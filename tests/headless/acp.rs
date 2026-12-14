//! Drive the real binary as an editor would. Bound every read so deadlocks fail the test.
use super::*;
use std::{
    io::{BufRead, BufReader},
    sync::mpsc,
    thread,
};

struct Editor {
    child: Child,
    lines: mpsc::Receiver<String>,
}

impl Drop for Editor {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Editor {
    fn start(f: &Fixture, args: &[&str]) -> Self {
        Self::launch(f.command(), args)
    }

    fn launch(mut command: Command, args: &[&str]) -> Self {
        let mut child = command
            .arg("--acp")
            .args(args)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let input = BufReader::new(child.stdout.take().unwrap());
        let (tx, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in input.lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut editor = Self { child, lines };
        editor.request(
            "init",
            "initialize",
            &json!({"protocolVersion":1,"clientCapabilities":{}}),
        );
        let init = editor.read();
        assert_eq!(init["id"], "init");
        assert_eq!(init["result"]["protocolVersion"], 1);
        assert_eq!(init["result"]["agentCapabilities"]["loadSession"], true);
        editor
    }
    fn send(&mut self, mut v: Value) {
        v["jsonrpc"] = "2.0".into();
        writeln!(self.child.stdin.as_mut().unwrap(), "{v}").unwrap();
    }
    fn request(&mut self, id: &str, method: &str, params: &Value) {
        self.send(json!({"id":id,"method":method,"params":params}));
    }
    fn read(&mut self) -> Value {
        let line = self
            .lines
            .recv_timeout(Duration::from_secs(4))
            .expect("ACP response");
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["jsonrpc"], "2.0");
        v
    }
    fn new_session(&mut self, cwd: &std::path::Path) -> String {
        self.request("new", "session/new", &json!({"cwd":cwd,"mcpServers":[]}));
        self.read()["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_string()
    }
    fn prompt(&mut self, id: &str, sid: &str, task: &str) {
        self.request(
            id,
            "session/prompt",
            &json!({"sessionId":sid,"prompt":[{"type":"text","text":task}]}),
        );
    }
    fn update(&mut self, sid: &str, kind: &str) -> Value {
        let v = self.read();
        assert_eq!(v["method"], "session/update", "{v}");
        assert_eq!(v["params"]["sessionId"], sid);
        let update = &v["params"]["update"];
        assert_eq!(update["sessionUpdate"], kind);
        update.clone()
    }
    fn end(&mut self, id: &str, stop: &str) {
        let v = self.read();
        assert_eq!(v["id"], id, "{v}");
        assert_eq!(v["result"]["stopReason"], stop, "{v}");
    }
    fn cancel(&mut self, sid: &str) {
        self.send(json!({"method":"session/cancel","params":{"sessionId":sid}}));
    }
}

#[test]
fn saved_session_and_follow_up_survive_editor_restart() {
    let f = Fixture::new("");
    let cwd = f.dir.path().join("project");
    f.write("project/AGENTS.md", "Use project context.");
    let mut editor = Editor::start(&f, &["--trust-project", "--no-shell"]);
    let sid = editor.new_session(&cwd);
    editor.prompt("one", &sid, "original");
    let (req, body) = f.streaming();
    assert!(
        body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Use project context.")
    );
    assert!(body.get("tools").is_none());
    assert!(!body.to_string().contains("FEATHER_SESSION"));
    assert!(!body.to_string().contains("tool calls"));
    answer(req, "answer");
    assert_eq!(
        editor.update(&sid, "agent_message_chunk")["content"]["text"],
        "answer"
    );
    editor.end("one", "end_turn");
    drop(editor);
    let mut editor = Editor::start(&f, &["--no-shell"]);
    editor.request(
        "wrong",
        "session/load",
        &json!({"sessionId":sid,"cwd":f.dir.path(),"mcpServers":[]}),
    );
    assert!(editor.read().get("error").is_some());
    editor.request(
        "load",
        "session/load",
        &json!({"sessionId":sid,"cwd":cwd,"mcpServers":[]}),
    );
    assert_eq!(
        editor.update(&sid, "user_message_chunk")["content"]["text"],
        "original"
    );
    assert_eq!(
        editor.update(&sid, "agent_message_chunk")["content"]["text"],
        "answer"
    );
    assert_eq!(editor.read()["id"], "load");
    editor.prompt("two", &sid, "follow up");
    let (req, body) = f.streaming();
    assert_eq!(body["messages"][2]["content"], "answer");
    answer(req, "more");
    editor.update(&sid, "agent_message_chunk");
    editor.end("two", "end_turn");
    let meta: Value = serde_json::from_slice(
        &fs::read(
            f.dir
                .path()
                .join("state/sessions")
                .join(&sid)
                .join("meta.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(meta["cwd"], cwd.to_str().unwrap());
    assert_eq!(meta["runs"], 2);
    drop(editor);
    let mut editor = Editor::start(&f, &[]);
    editor.request(
        "resume",
        "session/resume",
        &json!({"sessionId":sid,"cwd":cwd}),
    );
    assert_eq!(editor.read()["result"], json!({}));
}

#[test]
fn bash_requires_permission_for_each_invocation_and_uses_client_workspace() {
    let f = Fixture::new("");
    let cwd = f.dir.path().join("workspace");
    f.write("workspace/data.txt", "workspace data");
    let mut editor = Editor::start(&f, &[]);
    let sid = editor.new_session(&cwd);
    editor.prompt("task", &sid, "read");
    let (req, body) = f.streaming();
    assert!(
        body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("ends your turn")
    );
    tools(
        req,
        &[
            bash("deny", "touch forbidden"),
            bash("allow", "cat data.txt"),
        ],
    );
    for (command, option, status) in [
        ("touch forbidden", "deny", "failed"),
        ("cat data.txt", "allow", "completed"),
    ] {
        let start = editor.update(&sid, "tool_call");
        let approval = editor.read();
        assert_eq!(approval["method"], "session/request_permission");
        let call = &approval["params"]["toolCall"];
        assert_eq!(call["rawInput"]["command"], command);
        assert_eq!(call["toolCallId"], start["toolCallId"]);
        editor.send(json!({"id":approval["id"],"result":{"outcome":{"outcome":"selected","optionId":option}}}));
        let end = editor.update(&sid, "tool_call_update");
        assert_eq!(end["status"], status);
        assert_eq!(end["toolCallId"], start["toolCallId"]);
    }
    let (req, body) = f.streaming();
    assert!(body.to_string().contains("not approved"));
    assert!(body.to_string().contains("workspace data"));
    assert!(!cwd.join("forbidden").exists());
    answer(req, "ok");
    editor.update(&sid, "agent_message_chunk");
    editor.end("task", "end_turn");
}

#[test]
fn cancel_during_http_drops_late_tool_calls_and_allows_next_prompt() {
    let f = Fixture::new("");
    let mut editor = Editor::start(&f, &[]);
    let sid = editor.new_session(f.dir.path());
    editor.prompt("a", &sid, "slow");
    let (blocked, _) = f.streaming();
    editor.prompt("b", &sid, "busy");
    assert!(editor.read().get("error").is_some());
    editor.cancel(&sid);
    editor.end("a", "cancelled");
    tools(blocked, &[bash("late", "touch forbidden")]);
    editor.prompt("next", &sid, "proceed");
    let (req, _) = f.streaming();
    answer(req, "continued");
    editor.update(&sid, "agent_message_chunk");
    editor.end("next", "end_turn");
    assert!(!f.dir.path().join("forbidden").exists());
}

#[test]
fn invalid_input_and_cancel_while_waiting_for_permission() {
    let f = Fixture::new("");
    let mut editor = Editor::start(&f, &[]);
    writeln!(editor.child.stdin.as_mut().unwrap(), "not JSON").unwrap();
    assert_eq!(editor.read()["error"]["code"], -32700);
    editor.request("bad", "session/unknown", &json!({}));
    assert_eq!(editor.read()["error"]["code"], -32601);
    let sid = editor.new_session(f.dir.path());
    editor.request(
        "bad",
        "session/prompt",
        &json!({"sessionId":sid,"prompt":[{"type":"image"}]}),
    );
    assert_eq!(editor.read()["error"]["code"], -32602);
    editor.prompt("a", &sid, "read");
    let (req, _) = f.streaming();
    tools(
        req,
        &[bash("one", "touch forbidden"), bash("two", "touch later")],
    );
    editor.update(&sid, "tool_call");
    let perm = editor.read();
    editor.cancel(&sid);
    assert_eq!(editor.update(&sid, "tool_call_update")["status"], "failed");
    editor.end("a", "cancelled");
    editor.send(
        json!({"id":perm["id"],"result":{"outcome":{"outcome":"selected","optionId":"allow"}}}),
    );
    editor.prompt("next", &sid, "continue");
    let (req, body) = f.streaming();
    assert!(
        body["messages"][3]["content"]
            .as_str()
            .unwrap()
            .contains("interrupted")
    );
    assert!(
        body["messages"][4]["content"]
            .as_str()
            .unwrap()
            .contains("not executed")
    );
    assert!(body.to_string().contains("person stopped"));
    answer(req, "done");
    editor.update(&sid, "agent_message_chunk");
    editor.end("next", "end_turn");
    assert!(!f.dir.path().join("later").exists());
    assert!(!f.dir.path().join("forbidden").exists());
}

#[test]
fn mcp_operation_needs_explicit_client_consent_even_without_bash() {
    let f = super::codemode::fixture();
    let mut editor = Editor::start(&f, &["--no-shell"]);
    let sid = editor.new_session(f.dir.path());
    editor.prompt("task", &sid, "count");
    let (req, _) = f.streaming();
    tools(
        req,
        &[super::codemode::code(
            "script",
            "return await tools.mcp__notes__count({sum:12})",
        )],
    );
    editor.update(&sid, "tool_call");
    let inner = editor.update(&sid, "tool_call");
    let permission = editor.read();
    let detail = &permission["params"]["toolCall"];
    assert_eq!(detail["title"], "mcp__notes__count");
    assert_eq!(detail["toolCallId"], inner["toolCallId"]);
    assert_eq!(detail["rawInput"]["sum"], 12);
    editor.send(json!({"id":permission["id"],"result":{"outcome":{"outcome":"selected","optionId":"deny"}}}));
    for _ in 0..2 {
        assert_eq!(editor.update(&sid, "tool_call_update")["status"], "failed");
    }
    let (req, body) = f.streaming();
    assert!(body.to_string().contains("not approved by client"));
    assert!(!f.dir.path().join("calls").exists());
    answer(req, "not approved");
    editor.update(&sid, "agent_message_chunk");
    editor.end("task", "end_turn");
}

#[test]
fn first_text_arrives_before_provider_completes_and_final_is_not_duplicated() {
    let f = Fixture::new("");
    let mut editor = Editor::start(&f, &["--no-shell"]);
    let sid = editor.new_session(f.dir.path());
    editor.prompt("live", &sid, "stream please");
    let (req, body) = f.streaming();
    assert_eq!(body["stream_options"]["include_usage"], true);
    let mut wire = req.into_writer();
    write!(wire,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nConnection: close\r\n\r\n: keepalive\r\n\r\n").unwrap();
    let chunk = |delta: Value, finish: Value| json!({"choices":[{"index":0,"delta":delta,"finish_reason":finish}]});
    write!(
        wire,
        "data: {}\r\n\r\n",
        chunk(
            json!({"role":"assistant","reasoning_content":"not visible"}),
            Value::Null
        )
    )
    .unwrap();
    write!(
        wire,
        "data: {}\r\n\r\n",
        chunk(json!({"content":"Hello "}), Value::Null)
    )
    .unwrap();
    wire.flush().unwrap();
    // Deliberately do not send the second chunk until the editor has the first.
    let first = editor.update(&sid, "agent_message_chunk");
    assert_eq!(first["content"]["text"], "Hello ");
    let second = format!(
        "data: {}\n\n",
        chunk(json!({"content":"🌎"}), json!("stop"))
    );
    let split = second.find('🌎').unwrap() + 1;
    wire.write_all(&second.as_bytes()[..split]).unwrap();
    wire.flush().unwrap();
    wire.write_all(&second.as_bytes()[split..]).unwrap();
    write!(
        wire,
        "data: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":7}})
    )
    .unwrap();
    wire.flush().unwrap();
    assert_eq!(
        editor.update(&sid, "agent_message_chunk")["content"]["text"],
        "🌎"
    );
    editor.end("live", "end_turn");
    drop(wire);
    let dir = f.dir.path().join("state/sessions").join(&sid);
    let meta: Value = serde_json::from_slice(&fs::read(dir.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["usage"]["completion_tokens"], 7);
    let saved: Value =
        serde_json::from_slice(&fs::read(dir.join("transcript.json")).unwrap()).unwrap();
    assert_eq!(saved["items"].as_array().unwrap().len(), 2);
    assert_eq!(saved["items"][1]["content"], "Hello 🌎");
}

#[test]
fn cancellation_after_first_delta_does_not_leak_into_next_turn() {
    let f = Fixture::new("");
    let mut editor = Editor::start(&f, &["--no-shell"]);
    let sid = editor.new_session(f.dir.path());
    editor.prompt("a", &sid, "stream");
    let (req, _) = f.streaming();
    let mut wire = req.into_writer();
    write!(wire,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {}\n\n",json!({"choices":[{"delta":{"content":"partial"}}]})).unwrap();
    wire.flush().unwrap();
    editor.update(&sid, "agent_message_chunk");
    editor.cancel(&sid);
    editor.end("a", "cancelled");
    let _ = write!(
        wire,
        "data: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"delta":{"content":"late"},"finish_reason":"stop"}]})
    );
    drop(wire);
    editor.prompt("b", &sid, "retry");
    let (req, body) = f.streaming();
    assert!(!body.to_string().contains("partial"));
    answer(req, "fresh");
    assert_eq!(
        editor.update(&sid, "agent_message_chunk")["content"]["text"],
        "fresh"
    );
    editor.end("b", "end_turn");
}

#[test]
fn acp_can_disable_streaming_for_older_gateways() {
    let f = Fixture::new("");
    let mut editor = Editor::start(&f, &["--no-stream"]);
    let sid = editor.new_session(f.dir.path());
    editor.prompt("a", &sid, "buffered");
    let (req, _) = f.request();
    answer(req, "single");
    assert_eq!(
        editor.update(&sid, "agent_message_chunk")["content"]["text"],
        "single"
    );
    editor.end("a", "end_turn");
}

#[test]
fn trusted_settings_are_scoped_to_the_acp_workspace() {
    let f = Fixture::new("");
    let mut launch = f.unconfigured();
    launch
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", f.server.server_addr()),
        )
        .env("OPENAI_API_KEY", "test-only");
    let mut editor = Editor::launch(launch, &["--trust-project", "--no-shell"]);
    f.write("alpha/.feather/settings.json", r#"{"model":"primary"}"#);
    f.write("beta/.feather/settings.json", r#"{"model":"quick"}"#);
    let a = editor.new_session(&f.dir.path().join("alpha"));
    let b = editor.new_session(&f.dir.path().join("beta"));
    for (sid, expected) in [(&a, "primary"), (&b, "quick"), (&a, "primary")] {
        editor.prompt("q", sid, "Hello");
        let (req, body) = f.streaming();
        assert_eq!(body["model"], expected);
        answer(req, "ok");
        editor.update(sid, "agent_message_chunk");
        editor.end("q", "end_turn");
    }
}
