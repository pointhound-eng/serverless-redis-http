// Run with @upstash/redis installed, SRH_SEARCH=true and a Valkey Search backend.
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

for (const dataType of ["hash", "json"]) {
  test(`SDK search over ${dataType}`, async (t) => {
    const name = "idx" + randomUUID().replaceAll("-", "");
    const prefix = name + ":";
    const schema = {
      price: { type: "F64", fast: true },
      title: { type: "TEXT", noStem: true },
      category: "KEYWORD",
      active: "BOOL",
      ...(dataType === "json" ? { nested: { field_d: "TEXT" } } : {}),
    };
    const options = { name, prefix, schema, dataType };
    const index = await redis.search.createIndex(options);
    const keys = [prefix + 1, prefix + 2];
    const alias = name + "_alias";
    t.after(async () => {
      await redis.search.alias.delete({ alias });
      await index.drop();
      await redis.del(...keys);
    });
    await redis.search.createIndex({ ...options, existsOk: true });
    for (const [i, key] of keys.entries()) {
      const doc = { title: "hello world", category: "A, B", price: i + 1, active: true };
      if (dataType === "json") {
        await redis.json.set(key, "$", { ...doc, nested: { field_d: "test" } });
      } else {
        await redis.hset(key, doc);
      }
    }
    assert.equal(await index.waitIndexing(), 1);
    assert.equal(await index.addAlias({ alias }), 1);
    assert.equal((await redis.search.alias.list())[alias], name);
    const aliasIndex = redis.search.index({ name: alias });
    assert.deepEqual(await aliasIndex.count({ filter: {} }), { count: 2 });
    assert.equal(await redis.search.alias.delete({ alias }), 1);
    const info = await index.describe();
    assert.equal(info.dataType, dataType);
    assert.deepEqual(info.prefixes, [prefix]);
    assert.deepEqual(info.schema.price, schema.price);
    assert.deepEqual(info.schema.title, schema.title);
    const filter = { title: "hello world", price: { $gt: 1 }, active: true, category: "A, B" };
    assert.deepEqual(await index.count({ filter }), { count: 1 });
    assert.deepEqual(await index.count({ filter: { $or: { price: 2, active: false } } }), { count: 1 });
    assert.deepEqual(await index.count({ filter: {
      $must: { active: true }, $mustNot: { price: 2, category: "unknown" },
    } }), { count: 1 });
    const [hit] = await index.query({ filter });
    assert.equal(hit.key, keys[1]);
    assert.equal(hit.data.price, 2);
    assert.equal(hit.data.title, "hello world");
    assert.equal(typeof hit.score, "number");
    const [projected] = await index.query({
      orderBy: { price: "DESC" },
      select: { price: true },
      limit: 1,
      offset: 1,
    });
    assert.deepEqual(projected.data, { price: 1 });
    const [empty] = await index.query({ select: {} });
    assert.ok(!("data" in empty));
    if (dataType === "json") {
      const [nested] = await index.query({
        filter: { "nested.field_d": "test" },
        select: { "nested.field_d": true },
      });
      assert.deepEqual(nested.data, { nested: { field_d: "test" } });
    }
    const stats = await index.aggregate({
      aggregations: { total: { $sum: { field: "price" } } },
    });
    assert.deepEqual(stats, { total: { value: 3 } });
    const highlighted = await index.query({
      filter: { title: "hello" },
      scoreFunc: { field: "price", scoreMode: "replace" },
      highlight: { fields: ["title"], preTag: "<b>", postTag: "</b>" },
    });
    assert.equal(highlighted[0].key, keys[1]);
    assert.equal(highlighted[0].score, 2);
    assert.equal(highlighted[0].data.title, "<b>hello</b> world");
    assert.deepEqual(await index.count({ filter: { title: { $regex: "^hello" } } }), { count: 2 });
    await assert.rejects(index.query({ filter: { title: { $regex: "[" } } }));
    const groups = await index.aggregate({
      aggregations: {
        byCategory: {
          $terms: { field: "category" },
          $aggs: { stats: { $stats: { field: "price" } } },
        },
      },
    });
    assert.deepEqual(groups.byCategory.buckets, [
      { key: "A, B", docCount: 2, stats: { count: 2, min: 1, max: 2, sum: 3, avg: 1.5 } },
    ]);
    assert.equal(await index.drop(), 1);
    assert.equal(await index.drop(), 0);
    assert.equal(await index.describe(), null);
    assert.equal(await index.waitIndexing(), 0);
    assert.equal(await redis.exists(...keys), 2);
  });
}

test("hybrid search uses external embeddings and reciprocal rank fusion", {
  skip: !process.env.SRH_EMBEDDING_URL,
}, async (t) => {
  const name = "idx" + randomUUID().replaceAll("-", "");
  const prefix = name + ":";
  const index = await redis.search.createIndex({
    name, prefix, dataType: "json", schema: { content: "HYBRID" },
  });
  const keys = [prefix + 1, prefix + 2];
  t.after(async () => {
    await index.drop();
    await redis.del(...keys);
  });
  const query = "fruit trees in a garden";
  await redis.json.set(keys[0], "$", { content: query });
  await redis.json.set(keys[1], "$", { content: "a long distance train" });
  await index.waitIndexing();
  const ann = { $ann: { field: "content", query } };
  const hits = await index.query({ filter: ann });
  assert.equal(hits[0].key, keys[0]);
  assert.ok(hits[0].score > hits[1].score);
  const fused = await index.query({
    filter: { $rrf: { retrievers: [ann, { content: "garden" }] } },
  });
  assert.equal(fused[0].key, keys[0]);
});

test("the backend applies the selected index language", async (t) => {
  const name = "idx" + randomUUID().replaceAll("-", "");
  const index = await redis.search.createIndex({
    name, dataType: "hash", prefix: name + ":", language: "turkish", schema: { title: "TEXT" },
  });
  t.after(() => index.drop());
  assert.equal((await index.describe()).language, "turkish");
  const [, names] = await redis.scan(0, { type: "search", match: name + "*" });
  assert.deepEqual(names, [name]);
});
