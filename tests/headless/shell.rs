use super::*;

#[test]
fn bash_byte_override_preserves_both_ends_and_full_log() {
    let f = Fixture::new("[limits]\noutput_bytes=256");
    let child = f.run(&[]);
    let (req, _) = f.request();
    tools(req, &[bash("a", "printf '界%.0s' {1..256}")]);
    let (req, body) = f.request();
    let out = body["messages"][3]["content"].as_str().unwrap();
    let half = "界".repeat(42);
    assert!(out.starts_with(&format!("{half}\n…[172 chars truncated; full output: ")));
    assert!(out.contains(&format!("]…\n{half}\n[exit 0,")));
    let path = out
        .split_once("full output: ")
        .unwrap()
        .1
        .split_once("]…")
        .unwrap()
        .0;
    assert_eq!(fs::read_to_string(path).unwrap(), "界".repeat(256));
    answer(req, "done");
    events(child, true);
}

#[test]
fn bash_only_context_edit_truncation_and_resume() {
    let f = Fixture::new("[limits]\noutput_bytes=512");
    skill(&f);
    let child = f.run(&["--session", "history"]);
    let (req, body) = f.request();
    assert_eq!(body["tools"].as_array().unwrap().len(), 3);
    assert_eq!(body["tools"][0]["function"]["name"], "bash");
    assert_eq!(offered(&body), &json!(["general-purpose"]));
    assert!(!body.to_string().contains("Check things"));
    tools(
        req,
        &[bash(
            "a",
            r#"printf '%s' '{"items":[{"role":"user","content":"shorter"}]}' > "$FEATHER_SESSION/transcript.json"; echo "${TEST_MODEL_KEY-absent}"; printf '%.0sx' {1..100000}; echo END >&2"#,
        )],
    );
    let (req, body) = f.request();
    assert_eq!(body["messages"][1]["content"], "shorter");
    let out = body["messages"][3]["content"].as_str().unwrap();
    assert!(
        out.len() < 1024
            && out.contains("absent")
            && out.contains("chars truncated")
            && out.contains("END")
            && out.contains("exit 0")
    );
    tools(
        req,
        &[bash(
            "b",
            r#"echo '{"items":[{"role":"system","content":"not allowed"}]}' > "$FEATHER_SESSION/transcript.json""#,
        )],
    );
    let (req, body) = f.request();
    assert_eq!(body["messages"][1]["content"], "shorter");
    assert!(body.to_string().contains("could not be loaded"));
    answer(req, "ready");
    let log = events(child, true);
    assert_eq!(
        log.iter().filter(|v| v["type"] == "context_edit").count(),
        2
    );
    let child = f.run(&["--session", "history"]);
    let (req, body) = f.request();
    assert!(body.to_string().contains("ready"));
    answer(req, "continued");
    assert_eq!(events(child, true)[0]["resumed"], true);
}

#[test]
fn unauthorized_tools_never_run_and_shared_requests_stop() {
    let f = Fixture::new("[limits]\nmax_requests=2");
    let child = f.run(&["--no-shell"]);
    let (req, body) = f.request();
    assert!(body.get("tools").is_none());
    tools(
        req,
        &[
            bash("a", "touch forbidden"),
            delegate("b", "missing", "task"),
        ],
    );
    let (req, body) = f.request();
    assert!(body.to_string().contains("tool not available"));
    assert!(body.to_string().contains("agent not available"));
    tools(req, &[bash("c", "touch forbidden")]);
    let log = events(child, false);
    assert!(
        log.last().unwrap()["summary"]
            .as_str()
            .unwrap()
            .contains("max_requests")
    );
    assert!(!f.dir.path().join("forbidden").exists());
}

#[test]
fn freehand_login_bash_schema_timeout_and_config() {
    let f = Fixture::new("[limits]\nshell_timeout_s=1");
    let child = f.run(&["--session", "saved"]);
    let (req, body) = f.request();
    let tool = &body["tools"][0]["function"];
    assert!(
        tool["description"]
            .as_str()
            .unwrap()
            .starts_with("Run a bash command (bash -lc) as ")
    );
    assert_eq!(
        tool["parameters"]["required"],
        json!(["command", "description"])
    );
    assert!(
        tool["parameters"]["properties"]["description"]["description"]
            .as_str()
            .unwrap()
            .contains("working tree status")
    );
    tools(
        req,
        &[call(
            "run",
            "bash",
            &json!({"command":"shopt -q login_shell && test -f \"$FREEHAND_SESSION/config.json\" && echo login && echo merged >&2", "timeout_s": "2","description":"Check shell setup"}),
        )],
    );
    let (req, body) = f.request();
    let text = body["messages"][3]["content"].as_str().unwrap();
    assert!(text.contains("login\nmerged\n[exit 0, "), "{text}");
    let cfg: Value =
        serde_json::from_slice(&fs::read(f.dir.path().join("saved/config.json")).unwrap()).unwrap();
    assert_eq!(cfg["bash_timeout_s"], 1);
    answer(req, "ok");
    events(child, true);
}
