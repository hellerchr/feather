//! Stable Agent Client Protocol v1, newline-delimited JSON-RPC over stdio.
//! One reader stays available for cancellations and permission responses while
//! prompt workers use the same runner, limits, and on-disk sessions as the CLI.
use crate::{
    App, Outcome,
    cancel::Cancel,
    events::Output,
    message::{Message, Role},
    store::{self, Mode},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
};
use uuid::Uuid;

fn send(message: &Value) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, message)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}
fn reply(id: &Value, result: &Value) -> Result<()> {
    send(&json!({"jsonrpc":"2.0","id":id,"result":result}))
}
fn error(id: &Value, code: i32, message: &str) -> Result<()> {
    send(&json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}))
}
fn notify(id: Uuid, update: &Value) -> Result<()> {
    send(
        &json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":id.to_string(),"update":update}}),
    )
}
fn text(id: Uuid, kind: &str, content: &str) -> Result<()> {
    notify(
        id,
        &json!({"sessionUpdate":kind,"content":{"type":"text","text":content}}),
    )
}

// Client request IDs and our permission request IDs have separate namespaces.
type Permissions = Arc<Mutex<HashMap<String, mpsc::Sender<bool>>>>;

pub struct Turn {
    session: Uuid,
    pub cancel: Cancel,
    permissions: Permissions,
}

impl Turn {
    pub fn approve(
        &self,
        run: &str,
        agent: usize,
        call: &str,
        title: &str,
        input: Value,
        deadline: Option<std::time::Instant>,
    ) -> Result<()> {
        self.cancel.check()?;
        let preview = if title == "Run Bash command" {
            input["command"].as_str().unwrap_or_default().to_owned()
        } else {
            input.to_string()
        };
        let id = Uuid::now_v7().to_string();
        let (tx, rx) = mpsc::channel();
        self.permissions.lock().unwrap().insert(id.clone(), tx);
        let request = json!({"jsonrpc":"2.0","id":id,"method":"session/request_permission","params":{
            "sessionId":self.session.to_string(),
            "toolCall":{"toolCallId":format!("{run}:{agent}:{call}"),"kind":"execute",
                "title":title,"rawInput":input,
                "content":[{"type":"content","content":{"type":"text","text":preview}}]},
            "options":[{"optionId":"allow","kind":"allow_once","name":"Run once"},
                       {"optionId":"deny","kind":"reject_once","name":"Reject"}]
        }});
        let decision = send(&request).and_then(|()| self.cancel.wait(&rx, deadline));
        self.permissions.lock().unwrap().remove(&id);
        ensure!(decision?, "{title} not approved by client");
        Ok(())
    }

    pub fn delta(&self, chunk: &str) -> Result<()> {
        self.cancel.check()?;
        text(self.session, "agent_message_chunk", chunk)
    }

