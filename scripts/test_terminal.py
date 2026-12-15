"""Exercise the interactive UI in an isolated tmux, with no external model or clipboard."""

import base64
import json
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

exe = Path(sys.argv[1] if len(sys.argv) > 1 else "target/release/feather").resolve()
image = (
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
)
diagram_reply = (
    "New session\n\n```mermaid\nsequenceDiagram\n"
    "Client->>Server: Fetch current account details and preferences\n```"
)
requests = []
side_questions = []
release = threading.Event()
steered = threading.Event()
markdown_ready = threading.Event()
release_markdown = threading.Event()
close_diagram = threading.Event()
finish_reply = threading.Event()
stop = threading.Event()


class Endpoint(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if data["messages"][-1]["content"] == "side question":
            side_questions.append(data)
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            reply = dict(role="assistant", content="Independent answer")
            self.wfile.write(json.dumps(dict(choices=[dict(message=reply)])).encode())
            return
        requests.append(data)
        n = len(requests)
        if n == 1:
            release.wait(12)
        if n == 7:
            stop.wait(10)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()

        def delta(part, finish=None):
            chunk = json.dumps(dict(choices=[dict(index=0, delta=part, finish_reason=finish)]))
            self.wfile.write(f"data: {chunk}\n\n".encode())
            self.wfile.flush()

        try:
            if n in (5, 8):
                if n == 5:
                    steered.wait(10)
                delta({"content": "I’ll check the output."})
                args = dict(
                    command="sleep 0.6; printf 'row-%s\\n' {1..9}", description="Show nine rows"
                )
                if n == 8:
                    args = dict(
                        command="until test -f go; do sleep .05; done; echo $((731*9))",
                        description="Wait for signal",
                    )
                delta(
                    {
                        "tool_calls": [
                            dict(
                                index=0,
                                id="test",
                                type="function",
                                function=dict(name="bash", arguments=json.dumps(args)),
                            )
                        ]
                    },
                    "tool_calls",
                )
            elif n == 6:
                delta(
                    {
                        "content": "## Streaming heading\n\n**Bold** `inline`\n\n| Region | Count |\n| :--- | ---: |\n| **Berlin** | 7 |\n| `Tokyo` | 125 |\n\n- item\n\n```python\nprint(123)\n"
                    }
                )
                markdown_ready.set()
                release_markdown.wait(12)
                delta(
                    {"content": "```\n\n```mermaid\nsequenceDiagram\nApp->>API: Live request\n``"}
                )
                close_diagram.wait(12)
                delta({"content": "`"})
                finish_reply.wait(12)
                delta({"content": "\n\n**Finished streaming**"}, "stop")
            else:
                msg = {
                    1: "late response",
                    2: "## Result\n\n**Queued** `code`\n\n- first\n- second",
                    3: "Image received",
                    4: diagram_reply,
                    7: "should not arrive",
                    9: "Tool released",
                    10: "Result received: [OpenDocs](https://example.org/doc?a=1&b=2#part)",
                }[n]
                delta({"content": msg}, "stop")
            self.wfile.write(b"data: [DONE]\n\n")
        except (BrokenPipeError, ConnectionResetError):
            pass


with tempfile.TemporaryDirectory() as d, ThreadingHTTPServer(("127.0.0.1", 0), Endpoint) as server:
    threading.Thread(target=server.serve_forever, daemon=True).start()
    root = Path(d)
    (root / "img.png").write_bytes(base64.b64decode(image))
    (root / "wl-paste").write_text("#!/bin/sh\ncat img.png\n")
    (root / "wl-paste").chmod(0o700)
    (root / "claude").write_text(
        """#!/bin/sh
if [ "$*" = "auth status" ]; then
    while [ ! -f prompt-ready ]; do sleep 0.02; done
    cat auth.json 2>/dev/null
    exit
fi
test -t 0 && echo "Claude CLI: [$*]"
"""
    )
    (root / "claude").chmod(0o700)
    (root / "skills/notes").mkdir(parents=True)
    (root / "skills/notes/SKILL.md").write_text("---\ndescription: Notes\n---\nRead notes.")
    for i in range(18):
        folder = root / f"skills/skill-{i:02}"
        folder.mkdir()
        (folder / "SKILL.md").write_text("Extra skill")
    (root / "settings.json").write_text(
        json.dumps(
            {
                "model": "demo",
                "profiles": {"local": {"id": "other"}, "main": {"id": "demo"}},
                "skills": ["skills"],
                "mcpServers": {"notebook": {"command": "must-not-launch"}},
            }
        )
    )
    running = root / "feather"
    shutil.copy2(exe, running)
    cmd = shlex.join(
        [
            "env",
            "-i",
            "HOME=" + d,
            "PATH=" + d + ":/usr/bin:/bin",
            "TERM=xterm-256color",
            f"OPENAI_BASE_URL=http://127.0.0.1:{server.server_port}/v1",
            str(running),
            "--config",
            "settings.json",
            "--no-session",
        ]
    )

    def tmux(*args):
        return subprocess.check_output(["tmux", "-L", f"feather-{os.getpid()}", *args], text=True)

    def wait(text):
        end = time.monotonic() + 4
        while time.monotonic() < end:
            screen = tmux("capture-pane", "-p", "-S", "-80")
            if text in screen:
                return screen
            time.sleep(0.025)
        raise AssertionError((text, screen))

    def type_line(s):
        tmux("send-keys", "-l", s)
        tmux("send-keys", "Enter")

    tmux("new-session", "-d", "-c", d, "-x", "108", "-y", "32", cmd)
    try:
        # The first prompt must not wait for Claude Code authentication.
        screen = wait("context")
        (root / "prompt-ready").touch()
        if os.getenv("FEATHER_TEST_SCREEN"):
            print("\n".join(screen.splitlines()[:11]))
        assert "v" + subprocess.check_output([exe, "--version"], text=True).split()[-1] in screen
        assert (
            "   / /.'/    F E A T H E R   v" in screen
            and "Feather ·" not in screen
            and "session " not in screen
            and "without confirmation" not in screen
        )
        assert "Tab model" not in screen and "demo · default   ~" in screen
        assert "Skills  /notes" in screen and "MCP     notebook" in screen
        assert all(f"/skill-{i:02}" in screen for i in range(18)) and "more (/skills)" not in screen
        assert "MCP     notebook\n\n─" in screen, screen
        type_line("/login")
        wait("/login codex")
        wait("/login claude")
        tmux("send-keys", "Down", "Enter")
        wait("Claude CLI: [auth login --claudeai]")
        type_line("/theme")
        wait("/theme purple")
        tmux("send-keys", "Down", "Enter")
        wait("● mint")
        assert (root / ".feather/theme").read_text().strip() == "mint"
        tmux("send-keys", "-l", "/model")
        wait("switch the model")
        tmux("send-keys", "Tab")
        wait("/model local")
        tmux("send-keys", "-l", "local")
        tmux("send-keys", "Enter")
        wait("other · default")
        # No model turn for direct commands. Include results as notes, not prompts.
        type_line("!sleep 0.8; echo $((23*41))")
        wait("1 shell · Ctrl+B")
        type_line("/shells")
        wait("Shell 1/1 · PGID")
        tmux("send-keys", "Escape")
        wait("943")
        type_line("/shells")
        wait("Finished shell")
        tmux("send-keys", "Escape")
        time.sleep(0.1)
        assert not requests
        type_line("/goal hold")
        wait("esc to interrupt")
        wait("Goal · other")
        frame = tmux("capture-pane", "-p", "-S", "-80").splitlines()
        prompt = next(i for i, s in enumerate(frame) if "› /goal hold" in s)
        assert "Thinking…" in frame[prompt + 2], frame
        assert any("943" in m["content"] for m in requests[0]["messages"])
        type_line("/btw side question")
        wait("Independent answer")
        assert not side_questions[0].get("tools") and len(requests) == 1
        type_line("temporary direction")
        wait("1 queued")
        tmux("send-keys", "Up")
        wait("› temporary direction")
        tmux("send-keys", "C-u", "C-y")
        wait("› temporary direction")
        tmux("send-keys", "C-u")
        tmux("send-keys", "-l", "/not")
        wait("/notes  ")
        wait("Notes")
        tmux("send-keys", "Tab")
        type_line("next")
        wait("1 queued")
        tmux("send-keys", "C-v")
        wait("[Image #1]")
        type_line("inspect")
        wait("2 queued")
        tmux("send-keys", "Escape")
        screen = wait("Image received")
        release.set()
        assert (
            "cancelled" in screen
            and "Queued code" in screen
            and "• first" in screen
            and "late response" not in screen
        ), screen
        assert "› /goal hold" in screen and "Worked for" in screen
        assert "Worked for" in screen and "s\n\n › " in screen, screen
        assert requests[1]["messages"][-1]["content"] == "next"
        assert "Independent answer" not in str(requests[1]) and "side question" not in str(
            requests[1]
        )
        assert (
            "Read notes." in requests[1]["messages"][0]["content"]
            and "Read notes." not in requests[2]["messages"][0]["content"]
        )
        content = requests[2]["messages"][-1]["content"]
        assert (
            content[0]["text"] == "[Image #1] inspect"
            and content[1]["image_url"]["url"] == "data:image/png;base64," + image
        ), content
        type_line("/goal")
        wait("Goal paused · hold")
        tmux("resize-window", "-x", "68", "-y", "24")
        time.sleep(0.12)
        type_line("/new")
        time.sleep(0.15)
        screen = tmux("capture-pane", "-p", "-S", "-80")
        assert (
            "Image received" not in screen and "Goal paused" not in screen and "/skill-17" in screen
        ), screen
        type_line("fresh")
        screen = wait("New session")
        assert "sequenceDiagram" in screen, screen
        assert len(requests[-1]["messages"]) == 2
        assert tmux("capture-pane", "-p", "-S", "-80").count("   / /.'/    F E A T H E R   v") == 1
        running.unlink()  # Simulate a rebuild while Feather is open.
        shutil.copy2(exe, running)
        tmux("resize-window", "-x", "110", "-y", "38")
        screen = wait("──▸")
        assert "sequenceDiagram" not in screen and "Fetch current account" in screen, screen
        time.sleep(0.12)
        tmux("send-keys", "Tab", "BTab", "BTab")
        wait("demo · low")
        type_line("/clear")
        time.sleep(0.12)
        screen = tmux("capture-pane", "-p", "-S", "-80")
        assert "New session" not in screen and "Skills" not in screen and "context" in screen, (
            screen
        )
        type_line("show tool")
        wait("Thinking…")
        type_line("queued direction")
        wait("1 queued")
        tmux("send-keys", "-l", "typed direction")
        tmux("send-keys", "-l", "\x1b[13;5u")  # Ctrl+Enter prioritizes the draft.
        wait("› typed direction")
        tmux("send-keys", "-l", "\x1b[13;5u")  # Empty composer promotes the queue head.
        wait("› queued direction")
        steered.set()
        tool_gap = "I’ll check the output.\n │\n ├─  sleep 0.6"
        assert tool_gap in wait("├─  sleep 0.6")
        wait("Running…")
        wait("1 shell · Ctrl+B")
        tmux("send-keys", "C-b")
        assert "Show nine rows" in wait("Shell 1/1 · PGID")
        tmux("send-keys", "Escape")
        assert markdown_ready.wait(4)
        directions = [m["content"] for m in requests[5]["messages"] if m["role"] == "user"]
        assert directions[-2:] == ["typed direction", "queued direction"], directions
        screen = wait("Bold inline")
        assert "1 shell · Ctrl+B" not in screen, screen
        assert "Streaming heading" in screen and "• item" in screen and "print(123)" in screen
        assert "╭─" in screen and "│ Berlin │     7 │" in screen and "┼" in screen, screen
        assert (
            "## Streaming" not in screen and "```python" not in screen and "**Bold**" not in screen
        )
        assert (
            "4 earlier lines" in screen
            and "row-9" in screen
            and "row-1" not in screen
            and "Took 0." in screen
        ), screen
        assert (
            tool_gap in screen and "├─  Streaming heading" in screen and "│   • item" in screen
        ), screen
        assert requests[4]["messages"][2]["content"] == diagram_reply
        assert requests[4]["model"] == "demo" and requests[4]["reasoning_effort"] == "low"
        tmux("send-keys", "C-o")
        wait("Ctrl+O collapse")
        wait("row-1")
        tmux("send-keys", "C-o")
        time.sleep(0.15)
        assert "row-1" not in tmux("capture-pane", "-p")
        tmux("send-keys", "Tab", "BTab")
        wait("other · medium")
        release_markdown.set()
        assert "sequenceDiagram" in wait("Live request")
        close_diagram.set()
        screen = wait("──▸")
        assert "Live request" in screen and "sequenceDiagram" not in screen, screen
        finish_reply.set()
        wait("Finished streaming")
        time.sleep(0.1)
        screen = tmux("capture-pane", "-p", "-S", "-80")
        assert screen.count("Streaming heading") == screen.count("Live request") == 1
        assert "╰─  ✓ Worked for" in screen and "done ·" not in screen and " in / " not in screen
        if os.getenv("FEATHER_TEST_SCREEN"):
            print(tmux("capture-pane", "-p"))
        type_line("cancel my request")
        wait("Thinking…")
        for _ in range(80):
            if len(requests) == 7:
                break
            time.sleep(0.025)
        assert requests[-1]["model"] == "other" and requests[-1]["reasoning_effort"] == "medium"
        tmux("send-keys", "C-c")
        time.sleep(0.4)
        assert (
            subprocess.run(
                ["tmux", "-L", f"feather-{os.getpid()}", "has-session"], capture_output=True
            ).returncode
            != 0
        )
        (root / "auth.json").write_text(json.dumps({"loggedIn": True, "authMethod": "claude.ai"}))
        tmux("new-session", "-d", "-c", d, "-x", "108", "-y", "32", cmd)
        wait("context")
        type_line("/theme")
        wait("/theme mint")
        time.sleep(0.12)
        assert "/theme mint" in tmux("capture-pane", "-p") and "current" in next(
            row for row in tmux("capture-pane", "-p").splitlines() if "/theme mint" in row
        )
        tmux("send-keys", "C-u")
        tmux("send-keys", "-l", "/model ")
        wait("/model claude")
        tmux("send-keys", "-l", "opus")
        tmux("send-keys", "Enter")
        wait("claude-opus-5-5 · default")
        tmux("respawn-pane", "-k", "-c", d, cmd)
        wait("context")
        type_line("run a long tool")
        wait("1 shell · Ctrl+B")
        tmux("send-keys", "C-x", "C-b")
        wait("Tool released")
        assert "running in background" in str(requests[-1])
        (root / "go").touch()
        wait("6579")
        type_line("show the result")
        wait("Result received")
        (root / "xdg-open").write_text('#!/bin/sh\nprintf "%s\\n" "$@" > opened\n')
        (root / "xdg-open").chmod(0o700)
        tmux("send-keys", "F2")
        wait("Click a web link")
        visible = tmux("capture-pane", "-p")
        assert "example.org" not in visible, visible
        y, row = next((i, r) for i, r in enumerate(visible.splitlines(), 1) if "OpenDocs" in r)
        x = row.index("OpenDocs") + 2
        tmux("send-keys", "-l", f"\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m")
        wait("Opening https://example.org")
        time.sleep(0.1)
        assert (root / "opened").read_text() == "https://example.org/doc?a=1&b=2#part\n"
        assert str(requests[-1]).count("6579") == 1
        type_line("!exec sleep 30")
        wait("1 shell · Ctrl+B")
        type_line("/shells")
        wait("Shell 1/1 · PGID")
        tmux("send-keys", "x")
        wait("shell cancelled")
        time.sleep(0.10)
        assert not (root / ".feather/prompts").exists()  # explicit config: no user history
        tmux("respawn-pane", "-k", "-c", d, cmd + " --no-shell")
        wait("context")
        type_line("!touch must-not-exist")
        wait("shell disabled")
        assert not (root / "must-not-exist").exists()
        # Normal startup persists project history, but excludes direct shell input.
        cmd_user = cmd.split(" --config ")[0] + " --model demo"
        tmux("respawn-pane", "-k", "-c", d, cmd_user)
        wait("context")
        type_line("/status")
        wait("session ")
        type_line("!echo $((519*3))")
        wait("1557")
        saved = list((root / ".feather/prompts").glob("*.json"))
        assert len(saved) == 1 and json.loads(saved[0].read_text()) == ["/status"]
        tmux("respawn-pane", "-k", "-c", d, cmd_user)
        wait("context")
        tmux("send-keys", "C-r")
        tmux("send-keys", "-l", "stat")
        wait("History: stat")
        tmux("send-keys", "Enter")
        wait("› /status")
        tmux("send-keys", "C-s", "C-s")
        wait("› /status")
        tmux("send-keys", "C-c", "C-c")
        print(
            "PASS: persistent recall, --no-shell, /shells, !shell, /btw, queue editing, startup, theme persistence, turn spacing, menu, Tab / Shift+Tab, queue, Esc, image paste, live Markdown, tool cards, Ctrl+O, resize, /new and Ctrl+C"
        )
    finally:
        (root / "prompt-ready").touch()
        release.set()
        steered.set()
        release_markdown.set()
        close_diagram.set()
        finish_reply.set()
        stop.set()
        server.shutdown()
        subprocess.run(
            ["tmux", "-L", f"feather-{os.getpid()}", "kill-server"], stderr=subprocess.DEVNULL
        )
