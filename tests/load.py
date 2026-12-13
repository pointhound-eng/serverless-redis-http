"""Bounded HTTP load with response validation and a fixed-size latency histogram."""

import json
import math
import re
import subprocess
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier
from time import monotonic


def measure(client, path, body, expected, concurrency, seconds):
    payload = json.dumps(body)
    barrier = Barrier(concurrency, timeout=15)

    def worker():
        histogram = Counter()
        with closing(client.connection()) as conn:

            def request():
                conn.request("POST", path, payload, client.headers)
                response = conn.getresponse()
                if response.status != 200 or json.load(response) != expected:
                    raise RuntimeError(f"invalid {path} reply ({response.status})")

            request()  # Warm each persistent connection before starting the clock.
            barrier.wait()
            start = monotonic()
            now = start
            while now < start + seconds:
                request()
                end = monotonic()
                histogram[math.ceil((end - now) * 1000)] += 1
                now = end
        return start, now, histogram

    with ThreadPoolExecutor(concurrency) as pool:
        workers = [pool.submit(worker) for _ in range(concurrency)]
        starts, ends, histograms = zip(*(job.result() for job in workers))

    counts = sum(histograms, Counter())
    total = sum(counts.values())

    def percentile(fraction):
        remaining = math.ceil(fraction * total)
        for latency, count in sorted(counts.items()):
            remaining -= count
            if remaining <= 0:
                return latency

    return {
        "path": path,
        "concurrency": concurrency,
        "requests": total,
        "requests_per_sec": round(total / (max(ends) - min(starts)), 1),
        "p95_ms": percentile(0.95),
        "p99_ms": percentile(0.99),
    }


def memory_mib(container):
    # Docker reports usage before the slash and the configured limit after it.
    stats = subprocess.check_output(
        ["docker", "stats", "--no-stream", "--format", "{{.MemUsage}}", container],
        timeout=15,
        text=True,
    )
    sample = re.fullmatch(r"([\d.]+)\s*([KMGTk]?i?B)", stats.split("/")[0].strip())
    if not sample:
        raise RuntimeError(f"unrecognized Docker memory sample: {stats}")
    unit = sample[2].upper().replace("I", "")
    return round(
        float(sample[1]) * 1024 ** (["B", "KB", "MB", "GB", "TB"].index(unit) - 2), 2
    )


def load_gate(client, container, seconds):
    key = "load"
    if client.post(["SET", key, "value"]) != (200, {"result": "OK"}):
        raise RuntimeError("fixture setup failed")
    command, result = ["GET", key], {"result": "value"}
    rows = []
    with ThreadPoolExecutor(1) as executor:
        for path, payload, expected in [
            ("/", command, result),
            ("/pipeline", [command] * 10, [result] * 10),
        ]:
            for concurrency in (1, 8, 32):
                run = executor.submit(
                    measure, client, path, payload, expected, concurrency, seconds
                )
                samples = [memory_mib(container)]
                while not run.done():
                    samples.append(memory_mib(container))
                row = run.result()
                row["max_sampled_mib"] = max(samples)
                print(json.dumps(row), flush=True)
                rows.append(row)
    return rows
