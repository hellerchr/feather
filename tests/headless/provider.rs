use super::*;

#[test]
fn retry_then_timeout_and_stdin_plain_output() {
    let f = Fixture::new("[limits]\nshell_timeout_s=1");
    let mut child = f
        .command()
        .args(["-p", "-"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"stdin task")
        .unwrap();
    let (req, body) = f.request();
    assert!(body.get("prompt_cache_key").is_none());
    assert!(!req.headers().iter().any(|h| h.field.equiv("session-id")));
    assert!(
        body["messages"][1]["content"]
            .as_str()
            .unwrap()
            .ends_with("</context>\n\nstdin task\n")
    );
    req.respond(
        Response::empty(429).with_header("Retry-After: 0".parse::<tiny_http::Header>().unwrap()),
    )
    .unwrap();
    let (req, again) = f.request();
    assert_eq!(body, again);
    tools(req, &[bash("a", "sleep 5")]);
    let (req, body) = f.request();
    assert!(body.to_string().contains("killed after 1s timeout"));
    answer(req, "finished");
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"finished\n");
    assert!(
        out.stderr.is_empty(),
        "plain output must not print progress"
    );
}

#[test]
fn incomplete_calls_do_not_execute() {
    let f = Fixture::new("");
    let child = f.run(&[]);
    let (req, _) = f.request();
    req.respond(Response::from_string(json!({"choices":[{"finish_reason":"length","message":{"role":"assistant","tool_calls":[bash("a","touch forbidden")]}}]}).to_string())).unwrap();
    events(child, false);
    assert!(!f.dir.path().join("forbidden").exists());
}

#[test]
fn failed_requests_are_logged_without_echoing_api_keys() {
    let f = Fixture::new("");
    let child = f.run(&["--session", "saved"]);
    let (req, _) = f.request();
    req.respond(Response::from_string("rejected bearer test-only").with_status_code(401))
        .unwrap();
    let log = events(child, false);
    assert!(
        log.iter()
            .any(|e| e["type"] == "model_end" && e["ok"] == false)
    );
    let saved = fs::read_to_string(f.dir.path().join("saved/events.jsonl")).unwrap();
    for text in [saved, serde_json::to_string(&log).unwrap()] {
        assert!(text.contains("HTTP 401") && text.contains("[redacted]"));
        assert!(!text.contains("test-only"));
    }
}

