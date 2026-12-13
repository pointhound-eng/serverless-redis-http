# Local gateway benchmark

Apple M4 Pro, ARM64 Linux containers on OrbStack, one shared Valkey Bundle 9.2.2 backend, unencrypted private Docker bridge, oha 1.17.0 on the host, HTTP keep-alive, 16 concurrent clients. Both gateways ran with default pools and verified bearer tokens. Each trial used 20,000 HTTP requests after 2,000 warm-up requests per scenario. Three trials alternated execution order. Each cell is the median of the trial measurements. Responses were checked for expected content before timing, and all timed requests returned HTTP 200. The pipeline rate counts HTTP requests, each containing ten GETs.

| Operation | Gateway | Requests/s | p95 ms | p99 ms |
| --- | --- | ---: | ---: | ---: |
| GET | Rust | 43,662 | 0.548 | 0.674 |
| GET | Upstream | 23,399 | 1.169 | 1.593 |
| Pipeline | Rust | 36,391 | 0.698 | 0.909 |
| Pipeline | Upstream | 5,147 | 4.331 | 5.490 |

These are short local hot-key tests. They exclude managed-service latency, TLS, cold starts, memory pressure, long-running connections and failover. Remeasure your workload before setting scaling targets.

## Reproduce

Use an isolated Docker network and a disposable token. The benchmark passes the test token in local process arguments. Run from the repository root with Docker, Python 3 and oha installed.

```sh
export SRH_TOKEN="$(openssl rand -hex 32)"
export SRH_CONNECTION_STRING=redis://srh-val:6379
docker network create srh-test-net
docker run --rm -d --name srh-val --network srh-test-net \
  valkey/valkey-bundle@sha256:ee2912642b84e557c1b759b0d21cfcf82f583421a5efff8eb283434d8dfc692c
docker build -t srh:rust .
docker run --rm -d --name srh-gateway --network srh-test-net \
  -e SRH_TOKEN -e SRH_CONNECTION_STRING -p 127.0.0.1:18081:8080 srh:rust
docker run --rm -d --name srh-upstream --network srh-test-net \
  -e SRH_MODE=env -e SRH_TOKEN -e SRH_CONNECTION_STRING -p 127.0.0.1:18082:80 \
  hiett/serverless-redis-http@sha256:5b0bb9239fce53abf87b2018a7a0deb9ec7bd900c5360738fe5fbeeb426f9150
curl --retry 10 --retry-connrefused -fsS http://127.0.0.1:18081/readyz
python3 tests/bench.py
docker stop srh-gateway srh-upstream srh-val
docker network rm srh-test-net
```

## Load and recovery gate

Run from the repository root with Docker Compose v2 and Python 3.10 or newer. The harness builds its own release image, starts a disposable Valkey instance, generates a token and asks Docker for a free loopback port. It ignores any existing gateway URL. It stops and removes its own Compose project on exit.

```sh
python3 -B tests/resilience.py --output /tmp/load.json
# Sustained run, 60 seconds per workload and concurrency level
python3 -B tests/resilience.py --seconds 60 --output /tmp/load-sustained.json
```

The harness warms each persistent connection, then sends GETs and ten-GET pipelines at 1, 8 and 32 concurrent clients for three seconds per combination by default. Every response must have HTTP 200 and the expected JSON. The report counts HTTP requests, rounds elapsed request times up to whole milliseconds for p95 and p99, and records the largest sampled gateway memory usage from Docker stats.

Each combination must sustain at least 100 HTTP requests/s with p99 at most 500 ms and sampled memory at most 128 MiB. Docker caps gateway memory at 256 MiB. These deliberately broad smoke budgets catch severe regressions on shared runners. The Python client, container bridge and host load all affect timing. Sampling can miss short memory spikes. Use the separate oha benchmark above for capacity comparisons.

A four-connection pool, one stream slot, 32 queue slots and a four-second request deadline exercise the following failure paths with a small fixture.

- Exhaust the stream slot and confirm ordinary commands still work. Saturate the queue with blocking reads, check HTTP 429 and 504, verify liveness and reuse the pool.
- Pause Valkey past the deadline and check the next command receives its own reply. Stop the backend and verify readiness fails while liveness stays healthy. Restart Valkey and verify writes and reads recover without restarting the gateway.
- Send SIGTERM with an active subscription and an in-flight blocking read. Verify the stream closes, the command returns its result and the gateway exits cleanly.

The stop/start test exercises a single backend. Test provider-specific DNS changes, replica promotion, certificate rotation and reconnect behavior on a managed-service canary before routing traffic.
