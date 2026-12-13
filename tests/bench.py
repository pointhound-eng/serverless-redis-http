"""Compare two local Docker gateways against one isolated backend. Requires oha."""
import json
import os
import statistics
import subprocess
import urllib.request

auth = "Bearer " + os.environ["SRH_TOKEN"]
ports = [18081, 18082]
runs = int(os.getenv("RUNS", "3"))
n = int(os.getenv("REQUESTS", "20000"))


def post(port, path, data):
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}/{path}", json.dumps(data).encode(),
        {"Content-Type": "application/json", "Authorization": auth},
    )
    with urllib.request.urlopen(req, timeout=3) as response:
        return json.load(response)


def measure(port, path, data, requests):
    report = json.loads(subprocess.check_output([
        "oha", "--no-tui", "--output-format", "json", "-n", str(requests), "-c", "16",
        "-m", "POST", "-T", "application/json", "-H", "Authorization: " + auth,
        "-d", json.dumps(data), f"http://127.0.0.1:{port}/{path}",
    ]))
    if report["statusCodeDistribution"] != {"200": requests} or report["errorDistribution"]:
        raise RuntimeError(report)
    metrics = report["metrics"]
    return [metrics["requests_per_sec"], metrics["latency_ms"]["p95"], metrics["latency_ms"]["p99"]]


for path in ["", "pipeline"]:
    command = ["GET", "srh:bench"]
    data = [command] * 10 if path else command
    expected = {"result": "value"}
    samples = {port: [] for port in ports}
    for port in ports:
        post(port, "", ["SET", "srh:bench", "value", "EX", 600])
        if post(port, path, data) != ([expected] * 10 if path else expected):
            raise RuntimeError("unexpected response")
        measure(port, path, data, 2000)
    for i in range(runs):
        for port in ports[::(-1)**i]:
            samples[port].append(measure(port, path, data, n))
    for port in ports:
        print(path or "GET", port, samples[port], "median RPS, p95 ms, p99 ms",
              list(map(statistics.median, zip(*samples[port]))), flush=True)
