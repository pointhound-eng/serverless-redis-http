import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import test from "node:test";
import { Redis } from "@upstash/redis";

const redis = new Redis({
  url: process.env.SRH_URL ?? "http://127.0.0.1:8080",
  token: process.env.SRH_TOKEN,
  retry: false,
  responseEncoding: "base64",
  enableAutoPipelining: false,
});

function array(t) {
  const key = "array:" + randomUUID();
  t.after(() => redis.del(key));
  return key;
}

test("ARGREP supports classes, escaped literals and bounded regex in a transaction", async (t) => {
  const k = array(t);
  const [count, matches, indexes, removed] = await redis.multi()
    .arset(k, 0, "disk*01", "Disk*02", "disk?03", "disk*00", "disk*20")
    .argrep(k, "-", "+", {
      predicates: [{ glob: "disk\\*[0-9][^0]" }, { re: "^disk\\*\\d{2}$" }],
      combine: "and", noCase: true, withValues: true,
    })
    .argrep(k, "+", "-", {
      predicates: [{ exact: "Disk*02" }, { glob: "disk\\?[0-1]?" }, { re: "missing" }],
      combine: "or", limit: 1,
    })
    .ardelrange(k, [0, 4])
    .exec();
  assert.equal(count, 5);
  assert.deepEqual(matches, [["0", "disk*01"], ["1", "Disk*02"]]);
  assert.deepEqual(indexes, ["2"]);
  assert.equal(removed, 5);
  assert.deepEqual(await redis.argrep(k, "-", "+", { predicates: [{ re: ".*" }] }), []);
});

test("ARGREP validates predicate count, syntax, limit and pattern size", async (t) => {
  const k = array(t);
  const grep = (predicates, limit) => redis.argrep(k, "-", "+", { predicates, limit });
  await redis.arset(k, 4, "x");
  assert.deepEqual(await grep(Array.from({ length: 250 }, () => ({ exact: "x" }))), ["4"]);
  for (const options of [
    [], [{ re: "(" }], [{ re: "(x)\\1" }], [{ re: "a".repeat(2049) }],
    [{ glob: "[abc" }], Array.from({ length: 251 }, () => ({ exact: "x" })),
  ]) {
    await assert.rejects(grep(options), /ARGREP/);
  }
  await assert.rejects(grep([{ match: "x" }], 0), /ARGREP/);
});

test("ARINFO reports logical sparse pages and FULL statistics", async (t) => {
  const k = array(t);
  await assert.rejects(redis.arinfo(k), /no such key/);
  await redis.armset(k, [[0, "a"], [4095, "b"], [4096, "c"], ["18446744073709551614", "d"]]);
  const info = await redis.arinfo(k);
  assert.deepEqual(info, {
    len: "18446744073709551615", count: 4, nextInsertIndex: "0",
    sliceSize: 4096, slices: 3, directorySize: 3, superDirEntries: 0,
  });
  const full = await redis.arinfo(k, { full: true });
  assert.equal(full.sparseSlices, 3);
  assert.equal(full.denseSlices, 0);
  assert.equal(full.avgDenseSize, 0);
  assert.equal(full.avgDenseFill, 0);
  assert.ok(Math.abs(full.avgSparseSize - 4 / 3) < 1e-10);
});

test("u64 indexing preserves sparse ranges, carries, deletes and exhaustion", async (t) => {
  const k = array(t);
  const hi = "18446744073709551613";
  const max = "18446744073709551614";
  await redis.arset(k, "999999999999", "a", "b");
  assert.deepEqual(await redis.argetrange(k, "1000000000000", "999999999999"), ["b", "a"]);
  await redis.arset(k, hi, "p");
  assert.equal(await redis.arseek(k, hi), 1);
  assert.equal(await redis.arnext(k), hi);
  assert.equal(await redis.arinsert(k, "x", "y"), max);
  assert.equal(await redis.arnext(k), null);
  await assert.rejects(redis.arinsert(k, "overflow"), /overflow/);
  await assert.rejects(redis.arset(k, max, "bad", "bad"), /too large/);
  assert.deepEqual(await redis.arlastitems(k, 2), ["x", "y"]);
  assert.deepEqual(await redis.argrep(k, hi, "+", { predicates: [{ re: "[xy]" }] }), [hi, max]);
  assert.deepEqual(await redis.arscan(k, max, hi), [[max, "y"], [hi, "x"]]);
  assert.equal(await redis.ardelrange(k, [hi, max]), 2);
  assert.equal(await redis.arlen(k), "1000000000001");
});

test("AROP folds signed 64-bit operands before converting the SDK result", async (t) => {
  const k = array(t);
  await redis.arset(k, 0, "9223372036854775807", "9223372036854775806", 15.75, "ignored");
  assert.equal(await redis.arop(k, 0, 1, "xor"), 1);
  assert.equal(await redis.arop(k, 0, 3, "and"), 14);
  await redis.arset(k, 0, "-9223372036854775807", "9223372036854775806");
  assert.equal(await redis.arop(k, 0, 1, "or"), -1);
  assert.equal(await redis.arop(k, 0, 1, "and"), 0);
  await redis.arset(k, 0, "9223372036854775808");
  await assert.rejects(redis.arop(k, 0, 1, "and"), /outside i64/);
});
