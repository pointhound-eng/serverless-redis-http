# SDK compatibility checks

Use an isolated test database. The HTTP suite writes randomly named keys, subscribes to channels, runs scripts, and cleans up after itself. The optional admin test loads and removes a uniquely named function library. Run with Node.js 24 or newer and npm. The runner installs the pinned JavaScript SDK in a temporary directory and disables npm lifecycle scripts.

```sh
# Print the SDK wire inventory, one command or subcommand per line.
tests/run-sdk.sh inventory

# Ask a local Valkey directly for COMMAND LIST. Requires valkey-cli.
tests/run-sdk.sh probe -h 127.0.0.1 -p 6379

# Export the test gateway's SRH_TOKEN in this shell first.
SRH_URL=http://127.0.0.1:8080 tests/run-sdk.sh

# Use these flags on both the gateway and test process to exercise adapters.
SRH_ARRAYS=true SRH_VECTOR=true SRH_JSON=true SRH_SEARCH=true tests/run-sdk.sh
```

The inventory covers 236 wire verbs and subcommands in `@upstash/redis@1.41.1`. It includes the transaction and subscription commands that have dedicated HTTP routes. The SDK's arbitrary `exec()` method remains subject to the gateway allowlist. When updating the pinned SDK, review the manual mappings for namespaces, prototypes and helpers.

The probe reports what the backend advertises. Server ACLs, option support, gateway policy and emulation can change the actual behavior. The HTTP suite separately checks the allowlist and exercises real SDK calls. Use `SRH_ALLOW_ADMIN=true` only on an isolated gateway and its test process to include function management. Use `SRH_REQUIRE_EXTENSIONS=true` to also require JSON, search, array, vector, hash-field expiry and extended stream behavior. With this setting the direct probe will also fail for any missing native command, even if the gateway emulates it.

## Reproduce the complete suite

Use a **new disposable database** with no other clients. The upstream tests delete keys, drop indexes and change function libraries. The commands below use Node 26, Bun 1.3.12, npm, shasum, Docker Compose and curl from the fork root. The semantic override downloads MiniLM and starts a private embedding fixture. The first start can take several minutes.

```sh
# Leave port 8080 free for the upstream HTTP mocks.
export PORT=18108
export SRH_URL="http://127.0.0.1:$PORT"
export SRH_TOKEN="$(openssl rand -hex 32)"
export SRH_ALLOW_ADMIN=true SRH_ARRAYS=true SRH_VECTOR=true SRH_SEARCH=true SRH_JSON=true
export SRH_EMBEDDING_URL=http://embeddings:18718/v1/embeddings
docker compose -f compose.yaml -f compose.semantic.yaml up --build -d
curl --retry 20 --retry-all-errors --retry-delay 1 --max-time 4 -fsS "$SRH_URL/readyz"
SRH_REQUIRE_EXTENSIONS=true tests/run-sdk.sh
SRH_DISPOSABLE=yes tests/upstream.sh
docker compose -f compose.yaml -f compose.semantic.yaml down
```

The upstream runner verifies the source archive digest at the npm release's Git commit and runs the entire unmodified package test directory. It always targets loopback. Upstream skips PUBLISH's return value and zero-key EVALSHA_RO. The fork checks the subscriber count and runs a zero-key script. The separate HTTP policy suite runs with administrative commands disabled.

## Check the latest upstream release

Run `tests/canary.sh` from the repository root with OpenSSL and Docker Compose 2.24.4 or newer. The [SDK canary](../.github/workflows/compat.yml) runs this command daily at 06:17 UTC on the default branch, on manual dispatch and on PRs that change the canary inputs. Enable Actions and scheduled workflows on forks after reviewing the workflow. The regular gateway workflow continues to run the pinned release on every PR.

Each run resolves npm’s `@upstash/redis@latest` once, checks its version and SHA-512 integrity against the installed package, and fetches the upstream source at that release’s exact Git commit. The log records the release, Git SHA, npm integrity and source archive SHA-256. The package install disables lifecycle scripts. The test container runs as a non-root user on a Docker internal network with only a disposable gateway, a read-only root filesystem and no host mounts. The gateway publishes no host ports. The disposable stack and project images are removed on exit.

The canary compares method and accessor names with 1.41.1 across the client, pipelines, transactions, script and bitfield builders, JSON, functions, search and vector namespaces. It checks the wire inventory against the gateway routes and exercises the published client end to end. It also runs the matching upstream Bun suite. Added or removed methods, failed tests, fewer than 1,063 upstream passes or more than two upstream skips fail the job. Method discovery cannot detect every option or type change. Review the upstream changelog and failing cases before updating the baseline, route mappings and coverage thresholds together. Keep the pinned archive digest in `upstream.sh` independent of the live check.

