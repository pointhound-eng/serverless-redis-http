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

## Array adapter limits

`SRH_ARRAYS=true` translates each of the 18 array commands into one atomic Lua operation. The adapter stores a versioned string at the original key. Expiration, deletion and transactions use this same key. Native `TYPE` and typed scans report `string`. Reserve these keys for array operations and key-level commands. Plain string writes can destroy the representation. Keep the flag consistent across writers and readers. Export the values before changing to native arrays.

- Each operation reads the array, and writes replace it with `SET KEEPTTL`. The backend must permit scripting and the underlying string and key operations.
- Each array holds up to 512 occupied slots and 64 KiB of encoded data. Indices range from 0 through 9,007,199,254,740,990. Appends also require a representable next cursor. Ring size, dense reads and multi-gets are capped at 512. Each request to the adapter accepts up to 64 KiB of arguments and 32 deletion ranges. The gateway also limits translated commands in a batch.
- `ARINFO` reports length, count and next insert index. Native slice allocation statistics have no equivalent in this representation.
- `ARGREP` supports exact matches, substrings and byte-oriented `*` and `?` globs. Case folding is ASCII. It rejects regular expressions, character classes and glob escapes. There are at most 32 predicates of 256 bytes each and a combined comparison budget of 262,144 units, measured by multiplying text and pattern lengths plus one for each.
- Numeric reductions use Lua doubles. Bitwise operations truncate fractions and accept operands within the index magnitude limit.

## JSON adapter limits

The SDK suite exercises all 23 JSON methods against Valkey JSON. For string literals passed to operations such as `json.strappend` or `json.arrappend`, pass serialized JSON such as `JSON.stringify("value")`.

The upstream SDK tests for [JSON.GET](https://github.com/upstash/redis-js/blob/25524427a3f0c1411d4258e19fa4b73cd42e1bba/packages/redis/pkg/commands/json_get.test.ts), [JSON.MGET](https://github.com/upstash/redis-js/blob/25524427a3f0c1411d4258e19fa4b73cd42e1bba/packages/redis/pkg/commands/json_mget.test.ts) and [JSON.OBJLEN](https://github.com/upstash/redis-js/blob/25524427a3f0c1411d4258e19fa4b73cd42e1bba/packages/redis/pkg/commands/json_objlen.test.ts) expect children before parents for recursive field matches. With `SRH_JSON=true`, the gateway fetches complete documents in one backend operation and walks them in this order. The adapter handles simple `$..field` paths of up to 128 ASCII letters, digits or underscores. It accepts up to 16 such paths in a single GET. Other path forms, mixed paths and formatting options retain native backend behavior.

Each translated command accepts at most 256 KiB of combined document input, 65,536 node visits and 512 KiB of result data. Each OBJLEN result consumes 64 bytes of this budget. A missing key stays null. Requests exceeding a budget return an error.
