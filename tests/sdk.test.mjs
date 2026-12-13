import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { after, test } from "node:test";
import { Redis } from "@upstash/redis";

const config = {
  url: process.env.SRH_URL ?? "http://127.0.0.1:8080",
  token: process.env.SRH_TOKEN,
  retry: false,
  enableAutoPipelining: false,
};
assert.ok(config.token, "Set SRH_TOKEN to the test gateway token");
const redis = new Redis(config);
const encoded = new Redis({ ...config, responseEncoding: "base64" });
const namespace = "srh" + randomUUID().replaceAll("-", "");
const keys = new Set();

function key(name) {
  const k = `{${namespace}}:${name}`;
  keys.add(k);
  return k;
}

after(async () => {
  if (keys.size) await redis.del(...keys);
});

test("authenticated SDK and raw exec", async () => {
  const unauthorized = new Redis({ ...config, token: randomUUID() });
  await assert.rejects(unauthorized.ping(), { name: "UpstashError" });
  assert.equal(await redis.ping(), "PONG");
  assert.equal(await redis.exec(["ECHO", "untyped"]), "untyped");
});

for (const [mode, client] of [["plain", redis], ["base64", encoded]]) {
  test(`${mode} handles UTF-8, controls, JSON, booleans, nil and TTL`, async () => {
    const k = key(mode);
    const value = { text: "café 日本 🐕", nested: [1, false, null] };
    assert.equal(await client.set(k, value, { ex: 120, nx: true }), "OK");
    assert.equal(await client.set(k, 42, { nx: true }), null);
    assert.ok((await client.ttl(k)) > 0);
    assert.deepEqual(await client.get(k), value);
    const str = key(mode + ":str");
    const bool = key(mode + ":bool");
    const text = "a\r\nb\0c💾";
    await client.mset({ [str]: text, [bool]: false });
    assert.deepEqual(await client.mget(str, bool, key("absent"), str), [text, false, null, text]);
    assert.equal(await client.getdel(bool), false);
    assert.equal(await client.exists(bool), 0);
  });

  test(`${mode} pipeline and transaction preserve order and per-command errors`, async () => {
    for (const method of ["pipeline", "multi"]) {
      const k = key(mode + method);
      const replies = await client[method]()
        .set(k, 40).incrby(k, 2).lpush(k, "wrong type").get(k).get(key("absent"))
        .exec({ keepErrors: true });
      assert.deepEqual(replies.map((r) => r.result), ["OK", 42, undefined, 42, null]);
      assert.match(replies[2].error, /WRONGTYPE/i);
      await assert.rejects(client[method]().get(k).lpush(k, "bad").exec(), /WRONGTYPE/i);
    }
  });

  test(`${mode} nested stream replies and consumer groups`, async () => {
    const stream = key(mode + ":stream");
    const id = await client.xadd(stream, "*", { body: { x: "☺" } });
    assert.deepEqual(await client.xrange(stream, "-", "+"), { [id]: { body: { x: "☺" } } });
    await client.xgroup(stream, { type: "CREATE", group: "workers", id: "0" });
    assert.deepEqual(await client.xreadgroup("workers", "worker", stream, ">"),
      [[stream, [[id, ["body", { x: "☺" }]]]]]);
    assert.equal(await client.xack(stream, "workers", id), 1);
  });
}

test("queue-time errors abort every write in a transaction", async () => {
  const k = key("aborted");
  await assert.rejects(redis.multi().set(k, 1).get(k, "extra-argument").exec(), /EXECABORT|wrong number/i);
  assert.equal(await redis.get(k), null);
});

test("auto-pipeline splits at the SDK limit, preserves input order and reads raw strings", async () => {
  const client = new Redis({ ...config, enableAutoPipelining: true, automaticDeserialization: false });
  const k = key("auto");
  await client.set(k, 17);
  const before = client.pipelineCounter;
  const requests = Array.from({ length: 1001 }, (_, i) => client.get(i % 2 ? key("absent") : k));
  assert.deepEqual(await Promise.all(requests), requests.map((_, i) => i % 2 ? null : "17"));
  assert.equal(client.pipelineCounter - before, 2);
});

