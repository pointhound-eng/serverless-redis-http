// Portable, non-administrative E2E for Node, Bun, Deno and isolated cloud canaries.
import { Redis } from "@upstash/redis";
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";

const url = process.env.SRH_URL;
const token = process.env.SRH_TOKEN;
assert.ok(token && url);
const endpoint = new URL(url);
assert.ok(endpoint.protocol === "https:" ||
  (endpoint.protocol === "http:" && endpoint.hostname === "127.0.0.1"));
assert.ok(!endpoint.username && !endpoint.password && !endpoint.search && !endpoint.hash);
const db = new Redis({ url, token, retry: false, responseEncoding: "base64" });
const key = "{srh-ci-" + randomUUID() + "}";
const counter = key + ":counter";
const value = { spanish: "mañana", count: 42, nested: [null, false, "🐕"] };
try {
  assert.equal(await db.ping(), "PONG");
  assert.equal(await db.set(key, value, { nx: true, ex: 120 }), "OK");
  assert.deepEqual(await Promise.all([db.get(key), db.get(counter)]), [value, null]);
  assert.deepEqual(await db.pipeline().get(key).set(counter, 0, { ex: 120 }).exec(), [value, "OK"]);
  assert.deepEqual(await db.multi().incr(counter).get(counter).exec(), [1, 1]);
  assert.equal(await db.eval("return redis.call('GET', KEYS[1])", [counter], []), 1);
  assert.ok(await db.ttl(key) > 0);
} finally {
  await db.del(key, counter);
}
console.log("SDK round trip passed");
