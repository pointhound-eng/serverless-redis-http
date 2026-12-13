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

test("read-only function calls preserve keys and args across library replacement", async (t) => {
  const lib = "srh" + randomUUID().replaceAll("-", "");
  const keys = ["{" + lib + "}:a", "{" + lib + "}:b"];
  const args = ["a\0b", "café"];
  const code = (version) => `#!lua name=${lib}
local function read(key) return redis.call("GET", key) end
redis.register_function{
  function_name="${lib}_read",
  callback=function(keys, args)
    return {"${version}", read(keys[2]), read(keys[1]), args[2], args[1]}
  end
}
redis.register_function("${lib}_first", function(keys, args) return args[1] end)`;
  await redis.functions.load({ code: code("first") });
  t.after(() => redis.functions.delete(lib));
  t.after(() => redis.del(...keys));
  await redis.set(keys[0], "first value", { ex: 60 });
  await redis.set(keys[1], "second value", { ex: 60 });
  assert.equal(await redis.functions.callRo(lib + "_first", [], args), args[0]);
  for (const version of ["first", "second"]) {
    if (version === "second") await redis.functions.load({ code: code(version), replace: true });
    assert.deepEqual(await redis.functions.callRo(lib + "_read", keys, args), [
      version, "second value", "first value", args[1], args[0],
    ]);
  }
});

test("read-only function calls reject writes on both native and adapted paths", async (t) => {
  const lib = "srh" + randomUUID().replaceAll("-", "");
  const key = "srh:" + lib;
  const code = `#!lua name=${lib}
local function change(keys, args)
  return redis.call("SET", keys[1], args[1])
end
redis.register_function("${lib}_write", change)
redis.register_function{function_name="${lib}_flagged", callback=change, flags={"no-writes"}}`;
  await redis.functions.load({ code });
  t.after(() => redis.functions.delete(lib));
  t.after(() => redis.del(key));
  await redis.set(key, "original", { ex: 60 });
  for (const fn of ["_write", "_flagged"]) {
    await assert.rejects(redis.functions.callRo(lib + fn, [key], ["unexpected"]), /read-only/i);
    assert.equal(await redis.get(key), "original");
  }
  assert.equal(await redis.functions.call(lib + "_write", [key], ["changed"]), "OK");
  assert.equal(await redis.get(key), "changed");
});

test("a function deleted earlier in a transaction cannot run from a stale lookup", async (t) => {
  const lib = "srh" + randomUUID().replaceAll("-", "");
  const code = `#!lua name=${lib}
redis.register_function("${lib}", function() return "stale" end)`;
  await redis.functions.load({ code });
  t.after(async () => {
    if ((await redis.functions.list({ libraryName: lib })).length) await redis.functions.delete(lib);
  });
  const res = await fetch((process.env.SRH_URL ?? "http://127.0.0.1:8080") + "/multi-exec", {
    method: "POST",
    headers: { authorization: "Bearer " + process.env.SRH_TOKEN, "Content-Type": "application/json" },
    body: JSON.stringify([["FUNCTION", "DELETE", lib], ["FCALL_RO", lib, 0]]),
  });
  assert.equal(res.status, 200);
  const [deleted, call] = await res.json();
  assert.equal(deleted.result, "OK");
  assert.match(call.error, /not found/i);
});