test("hash field serialization, cursor scans, lists, sets and sorted sets", async () => {
  const h = key("hash");
  await encoded.hset(h, { active: true, count: 2, nested: { message: "Hi" } });
  assert.equal(await encoded.hincrby(h, "count", 2), 4);
  assert.deepEqual(await encoded.hgetall(h), { active: true, count: 4, nested: { message: "Hi" } });
  let cursor = "0";
  const found = [];
  do {
    const [next, matches] = await encoded.scan(cursor, { match: h, count: 64 });
    assert.equal(typeof next, "string");
    cursor = next;
    found.push(...matches);
  } while (cursor !== "0");
  assert.ok(found.includes(h));
  const list = key("list");
  await encoded.rpush(list, { a: 1 }, "b");
  assert.deepEqual(await encoded.lrange(list, 0, -1), [{ a: 1 }, "b"]);
  const set = key("set");
  await encoded.sadd(set, "a", "b");
  assert.deepEqual(await encoded.smismember(set, ["a", "c"]), [1, 0]);
  const z = key("zset");
  await encoded.zadd(z, { score: 2, member: "b" }, { score: 1.5, member: "a" });
  assert.deepEqual(await encoded.zrange(z, 0, -1, { withScores: true }), ["a", 1.5, "b", 2]);
});

test("bitmaps, HyperLogLog and geospatial coordinates", async () => {
  const bits = key("bits");
  await redis.setbit(bits, 0, 1);
  assert.equal(await redis.bitcount(bits), 1);
  assert.deepEqual(await redis.bitfield(bits).get("u8", 0).exec(), [128]);
  const hll = key("hll");
  await redis.pfadd(hll, "repeat", "repeat");
  assert.equal(await redis.pfcount(hll), 1);
  const geo = key("geo");
  await redis.geoadd(geo, { longitude: -73.7, latitude: 40.6, member: "a" });
  assert.equal(await redis.geodist(geo, "a", "a"), "0.0000");
});

test("script cache miss, EVALSHA, SCRIPT EXISTS and read-only eval", async () => {
  const k = key("lua");
  const script = encoded.createScript(`return redis.call('INCRBY', KEYS[1], ARGV[1]) -- ${namespace}`);
  assert.equal(await script.exec([k], [2]), 2);
  assert.equal(await script.evalsha([k], [3]), 5);
  const sha = await encoded.scriptLoad("return redis.call('GET', KEYS[1])");
  assert.deepEqual(await encoded.scriptExists(sha), [1]);
  assert.equal(await encoded.evalshaRo(sha, [k], []), 5);
});

test("EVALSHA_RO accepts scripts without keys", async () => {
  const noKeys = await encoded.scriptLoad("return {ARGV[1], 'ok'}");
  assert.deepEqual(await encoded.evalshaRo(noKeys, [], ["value"]), ["value", "ok"]);
});

for (const prefix of ["", "p"]) {
  test(`${prefix}subscribe over SSE receives acknowledgements and JSON on encoded paths`, async (t) => {
    const channel = namespace + "/events #1";
    const pattern = prefix ? namespace + "/events *" : channel;
    const subscriber = redis[prefix + "subscribe"](pattern);
    t.after(() => subscriber.unsubscribe());
    function next(event) {
      return new Promise((resolve, reject) => {
        subscriber.on(event, resolve);
        subscriber.on("error", reject);
      });
    }
    assert.equal(await next(prefix + "subscribe"), 1);
    const incoming = next(prefix + "message");
    const message = { text: "text, comma, 🌍" };
    assert.equal(await redis.publish(channel, message), 1);
    assert.deepEqual(await incoming, prefix ? { pattern, channel, message } : { channel, message });
  });
}

test("opt-in administrative function loading and calls", {
  skip: process.env.SRH_ALLOW_ADMIN !== "true",
}, async (t) => {
  const code = `#!lua name=${namespace}
redis.register_function{function_name='${namespace}', callback=function(keys, args)
  return args[1]
end, flags={'no-writes'}}`;
  await redis.functions.load({ code });
  t.after(() => redis.functions.delete(namespace));
  const list = await encoded.functions.list({ libraryName: namespace });
  assert.equal(list[0].functions[0].name, namespace);
  assert.equal(await encoded.functions.call(namespace, [], ["test"]), "test");
  assert.equal(await encoded.functions.callRo(namespace, [], ["test"]), "test");
});

