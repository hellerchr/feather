use super::*;

#[test]
fn saved_sessions_are_private_resumable_and_recoverable() {
    use std::{os::unix::fs::PermissionsExt, path::Path};
    let f = Fixture::new("");
    let first = f.run(&[]);
    let (req, _) = f.request();
    // The session is locked while the first process is waiting on the provider.
    let busy = f
        .command()
        .args(["-c", "-p", "concurrent"])
        .output()
        .unwrap();
    assert!(!busy.status.success());
    assert!(String::from_utf8_lossy(&busy.stderr).contains("already in use"));
    answer(req, "original response");
    let log = events(first, true);
    let dir = Path::new(log[0]["path"].as_str().unwrap());
    let id = log[0]["session_id"].as_str().unwrap();
    for (i, event) in log.iter().enumerate() {
        assert_eq!(event["session_id"], id);
        assert_eq!(event["seq"], i + 1);
        assert!(event["ts_ms"].as_u64().unwrap() > 0);
    }
    for file in [
        "meta.json",
        "events.jsonl",
        "transcript.json",
        "history.jsonl",
    ] {
        let path = dir.join(file);
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        assert!(!fs::read_to_string(path).unwrap().contains("test-only"));
    }
    let saved: Vec<Value> = fs::read_to_string(dir.join("events.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(saved, log);
    fs::write(dir.join("transcript.json"), "invalid").unwrap();
    for file in ["events.jsonl", "history.jsonl"] {
        fs::OpenOptions::new()
            .append(true)
            .open(dir.join(file))
            .unwrap()
            .write_all(b"{\"partial\":")
            .unwrap();
    }
    let second = f.run(&["--resume", id]);
    let (req, body) = f.request();
    assert_eq!(body["messages"][2]["content"], "original response");
    answer(req, "second response");
    let log2 = events(second, true);
    assert_eq!(log2[0]["recovered"], true);
    assert_ne!(log[0]["run_id"], log2[0]["run_id"]);
    let third = f.run(&["-c"]);
    let (req, body) = f.request();
    assert!(
        body["messages"][3]["content"]
            .as_str()
            .unwrap()
            .contains("could not be loaded")
    );
    assert_eq!(body["messages"][4]["content"], "private root task");
    assert_eq!(body["messages"][5]["content"], "second response");
    answer(req, "third response");
    events(third, true);
    let out = f
        .command()
        .args(["--list-sessions", "--json"])
        .output()
        .unwrap();
    let listed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(listed["session_id"], id);
    assert_eq!(listed["runs"], 3);
    assert_eq!(listed["usage"]["prompt_tokens"], 36);
    assert_eq!(listed["status"], "done");
    let other = f.dir.path().join("other");
    fs::create_dir(&other).unwrap();
    let out = f
        .command()
        .current_dir(other)
        .arg("--list-sessions")
        .output()
        .unwrap();
    assert!(out.status.success() && out.stdout.is_empty());
}

#[test]
fn provider_rejected_edit_restores_prefix_with_tool_results_once() {
    let f = Fixture::new("");
    let child = f.run(&["--session", "saved"]);
    let (req, _) = f.request();
    tools(
        req,
        &[bash(
            "edit",
            r#"echo once >> count; echo '{"items":[{"role":"user","content":"changed"}]}' > "$FEATHER_SESSION/transcript.json""#,
        )],
    );
    let (req, body) = f.request();
    assert_eq!(body["messages"][1]["content"], "changed");
    req.respond(Response::empty(400)).unwrap();
    let (req, body) = f.request();
    assert!(
        body["messages"][1]["content"]
            .as_str()
            .unwrap()
            .ends_with("\n\nprivate root task\n")
    );
    assert_eq!(body["messages"][3]["tool_call_id"], "edit");
    answer(req, "recovered");
    let log = events(child, true);
    assert_eq!(
        fs::read_to_string(f.dir.path().join("count")).unwrap(),
        "once\n"
    );
    assert!(
        log.iter()
            .any(|e| e["type"] == "context_edit" && e["accepted"] == false)
    );
    let history = fs::read_to_string(f.dir.path().join("saved/history.jsonl")).unwrap();
    assert!(history.contains("private root task") && history.contains("changed"));
}

#[test]
fn no_session_discards_all_files_and_reports_command_status() {
    let f = Fixture::new("");
    let child = f.run(&["--no-session"]);
    let (req, _) = f.request();
    tools(req, &[bash("exit", "exit 17")]);
    let (req, _) = f.request();
    answer(req, "handled");
    let log = events(child, true);
    assert_eq!(log[0]["persistent"], false);
    assert!(!std::path::Path::new(log[0]["path"].as_str().unwrap()).exists());
    assert!(!f.dir.path().join("state").exists());
    let end = log.iter().find(|e| e["type"] == "tool_end").unwrap();
    assert_eq!(end["shell"]["exit_code"], 17);
    assert_eq!(end["shell"]["timed_out"], false);
}

#[test]
fn resume_uses_checkpoint_but_honors_external_context_edits() {
    let f = Fixture::new("");
    let args = ["--session", "saved"];
    let first = f.run(&args);
    let (req, _) = f.request();
    answer(req, "previous answer");
    events(first, true);
    let meta: Value =
        serde_json::from_slice(&fs::read(f.dir.path().join("saved/meta.json")).unwrap()).unwrap();
    assert!(meta["checkpoint"].is_object());
    let rollback = f.dir.path().join("saved/.state/transcript.last_good.json");
    assert!(!rollback.exists(), "ordinary appends need no rollback copy");
    let second = f.run(&args);
    let (req, body) = f.request();
    assert_eq!(body["messages"][2]["content"], "previous answer");
    answer(req, "second answer");
    events(second, true);
    f.write(
        "saved/transcript.json",
        r#"{"items":[{"role":"user","content":"edited summary"}]}"#,
    );
    let third = f.run(&args);
    let (req, body) = f.request();
    assert_eq!(body["messages"][1]["content"], "edited summary");
    assert!(!body.to_string().contains("previous answer"));
    assert!(
        fs::read_to_string(rollback)
            .unwrap()
            .contains("second answer")
    );
    answer(req, "done");
    events(third, true);
    let log = fs::read_to_string(f.dir.path().join("saved/history.jsonl")).unwrap();
    assert!(log.contains("edited summary") && log.contains("previous answer"));
}

#[test]
fn bare_array_image_edit_can_be_rolled_back_after_a_restart() {
    let f = Fixture::new("");
    let args = ["--session", "saved"];
    let child = f.run(&args);
    let (req, _) = f.request();
    tools(
        req,
        &[bash(
            "edit",
            r#"echo once >> count; echo '[{"role":"user","content":[{"type":"text","text":"edited"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]}]' > "$FREEHAND_SESSION/transcript.json""#,
        )],
    );
    let (req, body) = f.request();
    assert_eq!(body["messages"][1]["content"][1]["type"], "image_url");
    req.respond(Response::empty(401)).unwrap();
    events(child, false);
    let good =
        fs::read_to_string(f.dir.path().join("saved/.state/transcript.last_good.json")).unwrap();
    assert!(good.contains("private root task") && !good.contains("image_url"));
    let resumed = f.run(&args);
    let (req, _) = f.request();
    req.respond(Response::empty(422)).unwrap();
    let (req, body) = f.request();
    assert!(
        body["messages"][1]["content"]
            .as_str()
            .unwrap()
            .ends_with("\n\nprivate root task\n")
    );
    assert_eq!(body["messages"][3]["tool_call_id"], "edit");
    assert!(
        body.to_string()
            .contains("last accepted transcript was restored")
    );
    answer(req, "ok");
    events(resumed, true);
    assert_eq!(
        fs::read_to_string(f.dir.path().join("count")).unwrap(),
        "once\n"
    );
}

#[test]
fn provider_and_local_pressure_are_separate_and_compaction_preserves_history() {
    let f = Fixture::new("[limits]\ncontext_bytes=17000\noutput_bytes=9500");
    let path = f.dir.path().join("agent.toml");
    fs::write(
        &path,
        fs::read_to_string(&path)
            .unwrap()
            .replace("id = \"primary\"", "id = \"primary\", context_window = 15"),
    )
    .unwrap();
    let child = f.run(&["--session", "run"]);
    let (req, body) = f.request();
    assert!(body.get("contextWindow").is_none());
    tools(
        req,
        &[bash("fill", "printf 'ORIGINAL-DATA'; printf '%09000d' 1")],
    );
    let (req, body) = f.request();
    let text = body.to_string();
    assert!(text.contains("context 12 / 15 tokens"));
    // 12/15 = 80%: a shell agent gets the token warning, not only the byte one.
    assert!(text.contains("over 80% of the context window"));
    assert!(text.contains("% of local request byte limit"));
    tools(
        req,
        &[bash(
            "trim",
            r#"printf '[{"role":"user","content":"Checkpoint: preserve the goal"}]' > "$FEATHER_SESSION/transcript.json""#,
        )],
    );
    let (req, body) = f.request();
    let text = body.to_string();
    assert!(text.contains("Checkpoint: preserve the goal") && text.contains("loaded your edited"));
    assert!(!text.contains("ORIGINAL-DATA") && !text.contains("% of local request byte limit"));
    answer(req, "ok");
    let log = events(child, true);
    let end = log.iter().find(|e| e["type"] == "model_end").unwrap();
    assert!(end["request_bytes"].as_u64().unwrap() > 0);
    assert_eq!(end["context_window"], 15);
    let saved = fs::read_to_string(f.dir.path().join("run/history.jsonl")).unwrap();
    assert!(saved.contains("ORIGINAL-DATA"));
    assert!(!saved.contains("% of local request byte limit"));
}

#[test]
fn no_shell_resumed_session_gets_an_actionable_byte_warning_without_token_guess() {
    let f = Fixture::new("[limits]\ncontext_bytes=8000\noutput_bytes=1000");
    let child = f.run(&["--no-shell", "--session", "run"]);
    let (req, _) = f.request();
    answer(req, &"x".repeat(6200));
    events(child, true);
    let child = f.run(&["--no-shell", "--session", "run"]);
    let (req, body) = f.request();
    let last = body["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap();
    assert!(last.contains("use compact") && !last.contains("transcript.json"));
    tools(
        req,
        &[call(
            "trim",
            "compact",
            &json!({"summary":"Checkpoint with next steps"}),
        )],
    );
    let (req, body) = f.request();
    let text = body.to_string();
    assert!(
        text.contains("Checkpoint with next steps")
            && !text.contains("% of local request byte limit")
            && !text.contains("xxxxxxxxxxxx")
    );
    answer(req, "done");
    events(child, true);
}
