import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import test from "node:test";

const url = process.env.SRH_URL ?? "http://127.0.0.1:8080";
const token = process.env.SRH_TOKEN;
assert.ok(token);

function send(path, body, authorization = "Bearer " + token) {
  return fetch(url + path, {
    method: "POST",
    headers: { authorization, "Content-Type": "application/json" },
    body: typeof body === "string" ? body : JSON.stringify(body),
  });
}

test("probes are accessible and a query token cannot authorize a command", async () => {
  for (const path of ["/healthz", "/readyz"]) {
    assert.equal((await fetch(url + path)).status, 200);
  }
  for (const path of ["/", "/multi-exec", "/pipeline", "/subscribe/example", "/psubscribe/*"]) {
    const res = await send(path + "?_token=invalid", [], "Bearer " + randomUUID());
    assert.equal(res.status, 401);
    assert.deepEqual(await res.json(), { error: "unauthorized" });
  }
});

test("invalid requests fail before the first write", async () => {
  const key = "srh:" + randomUUID();
  const first = ["SET", key, "unexpected", "EX", 30];
  for (const path of ["/pipeline", "/multi-exec"]) {
    for (const command of [["SELECT", 1], ["CLIENT", "REPLY", "OFF"], ["AUTH", "invalid"],
      ["CONFIG", "GET", "*"], ["SUBSCRIBE", key], ["MULTI"], ["QUIT"]]) {
      assert.equal((await send(path, [first, command])).status, 403);
    }
    assert.equal((await send(path, [first, null])).status, 400);
    assert.equal((await send(path, Array(4097).fill(first))).status, 400);
  }
  assert.deepEqual(await (await send("/", ["GET", key])).json(), { result: null });
  assert.equal((await send("/", ["GET", "x".repeat(1 << 20)])).status, 413);
  assert.equal((await send("/", "{")).status, 400);
});

test("default policy rejects administrative commands", { skip: process.env.SRH_ALLOW_ADMIN === "true" }, async () => {
  for (const cmd of [["FLUSHALL", "invalid"], ["FLUSHDB", "invalid"], ["SCRIPT", "FLUSH", "invalid"],
      ["FUNCTION", "LOAD", "invalid"]]) {
    assert.equal((await send("/", cmd)).status, 403);
  }
});

test("timed-out connections are discarded", { skip: process.env.SRH_TEST_TIMEOUT !== "true" }, async () => {
  const res = await send("/", ["BLPOP", "srh:" + randomUUID(), 10]);
  assert.equal(res.status, 504);
  assert.deepEqual(await (await send("/", ["PING"])).json(), { result: "PONG" });
});

test("responses stay private and ambiguous encodings cannot mutate data", async () => {
  const key = "srh:" + randomUUID();
  for (const [headers, status] of [
    [{ "content-encoding": "gzip" }, 415],
    [[["upstash-encoding", "base64"], ["upstash-encoding", "raw"]], 400],
  ]) {
    const requestHeaders = new Headers(headers);
    requestHeaders.set("Authorization", "Bearer " + token);
    const response = await fetch(url, {
      method: "POST", headers: requestHeaders, body: JSON.stringify(["SET", key, 1, "EX", 60]),
    });
    assert.equal(response.status, status);
    assert.equal(response.headers.get("cache-control"), "no-store");
    assert.equal(response.headers.get("x-content-type-options"), "nosniff");
  }
  const get = await send("/", ["GET", key]);
  assert.equal(get.headers.get("cache-control"), "no-store");
  assert.deepEqual(await get.json(), { result: null });
});

test("malformed scalars and aggregate argument overflow reject the entire batch", async () => {
  const key = "srh:" + randomUUID();
  const write = ["SET", key, "unexpected", "EX", 30];
  for (const value of [null, {}, [], { "$serde_json::private::Number": "42" }]) {
    assert.equal((await send("/multi-exec", [write, ["ECHO", value]])).status, 400);
  }
  const row = ["MGET", ...Array(16383).fill("k")];
  assert.equal((await send("/pipeline", [write, row, row, row, row])).status, 400);
  assert.deepEqual(await (await send("/", ["GET", key])).json(), { result: null });
  assert.deepEqual(await (await send("/", '["ECHO",9223372036854775807]')).json(), {result: "9223372036854775807"});
});
