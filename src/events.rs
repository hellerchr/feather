use crate::{acp, cancel::Cancel, journal::now};
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    fs::File,
    io::{self, Write},
    sync::Mutex,
};

// One serialized stream across all agents; a consumer may disconnect without
// interrupting the job. A disk write error, in contrast, must not go unnoticed.
pub enum Output {
    Plain,
    Json,
    Acp(acp::Turn),
    Tui(crate::tui::Turn),
}

pub struct Events {
    session_id: String,
    run_id: String,
    pub output: Output,
    pub stream: bool,
    state: Mutex<(u64, Option<File>)>,
}

impl Events {
    pub fn new(
        session_id: String,
        run_id: String,
        output: Output,
        stream: bool,
        file: Option<File>,
    ) -> Self {
        Self {
            session_id,
            run_id,
            output,
            stream,
            state: Mutex::new((0, file)),
        }
    }

    pub fn delta(&self, turn: usize, text: &str) -> Result<()> {
        match &self.output {
            Output::Acp(acp) => acp.delta(text),
            Output::Tui(turn) => turn.delta(text),
            Output::Json => {
                self.emit(serde_json::json!({"type":"text_delta","id":0,"turn":turn,"text":text}))
            }
            Output::Plain => {
                let mut out = io::stdout().lock();
                out.write_all(text.as_bytes())?;
                out.flush()?;
                Ok(())
            }
        }
    }

    pub fn cancel(&self) -> Cancel {
        match &self.output {
            Output::Acp(turn) => turn.cancel.clone(),
            Output::Tui(turn) => turn.cancel.clone(),
            _ => Cancel::default(),
        }
    }

    /// Messages the person sent into the running turn (TUI Ctrl+Enter).
    pub fn steer(&self) -> Vec<crate::message::Message> {
        match &self.output {
            Output::Tui(turn) => turn.steer(),
            _ => vec![],
        }
    }

    /// The root agent waits for background agents; the TUI delivers messages at once.
    pub fn set_idle(&self, idle: bool) {
        if let Output::Tui(turn) = &self.output {
            turn.idle.store(idle, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub fn can_ask(&self) -> bool {
        matches!(self.output, Output::Tui(_))
    }

    pub fn ask(&self, questions: &[crate::ask::Question]) -> Result<Vec<String>> {
        match &self.output {
            Output::Tui(turn) => turn.ask(questions),
            _ => anyhow::bail!("no person to ask in this mode"),
        }
    }

    pub fn approve(&self, agent: usize, call: &str, command: &str) -> Result<()> {
        self.request(
            agent,
            call,
            "Run Bash command",
            || serde_json::json!({"command":command}),
            None,
        )
    }

    pub fn approve_mcp(
        &self,
        agent: usize,
        call: &str,
        tool: &str,
        args: &Value,
        deadline: std::time::Instant,
    ) -> Result<()> {
        self.request(agent, call, tool, || args.clone(), Some(deadline))
    }

    /// Only an ACP client approves tool calls; other modes allow them.
    fn request(
        &self,
        agent: usize,
        call: &str,
        title: &str,
        input: impl FnOnce() -> Value,
        deadline: Option<std::time::Instant>,
    ) -> Result<()> {
        match &self.output {
            Output::Acp(turn) => turn.approve(&self.run_id, agent, call, title, input(), deadline),
            _ => Ok(()),
        }
    }

    pub fn emit(&self, event: Value) -> Result<()> {
        self.emit_inner(event, None)
    }

    // Raw terminal detail is not part of the JSONL or ACP event contract.
    pub fn tool_event(&self, event: Value, text: &str) -> Result<()> {
        self.emit_inner(event, Some(text))
    }
    fn emit_inner(&self, mut event: Value, detail: Option<&str>) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        state.0 += 1;
        event["seq"] = state.0.into();
        event["ts_ms"] = now().into();
        event["session_id"] = self.session_id.as_str().into();
        event["run_id"] = self.run_id.as_str().into();
        let json = matches!(self.output, Output::Json);
        let mut logged = Ok(());
        if json || state.1.is_some() {
            let mut line = serde_json::to_vec(&event)?;
            line.push(b'\n');
            if let Some(file) = &mut state.1 {
                logged = file.write_all(&line).context("writing session event log");
            }
            if json {
                let _ = io::stdout().lock().write_all(&line);
            }
        }
        // Show the event even when the log write failed (a full disk), so the screen
        // never keeps an agent or turn running that has ended; then report the failure.
        match &self.output {
            Output::Acp(turn) => turn.update(&event, self.stream),
            Output::Tui(turn) => turn.update(&event, self.stream, detail),
            _ => Ok(()),
        }?;
        logged
    }
}
