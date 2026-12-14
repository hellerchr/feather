use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    process::{Child, Command, Stdio},
    time::Duration,
};
use tempfile::TempDir;
use tiny_http::{Request, Response, Server};

struct Fixture {
    dir: TempDir,
    server: Server,
}

impl Fixture {
    fn new(config: &str) -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let addr = server.server_addr();
        fs::write(
            dir.path().join("agent.toml"),
            format!(
                r#"model = {{ id = "primary", base_url = "http://{addr}/v1", api_key_env = "TEST_MODEL_KEY" }}
{config}"#,config=config.replace("$addr", &addr.to_string())
            ),
        )
        .unwrap();
        Self { dir, server }
    }

    fn write(&self, file: &str, text: &str) {
        let p = self.dir.path().join(file);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn command(&self) -> Command {
        let mut cmd = self.unconfigured();
        cmd.args(["--config", "agent.toml"]);
        cmd
    }

    fn unconfigured(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_feather"));
        cmd.current_dir(self.dir.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.dir.path())
            .env("TEST_MODEL_KEY", "test-only")
            .env("FEATHER_HOME", self.dir.path().join("state"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn run(&self, args: &[&str]) -> Child {
        self.command()
            .args(["--json", "-p", "private root task"])
            .args(args)
            .spawn()
            .unwrap()
    }

    fn request(&self) -> (Request, Value) {
        self.expect_request(false)
    }
    fn streaming(&self) -> (Request, Value) {
        self.expect_request(true)
    }
    fn expect_request(&self, stream: bool) -> (Request, Value) {
        let mut req = self
            .server
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .expect("model request");
        let body: Value = serde_json::from_reader(req.as_reader()).unwrap();
        assert_eq!(body["stream"], stream);
        assert_eq!(body.get("stream_options").is_some(), stream);
        let key = req
            .headers()
            .iter()
            .find(|h| h.field.equiv("authorization"))
            .map(|h| h.value.as_str());
        match body["model"].as_str().unwrap() {
            "primary" | "quick" | "openai/gpt-5-codex" | "gpt-4.1" | "claude-sonnet-4-6" => {
                assert_eq!(req.url(), "/v1/chat/completions");
                assert_eq!(key, Some("Bearer test-only"));
            }
            "small" => {
                assert_eq!(req.url(), "/other/v1/chat/completions");
                assert!(key.is_none());
            }
            other => panic!("wrong model: {other}"),
        }
        (req, body)
    }
}

fn respond(req: Request, message: &Value) {
    let body =
        json!({"choices":[{"message":message}],"usage":{"prompt_tokens":12,"completion_tokens":3}});
    req.respond(Response::from_string(body.to_string()))
        .unwrap();
}
fn answer(req: Request, text: &str) {
    respond(req, &json!({"role":"assistant","content":text}));
}
fn call(id: &str, name: &str, args: &Value) -> Value {
    json!({"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}})
}
fn delegate(id: &str, role: &str, task: &str) -> Value {
    call(
        id,
        "Agent",
        &json!({"description":"Review the notes","subagent_type":role,"prompt":task}),
    )
}
fn bash(id: &str, cmd: &str) -> Value {
    call(
        id,
        "bash",
        &json!({"command":cmd,"description":"Test shell"}),
    )
}
/// A subagent result: the agent's answer followed by its agentId for SendMessage.
fn agent_result(message: &Value, text: &str) -> bool {
    message["content"]
        .as_str()
        .unwrap()
        .starts_with(&format!("{text}\n\nagentId: "))
}
fn tools(req: Request, calls: &[Value]) {
    respond(
        req,
        &json!({"role":"assistant","content":null,"tool_calls":calls}),
    );
}
fn events(child: Child, success: bool) -> Vec<Value> {
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.success(), success, "{out:?}");
    let list: Vec<Value> = std::str::from_utf8(&out.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(list.first().unwrap()["type"], "session");
    let last = list.last().unwrap();
    assert_eq!(last["type"], "result");
    assert_eq!(last["status"], if success { "done" } else { "error" });
    list
}
fn offered(body: &Value) -> &Value {
    &body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["function"]["name"] == "Agent")
        .unwrap()["function"]["parameters"]["properties"]["subagent_type"]["enum"]
}
fn skill(f: &Fixture) {
    f.write(
        ".agents/skills/check/SKILL.md",
        "---\nname: check\ndescription: Check things\n---\nAsk the reader.",
    );
    f.write(
        ".agents/skills/check/agents/plan.md",
        "---\ndescription: Plans\nshell: false\n---\nPlan precisely.",
    );
    f.write(".agents/skills/check/agents/read.md", "Read precisely.");
}

fn sse(req: Request, chunks: &[Value]) {
    let mut body = chunks.iter().map(sse_chunk).collect::<String>();
    body.push_str("data: [DONE]\n\n");
    req.respond(
        Response::from_string(body).with_header(
            "Content-Type: text/event-stream"
                .parse::<tiny_http::Header>()
                .unwrap(),
        ),
    )
    .unwrap();
}

fn sse_chunk(chunk: &Value) -> String {
    format!("data: {chunk}\n\n")
}

#[path = "headless/acp.rs"]
mod acp;

#[path = "headless/agents.rs"]
mod agents;

#[path = "headless/codemode.rs"]
mod codemode;

#[path = "headless/provider.rs"]
mod provider;

#[path = "headless/recovery.rs"]
mod recovery;

#[path = "headless/session.rs"]
mod session;

#[path = "headless/settings.rs"]
mod settings;

#[path = "headless/shell.rs"]
mod shell;

#[cfg(has_shell_compact)]
#[rustfmt::skip] // rustfmt follows disabled modules even after directory removal.
#[path = "../src/shell/compact/headless.rs"]
mod shell_compact;

#[path = "headless/skills.rs"]
mod skills;

#[path = "headless/tui.rs"]
mod tui;
