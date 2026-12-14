use super::*;

#[test]
fn nested_delegation_has_one_shared_budget() {
    let f = Fixture::new("[limits]\nmax_requests=3\nmax_agents=1\nmax_parallel=1");
    skill(&f);
    let child = f.run(&["--trust-project", "--skill", "check"]);
    let (req, _) = f.request();
    tools(req, &[delegate("a", "plan", "make a plan")]);
    let (req, _) = f.request();
    tools(req, &[delegate("b", "read", "read")]);
    let (req, body) = f.request();
    assert!(body.to_string().contains("max_agents"));
    answer(req, "partial plan");
    let log = events(child, false);
    assert_eq!(log.last().unwrap()["requests"], 3);
    assert!(
        log.last().unwrap()["summary"]
            .as_str()
            .unwrap()
            .contains("max_requests")
    );
}

#[test]
fn all_models_see_the_same_claude_style_agent_tool() {
    let f = Fixture::new("[models]\nplan='claude-sonnet-4-6'");
    skill(&f);
    let child = f.run(&[
        "--model",
        "openai/gpt-5-codex",
        "--trust-project",
        "--skill",
        "check",
        "--no-shell",
    ]);
    let (req, root) = f.request();
    let tools_sent = root["tools"].as_array().unwrap();
    assert_eq!(tools_sent.len(), 2);
    let agent = &tools_sent[0]["function"];
    assert_eq!(agent["name"], "Agent");
    assert_eq!(
        agent["parameters"]["required"],
        json!(["description", "subagent_type", "prompt"])
    );
    let role = &agent["parameters"]["properties"]["subagent_type"];
    assert_eq!(role["enum"], json!(["plan", "read"]));
    let listed = agent["description"].as_str().unwrap();
    assert!(listed.contains("plan: Plans (Tools: no tools)"));
    assert!(listed.contains("Launch multiple agents concurrently"));
    assert!(!listed.contains("general-purpose"), "needs Bash");
    assert!(
        !root["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("plan: Plans")
    );
    tools(
        req,
        &[call(
            "p",
            "Agent",
            &json!({
                "description":"Prepare a plan", "subagent_type":"plan", "prompt":"Make a plan."
            }),
        )],
    );
    let (req, plan) = f.request();
    assert_eq!(plan["model"], "claude-sonnet-4-6");
    assert_eq!(plan["messages"][1]["content"], "Make a plan.");
    assert_eq!(plan["tools"].as_array().unwrap().len(), 2);
    assert_eq!(offered(&plan), &json!(["read"]));
    assert_eq!(
        plan["tools"][0]["function"]["parameters"]["required"],
        json!(["description", "subagent_type", "prompt"])
    );
    tools(req, &[delegate("r", "read", "Read these notes.")]);
    let (req, read) = f.request();
    assert_eq!(read["messages"][1]["content"], "Read these notes.");
    assert!(read.get("tools").is_none());
    answer(req, "notes read");
    let (req, plan) = f.request();
    assert!(
        plan["messages"][3]["content"]
            .as_str()
            .unwrap()
            .starts_with("notes read\n\nagentId: 2")
    );
    answer(req, "plan ready");
    let (req, root) = f.request();
    assert!(agent_result(&root["messages"][3], "plan ready"));
    answer(req, "done");
    let log = events(child, true);
    for (id, label) in [("p", "Prepare a plan"), ("r", "Review the notes")] {
        for kind in ["tool_start", "agent_start"] {
            assert!(
                log.iter()
                    .any(|e| e["type"] == kind && e["call_id"] == id && e["description"] == label)
            );
        }
    }
}

#[test]
fn omitted_agent_type_uses_general_purpose_only_when_available() {
    for shell in [true, false] {
        let f = Fixture::new("");
        skill(&f);
        let mut args = vec!["--trust-project", "--skill", "check"];
        if !shell {
            args.push("--no-shell");
        }
        let child = f.run(&args);
        let (req, _) = f.request();
        tools(
            req,
            &[call(
                "a",
                "Agent",
                &json!({"description":"Review bindings", "prompt":"Review bindings."}),
            )],
        );
        if shell {
            let (req, worker) = f.request();
            assert!(
                worker["messages"][1]["content"]
                    .as_str()
                    .unwrap()
                    .ends_with("Review bindings.")
            );
            answer(req, "reviewed");
        }
        let (req, root) = f.request();
        let expected = if shell {
            "reviewed"
        } else {
            "Agent error: agent not available: general-purpose"
        };
        assert!(
            root["messages"][3]["content"]
                .as_str()
                .unwrap()
                .starts_with(expected)
        );
        answer(req, "done");
        events(child, true);
    }
}

#[test]
fn legacy_handoffs_use_the_same_role_and_model_checks() {
    let f = Fixture::new("[models]\nread='quick'");
    skill(&f);
    let child = f.run(&[
        "--model",
        "gpt-4.1",
        "--trust-project",
        "--skill",
        "check",
        "--no-shell",
    ]);
    let (req, body) = f.request();
    assert_eq!(body["tools"][0]["function"]["name"], "Agent");
    tools(
        req,
        &[
            call(
                "bad",
                "Agent",
                &json!({"description":"Read the notes", "subagent_type":"read", "prompt":"read", "model":"wrong"}),
            ),
            call(
                "missing",
                "Task",
                &json!({"subagent_type":"hidden", "prompt":"read", "description":"Read the notes"}),
            ),
            call(
                "old",
                "delegate",
                &json!({"agent":"read", "task":"legacy request"}),
            ),
        ],
    );
    let (req, body) = f.request();
    assert_eq!(body["model"], "quick");
    assert_eq!(body["messages"][1]["content"], "legacy request");
    answer(req, "old result");
    let (req, body) = f.request();
    let messages = &body["messages"];
    assert!(
        messages[3]["content"]
            .as_str()
            .unwrap()
            .contains("unknown model profile \"wrong\"")
    );
    assert!(
        messages[4]["content"]
            .as_str()
            .unwrap()
            .contains("agent not available")
    );
    assert!(
        messages[5]["content"]
            .as_str()
            .unwrap()
            .starts_with("old result\n\nagentId: ")
    );
    answer(req, "done");
    assert_eq!(events(child, true).last().unwrap()["requests"], 3);
}

#[test]
fn send_message_continues_a_finished_agent_with_its_context() {
    let f = Fixture::new("");
    skill(&f);
    let child = f.run(&["--trust-project", "--skill", "check", "--no-shell"]);
    let (req, body) = f.request();
    assert!(
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == "SendMessage")
    );
    tools(req, &[delegate("first", "plan", "draft a plan")]);
    let (req, body) = f.request();
    let system = body["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("You are a subagent") && system.contains("Plan precisely."));
    answer(req, "plan v1");
    let (req, body) = f.request();
    let result = body["messages"][3]["content"].as_str().unwrap();
    assert!(result.starts_with("plan v1") && result.contains("agentId: 1"));
    tools(
        req,
        &[
            call(
                "again",
                "SendMessage",
                &json!({"to":"1","message":"add tests"}),
            ),
            call("bad", "SendMessage", &json!({"to":"7","message":"hello"})),
        ],
    );
    let (req, body) = f.request();
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs[1]["content"], "draft a plan");
    assert_eq!(msgs[2]["content"], "plan v1");
    assert!(msgs.iter().any(|m| m["content"] == "add tests"));
    answer(req, "plan v2");
    let (req, body) = f.request();
    let text = body.to_string();
    assert!(text.contains("plan v2") && text.contains("is not running, so nothing was sent"));
    answer(req, "done");
    events(child, true);
}

