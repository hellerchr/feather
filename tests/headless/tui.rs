use super::*;

fn chat(f: &Fixture, args: &[&str], lines: &str) -> Child {
    let mut child = f
        .command()
        .args(["--tui", "--no-shell"])
        .args(args)
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(lines.as_bytes())
        .unwrap();
    child
}

fn output(child: Child) -> String {
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn tui_streams_follow_ups_and_starts_fresh_without_exiting() {
    let f = Fixture::new("");
    let child = chat(&f, &[], "/help\nfirst\nfollow up\n/new\nnew topic\n/quit\n");
    let (req, body) = f.streaming();
    assert_eq!(body["messages"][1]["content"], "first");
    sse(
        req,
        &[
            json!({"choices":[{"delta":{"content":"hello "}}]}),
            json!({"choices":[{"delta":{"content":"world"},"finish_reason":"stop"}]}),
        ],
    );
    let (req, body) = f.streaming();
    assert_eq!(body["messages"][2]["content"], "hello world");
    assert_eq!(body["messages"][3]["content"], "follow up");
    answer(req, "second response");
    let (req, body) = f.streaming();
    assert_eq!(body["messages"].as_array().unwrap().len(), 2);
    assert_eq!(body["messages"][1]["content"], "new topic");
    answer(req, "\u{1b}[2Jfresh answer");
    let text = output(child);
    assert_eq!(text.matches("hello world").count(), 1);
    assert!(!text.contains('\u{1b}'));
    assert!(text.contains("fresh answer") && text.contains("/new"));
    assert_eq!(
        fs::read_dir(f.dir.path().join("state/sessions"))
            .unwrap()
            .count(),
        2
    );
}

#[test]
fn tui_direct_skill_is_scoped_to_one_message_and_preserves_context() {
    let f = Fixture::new("");
    skill(&f);
    let child = chat(
        &f,
        &["--trust-project", "--no-stream", "--no-session"],
        "/skills\n/skill check\n/check first\nsecond\n",
    );
    let (req, body) = f.request();
    assert!(body.to_string().contains("Ask the reader."));
    assert_eq!(body["messages"][1]["content"], "first");
    assert_eq!(offered(&body), &json!(["plan", "read"]));
    answer(req, "first result");
    let (req, body) = f.request();
    assert!(!body.to_string().contains("Ask the reader."));
    assert_eq!(body["messages"][2]["content"], "first result");
    assert!(!body.to_string().contains("Ask the reader."));
    answer(req, "second result");
    let text = output(child);
    assert!(
        text.contains("unknown command /skill")
            && text.contains("/check")
            && text.contains("Check things")
            && text.contains("second result")
    );
    assert!(!f.dir.path().join("state").exists());
}

#[test]
fn tui_continue_selects_one_session_and_does_not_pollute_machine_output() {
    let f = Fixture::new("");
    let first = f.run(&[]);
    let (req, _) = f.request();
    answer(req, "earlier answer");
    let id = events(first, true)[0]["session_id"].clone();
    let child = chat(&f, &["-c"], "/status\ncontinue\n/exit\n");
    let (req, body) = f.streaming();
    assert_eq!(body["messages"][2]["content"], "earlier answer");
    answer(req, "continued");
    assert!(output(child).contains(id.as_str().unwrap()));
    for flag in ["--acp", "--json", "--list-sessions"] {
        let out = f.command().args(["--tui", flag]).output().unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
    }
}

#[test]
fn saved_codex_login_is_selectable_without_settings() {
    let f = Fixture::new("");
    f.write(
        "state/auth.json",
        r#"{"openai-codex":{"refresh":"fixture"}}"#,
    );
    let mut child = f
        .unconfigured()
        .args(["--tui", "--no-session"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"/models\n/model astra\n/model\n/quit\n")
        .unwrap();
    let text = output(child);
    assert!(text.contains("No model selected"), "{text}");
    assert!(text.contains("astra → gpt-6.3-astra"), "{text}");
    assert!(text.contains("Current: gpt-6.3-astra"), "{text}");
    assert!(!f.dir.path().join("state/settings.json").exists());
}

#[test]
fn codex_uses_the_standard_model_commands() {
    let f = Fixture::new(
        r#"[profiles.work]
id = "gpt-6.3-astra"
provider = "openai-codex""#,
    );
    f.write(
        "state/auth.json",
        r#"{"openai-codex":{"refresh":"fixture"}}"#,
    );
    let text = output(chat(&f, &[], "/models\n/model work\n/model\n/quit\n"));
    let (before, after) = text.split_once("Current: gpt-6.3-astra").unwrap();
    assert!(!text.contains("astra →"));
    assert!(before.contains("work → gpt-6.3-astra"));
    assert!(after.contains("work → gpt-6.3-astra"));
}

#[test]
fn model_and_effort_switches_keep_history_and_isolate_connections() {
    let f = Fixture::new("");
    let host = f.server.server_addr();
    f.write("state/settings.json", &json!({"model":"main", "profiles":{
        "main":{"id":"primary", "baseUrl":format!("http://{host}/v1"), "apiKeyEnv":"TEST_MODEL_KEY"},
        "local":{"id":"small", "baseUrl":format!("http://{host}/other/v1"), "chatTemplate":true, "maxCompletionTokens":200}
    }}).to_string());
    let mut child = f
        .unconfigured()
        .args(["--tui", "--no-shell", "--no-session", "--effort", "high"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"/models\nfirst\n/model local\n/effort off\nsecond\n/effort low\n/status\nthird\n/model main\n/effort default\nlast\n/quit\n").unwrap();
    let (req, body) = f.streaming();
    assert_eq!(body["model"], "primary");
    assert_eq!(body["reasoning_effort"], "high");
    answer(req, "first result");
    let (req, body) = f.streaming();
    assert_eq!(body["model"], "small");
    assert_eq!(body["max_tokens"], 200);
    assert_eq!(
        body["chat_template_kwargs"],
        json!({"enable_thinking":false})
    );
    assert!(body.get("reasoning_effort").is_none());
    assert_eq!(body["messages"][2]["content"], "first result");
    answer(req, "second result");
    let (req, body) = f.streaming();
    assert_eq!(
        body["chat_template_kwargs"],
        json!({"enable_thinking":true,"reasoning_effort":"low"})
    );
    answer(req, "third result");
    let (req, body) = f.streaming();
    assert_eq!(body["model"], "primary");
    assert!(body.get("chat_template_kwargs").is_none());
    assert!(body.get("reasoning_effort").is_none());
    answer(req, "done");
    let result = output(child);
    assert!(result.contains("local → small") && result.contains("effort low"));
}

#[test]
fn goal_mode_survives_compaction_and_exits_without_affecting_the_next_prompt() {
    let f = Fixture::new("");
    let child = chat(
        &f,
        &["--no-stream", "--session", "goal-run"],
        "/goal Verify the inventory\n/goal\nnormal question\n/goal clear\n/goal\n/quit\n",
    );
    let (req, body) = f.request();
    assert_eq!(body["messages"][1]["content"], "Verify the inventory");
    assert!(
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == "finish_goal")
    );
    answer(req, "Checking the list.");
    let (req, body) = f.request();
    assert!(body.to_string().contains("Continue working"));
    tools(
        req,
        &[call(
            "compact1",
            "compact",
            &json!({"summary":"Found 12 items"}),
        )],
    );
    let (req, body) = f.request();
    assert!(
        body.to_string()
            .contains("Active goal: Verify the inventory")
    );
    tools(
        req,
        &[call(
            "finish",
            "finish_goal",
            &json!({"status":"complete","summary":"Verified all 12 items."}),
        )],
    );
    let (req, body) = f.request();
    assert!(
        !body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Goal mode")
    );
    assert!(!body["tools"].to_string().contains("finish_goal"));
    assert!(body.to_string().contains("Verified all 12 items."));
    answer(req, "regular answer");
    let out = output(child);
    assert!(
        out.contains("Goal complete · Verify the inventory") && out.contains("regular answer"),
        "{out}"
    );
    assert_eq!(out.matches("Verified all 12 items.").count(), 1);
    assert!(!f.dir.path().join("goal-run/goal.json").exists());
}

#[test]
fn blocked_goal_resumes_across_processes_and_does_not_run_on_new() {
    let f = Fixture::new("");
    let child = chat(&f, &["--session", "chat"], "/goal Make a summary\n/quit\n");
    let (req, _) = f.streaming();
    tools(
        req,
        &[call(
            "finish",
            "finish_goal",
            &json!({"status":"blocked","summary":"Missing notes."}),
        )],
    );
    let first = output(child);
    assert!(
        first.contains("Goal blocked") && first.contains("Missing notes."),
        "{first}"
    );
    let child = chat(
        &f,
        &["--session", "chat"],
        "/goal\n/goal resume\n/goal\n/new\n/goal\n/quit\n",
    );
    let (req, body) = f.streaming();
    assert_eq!(
        body["messages"].as_array().unwrap().last().unwrap()["content"],
        "Make a summary"
    );
    answer(req, "progress");
    let (req, _) = f.streaming();
    answer(req, "still progress");
    let text = output(child);
    assert!(
        text.contains("Goal blocked · Make a summary")
            && text.contains("Goal paused · Make a summary")
            && text.contains("/goal <objective>"),
        "{text}"
    );
}

#[test]
fn goal_summary_streamed_before_finish_call_is_not_repeated() {
    let f = Fixture::new("");
    let child = chat(&f, &["--no-session"], "/goal Verify the count\n/quit\n");
    let (req, _) = f.streaming();
    respond(
        req,
        &json!({"role":"assistant","content":"Verified: 42.","tool_calls":[call("result","finish_goal",&json!({"status":"complete","summary":"Verified: 42."}))]}),
    );
    let text = output(child);
    assert_eq!(text.matches("Verified: 42.").count(), 1);
    assert!(text.contains("Verified: 42.\nGoal complete"), "{text}");
}

#[test]
fn ask_user_question_reads_choices_and_returns_claude_style_result() {
    let f = Fixture::new("");
    let child = chat(&f, &["--no-stream", "--no-session"], "pick a color\n2\n");
    let (req, body) = f.request();
    assert!(body.to_string().contains("AskUserQuestion"));
    let q = json!({"questions":[{"question":"Which color?","header":"Color","multiSelect":false,
        "options":[{"label":"Red","description":"warm"},{"label":"Blue","description":"cool"}]}]});
    tools(req, &[call("q1", "AskUserQuestion", &q)]);
    let (req, body) = f.request();
    let last = &body["messages"].as_array().unwrap()[3];
    assert_eq!(last["role"], "tool");
    assert_eq!(
        last["content"],
        "User has answered your questions: \"Which color?\"=\"Blue\". You can now continue with the user's answers in mind."
    );
    answer(req, "blue it is");
    let text = output(child);
    assert!(text.contains("2. Blue cool") && text.contains("blue it is"));
}

#[test]
fn ask_user_question_is_not_offered_headless() {
    let f = Fixture::new("");
    let child = f.run(&[]);
    let (req, body) = f.request();
    assert!(!body.to_string().contains("AskUserQuestion"));
    answer(req, "done");
    events(child, true);
}

#[test]
fn default_profile_survives_restart_without_switching_the_session() {
    let f = Fixture::new("");
    f.write(
        "state/settings.json",
        r#"{"defaultModel":"old","profiles":{"fast":{"id":"quick"}}}"#,
    );
    let mut child = f
        .unconfigured()
        .arg("--tui")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"/model default fast\n/models\n/quit\n")
        .unwrap();
    assert!(output(child).contains("Current: old"));
    let check = f.unconfigured().arg("--check").output().unwrap();
    assert!(
        String::from_utf8(check.stdout)
            .unwrap()
            .contains("root -> quick")
    );
}

#[test]
fn aliases_select_and_save_the_original_profile() {
    let f = Fixture::new("");
    f.write(
        "state/settings.json",
        r#"{"profiles":{"main":{"id":"quick","aliases":["fast","work"]}}}"#,
    );
    let mut child = f
        .unconfigured()
        .arg("--tui")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"/model fast\n/models\n/model default work\n/quit\n")
        .unwrap();
    let text = output(child);
    assert!(
        text.contains("Current: quick") && text.contains("work → quick"),
        "{text}"
    );
    let saved: Value =
        serde_json::from_slice(&fs::read(f.dir.path().join("state/settings.json")).unwrap())
            .unwrap();
    assert_eq!(saved["model"], "main");
}

#[test]
fn aliases_cannot_shadow_another_profile() {
    let f = Fixture::new(
        "[profiles.main]\nid = 'quick'\naliases = ['work']\n[profiles.work]\nid = 'small'",
    );
    let out = f.command().arg("--models").output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("conflicting model alias"));
}
