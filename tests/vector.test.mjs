import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import test from "node:test";
import { Redis } from "@upstash/redis";

const redis = new Redis({
  url: process.env.SRH_URL ?? "http://127.0.0.1:8080",
  token: process.env.SRH_TOKEN,
  retry: false,
  enableAutoPipelining: false,
});

function indexName(t) {
  const name = "vector:" + randomUUID();
  t.after(() => redis.del(name));
  return name;
}

test("vector index identity, missing rows, expiry and idempotent creation", async (t) => {
  const name = indexName(t);
  const index = redis.vector.index(name);
  assert.equal(await index.count(), 0);
  assert.equal(await index.info(), null);
  assert.equal(await index.drop(), 0);
  await assert.rejects(index.get("a"), /not found/);
  await assert.rejects(index.delete("a"), /not found/);
  await assert.rejects(index.query({ vector: [1], topK: 1 }), /not found/);
  const create = ["VECTOR.CREATE", name, "METRIC", "cosine", "DIM", 1];
  assert.equal(await redis.exec(create), 1);
  assert.equal(await redis.expire(name, 60), 1);
  assert.equal(await redis.exec([...create, "EXISTSOK"]), 0);
  await assert.rejects(redis.exec(create), /already exists/);
  await assert.rejects(
    redis.vector.createIndex({ name, dimension: 1, metric: "DOT", existsOk: true }),
    /different configuration/,
  );
  assert.equal(await index.get("a"), null);
  await index.add("a", [1]);
  assert.ok(await redis.ttl(name) > 0);
  await redis.expire(name, 0);
  assert.equal(await index.count(), 0);
  assert.equal(await index.info(), null);
});

for (const metric of ["COSINE", "DOT", "EUCLIDEAN"]) {
  test(`vector ${metric} scores, ties and profiles`, async (t) => {
    const name = indexName(t);
    const index = await redis.vector.createIndex({ name, dimension: 2, metric });
    for (const [id, vector] of [["z", [0, 1]], ["123", [0, -1]], ["positive", [1, 0]], ["negative", [-1, 0]]]) {
      await index.add(id, vector);
    }
    const expected = [
      { id: "positive", score: 1 },
      { id: "123", score: metric === "EUCLIDEAN" ? 1 / 3 : 0.5 },
      { id: "z", score: metric === "EUCLIDEAN" ? 1 / 3 : 0.5 },
      { id: "negative", score: metric === "EUCLIDEAN" ? 1 / 5 : 0 },
    ];
    for (const profile of [undefined, "FAST", "BALANCED", "PRECISE"]) {
      assert.deepEqual(await index.query({ vector: [1, 0], topK: 1000, profile }), expected);
    }
    const raw = await redis.exec(["VECTOR.QUERY", name, "VALUES", 2, 1, 0, "TOPK", 1, "PROFILE", "fast"]);
    assert.equal(raw[0][0], "positive");
    assert.equal(Number(raw[0][1]), 1);
    await assert.rejects(index.query({ vector: [1, 0], topK: 1001 }));
    await assert.rejects(index.query({ vector: [1, 0], topK: 1, profile: "INVALID" }));
    if (metric === "DOT") {
      await assert.rejects(index.add("a", [1, 2]), /unit vector/);
      await assert.rejects(index.query({ vector: [0, 0], topK: 1 }), /unit vector/);
      assert.equal(await index.add("a", [0.6, 0.8]), 1);
    }
  });
}

test("vector accepts the full dimension range and rejects oversize indexes", async (t) => {
  const name = indexName(t);
  const metric = "EUCLIDEAN";
  for (const dimension of [0, 32769, 1.5]) {
    await assert.rejects(redis.vector.createIndex({ name, dimension, metric }));
  }
  const dimension = 32768;
  const index = await redis.vector.createIndex({ name, dimension, metric });
  const values = new Float32Array(dimension);
  values[0] = 0.1;
  values[dimension - 1] = 1;
  assert.equal(await index.add("a", values), 1);
  const numbers = Array.from(values);
  assert.deepEqual(await index.get("a"), numbers);
  assert.deepEqual(await index.query({ vector: numbers, topK: 1, profile: "FAST" }), [{ id: "a", score: 1 }]);
  for (let i = 1; i < 8; i++) {
    assert.equal(await index.add(String(i), values), 1);
  }
  await assert.rejects(index.add("overflow", values), /index limit/);
  assert.equal(await index.add("a", numbers), 0);
  assert.equal(await index.count(), 8);
});

test("vector malformed arguments never alter an existing entry", async (t) => {
  const name = indexName(t);
  const index = await redis.vector.createIndex({ name, dimension: 1, metric: "COSINE" });
  await index.add("a", [1]);
  for (const bad of [[0], [1, 2], { base64: "?" }, { base64: "AA==" }, new Float32Array([NaN]), new Float32Array([Infinity])]) {
    await assert.rejects(index.add("a", bad));
  }
  await assert.rejects(redis.exec(["VECTOR.ADD", name, "a", "PROFILE", "FAST", "VALUES", 1, 2]));
  await assert.rejects(redis.exec(["VECTOR.QUERY", name, "TOPK", 1, "VALUES", 1, 1, "TOPK", 2]));
  assert.deepEqual(await index.get("a"), [1]);
});

test("vector key type checks protect unrelated hashes", async (t) => {
  const name = indexName(t);
  await redis.hset(name, { unrelated: "value" });
  await assert.rejects(redis.vector.createIndex({ name, dimension: 1, metric: "DOT" }));
  await assert.rejects(redis.vector.index(name).drop());
  assert.equal(await redis.hget(name, "unrelated"), "value");
});
