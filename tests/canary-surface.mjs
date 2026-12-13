import { Redis as Baseline } from "baseline";
import { Redis as Latest } from "@upstash/redis";

// Include prototype helpers and namespaced builders omitted by the wire inventory.
// Use descriptors so discovery does not invoke arbitrary getters.
function surface(Client) {
  const db = new Client({ url: "http://gateway:8080", token: "inventory", enableAutoPipelining: false });
  const pipeline = db.pipeline();
  const targets = {
    db, pipeline, multi: db.multi(), json: db.json, functions: db.functions,
    pipelineJson: pipeline.json, pipelineFunctions: pipeline.functions,
    search: db.search, aliases: db.search.alias, searchIndex: db.search.index("inventory"),
    vector: db.vector, vectorIndex: db.vector.index("inventory"),
    bitfield: db.bitfield("inventory"), script: db.createScript("return 1"),
  };
  const names = new Set();
  for (const [prefix, target] of Object.entries(targets)) {
    for (let p = target; p && p !== Object.prototype; p = Object.getPrototypeOf(p)) {
      for (const [key, descriptor] of Object.entries(Object.getOwnPropertyDescriptors(p))) {
        if (key !== "constructor" && (descriptor.get || typeof descriptor.value === "function")) {
          names.add(prefix + "." + key);
        }
      }
    }
  }
  return names;
}

const baseline = surface(Baseline);
const latest = surface(Latest);
const added = [...latest.difference(baseline)].sort();
const removed = [...baseline.difference(latest)].sort();
console.log("SDK method and accessor comparison", { baseline: baseline.size, latest: latest.size, added, removed });
if (added.length || removed.length) process.exitCode = 1;
