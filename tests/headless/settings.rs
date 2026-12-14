use super::*;

fn routes(cmd: &mut Command) -> String {
    let out = cmd.arg("--check").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn scoped_settings_and_cli_precedence() {
    let f = Fixture::new("");
    f.write(
        "state/settings.json",
        r#"{"defaultModel":"global", "skills":["skills"], "models":{"reader":"small"}}"#,
    );
    f.write("state/skills/foo/SKILL.md", "test");
    f.write("state/skills/foo/agents/reader.md", "read");
    f.write(
        ".feather/settings.json",
        r#"{"model":"project", "agents":"agents", "models":{"writer":"other"}}"#,
    );
    f.write(".feather/agents/writer.md", "write");
    f.write(".git/HEAD", "ref: refs/heads/main");
    f.write("sub/readme", "hello");
    assert_eq!(
        routes(&mut f.unconfigured()),
        "root -> global\nfoo/reader -> small\ngeneral-purpose -> global\n"
    );
    let project = || {
        let mut cmd = f.unconfigured();
        cmd.current_dir(f.dir.path().join("sub"))
            .arg("--trust-project");
        cmd
    };
    assert_eq!(
        routes(&mut project()),
        "root -> project\nfoo/reader -> small\ngeneral-purpose -> project\nwriter -> other\n"
    );
    f.write(
        ".feather/settings.local.json",
        r#"{"model":"local", "models":{"writer":"fast"}}"#,
    );
    assert_eq!(
        routes(&mut project()),
        "root -> local\nfoo/reader -> small\ngeneral-purpose -> local\nwriter -> fast\n"
    );
    assert!(routes(project().env("OPENAI_MODEL", "openai")).starts_with("root -> openai\n"));
    assert!(
        routes(
            project()
                .env("FEATHER_MODEL", "custom")
                .env("OPENAI_MODEL", "openai")
        )
        .starts_with("root -> custom\n")
    );
    assert!(
        routes(
            project()
                .env("FEATHER_MODEL", "custom")
                .args(["--model", "cli"])
        )
        .starts_with("root -> cli\n")
    );
    f.write("only.json", r#"{"model":"explicit"}"#);
    assert_eq!(
        routes(project().env("FEATHER_CONFIG", "../only.json")),
        "root -> explicit\ngeneral-purpose -> explicit\nwriter -> explicit\n"
    );
    assert_eq!(
        routes(f.command().env("FEATHER_CONFIG", "missing.json")),
        "root -> primary\ngeneral-purpose -> primary\n"
    );
}

#[test]
fn env_only_auth_model_limits_and_redaction() {
    let f = Fixture::new("");
    let child = f
        .unconfigured()
        .env("OPENAI_MODEL", "primary")
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", f.server.server_addr()),
        )
        .env("OPENAI_API_KEY", "test-only")
        .env("FEATHER_MAX_COMPLETION_TOKENS", "512")
        .env("FEATHER_REASONING_EFFORT", "low")
        .args(["--json", "-p", "test"])
        .spawn()
        .unwrap();
    let (req, body) = f.request();
    assert_eq!(body["max_completion_tokens"], 512);
    assert_eq!(body["reasoning_effort"], "low");
    assert!(!body.to_string().contains("test-only"));
    answer(req, "ok");
    assert!(!format!("{:?}", events(child, true)).contains("test-only"));
}

#[test]
fn explicit_endpoint_without_key_never_inherits_default_key() {
    let f = Fixture::new("");
    f.write("state/settings.json",&json!({"model":{"id":"small","baseUrl":format!("http://{}/other/v1", f.server.server_addr()),"maxCompletionTokens":120,"reasoningEffort":"low"},"limits":{"maxRequests":1}}).to_string());
    f.write(
        "state/mcp.json",
        r#"{"mcpServers":{"notes":{"command":"never-invoked"}}}"#,
    );
    let child = f
        .unconfigured()
        .env("OPENAI_API_KEY", "do-not-forward")
        .env("FEATHER_API_KEY", "also-private")
        .args(["--no-shell", "--json", "-p", "test"])
        .spawn()
        .unwrap();
    let (req, body) = f.request();
    assert_eq!(body["max_completion_tokens"], 120);
    assert_eq!(body["reasoning_effort"], "low");
    assert_eq!(body["tools"][0]["function"]["name"], "codemode");
    answer(req, "ok");
    events(child, true);
}

#[test]
fn json_named_key_and_environment_override_default_connection() {
    let f = Fixture::new("");
    f.write("settings.json",&json!({"model":{"id":"primary","baseUrl":format!("http://{}/v1",f.server.server_addr()),"apiKeyEnv":"TEST_MODEL_KEY"}}).to_string());
    let child = f
        .unconfigured()
        .env("OPENAI_API_KEY", "unrelated")
        .args(["--config", "settings.json", "--json", "-p", "test"])
        .spawn()
        .unwrap();
    let (req, _) = f.request();
    answer(req, "ok");
    events(child, true);
    let child = f
        .unconfigured()
        .env("FEATHER_MODEL", "quick")
        .env(
            "FEATHER_BASE_URL",
            format!("http://{}/v1", f.server.server_addr()),
        )
        .env("FEATHER_API_KEY", "test-only")
        .env("OPENAI_API_KEY", "unrelated")
        .args(["--json", "-p", "test"])
        .spawn()
        .unwrap();
    let (req, _) = f.request();
    answer(req, "ok");
    events(child, true);
}

#[test]
fn full_id_and_short_name_choose_same_endpoint_and_effort() {
    let f = Fixture::new("");
    let host = f.server.server_addr();
    f.write(
        "state/settings.json",
        &json!({"model":"primary","profiles":{
            "local":{"id":"small","baseUrl":format!("http://{host}/other/v1"),"chatTemplate":true}
        }})
        .to_string(),
    );
    for id in ["local", "small"] {
        let child = f
            .unconfigured()
            .args([
                "--model",
                id,
                "--effort",
                "medium",
                "--no-session",
                "--no-shell",
                "--json",
                "-p",
                "test",
            ])
            .spawn()
            .unwrap();
        let (req, body) = f.request();
        assert_eq!(body["model"], "small");
        assert_eq!(body["chat_template_kwargs"]["reasoning_effort"], "medium");
        answer(req, "ok");
        events(child, true);
    }
    let out = f
        .unconfigured()
        .args(["--effort", "invalid", "--check"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn shared_and_project_skills_follow_instruction_scope_and_shadow_whole_roles() {
    let f = Fixture::new("");
    f.write("state/settings.json", &format!(r#"{{"model":{{"id":"primary","apiKeyEnv":"TEST_MODEL_KEY","baseUrl":"http://{}/v1"}}}}"#,f.server.server_addr()));
    f.write("state/AGENTS.md", "user guidance");
    f.write(
        ".agents/skills/common/SKILL.md",
        "---\ndescription: Shared skill\n---\nShared body.",
    );
    f.write(
        "state/skills/check/SKILL.md",
        "---\ndescription: Personal skill\n---\nPrivate body.",
    );
    f.write("state/skills/check/agents/old.md", "Stale role");
    f.write("repo/.git/HEAD", "ref: refs/heads/main");
    f.write("repo/AGENTS.md", "root guidance");
    f.write("repo/CLAUDE.md", "ignored guidance");
    f.write("repo/lib/CLAUDE.md", "library guidance");
    f.write("repo/lib/src/AGENTS.md", "local guidance");
    f.write(
        "repo/lib/.agents/skills/check/SKILL.md",
        "---\ndescription: Replacement\n---\nReplacement body.",
    );
    f.write("repo/lib/.agents/skills/check/agents/new.md", "Fresh role");
    f.write(
        "repo/lib/src/.feather/skills/optin/SKILL.md",
        "---\ndisable-model-invocation: yes\ndescription: Hidden skill\n---\nExplicit only.",
    );
    let run = |args: &[&str]| {
        f.unconfigured()
            .current_dir(f.dir.path().join("repo/lib/src"))
            .args(["--json", "-p", "task"])
            .args(args)
            .spawn()
            .unwrap()
    };
    let child = run(&[]);
    let (req, body) = f.request();
    let system = body["messages"][1]["content"].as_str().unwrap();
    assert!(system.contains("user guidance") && !system.contains("root guidance"));
    assert!(
        system.contains("Personal skill")
            && system.contains("Shared skill")
            && !system.contains("Shared body")
    );
    assert_eq!(offered(&body), &json!(["check/old", "general-purpose"]));
    answer(req, "ok");
    events(child, true);
    let child = run(&["--trust-project"]);
    let (req, body) = f.request();
    let system = body["messages"][1]["content"].as_str().unwrap();
    let pos = [
        "user guidance",
        "root guidance",
        "library guidance",
        "local guidance",
    ]
    .map(|s| system.find(s).unwrap());
    assert!(pos.windows(2).all(|p| p[0] < p[1]));
    for omitted in [
        "ignored guidance",
        "Hidden skill",
        "Personal skill",
        "Replacement body",
    ] {
        assert!(!system.contains(omitted));
    }
    assert!(system.contains("Replacement"));
    assert_eq!(offered(&body), &json!(["check/new", "general-purpose"]));
    answer(req, "ok");
    events(child, true);
    let child = run(&["--trust-project", "--skill", "optin"]);
    let (req, body) = f.request();
    assert!(
        body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Explicit only.")
    );
    answer(req, "ok");
    events(child, true);
}

#[test]
fn user_and_project_agents_are_discovered_and_project_shadows_user() {
    let f = Fixture::new("");
    f.write("state/settings.json", r#"{"model":"m"}"#);
    f.write(".agents/agents/shared.md", "Shared role");
    f.write("state/agents/mine.md", "Personal role");
    f.write("repo/.git/HEAD", "ref: refs/heads/main");
    f.write("repo/.feather/agents/mine.md", "Project role");
    f.write("repo/sub/.agents/agents/local.md", "Local role");
    let run = |args: &[&str]| {
        let mut cmd = f.unconfigured();
        cmd.current_dir(f.dir.path().join("repo/sub")).args(args);
        routes(&mut cmd)
    };
    assert_eq!(
        run(&[]),
        "root -> m\ngeneral-purpose -> m\nmine -> m\nshared -> m\n"
    );
    assert_eq!(
        run(&["--trust-project"]),
        "root -> m\ngeneral-purpose -> m\nlocal -> m\nmine -> m\nshared -> m\n"
    );
}
