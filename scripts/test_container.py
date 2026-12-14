#!/usr/bin/env python3
"""Exercise the built image against a deterministic local Chat Completions server."""

import json
from pathlib import Path
from shutil import copyfile
from sys import argv
from tempfile import TemporaryDirectory

from container_model import call, docker, model

IMAGE = argv[1] if len(argv) > 1 else "feather"


ANALYZE = r"""set -euo pipefail
for tool in gcc cargo rustc node npm npx bun go docker kubectl sqlite3 chromium agent-browser apply_patch; do
    if command -v "$tool" >/dev/null; then echo "Unexpected: $tool"; exit 1; fi
done
test ! -w /work/events.jsonl
rg 'warning' events.jsonl | jq -r '.service' | sort | uniq -c
python - <<'PY'
import json
with open('events.jsonl') as f:
    print('warnings:', sum(json.loads(line)['level'] == 'warning' for line in f))
PY
"""


def run(server, volume, dest, *args):
    cid = docker(
        "create",
        "--network",
        "host",
        "--read-only",
        "--memory",
        "32m",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "-v",
        volume + ":/state",
        "-v",
        str(dest.parent / "input") + ":/work:ro",
        "-e",
        f"OPENAI_BASE_URL=http://127.0.0.1:{server.server_port}/v1",
        IMAGE,
        "--json",
        *args,
    )
    try:
        lines = docker("start", "-a", cid).splitlines()
        events = [json.loads(line) for line in lines]
        assert events[0]["type"] == "session" and events[-1]["status"] == "done", events
        assert [e["seq"] for e in events] == list(range(1, len(events) + 1))
        docker("cp", cid + ":" + events[0]["path"], str(dest))
        print(" -> ".join(e["type"] for e in events))
        print(lines[-1])
        return events
    finally:
        docker("rm", "-fv", cid)


def check_sessions(server, volume, root):
    events = run(
        server,
        volume,
        root / "first",
        "--no-shell",
        "--skill",
        "brief",
        "-p",
        "Original notes: launch Friday.",
    )
    req = server.requests
    assert [r["model"] for r in req] == ["gpt-4.1", "gpt-4.1-mini", "gpt-4.1", "gpt-4.1"]
    assert [t["function"]["name"] for t in req[0]["tools"]] == ["Agent", "SendMessage"]
    assert "Separate decisions" in req[0]["messages"][0]["content"]
    assert req[1]["messages"][1]["content"] == "Extract: launch Friday."
    assert req[2]["messages"][3]["content"].startswith("Confirmed: Friday.\n\nagentId: ")
    assert all(t["function"]["name"] != "bash" for r in req for t in r.get("tools", []))
    assert "compact" in [t["function"]["name"] for t in req[2]["tools"]]
    assert req[3]["messages"][1]["content"] == "Brief: launch confirmed Friday."
    assert any(e["type"] == "context_edit" and e["accepted"] for e in events)
    assert next(e for e in events if e["type"] == "agent_start")["call_id"] == "Agent"
    assert events[-1]["usage"] == {
        "prompt_tokens": 40,
        "completion_tokens": 16,
        "prompt_tokens_details": {"cached_tokens": 0},
    }
    assert len(list((root / "first/agents").glob("*/history.jsonl"))) == 1
    assert "Original notes" in (root / "first/history.jsonl").read_text()
    assert "Original notes" not in (root / "first/transcript.json").read_text()
    more = run(
        server,
        volume,
        root / "second",
        "--no-shell",
        "--skill",
        "brief",
        "--continue",
        "-p",
        "Who owns it?",
    )
    assert more[0]["resumed"] and events[0]["session_id"] == more[0]["session_id"]
    assert more[0]["run_id"] != events[0]["run_id"]
    assert req[4]["messages"][-2]["content"] == events[-1]["summary"]
    stored = (root / "second/events.jsonl").read_text().splitlines()
    assert [json.loads(line) for line in stored] == events + more
    meta = json.loads((root / "second/meta.json").read_text())
    assert meta["runs"] == 2 and meta["requests"] == 5 and meta["status"] == "done"
    print("PASS: bundled skill, child, context edit, persisted logs, cross-container resume")


def check_logs(server, volume, root):
    events = run(server, volume, root / "logs", "--skill", "logs", "-p", "Summarize events.jsonl.")
    first, second = server.requests
    assert "untrusted data" in first["messages"][0]["content"]
    result = next(m["content"] for m in second["messages"] if m["role"] == "tool")
    assert "2 api" in result and "warnings: 2" in result, result
    assert next(e["shell"]["exit_code"] for e in events if e["type"] == "tool_end") == 0
    print("PASS: read-only log input, Bash, rg, jq and Python")


if __name__ == "__main__":
    brief = [
        call(
            "Agent",
            description="Read the notes",
            subagent_type="extractor",
            prompt="Extract: launch Friday.",
        ),
        {"content": "Confirmed: Friday."},
        call("compact", summary="Brief: launch confirmed Friday."),
        {"content": "Launch is confirmed for Friday."},
        {"content": "No owner was named."},
    ]
    logs = [
        call("bash", command=ANALYZE, description="Count records in supplied logs"),
        {"content": "Two warnings for the API service."},
    ]
    with TemporaryDirectory() as tmp:
        root = Path(tmp)
        inputs = root / "input"
        inputs.mkdir(mode=0o755)
        (inputs / "events.jsonl").write_text(
            "".join(
                json.dumps({"level": level, "service": "api"}) + "\n"
                for level in ["info", "warning", "warning"]
            )
        )
        volume = docker("volume", "create")
        try:
            with model(brief) as server:
                check_sessions(server, volume, root)
            with model(logs) as server:
                check_logs(server, volume, root)
            copyfile(Path(__file__).with_name("sample_mcp.py"), inputs / "sample_mcp.py")
            config = {
                "model": "gpt-4.1",
                "mcpServers": {"sample": {"command": "python3", "args": ["sample_mcp.py"]}},
            }
            (inputs / "settings.json").write_text(json.dumps(config))
            code = "return (await tools.mcp__sample__values()).structuredContent.items.reduce((a,b)=>a+b)"
            with model([call("codemode", code=code), {"content": "42"}]) as server:
                run(
                    server,
                    volume,
                    root / "code",
                    "--no-shell",
                    "--config",
                    "/work/settings.json",
                    "-p",
                    "Sum the sample values.",
                )
                first, second = server.requests
                assert [t["function"]["name"] for t in first["tools"]] == ["codemode"]
                assert "Servers: sample" in first["messages"][0]["content"]
                assert second["messages"][3]["content"] == "42"
                print("PASS: MCP via embedded QuickJS without Bash or Node.js")
        finally:
            docker("volume", "rm", volume)
