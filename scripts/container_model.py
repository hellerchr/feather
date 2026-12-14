"""Deterministic, local Chat Completions endpoint for the Docker integration tests."""

import json
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from subprocess import check_output
from threading import Thread


def docker(*args):
    return check_output(["docker", *args], text=True, timeout=60).strip()


def call(name, **args):
    return {
        "tool_calls": [
            {
                "id": name,
                "type": "function",
                "function": {"name": name, "arguments": json.dumps(args)},
            }
        ]
    }


class Model(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        self.server.requests.append(body)
        message = next(self.server.replies)
        raw = json.dumps(
            {
                "choices": [{"message": {"role": "assistant", **message}}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 4},
            }
        ).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)


@contextmanager
def model(replies):
    with ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        server.requests = []
        server.replies = iter(replies)
        Thread(target=server.serve_forever, daemon=True).start()
        try:
            yield server
        finally:
            server.shutdown()
