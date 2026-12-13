# Gateway verification and releases

Run commands from the repository root. Pull requests receive read-only repository access. No job in the pull request path needs cloud credentials, a signing identity or permission to publish packages. The public fork needs Actions and scheduled workflows enabled on the default branch. Configure branch protection to require the pinned tests and security checks.

## What runs automatically

| Workflow | Trigger and evidence |
| --- | --- |
| [Gateway](../.github/workflows/test.yml) | Pull requests, master pushes, manual runs and Mondays. Locked Rust tests, Clippy, formatting, live TLS tests and the pinned JavaScript suite on Docker Compose. |
| [Runtime matrix](../tests/matrix.sh) | Native Linux AMD64 and ARM64 containers with Node 24 on Valkey 9.0 and Node 26 on 9.1. A compatibility row uses Node 22 on Valkey 8 AMD64. Every row also runs Bun and Deno, checks header timeout and duplicate credentials, and exercises the SDK over HTTP. |
| [Load and recovery](../BENCHMARK.md) | Six workloads, saturation, failed and stalled backends, recovery, subscription isolation and shutdown. The weekly run uses 60 seconds per workload. Download the gateway-load artifact for throughput, p95, p99 and sampled memory. |
| [Security](../.github/workflows/security.yml) | Pull requests, master pushes, daily and manual runs. Check workflow and shell scripts, RustSec advisories, package sources and licenses, CodeQL Rust results, secrets and high or critical vulnerabilities. Trivy gates on fixable image findings. Download the CycloneDX SBOM and SARIF results from the run. |
| [Current SDK](../.github/workflows/compat.yml) | Daily, manual and changes to canary inputs. Run the latest published client and its matching upstream suite on an isolated, disposable stack. [Investigate API drift](../tests/README.md) separately from the pinned release gates. |

For local verification use Docker Compose, the pinned Rust toolchain, Node, Bun, Deno, Python 3.10+ and OpenSSL. The matrix uses local port 18109. The upstream mock servers require 8080. Run the [full pinned SDK suite](../tests/README.md) separately.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked
SRH_BIN=target/debug/srh SRH_TLS_DOCKER=1 tests/tls.sh
docker build -t srh:matrix .
tests/matrix.sh 9.0 node bun deno
tests/matrix.sh 9.1 node bun deno
python3 -B tests/resilience.py --output /tmp/load.json
tests/canary.sh
```

## Operational signals

Set `SRH_METRICS=true` to report aggregate 30-second intervals to stderr. Track `pool_waits`, discarded command sockets, connect failures, overload responses, deadlines and other 5xx responses. The latency sum covers command requests and subscription setup through the response headers. It excludes probes and time spent delivering a stream. Use the load balancer for end-to-end percentiles. No keys, URLs, tokens or command payloads are logged by these counters.

## Managed canary

Configure GitHub environments `aws-canary` and `gcp-canary` with required reviewers and a master-only deployment rule. Each needs an HTTPS `SRH_URL` environment variable and a separate `SRH_TOKEN` environment secret for an isolated, reachable test gateway. Never use a production store. Keep private endpoints private and use a trusted runner with network access if necessary.

Run [Managed Valkey canary](../.github/workflows/cloud.yml) manually from master and choose one environment. The job tests SET, expiration, JSON serialization, automatic pipelining, explicit pipelines, transactions and Lua with two random keys. It deletes them in a finally block and sets a short expiry on creation. The job provisions no resources. Test real provider failover, credential rotation, restricted commands and optional modules before rollout.

## Signed release

Set required reviewers and a master-only deployment rule on the `release` environment before enabling publication. Permit GHCR package writes and OIDC for that job. Dispatch [Publish signed gateway](../.github/workflows/release.yml) on master. The workflow reruns the pinned gateway and security gates, builds Linux AMD64 and ARM64, attaches BuildKit SBOMs and provenance, then signs and verifies the image index using keyless Cosign. A failed signing step may leave an unsigned tag. Consume only verified digests.

```sh
cosign verify --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  --certificate-identity https://github.com/pointhound-eng/serverless-redis-http/.github/workflows/release.yml@refs/heads/master \
  "ghcr.io/pointhound-eng/serverless-redis-http@$DIGEST"
```

The published tag uses the full commit SHA. Mirror the verified digest to the private registry used by ECS or Cloud Run and verify the digest after copying. Publication never deploys a service.
