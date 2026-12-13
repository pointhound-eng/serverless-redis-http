// Resolve once to avoid racing a dist-tag update between the client and source suites.
// No downloaded SDK or upstream test code runs during the networked build.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";

async function download(url) {
  const response = await fetch(url, { redirect: "error", signal: AbortSignal.timeout(90_000) });
  assert.ok(response.ok, `${url} returned ${response.status}`);
  return response;
}

const metadata = await download("https://registry.npmjs.org/@upstash%2fredis/latest");
const { name, version, gitHead, dist } = await metadata.json();
assert.equal(name, "@upstash/redis");
assert.match(version, /^\d+\.\d+\.\d+$/);
assert.match(gitHead, /^[a-f0-9]{40}$/);
assert.match(dist.integrity, /^sha512-[A-Za-z0-9+/]+=*$/);
writeFileSync("package.json", "{}");
execFileSync("npm", [
  "install", "--ignore-scripts", "--no-audit", "--no-fund", "--save-exact",
  `@upstash/redis@${version}`, "baseline@npm:@upstash/redis@1.41.1", "uncrypto@0.1.3",
], { stdio: "inherit" });
const installed = JSON.parse(readFileSync("package-lock.json")).packages["node_modules/@upstash/redis"];
assert.equal(installed.version, version);
assert.equal(installed.integrity, dist.integrity);

const response = await download(`https://codeload.github.com/upstash/redis-js/tar.gz/${gitHead}`);
const archive = Buffer.from(await response.arrayBuffer());
mkdirSync("source");
execFileSync("tar", ["-xzf", "-", "--strip-components=1", "-C", "source"], { input: archive });
const source = JSON.parse(readFileSync("source/packages/redis/package.json"));
assert.equal(source.name, name);
assert.equal(source.version, version);
writeFileSync("release.json", JSON.stringify({
  name, version, gitHead, integrity: dist.integrity,
  sourceSHA256: createHash("sha256").update(archive).digest("hex"),
}) + "\n");
