import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { Redis } from "@upstash/redis";

// Discover the SDK's command methods without issuing a request. The raw exec()
// escape hatch can send arbitrary commands and has no finite inventory.
const redis = new Redis({
  url: "http://127.0.0.1:8080",
  token: "inventory",
  enableAutoPipelining: false,
});
const aliases = {
  clientSetinfo: "client|setinfo",
  evalRo: "eval_ro",
  evalshaRo: "evalsha_ro",
  scriptExists: "script|exists",
  scriptLoad: "script|load",
  scriptFlush: "script|flush",
};
const helpers = new Set(["use", "addTelemetry", "pipeline", "autoPipeline", "exec"]);
const commands = new Set([
  ...Object.keys(redis)
    .filter((k) => typeof redis[k] === "function" && !helpers.has(k))
    .map((k) => aliases[k] ?? k),
  "exec", // multi() sends MULTI + EXEC
  "scan", // prototype method
  ...Object.keys(redis.json).map((k) => "json." + k),
  ...Object.keys(redis.functions).map((k) => {
    if (k === "call") return "fcall";
    if (k === "callRo") return "fcall_ro";
    return "function|" + k;
  }),
  ...["create", "describe", "drop", "query", "count", "aggregate", "waitindexing",
      "aliasadd", "aliasdel", "listaliases"].map((k) => "search." + k),
  ...["create", "add", "get", "del", "count", "drop", "info", "query"].map((k) => "vector." + k),
]);
const inventory = [...commands].sort();
if (process.argv[2] === "inventory") {
  console.log(inventory.join("\n"));
} else if (process.argv[2] === "check") {
  const allowed = new Set(readFileSync(process.argv[3], "utf8").trim().split(/\r?\n/));
  const dedicated = new Set(["multi", "exec", "subscribe", "psubscribe"]);
  const missing = inventory.filter((k) => !dedicated.has(k) && !allowed.has(k));
  if (missing.length) throw new Error("Missing SDK command routes: " + missing.join(", "));
  console.log(`SDK routes: ${inventory.length - dedicated.size} listed commands and ${dedicated.size} dedicated verbs`);
} else {
  // COMMAND LIST tests name availability only. ACLs, command flags, result
  // shapes and gateway policy are separate checks exercised through HTTP.
  const names = JSON.parse(execFileSync("valkey-cli", [
    ...process.argv.slice(3), "--json", "COMMAND", "LIST",
  ], { encoding: "utf8" }));
  const supported = new Set(names.map((k) => k.toLowerCase()));
  const missing = inventory.filter((k) => !supported.has(k));
  console.log(JSON.stringify({
    total: inventory.length,
    advertised: inventory.length - missing.length,
    missing,
  }, null, 2));
  if (missing.length && process.env.SRH_REQUIRE_EXTENSIONS === "true") process.exitCode = 1;
}
