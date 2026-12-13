# Valkey HTTP

A self-hosted HTTP gateway for the [Upstash JavaScript Redis client](https://github.com/upstash/redis-js). This Rust fork of [Scott Hiett's Serverless Redis HTTP](https://github.com/hiett/serverless-redis-http) targets a private, cluster-disabled Valkey primary. A single binary handles HTTP authentication, request limits, RESP2 translation, connection pooling and subscription streams. It stores no durable state locally.

**Compatibility status** — The gateway routes all 236 named wire commands and subcommands inventoried for `@upstash/redis@1.41.1`. On Valkey Bundle 9.2.2 with all adapters, admin operations and a local MiniLM embedding endpoint, 1,063 upstream tests passed. Upstream disables two tests. The [fork suite](tests/README.md) covers both behaviors separately. This result applies to the tested configuration. Check managed engine versions, permissions and [limits](#compatibility-limits) before switching.

Use **Valkey 9** for new deployments. CI tests standalone Valkey 9.0 and 9.1 on both AMD64 and ARM64. The smaller Valkey 8 job covers existing installations. See [production verification](deploy/CI.md) and [hybrid TLS](deploy/TLS.md).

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
| POST /pipeline | Up to 4,096 commands in order, including per-command errors. |
| POST /multi-exec | One exclusive connection for MULTI, the queued commands and EXEC. Queue errors abort the transaction. Runtime errors can coexist with successful writes. |
| POST /subscribe/{channel} and /psubscribe/{pattern} | URL-encoded channel, Accept text/event-stream. A dedicated backend connection is dropped on disconnect. |
| GET /healthz and /readyz | Unauthenticated process and backend checks. Keep them off public routes. |

Each command endpoint requires one `Authorization: Bearer …` header. Query tokens are ignored. `Upstash-Encoding: base64` encodes nested strings and preserves integers, nulls and OK. All calls use the primary, including reads after writes. The SDK receives a fresh opaque sync token after successful requests. Read-your-writes follows from routing to the primary. The token does not fence a failover or restore lost writes. The gateway never retries an ambiguous write. A timeout, lost connection or oversized reply can happen **after** a mutation. Review client retry settings.

## Configuration

| Environment variable | Default and meaning |
| --- | --- |
| SRH_TOKEN | Required. Use 32 random bytes encoded as hex. Minimum 32 printable ASCII bytes without spaces. |
| SRH_CONNECTION_STRING | Required. `rediss://[user:password@]primary:6379` with URL-encoded credentials. Use `redis://` only for isolated development. Database zero only. |
| SRH_GCP_IAM | false. Fetch a runtime identity token on new connections. Requires TLS and a URL without credentials. |
| SRH_CA_FILE | Optional PEM CA bundle replacing public roots. Hostname or IP verification stays enabled. |
| PORT | 8080 |
| SRH_TLS_HYBRID | On TLS connections, prefer X25519MLKEM768 by default. Explicit `prefer` requires TLS. Use `require` for hybrid-only TLS 1.3 after [checking endpoint support](deploy/TLS.md). |
| SRH_MAX_CONNECTIONS | 2048 accepted HTTP sockets including idle readers and subscriptions. Further connections wait in the OS backlog. |
| SRH_HEADER_TIMEOUT_MS | 10000 to receive request headers. HTTP/1.1 uses a 32 KiB buffer and at most 64 headers. |
| SRH_POOL_SIZE | 16 backend connections. Up to twice this many active authenticated requests including outstanding JSON responses. |
| SRH_QUEUE_SIZE | 1024 more requests may wait within their original deadline, then HTTP 429. |
| SRH_CONNECT_TIMEOUT_MS | 3000 for backend setup including DNS, TCP, TLS and authentication, bounded by the remaining request deadline. |
| SRH_METRICS | false. Enable 30-second aggregate JSON logs on stderr. Both cloud templates enable this. |
| SRH_STREAMS | 8 additional subscription connections. |
| SRH_TIMEOUT_MS | 5000, maximum 65535. Covers request reading, checkout, execution and stream setup. |
| SRH_ALLOW_ADMIN | false. Enables direct FLUSHDB, FLUSHALL, SCRIPT FLUSH and function writes. Use only for isolated, trusted stores. |
| SRH_ARRAYS, SRH_VECTOR, SRH_JSON, SRH_SEARCH | Individually false. Local Compose enables all four. Keep every gateway for the same store configured identically. |
| SRH_EMBEDDING_URL, SRH_EMBEDDING_MODEL | Optional OpenAI-compatible embeddings endpoint and model name for HYBRID fields. The endpoint receives query text and candidate field values. Use a trusted private service over HTTPS. Plain HTTP is allowed on loopback. The local semantic Compose override opts into private HTTP with `SRH_ALLOW_INSECURE_EMBEDDINGS=true`. |

One gateway fronts one database. This fork replaces the original Elixir release and file-based multi-token configuration. Use separate instances per trust boundary. Run behind a rate-limited HTTPS endpoint. Never expose tokens to browsers. Every token is privileged, including access to scripts and bulk reads. The [command list](src/commands.txt) limits direct calls and prevents connection state changes. **Enforce privileges on the backend**, including privileges of commands invoked through Lua or functions. Never rely on HTTP filtering for isolation. Restrict scripting, keys and channels with database ACLs where available. Protect internal network access and use separate stores when the provider lacks ACL support.

Request bodies are limited to 1 MiB and 65,536 total arguments, each command to 16,384 arguments (32,776 for VECTOR.ADD and VECTOR.QUERY) and translated operations to 16 per request. The RESP reply budget is 8 MiB including a per-value charge. Encoded JSON responses have a separate 16 MiB limit. Larger replies fail. Size instances for JSON expansion, outstanding responses and connection overhead. A blocked or cancelled operation discards the socket. The database can continue executing a submitted script. Use trusted workloads and server-side resource limits.

## Compatibility limits

- Backend command versions and ACLs apply. Use [the SDK checks](tests/README.md) against the actual engine. The SDK's raw `exec` method is limited to approved commands. User-managed connection state, arbitrary administrative operations, cluster redirects and Upstash's control plane are outside this protocol.
- Typed SCAN uses EVAL_RO to collect TYPE for each page, with COUNT up to 10,000. Array and vector adapters use Lua. Their physical types are string and hash. Native commands on these keys can overwrite adapter data.
- JSON requires Valkey JSON. The optional adapter normalizes recursive reads, RESP object layout and clear behavior. See the [JSON and array limits](tests/README.md).
- Vector queries use exact scans for all profiles. Up to 4,096 vectors, 32,768 dimensions, 262,144 total components, 1,024 bytes per ID or index key and top K up to 1,000. COSINE and unit-vector DOT map similarity to [0,1]. EUCLIDEAN uses reciprocal one plus squared distance. Scores and recall can differ from approximate indexes. The scan occupies the database thread.
- Search covers HASH and JSON indexes via Valkey Search, bounded STRING and STREAM snapshots, aliases, filters, highlighting, scoring, date and facet fields, projection, sorting, nested aggregations and hybrid retrieval. See [search requirements](tests/README.md). Ranking and language handling depend on the backend and model.
- Admin mode can adapt unflagged Lua functions for FCALL_RO via FUNCTION LIST WITHCODE and a read-only EVAL_RO wrapper. The database enforces read-only execution. Function initialization runs on every adapted call. Captured state does not persist. Coordinate library replacements with clients, since the lookup precedes execution. Batches that mutate libraries, flagged functions, unsupported engines and oversized libraries use native FCALL_RO.
- SSE uses the SDK's comma-separated single-line format. Avoid commas or line breaks in channel names and patterns. Raw multiline events are suppressed. Each event has a 1 MiB budget. Reconnect on disconnect.

## Verification

[CI and release guide](deploy/CI.md) covers the deterministic suite, the daily SDK drift canary, container scans, stress tests, disposable cloud checks and signed multi-platform releases.

Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` and `cargo test --locked`. See [the workflow](.github/workflows/test.yml) for the Docker integration suite. With a release build, local Valkey and OpenSSL installed, run `tests/tls.sh` to check trusted TLS, password failure and name verification. [Local benchmark results and reproduction steps](BENCHMARK.md) are specific to the measured machine.