// Enforce these tests against an extension-capable endpoint before claiming parity.
const extension = { skip: process.env.SRH_REQUIRE_EXTENSIONS !== "true" };

const json = { skip: extension.skip && process.env.SRH_JSON !== "true" };

test("JSON object paths, nested replies, merge and deletion", json, async () => {
  const k = key("json-object");
  const doc = { obj: { a: 1 }, list: [1, 2] };
  assert.equal(await encoded.json.set(k, "$", doc, { nx: true }), "OK");
  assert.equal(await encoded.json.set(k, "$", {}, { nx: true }), null);
  assert.deepEqual(await encoded.json.get(k), doc);
  assert.deepEqual(await encoded.json.get(k, "$.missing"), []);
  assert.deepEqual(await encoded.json.type(k, "$.obj"), ["object"]);
  assert.deepEqual(await encoded.json.objkeys(k, "$.obj"), [["a"]]);
  assert.deepEqual(await encoded.json.objlen(k, "$.obj"), [1]);
  assert.deepEqual(await encoded.json.resp(k, "$.list"), [["[", 1, 2]]);
  assert.equal(await encoded.json.merge(k, "$.obj", { a: null, b: 42 }), "OK");
  assert.deepEqual(await encoded.json.get(k, "$.obj"), [{ b: 42 }]);
  assert.equal(await encoded.json.clear(k, "$.list"), 1);
  assert.equal(await encoded.json.del(k, "$.list"), 1);
  assert.equal(await encoded.json.forget(k, "$.obj"), 1);
  assert.deepEqual(await encoded.json.get(k), {});
});

test("JSON multi-key reads, numbers, toggles and strings", json, async () => {
  const a = key("json-a");
  const b = key("json-b");
  assert.equal(await redis.json.mset(
    { key: a, path: "$", value: { n: 3, yes: true, text: "abc" } },
    { key: b, path: "$", value: { n: 17 } },
  ), "OK");
  assert.deepEqual(await redis.json.numincrby(a, "$.n", 1), [4]);
  assert.deepEqual(await redis.json.nummultby(a, "$.n", 3), [12]);
  assert.deepEqual(await redis.json.mget([b, a, key("absent")], "$.n"), [[17], [12], null]);
  assert.deepEqual(await redis.json.toggle(a, "$.yes"), [0]);
  assert.deepEqual(await redis.json.strappend(a, "$.text", JSON.stringify("def")), [6]);
  assert.deepEqual(await redis.json.strlen(a, "$.text"), [6]);
  assert.deepEqual(await redis.json.get(a, "$.text", "$.yes"), { "$.text": ["abcdef"], "$.yes": [false] });
});

test("JSON array mutation and indexing in a transaction", json, async () => {
  const k = key("json-array");
  await redis.json.set(k, "$", ["a", "b"]);
  const value = JSON.stringify("c");
  const replies = await encoded.multi()
    .json.arrappend(k, "$", value)
    .json.arrindex(k, "$", value)
    .json.arrinsert(k, "$", 1, 0)
    .json.arrlen(k, "$")
    .json.arrpop(k, "$", 0)
    .json.arrtrim(k, "$", 1, 2)
    .json.get(k)
    .exec();
  assert.deepEqual(replies, [[3], [2], [4], [4], ["a"], [2], ["b", "c"]]);
});