## Search requirements

For HASH or JSON sources, use Valkey Search with FT.CREATE, FT.INFO, FT.SEARCH, FT.AGGREGATE and FT.DROPINDEX. JSON also requires Valkey JSON. Choose supported language and prefix options for the installed module. Reserve `__srh:search:aliases` and `__srh:search:sources` for catalog hashes. Delete aliases before dropping targets. Issue dependent schema, alias and query changes in separate calls because metadata is resolved before batch execution.

STRING and STREAM sources use bounded snapshots in Lua, including a watermark for streams created with SKIPINITIALSCAN. String snapshots inspect databases of at most 8,192 keys and consider at most 512 matching keys totaling 2 MiB. The initial-scan exclusion for strings compares content hashes, so a rewrite with identical content stays excluded. Stream snapshots use at most 512 entries. The catalog permits 256 snapshot indexes per database.

Advanced queries process up to 512 complete candidate documents and 1 MiB of content, with a 2 MiB rendering budget. Aggregations allow four nesting levels. Regex patterns are limited to 256 bytes, fuzzy distance to three and phrase slop to 64. Analyzer behavior, date comparisons, ranking and scoring can differ from the hosted engine. Semantic queries require a configured embeddings endpoint. They send batches of up to 32 inputs, with at most 8 KiB per field and 256 KiB of input per retrieval. The gateway computes exact cosine scores and supports reciprocal rank fusion. It does not persist embeddings. Never expose the unauthenticated Python fixture publicly.

## Array adapter limits

`SRH_ARRAYS=true` translates each of the 18 array commands into one atomic Lua operation. The adapter stores a versioned string at the original key. Expiration, deletion and transactions use this same key. Native `TYPE` and typed scans report `string`. Reserve these keys for array operations and key-level commands. Plain string writes can destroy the representation. Keep the flag consistent across writers and readers. Export the values before changing to native arrays.

- Each operation reads the array, and writes replace it with `SET KEEPTTL`. The backend must permit scripting and the underlying string and key operations.
- Each array holds up to 512 occupied slots and 64 KiB of encoded data. Indices range from 0 through 18,446,744,073,709,551,614. Use decimal strings above the JavaScript safe integer range. Appends also require a representable next cursor. Ring size, dense reads and multi-gets are capped at 512. Each request to the adapter accepts up to 64 KiB of arguments and 32 deletion ranges. The gateway also limits translated commands in a batch.
- `ARINFO FULL` reports logical 4,096-slot sparse pages. These counts describe the adapter representation. Native allocation statistics can differ.
- `ARGREP` supports exact, substring, regex and Unicode glob predicates with ranges and escaping. Rust regex excludes lookaround and backreferences. Use at most 250 predicates of 2,048 bytes each, 64 KiB total options and a 512 KiB compilation budget.
- Numeric reductions use Lua doubles. Bitwise folding operates on integer limbs before the SDK converts the response.

## JSON adapter limits

The SDK suite exercises all 23 JSON methods against Valkey JSON. For string literals passed to operations such as `json.strappend` or `json.arrappend`, pass serialized JSON such as `JSON.stringify("value")`.

The upstream SDK tests for [JSON.GET](https://github.com/upstash/redis-js/blob/25524427a3f0c1411d4258e19fa4b73cd42e1bba/packages/redis/pkg/commands/json_get.test.ts), [JSON.MGET](https://github.com/upstash/redis-js/blob/25524427a3f0c1411d4258e19fa4b73cd42e1bba/packages/redis/pkg/commands/json_mget.test.ts) [JSON.OBJKEYS](https://github.com/upstash/redis-js/blob/25524427a3f0c1411d4258e19fa4b73cd42e1bba/packages/redis/pkg/commands/json_objkeys.test.ts) and [JSON.OBJLEN](https://github.com/upstash/redis-js/blob/25524427a3f0c1411d4258e19fa4b73cd42e1bba/packages/redis/pkg/commands/json_objlen.test.ts) expect children before parents for recursive field matches. With `SRH_JSON=true`, the gateway fetches complete documents in one backend operation and walks them in this order. The adapter handles simple `$..field` paths of up to 128 ASCII letters, digits or underscores. It accepts up to 16 such paths in a single GET. Other path forms, mixed paths and formatting options retain native backend behavior.

Each translated command accepts at most 256 KiB of combined document input, 65,536 node visits and 512 KiB of result data. Each OBJLEN result consumes 64 bytes of this budget. A missing key stays null. Requests exceeding a budget return an error.

The adapter flattens nested JSON.RESP object pairs and restricts JSON.CLEAR to objects, arrays and numbers. Wildcard clears support 512 immediate children. Complex selectors mixing eligible and ineligible targets fail before mutation.
