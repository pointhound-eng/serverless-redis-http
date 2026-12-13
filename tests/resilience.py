"""Run only against a private, disposable Compose project created here."""

import argparse
import json
import os
import secrets
import subprocess
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from http.client import HTTPConnection, HTTPException
from pathlib import Path
from time import monotonic, sleep

from load import load_gate


def check(condition, msg):
    if not condition:
        raise RuntimeError(msg)


def eventually(probe, timeout=15):
    deadline = monotonic() + timeout
    while monotonic() < deadline:
        try:
            if probe():
                return
        except (OSError, HTTPException):
            pass  # Docker can publish the port before the process is listening.
        sleep(0.1)
    raise RuntimeError(
        f"condition at line {probe.__code__.co_firstlineno} missed {timeout}s deadline"
    )


class Gateway:
    def __init__(self, port, token):
        self.port = port
        self.headers = {
            "Authorization": "Bearer " + token,
            "Content-Type": "application/json",
        }

    def connection(self):
        return HTTPConnection("127.0.0.1", self.port, timeout=8)

    def post(self, command):
        with closing(self.connection()) as conn:
            conn.request("POST", "/", json.dumps(command), self.headers)
            response = conn.getresponse()
            return response.status, json.load(response)

    def status(self, path):
        with closing(self.connection()) as conn:
            conn.request("GET", path)
            return conn.getresponse().status

    def subscribe(self, conn):
        conn.request(
            "POST",
            "/subscribe/check",
            headers={**self.headers, "Accept": "text/event-stream"},
        )
        return conn.getresponse()


def resilience(client, compose, container):
    def healthy():
        return client.post(["PING"]) == (200, {"result": "PONG"})

    with (
        closing(client.connection()) as first,
        closing(client.connection()) as second,
        client.subscribe(first) as stream,
    ):
        check(
            stream.status == 200 and b"subscribe,check,1" in stream.readline(),
            "subscription failed",
        )
        check(client.subscribe(second).status == 429, "stream limit bypassed")
        check(healthy(), "subscription starved commands")

    print("Saturating four backend connections and the waiting queue", flush=True)
    with ThreadPoolExecutor(48) as pool:
        blocked = [pool.submit(client.post, ["BLPOP", "empty", 20]) for _ in range(48)]
        eventually(
            lambda: any(job.done() and job.result()[0] == 429 for job in blocked), 4
        )
        check(client.status("/healthz") == 200, "liveness starved")
        statuses = {job.result()[0] for job in blocked}
        check(statuses == {429, 504}, f"unexpected saturation statuses {statuses}")
    check(healthy(), "pool failed to recover after deadlines")

    print("Stalling an established connection past its deadline", flush=True)
    compose("pause", "valkey")
    try:
        check(client.post(["GET", "load"])[0] == 504, "stalled server missed deadline")
    finally:
        compose("unpause", "valkey")
    check(healthy(), "late GET reply leaked into the next request")

    print("Stopping Valkey and checking liveness, readiness and recovery", flush=True)
    compose("stop", "-t", "3", "valkey")
    check(client.status("/healthz") == 200, "backend outage broke liveness")
    check(client.status("/readyz") == 503, "unavailable backend reported ready")
    check(client.post(["PING"])[0] in (502, 504), "backend failure did not propagate")
    compose("start", "valkey")
    eventually(lambda: client.status("/readyz") == 200)
    # Drain any stale idle sockets before checking an acknowledged write.
    eventually(healthy)
    check(
        client.post(["SET", "recovered", "yes"]) == (200, {"result": "OK"}),
        "write after restart failed",
    )
    check(
        client.post(["GET", "recovered"]) == (200, {"result": "yes"}),
        "read after restart failed",
    )

    print("Sending SIGTERM during BLPOP and a live subscription", flush=True)

    def valkey(*args):
        return compose("exec", "-T", "valkey", "valkey-cli", "--raw", *args)

    with (
        closing(client.connection()) as conn,
        client.subscribe(conn) as stream,
        ThreadPoolExecutor(1) as pool,
    ):
        check(
            stream.status == 200 and b"subscribe,check,1" in stream.readline(),
            "stream permit leaked",
        )
        request = pool.submit(client.post, ["BLPOP", "drain", 15])
        eventually(lambda: "blocked_clients:1" in valkey("INFO", "clients"), 3)
        subprocess.run(
            ["docker", "kill", "--signal=TERM", container], check=True, timeout=10
        )
        check(
            valkey("LPUSH", "drain", "ok") == "1", "could not release pending command"
        )
        check(
            request.result() == (200, {"result": ["drain", "ok"]}),
            "SIGTERM lost an in-flight reply",
        )
        stream.read()  # Socket timeout or incomplete chunking is a failed graceful close.
        exit_code = subprocess.check_output(
            ["docker", "wait", container], timeout=12, text=True
        )
        check(exit_code.strip() == "0", f"unclean gateway exit: {exit_code}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--seconds", type=int, default=3, help="seconds per workload and concurrency"
    )
    parser.add_argument("--output", type=Path, help="write load measurements as JSON")
    args = parser.parse_args()
    if args.seconds < 1:
        parser.error("--seconds must be positive")

    project = "srh-test-" + secrets.token_hex(6)
    token = secrets.token_hex(32)

    def compose(*cmd):
        return subprocess.check_output(
            [
                "docker",
                "compose",
                "-p",
                project,
                "-f",
                "compose.yaml",
                "-f",
                "tests/resilience.yaml",
                *cmd,
            ],
            env={
                **os.environ,
                "SRH_TOKEN": token,
                "PORT": "0",
                "SRH_ALLOW_ADMIN": "false",
            },
            cwd=Path(__file__).resolve().parents[1],
            text=True,
            timeout=900,
        ).strip()

    try:
        compose("up", "-d", "--build")
        address = compose("port", "gateway", "8080")
        check(address.startswith("127.0.0.1:"), "expected a loopback-only listener")
        client = Gateway(int(address.split(":")[1]), token)
        container = compose("ps", "-q", "gateway")
        eventually(lambda: client.status("/readyz") == 200)
        rows = load_gate(client, container, args.seconds)
        if args.output:
            args.output.write_text(json.dumps(rows, indent=2) + "\n")
        for row in rows:
            check(
                row["requests_per_sec"] >= 100
                and row["p99_ms"] <= 500
                and 0 < row["max_sampled_mib"] <= 128,
                f"load budget exceeded: {row}",
            )
        resilience(client, compose, container)
    finally:
        compose("down", "-v", "--rmi", "local", "-t", "3")


if __name__ == "__main__":
    main()