#[test]
fn streamed_mcp_script_runs_only_after_tool_arguments_are_complete() {
    let f = codemode::fixture();
    let child = f.run(&["--stream", "--no-shell"]);
    let (req, _) = f.streaming();
    let args = json!({"code":"return (await tools.mcp__notes__count({sum:12})).content[0].text"})
        .to_string();
    let (a, b) = args.split_at(18);
    sse(
        req,
        &[
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c","type":"function","function":{"name":"codemode","arguments":a}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":b}}]},"finish_reason":"tool_calls"}]}),
        ],
    );
    let (req, body) = f.streaming();
    assert_eq!(body["messages"][3]["content"], "counted");
    sse(
        req,
        &[
            json!({"choices":[{"delta":{"content":"All "}}]}),
            json!({"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]}),
        ],
    );
    let log = events(child, true);
    let chunks: Vec<_> = log.iter().filter(|v| v["type"] == "text_delta").collect();
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0]["text"], "All ");
    assert_eq!(chunks[1]["text"], "done");
    assert_eq!(log.last().unwrap()["summary"], "All done");
    assert_eq!(
        fs::read_to_string(f.dir.path().join("calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[test]
fn unfinished_stream_never_executes_tools_and_is_retried() {
    let f = Fixture::new("");
    let child = f.run(&["--stream"]);
    let (req, first) = f.streaming();
    let mut cmd = bash("call", "touch forbidden");
    cmd["index"] = 0.into();
    sse(req, &[json!({"choices":[{"delta":{"tool_calls":[cmd]}}]})]);
    let (req, again) = f.streaming();
    assert_eq!(first, again);
    assert!(!f.dir.path().join("forbidden").exists());
    sse(
        req,
        &[json!({"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]})],
    );
    let log = events(child, true);
    assert_eq!(log.last().unwrap()["requests"], 2);
    assert!(!f.dir.path().join("forbidden").exists());
}

/// Read one HTTP request from a raw socket and return its JSON body.
fn raw_request(stream: &mut std::net::TcpStream) -> Value {
    use std::io::{BufRead, BufReader, Read};
    let mut reader = BufReader::new(stream);
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" {
            break;
        }
        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = v.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[test]
fn stalled_stream_is_retried_and_long_streams_are_not_capped() {
    // tiny_http buffers response bodies, so stalls need a raw socket.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let f = Fixture::new("");
    f.write(
        "agent.toml",
        &format!(
            "model = {{ id = \"primary\", base_url = \"http://{addr}/v1\", api_key_env = \"TEST_MODEL_KEY\" }}\n[limits]\nrequest_timeout_s=1\n"
        ),
    );
    let child = f.run(&["--stream"]);
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
    let (mut first, _) = listener.accept().unwrap();
    let body = raw_request(&mut first);
    write!(
        first,
        "{head}{}",
        sse_chunk(&json!({"choices":[{"delta":{"content":"Hel"}}]}))
    )
    .unwrap();
    // Then silence, as from a stalled gateway; keep the socket open.
    let (mut second, _) = listener.accept().unwrap();
    assert_eq!(raw_request(&mut second), body);
    // Steady output for longer than request_timeout_s must not be cut off.
    write!(second, "{head}").unwrap();
    for word in ["Hello", " there"] {
        write!(
            second,
            "{}",
            sse_chunk(&json!({"choices":[{"delta":{"content":word}}]}))
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(700));
    }
    write!(
        second,
        "{}data: [DONE]\n\n",
        sse_chunk(&json!({"choices":[{"delta":{},"finish_reason":"stop"}]}))
    )
    .unwrap();
    drop(second);
    let log = events(child, true);
    drop(first);
    let retry = log.iter().find(|v| v["type"] == "retry").unwrap();
    assert!(
        retry["reason"]
            .as_str()
            .unwrap()
            .ends_with("partial reply discarded"),
        "{retry}"
    );
    assert_eq!(log.last().unwrap()["summary"], "Hello there");
    assert_eq!(log.last().unwrap()["requests"], 2);
}

#[test]
fn claude_uses_the_installed_cli_without_a_feather_session() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new("");
    let run = |args: &[&str]| {
        f.unconfigured()
            .env("PATH", f.dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    let unsigned = run(&["--model", "claude", "-p", "test"]);
    assert!(!unsigned.status.success());
    assert!(String::from_utf8_lossy(&unsigned.stderr).contains("--login claude"));
    let missing = run(&["--login", "claude"]);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("install `claude`"));
    f.write("claude", "#!/bin/sh\nprintf '%s\\n' \"$@\"\n");
    fs::set_permissions(
        f.dir.path().join("claude"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let login = run(&["--login", "claude"]);
    assert!(login.status.success());
    assert_eq!(login.stdout, b"auth\nlogin\n--claudeai\n");
    let launch = run(&["--claude"]);
    assert!(!launch.status.success());
    assert!(launch.stdout.is_empty());
    assert!(!f.dir.path().join("state").exists());
}

#[test]
fn claude_subscription_round_trips_feather_tools() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new("");
    f.write("claude", r#"#!/bin/sh
if [ "$*" = 'auth status' ]; then
    echo checked >> auth-checks
    echo '{"loggedIn":true,"authMethod":"claude.ai"}'
    exit
fi
[ -z "$ANTHROPIC_API_KEY" ] || exit 1
case "$*" in *'--safe-mode --tools  --strict-mcp-config --no-session-persistence --model claude-sonnet-5-5 '*) ;; *) exit 2;; esac
body=$(/bin/cat)
case "$body" in
    *'<f:result 0>'*'file-result'*) echo '{"type":"result","structured_output":{"text":"read successfully","calls":[]},"usage":{"input_tokens":2,"cache_read_input_tokens":5,"cache_creation_input_tokens":3,"output_tokens":4}}';;
    *'private root task'*) echo '{"type":"result","structured_output":{"text":"","calls":[{"name":"bash","arguments":"{\"command\":\"cat sample\",\"description\":\"Read sample\"}"}]}}';;
    *) exit 3;;
esac
"#);
    fs::set_permissions(
        f.dir.path().join("claude"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    f.write("sample", "file-result");
    let child = f
        .command()
        .env("PATH", format!("{}:/usr/bin:/bin", f.dir.path().display()))
        .env("ANTHROPIC_API_KEY", "unused")
        .args([
            "--model",
            "claude",
            "--json",
            "--stream",
            "-p",
            "private root task",
        ])
        .spawn()
        .unwrap();
    let log = events(child, true);
    let result = log.last().unwrap();
    assert_eq!(result["summary"], "read successfully");
    assert_eq!(
        fs::read_to_string(f.dir.path().join("auth-checks")).unwrap(),
        "checked\n"
    );
    assert_eq!(result["requests"], 2);
    assert_eq!(result["usage"]["prompt_tokens"], 10);
    assert_eq!(result["usage"]["completion_tokens"], 4);
}

#[test]
fn claude_subscription_offers_every_model_family() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new("");
    f.write(
        "claude",
        r#"#!/bin/sh
if [ "$*" = 'auth status' ]; then
    echo '{"loggedIn":true,"authMethod":"claude.ai"}'
    exit
fi
while [ "$1" != --model ]; do shift || exit 1; done
printf '{"type":"result","structured_output":{"text":"asked for %s","calls":[]},"usage":{"input_tokens":1,"output_tokens":1}}' "$2"
"#,
    );
    fs::set_permissions(
        f.dir.path().join("claude"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    for (profile, id) in [
        ("claude", "claude-sonnet-5-5"),
        ("sonnet", "claude-sonnet-5-5"),
        ("opus", "claude-opus-5-5"),
        ("fable", "claude-fable-5-2"),
        ("haiku", "claude-haiku-5-5"),
    ] {
        let out = f
            .command()
            .env("PATH", f.dir.path())
            .args(["--model", profile, "-p", "test"])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains(&format!("asked for {id}")),
            "{profile}: {out:?}"
        );
    }
}

#[test]
fn claude_timeout_reaps_the_cli() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new("[limits]\nrequest_timeout_s=1");
    f.write(
        "claude",
        "#!/bin/sh\n[ \"$1\" = auth ] && exit 1\necho $$ > pid\nexec /bin/sleep 5\n",
    );
    fs::set_permissions(
        f.dir.path().join("claude"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let out = f
        .command()
        .env("PATH", f.dir.path())
        .args(["--model", "claude/sonnet", "-p", "test"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Claude CLI request timed out"),
        "{out:?}"
    );
    let pid = fs::read_to_string(f.dir.path().join("pid")).unwrap();
    let pid = rustix::process::Pid::from_raw(pid.trim().parse().unwrap()).unwrap();
    assert_eq!(
        rustix::process::test_kill_process(pid),
        Err(rustix::io::Errno::SRCH)
    );
}

#[test]
fn codex_cache_identity_tracks_the_conversation_not_the_request() {
    let f = Fixture::new(
        r#"[profiles.work]
id = "mock-codex"
provider = "openai-codex"
baseUrl = "http://$addr""#,
    );
    f.write(
        "state/auth.json",
        r#"{"openai-codex":{"accountId":"fixture","access":"fixture","expires":4102444800000}}"#,
    );
    let request = || {
        let mut req = f
            .server
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .expect("Codex request");
        assert_eq!(req.url(), "/codex/responses");
        let body: Value = serde_json::from_reader(req.as_reader()).unwrap();
        let id = req
            .headers()
            .iter()
            .find(|h| h.field.equiv("session-id"))
            .expect("session-id header")
            .value
            .to_string();
        assert_eq!(body["prompt_cache_key"], id);
        assert_eq!(body["store"], false);
        (req, id)
    };
    let reply = |req, item: Value| {
        sse(
            req,
            &[
                item,
                json!({"type":"response.completed","response":{"status":"completed"}}),
            ],
        )
    };
    let done = json!({"type":"response.output_text.delta","delta":"done"});
    let child = f.run(&["--model", "work"]);
    let (req, root) = request();
    req.respond(Response::empty(503)).unwrap();
    let (req, retry) = request();
    assert_eq!(retry, root);
    let function = |call: Value| {
        json!({"type":"response.output_item.done","item":{
            "type":"function_call", "name":call["function"]["name"],
            "call_id":call["id"], "arguments":call["function"]["arguments"]
        }})
    };
    reply(req, function(delegate("a", "general-purpose", "review")));
    let (req, worker) = request();
    assert_ne!(worker, root);
    reply(req, done.clone());
    let (req, follow_up) = request();
    assert_eq!(follow_up, root);
    reply(
        req,
        function(call(
            "b",
            "SendMessage",
            &json!({"to":"1","message":"continue"}),
        )),
    );
    let (req, continued) = request();
    assert_eq!(continued, worker);
    reply(req, done.clone());
    let (req, final_turn) = request();
    assert_eq!(final_turn, root);
    reply(req, done.clone());
    assert_eq!(events(child, true)[0]["session_id"], root);

    let child = f.run(&["--model", "work", "--resume", &root]);
    let (req, resumed) = request();
    assert_eq!(resumed, root);
    reply(req, done);
    events(child, true);
}