    pub fn update(&self, event: &Value, stream: bool) -> Result<()> {
        let id = self.session;
        let call_id = || {
            format!(
                "{}:{}:{}",
                event["run_id"].as_str().unwrap_or_default(),
                event["id"],
                event["call_id"].as_str().unwrap_or_default()
            )
        };
        match event["type"].as_str() {
            Some("tool_start") => {
                let name = event["name"].as_str().unwrap_or("tool");
                let title = event["description"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .unwrap_or(name);
                notify(
                    id,
                    &json!({"sessionUpdate":"tool_call","toolCallId":call_id(),"title":title,
                    "kind":if name=="bash" {"execute"} else {"other"}, "status":"in_progress"}),
                )
            }
            Some("tool_end") => {
                let success = event["ok"] == true
                    && (event["shell"].is_null() || event["shell"]["exit_code"] == 0);
                notify(
                    id,
                    &json!({"sessionUpdate":"tool_call_update","toolCallId":call_id(),
                    "status":if success {"completed"} else {"failed"}}),
                )
            }
            // Main agent only: subagents have their own, smaller contexts.
            Some("model_end") if event["ok"] == true && event["id"] == 0 => {
                match (
                    event["usage"]["prompt_tokens"].as_u64(),
                    event["context_window"].as_u64(),
                ) {
                    (Some(used), Some(size)) => notify(
                        id,
                        &json!({"sessionUpdate":"usage_update","used":used,"size":size}),
                    ),
                    _ => Ok(()),
                }
            }
            Some("result") if !stream && event["status"] == "done" => text(
                id,
                "agent_message_chunk",
                event["summary"].as_str().unwrap_or_default(),
            ),
            _ => Ok(()),
        }
    }
}

fn parse_prompt(blocks: &Value, limit: usize) -> Result<String> {
    let mut task = String::new();
    for block in blocks.as_array().context("expected a prompt array")? {
        let part = match block["type"].as_str() {
            Some("text") => block["text"].as_str().context("missing prompt text")?,
            // A link is a reference, never an instruction to fetch a URI.
            Some("resource_link") => block["uri"].as_str().context("missing resource URI")?,
            _ => bail!("only text and resource_link blocks are supported"),
        };
        if !task.is_empty() {
            task.push('\n');
        }
        ensure!(
            task.len() + part.len() <= limit,
            "prompt exceeds context limit"
        );
        task.push_str(part);
    }
    ensure!(!task.trim().is_empty(), "empty prompt");
    Ok(task)
}

fn session_id(params: &Value) -> Result<Uuid> {
    Ok(Uuid::parse_str(
        params["sessionId"].as_str().context("missing sessionId")?,
    )?)
}

struct Workspace {
    app: Arc<App>,
    cwd: PathBuf,
    active: Arc<Mutex<Option<Cancel>>>,
}

impl Workspace {
    fn cancel(&self) {
        if let Some(cancel) = self.active.lock().unwrap().as_ref() {
            cancel.request();
        }
    }
}

fn workspace(params: &Value) -> Result<PathBuf> {
    let dir = Path::new(params["cwd"].as_str().context("missing cwd")?);
    ensure!(
        dir.is_absolute() && dir.is_dir(),
        "cwd must be an absolute directory"
    );
    for field in ["mcpServers", "additionalDirectories"] {
        ensure!(
            params[field].is_null() || params[field].as_array().is_some_and(Vec::is_empty),
            "{field} not supported"
        );
    }
    ensure!(
        params["systemPrompt"].is_null(),
        "systemPrompt overrides not supported"
    );
    Ok(dir.canonicalize()?)
}

// Replay the retained conversation, not private reasoning or the runner's turn notes.
fn replay(id: Uuid, items: &[Message]) -> Result<()> {
    let mut after_tool = false;
    for msg in items {
        if let Some(body) = msg.body().filter(|v| !v.is_empty()) {
            match msg.role {
                Role::User if !after_tool => text(id, "user_message_chunk", body)?,
                Role::Assistant => text(id, "agent_message_chunk", body)?,
                _ => (),
            }
        }
        after_tool = msg.role == Role::Tool;
    }
    Ok(())
}

fn finish(id: &Value, result: Result<Outcome>, cancelled: bool) -> Result<()> {
    let reason = match result {
        _ if cancelled => "cancelled",
        Ok(out) if out.status == "done" => "end_turn",
        Ok(out)
            if out.summary.contains("reached max_turns=")
                || out.summary.contains("reached max_requests=") =>
        {
            "max_turn_requests"
        }
        Ok(out) => return error(id, -32603, &out.summary),
        Err(e) => return error(id, -32603, &format!("{e:#}")),
    };
    reply(id, &json!({"stopReason":reason}))
}

struct Connection<'a> {
    load: &'a dyn Fn(&Path) -> Result<App>,
    initialized: bool,
    sessions: HashMap<Uuid, Workspace>,
    permissions: Permissions,
}

impl<'a> Connection<'a> {
    fn start_session(&mut self, method: &str, params: &Value) -> Result<Value> {
        let cwd = workspace(params)?;
        let app = Arc::new((self.load)(&cwd)?);
        app.catalog(&cwd)?;
        let new = method == "session/new";
        let id = if new {
            Uuid::now_v7()
        } else {
            let id = session_id(params)?;
            ensure!(!self.sessions.contains_key(&id), "session already open");
            let saved = store::load(id, &cwd, app.cfg.limits.context_bytes)?;
            if method == "session/load" {
                replay(id, saved.items())?;
            }
            id
        };
        let active = Arc::default();
        self.sessions.insert(id, Workspace { app, cwd, active });
        Ok(if new {
            json!({"sessionId":id.to_string()})
        } else {
            json!({})
        })
    }

