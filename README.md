# Valkey HTTP

A self-hosted HTTP gateway for the [Upstash JavaScript Redis client](https://github.com/upstash/redis-js). This Rust fork of [Scott Hiett's Serverless Redis HTTP](https://github.com/hiett/serverless-redis-http) targets a private, cluster-disabled Valkey primary. A single binary handles HTTP authentication, request limits, RESP2 translation, connection pooling and subscription streams. It stores no durable state locally.

**Compatibility status** — The gateway routes the 236 named wire commands and subcommands inventoried for `@upstash/redis@1.41.1`. The inventory includes four commands behind dedicated endpoints. It checks routing coverage. It cannot establish complete semantic parity. Some features require modules or bounded adapters. Read the [compatibility limits](#compatibility-limits) before migrating.

## Get started

From the clone root, install Docker with Compose, curl and OpenSSL. Start the local Valkey Bundle and gateway.

```sh
export SRH_TOKEN="$(openssl rand -hex 32)"
docker compose up --build -d
curl -fsS --retry 20 --retry-all-errors --retry-delay 1 --max-time 4 http://127.0.0.1:8080/readyz
curl -fsS -H "Authorization: Bearer $SRH_TOKEN" -H "Content-Type: application/json" \
  -d '[["SET","demo","hello","EX",60],["GET","demo"]]' http://127.0.0.1:8080/pipeline
```

Expected response is `[{"result":"OK"},{"result":"hello"}]`. In a server application with the SDK installed, pass that same token through its environment.

```ts
import { Redis } from "@upstash/redis";

const db = new Redis({
  url: "http://127.0.0.1:8080",
  token: process.env.SRH_TOKEN!,
  retry: false,
});
await db.set("demo", { greeting: "hello" }, { ex: 60 });
console.log(await db.get("demo"));
```

Run `docker compose down` to stop. For native development, use the pinned Rust toolchain, set `SRH_CONNECTION_STRING` and `SRH_TOKEN`, then run `cargo run --locked --release`. Bind native deployments only inside a protected network. The process listens on all interfaces. Compose publishes only on loopback.

[Deploy to Cloud Run with Memorystore or ECS Fargate with ElastiCache](deploy/README.md). The deployment templates reference an existing private database. They require an HTTPS load balancer and secret management.

## Wire behavior

| Route | Request and response |
| --- | --- |
| POST / | A JSON command array returns a result or error object. |
| POST /pipeline | Up to 1,000 commands in order, including per-command errors. |
| POST /multi-exec | One exclusive connection for MULTI, the queued commands and EXEC. Queue errors abort the transaction. Runtime errors can coexist with successful writes. |
| POST /subscribe/{channel} and /psubscribe/{pattern} | URL-encoded channel, Accept text/event-stream. A dedicated backend connection is dropped on disconnect. |
| GET /healthz and /readyz | Unauthenticated process and backend checks. Keep them off public routes. |

Each command endpoint requires one `Authorization: Bearer …` header. Query tokens are ignored. `Upstash-Encoding: base64` encodes nested strings and preserves integers, nulls and OK. All calls use the primary, including reads after writes. There is no replica synchronization token. The gateway never retries an ambiguous write. A timeout, lost connection or oversized reply can happen **after** a mutation. Review client retry settings.

## Configuration

| Environment variable | Default and meaning |
| --- | --- |
| SRH_TOKEN | Required. Use 32 random bytes encoded as hex. Minimum 32 printable ASCII bytes without spaces. |
| SRH_CONNECTION_STRING | Required. `rediss://[user:password@]primary:6379` with URL-encoded credentials. Use `redis://` only for isolated development. Database zero only. |
| SRH_GCP_IAM | false. Fetch a runtime identity token on new connections. Requires TLS and a URL without credentials. |
| SRH_CA_FILE | Optional PEM CA bundle replacing public roots. Hostname or IP verification stays enabled. |
| PORT | 8080 |
| SRH_POOL_SIZE | 16 backend connections. Up to twice this many concurrent authenticated requests, then HTTP 429. |
| SRH_STREAMS | 8 additional subscription connections. |
| SRH_TIMEOUT_MS | 5000, maximum 65535. Covers request reading, checkout, execution and stream setup. |
| SRH_ALLOW_ADMIN | false. Enables direct FLUSHDB, FLUSHALL, SCRIPT FLUSH and function writes. Use only for isolated, trusted stores. |
| SRH_ARRAYS, SRH_VECTOR, SRH_JSON, SRH_SEARCH | Individually false. Local Compose enables all four. Keep every gateway for the same store configured identically. |

One gateway fronts one database. This fork replaces the original Elixir release and file-based multi-token configuration. Use separate instances per trust boundary. Run behind a rate-limited HTTPS endpoint. Never expose tokens to browsers. Every token is privileged, including access to scripts and bulk reads. The [command list](src/commands.txt) limits direct calls and prevents connection state changes. **Enforce privileges on the backend**, including privileges of commands invoked through Lua or functions. Never rely on HTTP filtering for isolation. Restrict scripting, keys and channels with database ACLs where available. Protect internal network access and use separate stores when the provider lacks ACL support.

Request bodies are limited to 1 MiB, each command to 16,384 arguments and translated operations to 16 per request. The RESP reply budget is 8 MiB including a per-value charge. Larger replies fail. Size instances for JSON expansion, outstanding responses and connection overhead. A blocked or cancelled operation discards the socket. The database can continue executing a submitted script. Use trusted workloads and server-side resource limits.

## Compatibility limits

- Backend command versions and ACLs apply. Use [the SDK checks](tests/README.md) against the actual engine. The SDK's raw `exec` method is limited to approved commands. User-managed connection state, arbitrary administrative operations, cluster redirects and Upstash's control plane are outside this protocol.
- Typed SCAN uses EVAL_RO to collect TYPE for each page, with COUNT up to 10,000. Array and vector adapters use Lua. Their physical types are string and hash. Native commands on these keys can overwrite adapter data.
- JSON requires Valkey JSON. The optional adapter normalizes simple recursive field reads. See [JSON and array limits](tests/README.md), including unsupported array regular expressions.
- Vector queries perform exact scans for small collections. Up to 4,096 vectors, 4,096 dimensions, 262,144 total components, and top K up to 1,000. All profiles use the same scan. COSINE maps similarity to [0,1], EUCLIDEAN uses reciprocal one plus squared distance, DOT uses a sigmoid. Scores and recall can differ from Upstash. The scan occupies the database thread.
- Search requires compatible Valkey Search FT commands. The adapter covers HASH and JSON indexes, aliases, common boolean, numeric and text filters, projection, ordering, counting and simple metric aggregations. It rejects unsupported options including stream or string sources, regex, custom scoring, highlighting and complex aggregations. Ranking, tokenization and numeric precision follow Valkey. Reserve `__srh:search:aliases` for alias metadata. Remove aliases before dropping targets. Schema and alias lookups happen before the batch, so use separate calls for dependent index changes. Search prefixes must satisfy the backend's restrictions, including hash-tag restrictions.
- SSE uses the SDK's comma-separated single-line format. Avoid commas or line breaks in channel names and patterns. Raw multiline events are suppressed. Each event has a 1 MiB budget. Reconnect on disconnect.

## Verification

Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` and `cargo test --locked`. See [the workflow](.github/workflows/test.yml) for the Docker integration suite. With a release build, local Valkey and OpenSSL installed, run `tests/tls.sh` to check trusted TLS, password failure and name verification. [Local benchmark results and reproduction steps](BENCHMARK.md) are specific to the measured machine.