test("recursive JSONPath traversal visits children first and retains sibling order", json, async () => {
  const a = key("nested-a");
  const b = key("nested-b");
  await redis.json.set(a, "$", { field: 1, inner: { field: 2 } });
  await redis.json.set(b, "$", { field: [], inner: { field: { x: 3 } } });
  const results = await redis.pipeline()
    .json.get(a, "$..field").json.mget([a, b], "$..field").json.objlen(b, "$..field")
    .exec();
  assert.deepEqual(results, [[2, 1], [[2, 1], [{ x: 3 }, []]], [1, null]]);
  await encoded.json.set(a, "$", { a: 2, b: 3, z: { a: 4, b: null }, c: [{ a: 6 }] });
  assert.deepEqual(await encoded.json.get(a, "$..a", "$..b"), {
    "$..a": [4, 6, 2], "$..b": [null, 3],
  });
  assert.deepEqual(await encoded.json.mget([a, key("absent")], "$..a"), [[4, 6, 2], null]);
});

const arrays = { skip: extension.skip && process.env.SRH_ARRAYS !== "true" };

test("sparse arrays preserve holes, order, TTL and cursor across position writes", arrays, async () => {
  const k = key("array");
  assert.equal(await redis.arseek(k, 99), 0);
  assert.equal(await redis.arnext(k), "0");
  assert.equal(await redis.armset(k, { 2: "a", 9000000000: { big: true } }), 2);
  await redis.expire(k, 120);
  assert.equal(await redis.arset(k, 2, "b", "c"), 1);
  assert.ok((await redis.ttl(k)) > 0);
  assert.equal(await redis.arcount(k), 3);
  assert.equal(await redis.arlen(k), "9000000001");
  assert.equal(await redis.arnext(k), "0");
  assert.deepEqual(await encoded.armget(k, 2, 1, 9000000000, 2), ["b", null, { big: true }, "b"]);
  assert.deepEqual(await redis.argetrange(k, 4, 1), [null, "c", "b", null]);
  assert.deepEqual(await redis.arscan(k, 9000000000, 0, { limit: 2 }), [
    ["9000000000", { big: true }], ["3", "c"],
  ]);
  assert.equal(await redis.arseek(k, 3), 1);
  assert.equal(await redis.arinsert(k, "d", "e"), "4");
  assert.equal(await redis.arget(k, 3), "d");
  const info = await encoded.arinfo(k);
  assert.equal(info.count, 4);
  assert.equal(info.nextInsertIndex, "5");
  assert.equal(await redis.ardel(k, 3, 3, 4), 2);
  assert.equal(await redis.arnext(k), "5");
  assert.equal(await redis.ardelrange(k, [0, 2], [2, 9000000000]), 2);
  assert.equal(await redis.exists(k), 0);
});

test("array ring wrap, resize and transaction ordering", arrays, async () => {
  const k = key("ring");
  assert.deepEqual(await encoded.multi().arring(k, 3, "a", "b", "c")
    .arring(k, 3, "d").arlastitems(k, 3).exec(), ["2", "0", ["b", "c", "d"]]);
  assert.deepEqual(await redis.arlastitems(k, 3, { rev: true }), ["d", "c", "b"]);
  await redis.arring(k, 5, "e");
  assert.deepEqual(await redis.arlastitems(k, 5), ["b", "c", "d", "e"]);
  await redis.arring(k, 2, "f");
  assert.deepEqual(await redis.arlastitems(k, 5), ["e", "f"]);
});

test("array predicates and reductions", arrays, async () => {
  const k = key("reduce");
  await redis.arset(k, 0, "error: disk", "ok", "ERROR: network", 3, 4.5, 4294967297);
  assert.deepEqual(await redis.argrep(k, "-", "+", {
    predicates: [{ match: "error" }], noCase: true,
  }), ["0", "2"]);
  assert.deepEqual(await redis.argrep(k, "-", "+", {
    predicates: [{ glob: "err?r:*" }, { match: "disk" }], combine: "AND", withValues: true,
  }), [["0", "error: disk"]]);
  assert.equal(await redis.arop(k, 0, 4, "SUM"), 7.5);
  assert.equal(await redis.arop(k, 0, 2, "MIN"), null);
  assert.equal(await redis.arop(k, 0, 4, "USED"), 5);
  assert.equal(await redis.arop(k, 0, 4, { match: "ok" }), 1);
  assert.equal(await redis.arop(k, 3, 5, "XOR"), 4294967302);
});