    fn prompt<'s>(&self, scope: &'s thread::Scope<'s, '_>, id: Value, params: &Value) -> Result<()>
    where
        'a: 's,
    {
        let sid = session_id(params)?;
        let session = self.sessions.get(&sid).context("unknown session")?;
        let task = parse_prompt(&params["prompt"], session.app.cfg.limits.context_bytes)?;
        let cancel = Cancel::enabled();
        let mut current = session.active.lock().unwrap();
        ensure!(
            current.is_none(),
            "a prompt is already running in this session"
        );
        let turn = Turn {
            session: sid,
            cancel: cancel.clone(),
            permissions: self.permissions.clone(),
        };
        let app = session.app.clone();
        let cwd = session.cwd.clone();
        let active = session.active.clone();
        thread::Builder::new().spawn_scoped(scope, move || {
            let result = app.run(&cwd, Mode::Managed(sid), task, Output::Acp(turn));
            let mut slot = active.lock().unwrap();
            let cancelled = slot.take().is_some_and(|c| c.requested());
            if let Err(e) = finish(&id, result, cancelled) {
                eprintln!("ACP response: {e}");
            }
        })?;
        *current = Some(cancel);
        Ok(())
    }

    /// A client's answer to one of our permission requests.
    fn resolve_permission(&self, response: &Value) {
        if let Some(key) = response["id"].as_str()
            && let Some(tx) = self.permissions.lock().unwrap().remove(key)
        {
            let outcome = &response["result"]["outcome"];
            let _ = tx.send(
                response.get("error").is_none()
                    && outcome["outcome"] == "selected"
                    && outcome["optionId"] == "allow",
            );
        }
    }

    fn dispatch<'s>(&mut self, scope: &'s thread::Scope<'s, '_>, request: &Value) -> Result<()>
    where
        'a: 's,
    {
        let id = &request["id"];
        if request["jsonrpc"] != "2.0" || !(id.is_null() || id.is_string() || id.is_number()) {
            return error(&Value::Null, -32600, "invalid JSON-RPC request");
        }
        let Some(method) = request["method"].as_str() else {
            self.resolve_permission(request);
            return Ok(());
        };
        let params = &request["params"];
        if request.get("id").is_none() {
            if method == "session/cancel"
                && let Ok(sid) = session_id(params)
                && let Some(session) = self.sessions.get(&sid)
            {
                session.cancel();
            }
            return Ok(());
        }
        if !self.initialized && method != "initialize" {
            return error(id, -32600, "initialize first");
        }
        let result = match method {
            "initialize" => {
                if !params["protocolVersion"].is_u64() {
                    return error(id, -32602, "missing protocolVersion");
                }
                self.initialized = true;
                Ok(
                    json!({"protocolVersion":1,"agentInfo":{"name":"feather","version":env!("CARGO_PKG_VERSION")},
                    "agentCapabilities":{"loadSession":true,"sessionCapabilities":{"resume":{}}},"authMethods":[]}),
                )
            }
            "session/new" | "session/load" | "session/resume" => self.start_session(method, params),
            "session/prompt" => match self.prompt(scope, id.clone(), params) {
                Ok(()) => return Ok(()),
                Err(e) => Err(e),
            },
            _ => return error(id, -32601, "method not found"),
        };
        match result {
            Ok(value) => reply(id, &value),
            Err(e) => error(id, -32602, &format!("{e:#}")),
        }
    }
}

impl Drop for Connection<'_> {
    fn drop(&mut self) {
        for session in self.sessions.values() {
            session.cancel();
        }
    }
}

pub fn serve(load: &dyn Fn(&Path) -> Result<App>) -> Result<()> {
    const MAX_LINE: u64 = 32 * 1024 * 1024;
    thread::scope(|scope| {
        let mut server = Connection {
            load,
            initialized: false,
            sessions: HashMap::new(),
            permissions: Arc::default(),
        };
        let mut input = io::stdin().lock();
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = input
                .by_ref()
                .take(MAX_LINE + 1)
                .read_until(b'\n', &mut line)?;
            if n == 0 {
                return Ok(());
            }
            if n as u64 > MAX_LINE {
                if !line.ends_with(b"\n") {
                    input.skip_until(b'\n')?;
                }
                error(&Value::Null, -32600, "message too large")?;
                continue;
            }
            match serde_json::from_slice(&line) {
                Ok(request) => server.dispatch(scope, &request)?,
                Err(_) => error(&Value::Null, -32700, "parse error")?,
            }
        }
    })
}
