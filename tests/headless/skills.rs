use super::*;

#[test]
fn skill_route_override_nested_isolation_and_tool_order() {
    let f = Fixture::new(
        "[models]\nread='quick'\n'check/read'={id='small',base_url='http://$addr/other/v1'}\n[limits]\nmax_parallel=2",
    );
    skill(&f);
    f.write(".agents/skills/other/SKILL.md", "Unrelated skill");
    f.write(".agents/skills/other/agents/read.md", "Not in scope.");
    let child = f.run(&["--trust-project", "--skill", "check"]);
    let (req, root) = f.request();
    assert_eq!(offered(&root), &json!(["general-purpose", "plan", "read"]));
    assert!(
        root["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Ask the reader.")
    );
    tools(
        req,
        &[
            delegate("a", "plan", "plan task"),
            delegate("b", "read", "other task"),
        ],
    );
    // Both requests must be in flight before either gets its response.
    let a = f.request();
    let b = f.request();
    let ((req, plan), (sibling, read)) = if a.1["model"] == "primary" {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(read["model"], "small");
    assert!(
        read["messages"][1]["content"]
            .as_str()
            .unwrap()
            .ends_with("</context>\n\nother task")
    );
    assert_eq!(plan["messages"].as_array().unwrap().len(), 2);
    assert!(!plan.to_string().contains("private root task"));
    assert!(plan.to_string().contains("Plan precisely."));
    assert!(
        plan["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("You are a subagent")
    );
    assert!(!plan.to_string().contains("FEATHER_SESSION"));
    assert_eq!(offered(&plan), &json!(["read"]));
    assert_eq!(plan["tools"].as_array().unwrap().len(), 2);
    tools(req, &[delegate("inner", "read", "nested task")]);
    let (req, nested) = f.request();
    assert_eq!(nested["model"], "small");
    assert!(nested.get("tools").is_none()); // shell cannot be re-enabled by a child
    assert!(
        !nested["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("tool calls")
    );
    answer(req, "nested report");
    let (req, plan) = f.request();
    assert!(agent_result(&plan["messages"][3], "nested report"));
    answer(sibling, "second");
    answer(req, "first");
    let (req, root) = f.request();
    assert!(agent_result(&root["messages"][3], "first"));
    assert!(agent_result(&root["messages"][4], "second"));
    assert!(!root.to_string().contains("nested report"));
    answer(req, "done");
    let log = events(child, true);
    let result = log.last().unwrap();
    assert_eq!(result["requests"], 6);
    assert_eq!(result["usage"]["prompt_tokens"], 72);
}

#[test]
fn direct_agent_depth_cap_and_lazy_discovery() {
    let f = Fixture::new("[limits]\nmax_depth=0");
    skill(&f);
    let child = f.run(&["--trust-project"]);
    let (req, body) = f.request();
    assert!(body.to_string().contains("Check things"));
    assert!(!body.to_string().contains("Ask the reader."));
    assert_eq!(body["tools"].as_array().unwrap().len(), 1);
    answer(req, "lazy");
    events(child, true);
    let child = f.run(&["--trust-project", "--agent", "check/plan"]);
    let (req, body) = f.request();
    assert!(body.get("tools").is_none());
    assert!(body.to_string().contains("Plan precisely."));
    assert!(!body.to_string().contains("parent agent"));
    answer(req, "direct");
    events(child, true);
}

#[test]
fn skill_can_answer_without_delegation() {
    let f = Fixture::new("");
    skill(&f);
    let child = f.run(&["--trust-project", "--skill", "check", "--no-shell"]);
    let (req, body) = f.request();
    assert_eq!(body["model"], "primary");
    assert_eq!(offered(&body), &json!(["plan", "read"]));
    assert_eq!(body["messages"].as_array().unwrap().len(), 2);
    answer(req, "done directly");
    let log = events(child, true);
    assert_eq!(log.last().unwrap()["requests"], 1);
}

#[test]
fn short_model_id_inherits_endpoint_and_applies_to_role_across_skills() {
    let f = Fixture::new("[models]\nread='quick'");
    skill(&f);
    f.write(".agents/skills/other/SKILL.md", "Other task");
    f.write(".agents/skills/other/agents/read.md", "Other reader");
    let child = f.run(&["--trust-project"]);
    let (req, body) = f.request();
    assert_eq!(
        offered(&body),
        &json!(["check/plan", "check/read", "general-purpose", "other/read"])
    );
    tools(req, &[delegate("first", "check/read", "inspect")]);
    let (req, body) = f.request();
    assert_eq!(body["model"], "quick");
    assert_eq!(offered(&body), &json!(["general-purpose", "plan"]));
    tools(req, &[delegate("second", "other/read", "inspect")]);
    let (req, body) = f.request();
    assert!(body.to_string().contains("agent not available"));
    answer(req, "checked");
    let (req, _) = f.request();
    answer(req, "done");
    events(child, true);
    let child = f.run(&["--trust-project", "--agent", "other/read"]);
    let (req, body) = f.request();
    assert_eq!(body["model"], "quick");
    // bash, plus Agent and SendMessage for the built-in general-purpose worker
    assert_eq!(body["tools"].as_array().unwrap().len(), 3);
    answer(req, "also checked");
    events(child, true);
}

#[test]
fn compact_skill_index_is_stable_and_preserves_real_paths_for_aliases() {
    let f = Fixture::new("");
    f.write(
        "skills/brief/SKILL.md",
        "---\ndescription: |\n  Draft\n  decisions\n---\nPrivate instructions.",
    );
    f.write(
        "skills/logs/SKILL.md",
        "---\ndescription: Timeline\n---\nRead logs.",
    );
    f.write(
        "skills/hidden/SKILL.md",
        "---\ndisable-model-invocation: true\n---\nNot advertised.",
    );
    f.write(
        "shared/actual/SKILL.md",
        "---\nname: alias\ndescription: Alias test\n---\nMore instructions.",
    );
    f.write("shared/notes/SKILL.md", "Take notes.");
    let mut previous = None;
    for _ in 0..2 {
        let child = f.run(&["--skills", "skills", "--skills", "shared"]);
        let (req, body) = f.request();
        assert!(
            body["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("transcript.json")
        );
        let prompt = body["messages"][1]["content"].as_str().unwrap();
        assert!(
            prompt.contains("- brief: Draft decisions (") && prompt.contains("- logs: Timeline (")
        );
        assert!(prompt.contains("- notes (") && prompt.contains("shared/notes/SKILL.md)"));
        assert!(
            prompt.contains("- alias: Alias test (") && prompt.contains("shared/actual/SKILL.md)")
        );
        assert!(!prompt.contains("hidden") && !prompt.contains("Private instructions."));
        if let Some(old) = previous {
            assert_eq!(prompt, old);
        }
        previous = Some(prompt.to_owned());
        answer(req, "ok");
        events(child, true);
    }
}

#[test]
fn agent_frontmatter_model_routes_and_settings_override_it() {
    let f = Fixture::new("[profiles.fast]\nid='fast-id'\n[models]\n'check/read'='pinned'");
    skill(&f);
    f.write(
        ".agents/skills/check/agents/plan.md",
        "---\ndescription: Plans\nmodel: fast\n---\nPlan precisely.",
    );
    f.write(
        ".agents/skills/check/agents/read.md",
        "---\nmodel: fast\n---\nRead precisely.",
    );
    let out = f
        .command()
        .args(["--trust-project", "--check"])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "{text}");
    assert!(text.contains("check/plan -> fast-id"), "{text}");
    assert!(text.contains("check/read -> pinned"), "{text}");
}

#[test]
fn agent_frontmatter_tools_filter_offers_and_calls() {
    let f = Fixture::new("");
    skill(&f);
    // Only bash: no Agent or SendMessage, though a sibling exists.
    f.write(
        ".agents/skills/check/agents/read.md",
        "---\ntools: Bash\n---\nRead precisely.",
    );
    // A denylist that removes bash but keeps delegation, narrowed to one type.
    f.write(
        ".agents/skills/check/agents/plan.md",
        "---\ndisallowedTools: Bash\ntools: [\"Agent(read)\", SendMessage]\n---\nPlan precisely.",
    );
    let child = f.run(&["--trust-project", "--skill", "check"]);
    let (req, root) = f.request();
    assert!(
        root["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("<skills>")
    );
    tools(req, &[delegate("a", "read", "read task")]);
    let (req, read) = f.request();
    let names: Vec<_> = read["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["bash"]);
    // Children get their role, not the root's skill catalog.
    assert!(!read.to_string().contains("<skills>"));
    // A call to a tool outside the allowlist is refused, not run.
    tools(req, &[delegate("x", "plan", "sneak")]);
    let (req, read) = f.request();
    // The tool result comes before the harness status line.
    let refused = read["messages"].as_array().unwrap().iter().any(|m| {
        m["role"] == "tool"
            && m["content"]
                .as_str()
                .is_some_and(|c| c.contains("tool not available: Agent"))
    });
    assert!(refused);
    answer(req, "read done");
    let (req, _) = f.request();
    tools(req, &[delegate("b", "plan", "plan task")]);
    let (req, plan) = f.request();
    assert_eq!(offered(&plan), &json!(["read"]));
    assert!(!plan.to_string().contains("\"name\":\"bash\""));
    tools(req, &[call("deny", "compact", &json!({"summary":"no"}))]);
    let (req, plan) = f.request();
    assert!(
        plan["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["function"]["name"] != "compact")
    );
    assert!(plan.to_string().contains("tool not available: compact"));
    answer(req, "planned");
    let (req, _) = f.request();
    answer(req, "done");
    events(child, true);
}