test("emulation bounds reject invalid writes without losing previous data", {
  skip: process.env.SRH_ARRAYS !== "true",
}, async () => {
  const k = key("guard");
  await redis.set(k, "ordinary value");
  await assert.rejects(redis.arinsert(k, "value"), /WRONGTYPE/);
  assert.equal(await redis.getdel(k), "ordinary value");
  await redis.arinsert(k, "kept");
  await assert.rejects(redis.armset(k, [[0, "changed"], [-1, "bad"]]), /invalid array/);
  await assert.rejects(redis.argetrange(k, 0, 512), /array range limit/);
  assert.deepEqual(await redis.argrep(k, "-", "+", { predicates: [{ re: ".*" }] }), ["0"]);
  assert.equal(await redis.arget(k, 0), "kept");
});

test("secondary search index", {
  skip: extension.skip && process.env.SRH_SEARCH !== "true",
}, async (t) => {
  const prefix = namespace + ":document:";
  keys.add(prefix + "1");
  const index = await redis.search.createIndex({
    name: namespace, dataType: "hash", prefix, schema: { title: "TEXT" },
  });
  t.after(() => index.drop());
  await redis.hset(prefix + "1", { title: "Redis" });
  await index.waitIndexing();
  assert.deepEqual(await index.count({ filter: {} }), { count: 1 });
});

const vectors = { skip: extension.skip && process.env.SRH_VECTOR !== "true" };

for (const metric of ["COSINE", "EUCLIDEAN", "DOT"]) {
  test(`vector ${metric} create, upsert, query, delete and drop`, vectors, async (t) => {
    const name = key(metric);
    const params = { name, dimension: 3, metric };
    const index = await encoded.vector.createIndex(params);
    t.after(() => index.drop());
    await encoded.vector.createIndex({ ...params, existsOk: true });
    await assert.rejects(encoded.vector.createIndex(params));
    assert.deepEqual(await index.info(), { dimension: 3, metric });
    assert.equal(await index.get("absent"), null);
    assert.equal(await index.add("one", new Float32Array([1, 0, 0])), 1);
    assert.equal(await index.add("two", [1, 0, 0]), 1);
    const bytes = Buffer.alloc(12);
    bytes.writeFloatLE(metric === "DOT" ? 0 : 2, 0);
    bytes.writeFloatLE(1, 4);
    assert.equal(await index.add("two", { base64: bytes.toString("base64") }), 0);
    assert.deepEqual(await index.get("two"), metric === "DOT" ? [0, 1, 0] : [2, 1, 0]);
    assert.equal(await index.count(), 2);
    await assert.rejects(index.add("bad", [1, 2]));
    await assert.rejects(index.query({ vector: [1, 0, 0], topK: 0 }));
    const expected = ["one", "two"];
    for (const profile of ["FAST", "BALANCED", "PRECISE"]) {
      const hits = await index.query({ vector: new Float32Array([1, 0, 0]), topK: 2, profile });
      assert.deepEqual(hits.map((hit) => hit.id), expected);
      assert.ok(hits[0].score > hits[1].score);
    }
    assert.equal(await index.delete("two"), 1);
    assert.equal(await index.count(), 1);
    assert.equal(await index.drop(), 1);
    assert.equal(await index.info(), null);
  });
}

test("hash field TTL and atomic read/delete", extension, async () => {
  const k = key("hash-ttl");
  await redis.hsetex(k, { expiration: { ex: 60 } }, { field: "value" });
  assert.ok((await redis.httl(k, "field"))[0] > 0);
  assert.deepEqual(await redis.hgetdel(k, "field"), { field: "value" });
});

test("extended stream deletion", extension, async () => {
  const k = key("extended-stream");
  const id = await redis.xadd(k, "*", { field: "value" });
  assert.deepEqual(await redis.xdelex(k, "KEEPREF", id), [1]);
});

test("typed cursor scan", async () => {
  const k = key("typed-scan");
  await redis.set(k, "x");
  let cursor = "0";
  const rows = [];
  do {
    const [next, matches] = await redis.scan(cursor, { match: k, withType: true });
    cursor = next;
    rows.push(...matches);
  } while (cursor !== "0");
  assert.deepEqual(rows, [{ key: k, type: "string" }]);
});
