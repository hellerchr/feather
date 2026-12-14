//! A goal is a single bounded run. Only an explicit user command starts work.
use crate::{message::Message, store::Mode};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Paused,
    Complete,
    Blocked,
}
impl State {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Paused => "paused",
            Self::Complete => "complete",
            Self::Blocked => "blocked",
        }
    }
}
#[derive(Deserialize, Serialize)]
pub struct Goal {
    pub objective: String,
    pub state: State,
}
#[derive(Deserialize)]
pub struct Finish {
    pub status: State,
    pub summary: String,
}
fn path(mode: &Mode) -> Result<PathBuf> {
    Ok(mode
        .transcript()
        .context("missing session path")?
        .with_file_name("goal.json"))
}
impl Goal {
    pub fn load(mode: &Mode) -> Result<Option<Self>> {
        let file = path(mode)?;
        if !file.try_exists()? {
            return Ok(None);
        }
        Ok(Some(serde_json::from_reader(
            File::open(file)?.take(65536),
        )?))
    }
    pub fn clear(mode: &Mode) -> Result<()> {
        let file = path(mode)?;
        if file.try_exists()? {
            let lock = File::open(file.parent().unwrap())?;
            lock.try_lock().context("session is already in use")?;
            std::fs::remove_file(file)?;
        }
        Ok(())
    }
    // The normal session lock is held for these writes. If interrupted, the
    // durable state is already paused and no background job is left to resume.
    pub fn save(dir: &Path, objective: &str, state: State) -> Result<()> {
        let file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(
            file.as_file(),
            &Self {
                objective: objective.to_owned(),
                state,
            },
        )?;
        file.persist(dir.join("goal.json"))?;
        Ok(())
    }
    pub fn tool() -> Value {
        json!({"type":"function","function":{
            "name":"finish_goal","description":"End goal mode. Call alone. Report the verified result or the concrete blocker and what is needed next. The user sees the summary.",
            "parameters":{"type":"object","additionalProperties":false,"required":["status","summary"],"properties":{
                "status":{"type":"string","enum":["complete","blocked"]},"summary":{"type":"string"}
            }}
        }})
    }
    pub fn finish(reply: &Message) -> Result<Option<Finish>> {
        let [call] = reply.tool_calls.as_slice() else {
            return Ok(None);
        };
        if call.function.name != "finish_goal" {
            return Ok(None);
        }
        let finish: Finish = serde_json::from_str(&call.function.arguments)?;
        ensure!(
            !matches!(finish.status, State::Paused) && !finish.summary.trim().is_empty(),
            "finish_goal requires complete or blocked and a summary"
        );
        Ok(Some(finish))
    }
}
