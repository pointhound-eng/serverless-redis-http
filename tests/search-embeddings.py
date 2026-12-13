"""Loopback-only by default. A small OpenAI-compatible test fixture for hybrid search.

Run with: uv run --no-project --python 3.12 --with fastembed==0.9.1 tests/search-embeddings.py
The first run downloads the model. Keep this unauthenticated fixture on a private test network.
"""

import json
import os
from http.server import BaseHTTPRequestHandler, HTTPServer

from fastembed import TextEmbedding

MODEL = "sentence-transformers/all-MiniLM-L6-v2"
encoder = TextEmbedding(model_name=MODEL, threads=2)


class Embeddings(BaseHTTPRequestHandler):
    def do_POST(self):
        if self.path != "/v1/embeddings":
            self.send_error(404)
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
            if not 0 < length <= 2 * 1024 * 1024:
                raise ValueError
            payload = json.loads(self.rfile.read(length))
            inputs = payload["input"]
            if (
                payload["model"] != MODEL
                or not isinstance(inputs, list)
                or not 1 <= len(inputs) <= 32
                or not all(isinstance(s, str) and len(s) <= 8192 for s in inputs)
            ):
                raise ValueError
        except (KeyError, ValueError, TypeError):
            self.send_error(400)
            return

        data = [
            {"index": i, "embedding": vector.tolist()}
            for i, vector in enumerate(encoder.embed(inputs))
        ]
        body = json.dumps({"data": data}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


if __name__ == "__main__":
    address = (os.getenv("BIND", "127.0.0.1"), int(os.getenv("PORT", "18718")))
    HTTPServer(address, Embeddings).serve_forever()
