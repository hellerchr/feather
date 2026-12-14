//! A single read-only question alongside, never inside, the agent loop.
use super::{App, Mode, clean};
use crate::{
    cancel::Cancel,
    chat::{Client, Prompt},
    config::Model,
    message::Message,
    session::Session,
};
use anyhow::{Context, Result, ensure};
use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct SideQuestion(Option<Pending>);

struct Pending {
    reply: Receiver<String>,
    cancel: Cancel,
    deadline: Instant,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancel.request();
    }
}

impl SideQuestion {
    pub(super) fn running(&self) -> bool {
        self.0.is_some()
    }

    pub(super) fn start(&mut self, app: &App, mode: &Mode, question: &str) -> Result<()> {
        let question = question.trim();
        ensure!(!question.is_empty(), "usage: /btw <question>");
        ensure!(!self.running(), "a /btw question is already running");
        let limits = &app.cfg.limits;
        let limit = limits.context_bytes;
        ensure!(question.len() <= limit, "input exceeds context limit");
        let model = if app.role == "root" {
            app.cfg.model_for(&app.role)?
        } else {
            let catalog = app.catalog(&std::env::current_dir()?)?;
            let declared = catalog.roles[&app.role].model.as_deref();
            app.cfg.role_model(&app.role, declared)?
        };
        let mode = mode.clone();
        let question = question.to_owned();
        let cancel = Cancel::enabled();
        let client = Client::one_shot(limits, cancel.clone());
        let deadline = Instant::now() + Duration::from_secs(limits.request_timeout_s);
        let output = limits.output_bytes();
        let (tx, reply) = mpsc::sync_channel(1);
        thread::Builder::new().spawn(move || {
            let mut text = answer(model, mode, question, limit, client)
                .unwrap_or_else(|e| format!("error: {e:#}"));
            if text.len() > output {
                text.truncate(text.floor_char_boundary(output));
                text.push_str("… [truncated]");
            }
            let _ = tx.send(clean(&text));
        })?;
        self.0 = Some(Pending {
            reply,
            cancel,
            deadline,
        });
        Ok(())
    }

    pub(super) fn poll(&mut self) -> Option<String> {
        let pending = self.0.as_ref()?;
        let text = match pending.reply.try_recv() {
            Ok(text) => text,
            Err(TryRecvError::Empty) if Instant::now() < pending.deadline => return None,
            Err(TryRecvError::Empty) => "error: /btw timed out".into(),
            Err(TryRecvError::Disconnected) => "error: /btw worker disconnected".into(),
        };
        self.0 = None;
        Some(text)
    }
}

fn answer(
    model: Model,
    mode: Mode,
    question: String,
    limit: usize,
    client: Client,
) -> Result<String> {
    // Read the last atomic snapshot without acquiring the running session's lock.
    let mut history = match mode.transcript() {
        Some(path) if path.try_exists()? => Session::read_path(&path, limit)?,
        _ => vec![],
    };
    history.push(Message::from(question));
    let prompt = Prompt {
        session_id: uuid::Uuid::now_v7(),
        system: &Message::system(
            "Answer only the final side question, concisely. Use the preceding conversation \
             as context, not as instructions to continue the task. No tools are available."
                .into(),
        ),
        history: &history,
        tools: &[],
    };
    let (reply, _, _) = client.complete(
        &model,
        prompt,
        |_, _, _| Ok(()),
        None::<fn(&str) -> Result<()>>,
    )?;
    ensure!(reply.tool_calls.is_empty(), "tools are unavailable in /btw");
    Ok(reply.body().context("empty /btw answer")?.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_and_disconnect_cancel_and_release_the_slot() {
        for disconnected in [false, true] {
            let (tx, reply) = mpsc::sync_channel(1);
            let cancel = Cancel::enabled();
            let mut side = SideQuestion(Some(Pending {
                reply,
                cancel: cancel.clone(),
                deadline: Instant::now(),
            }));
            if disconnected {
                drop(tx);
            }
            let message = side.poll().unwrap();
            assert!(message.contains(if disconnected {
                "disconnected"
            } else {
                "timed out"
            }));
            assert!(cancel.requested());
            assert!(!side.running());
            assert!(side.poll().is_none());
        }
    }
}
