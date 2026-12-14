#!/usr/bin/env python3
"""Linux smoke benchmark: fresh process per task, loopback model, no credentials."""

import argparse
import json
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from statistics import median
from subprocess import check_output
from tempfile import TemporaryDirectory
from threading import Thread
from time import perf_counter

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "target/release/feather"


def call(i, name, **args):
    return {
        "id": str(i),
        "type": "function",
        "function": {"name": name, "arguments": json.dumps(args)},
    }


class Model(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    disable_nagle_algorithm = True

    def log_message(self, *_):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["content-length"])))
        messages = request["messages"]
        scenario = messages[1]["content"].strip().splitlines()[-1]
        reply = {"role": "assistant", "content": "ok"}
        if scenario == "parallel" and len(messages) == 2:
            reply["tool_calls"] = [
                call(
                    i,
                    "Agent",
                    description="Read the notes",
                    subagent_type="extractor",
                    prompt="read",
                )
                for i in range(4)
            ]
        if scenario == "codemode":
            if len(messages) == 2:
                reply["tool_calls"] = [
                    call(
                        0,
                        "codemode",
                        code="return (await tools.mcp__sample__values()).structuredContent.items.reduce((a,b)=>a+b);",
                    )
                ]
            else:
                assert messages[3]["content"] == "42"
        if scenario == "output" and len(messages) == 2:
            reply["tool_calls"] = [
                call(
                    0,
                    "bash",
                    command='head -c 8388608 /dev/zero | tr "\\0" x',
                    description="Generate sample output",
                )
            ]
        if scenario == "output" and len(messages) > 2:
            output = messages[3]["content"]
            assert "chars truncated; full output:" in output
            assert output.startswith("x" * 20_000 + "\n…[")
            assert "]…\n" + "x" * 20_000 + "\n[exit 0," in output
        if scenario == "parallel" and len(messages) > 2:
            results = [m["content"] for m in messages if m["role"] == "tool"]
            assert len(results) == 4 and all(s.startswith("ok\n\nagentId: ") for s in results)
        raw = json.dumps({"choices": [{"message": reply}]}).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)


def benchmark(scenario, args, count, cwd):
    samples, rss = [], []
    env = {k: os.environ[k] for k in ("PATH", "HOME")}
    env["FEATHER_HOME"] = str(cwd / "state")
    for _ in range(count):
        start = perf_counter()
        output = check_output(
            [
                "/usr/bin/time",
                "-f",
                "%M",
                "-o",
                "peak",
                str(BIN),
                "-p",
                scenario,
                "--json",
                "--config",
                "settings.json",
                *args,
            ],
            cwd=cwd,
            env=env,
            timeout=15,
        )
        samples.append((perf_counter() - start) * 1000)
        result = json.loads(output.splitlines()[-1])
        assert (
            result["summary"] == "ok"
            and result["requests"]
            == {"one": 1, "parallel": 6, "output": 2, "codemode": 2}[scenario]
        )
        rss.append(int((cwd / "peak").read_text()))
    print(
        f"{scenario:10} median {median(samples):6.2f} ms  median peak {median(rss):5.0f} KiB"
        f"  highest {max(rss):5} KiB"
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("-n", type=int, default=20, help="runs per scenario")
    with ThreadingHTTPServer(("127.0.0.1", 0), Model) as server, TemporaryDirectory() as tmp:
        Thread(target=server.serve_forever, daemon=True).start()
        n = parser.parse_args().n
        cwd = Path(tmp)
        config = {
            "model": {"id": "mock", "baseUrl": f"http://127.0.0.1:{server.server_port}/v1"},
            "models": {"extractor": "mock-child"},
        }
        (cwd / "settings.json").write_text(json.dumps(config))
        print(f"{BIN.stat().st_size / 2**20:.2f} MiB binary, {n} runs per scenario")
        benchmark("one", [], n, cwd)
        benchmark(
            "parallel", ["--skills", str(ROOT / "examples/skills"), "--skill", "brief"], n, cwd
        )
        benchmark("output", [], n, cwd)
        config["mcpServers"] = {
            "sample": {"command": "python3", "args": [str(ROOT / "scripts/sample_mcp.py")]}
        }
        (cwd / "settings.json").write_text(json.dumps(config))
        benchmark("codemode", ["--no-shell"], n, cwd)
        server.shutdown()
