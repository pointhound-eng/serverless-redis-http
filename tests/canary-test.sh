#!/bin/sh
set -eu
cat release.json
export UPSTASH_REDIS_REST_URL="$SRH_URL" UPSTASH_REDIS_REST_TOKEN="$SRH_TOKEN"
node --input-type=module -e '
for (let i = 0; i < 30; i++) {
  const res = await fetch(process.env.SRH_URL + "/readyz", { signal: AbortSignal.timeout(2000) }).catch(() => null);
  if (res?.ok) process.exit(0);
  await new Promise(resolve => setTimeout(resolve, 1000));
}
throw Error("Gateway did not become ready");
'

# Collect E2E evidence even when the inventory changes.
result=0
node canary-surface.mjs || result=1
node sdk-inventory.mjs check commands.txt || result=1
node --test --test-timeout=20000 sdk.test.mjs search.test.mjs arrays.test.mjs vector.test.mjs functions.test.mjs || result=1
bun test --cwd source/packages/redis ./pkg --timeout 20000 >/tmp/bun.log 2>&1 || result=1
cat /tmp/bun.log
node --input-type=module -e '
import { readFileSync } from "node:fs";
const log = readFileSync("/tmp/bun.log", "utf8");
if (!(Number(log.match(/^\s*(\d+) pass$/m)?.[1]) >= 1063) ||
    Number(log.match(/^\s*(\d+) skip$/m)?.[1] ?? 0) > 2) {
  throw Error("Upstream test coverage changed. Review test discovery and skips.");
}
'
exit "$result"