#[test]
fn named_agents_message_each_other_while_running() {
    let f = Fixture::new("");
    skill(&f);
    let child = f.run(&["--trust-project", "--skill", "check", "--no-shell"]);
    let (req, _) = f.request();
    let named = |id: &str, name: &str| {
        call(
            id,
            "Agent",
            &json!({"description":"Play","subagent_type":"plan","prompt":"play","name":name}),
        )
    };
    tools(req, &[named("a", "alice"), named("b", "bob")]);
    let mut started = std::collections::HashSet::new();
    loop {
        let (req, body) = f.request();
        let system = body["messages"][0]["content"].as_str().unwrap();
        let text = body.to_string();
        let who = ["alice", "bob"]
            .into_iter()
            .find(|n| system.contains(&format!("Your name is {n}.")));
        let Some(who) = who else {
            assert!(text.contains("alice heard hi") && text.contains("bob heard penguin"));
            answer(req, "done");
            break;
        };
        let tools_named = |b: &Value| {
            b["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["function"]["name"] == "SendMessage")
        };
        assert!(tools_named(&body) && system.contains("<teammate-message>"));
        let (peer, said, heard) = if who == "alice" {
            ("bob", "the word is penguin", "teammate_id=\\\"bob\\\"")
        } else {
            ("alice", "hi", "teammate_id=\\\"alice\\\"")
        };
        if started.insert(who) {
            tools(
                req,
                &[call(
                    "m",
                    "SendMessage",
                    &json!({"to":peer,"summary":"hello","message":said}),
                )],
            );
        } else if text.contains(heard) {
            let got = if who == "alice" { "hi" } else { "penguin" };
            assert!(text.contains("Message sent to"));
            answer(req, &format!("{who} heard {got}"));
        } else {
            answer(req, &format!("{who} waiting"));
        }
    }
    let log = events(child, true);
    assert!(log.iter().any(|e| e["type"] == "message"));
}
