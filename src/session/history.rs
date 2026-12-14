//! The on-disk conversation format. Only a batch or commit changes the live context.
//! Parallel tools share the writer, but their results replay in the order of the plan.
use super::{Session, Stamp, agents::Child, stamp, turn::Turn};
use crate::{
    journal::{self, now},
    message::{AssignmentId, Message, validate},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    sync::Mutex,
};

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Step {
    #[default]
    Batch,
    Plan,
    Child(Child),
    Finished(AssignmentId),
    Start(String),
    Result,
    // Insert the plan and ordered results here, between an edited prefix and the turn note.
    Commit(usize),
    // Results remain in history even if the whole batch cannot fit in context.
    Omitted,
}

impl Step {
    pub(super) fn batch(&self) -> bool {
        matches!(self, Self::Batch)
    }
}

#[derive(Serialize, Deserialize)]
struct Record<T> {
    ts_ms: u64,
    run_id: String,
    replace: bool,
    #[serde(default, skip_serializing_if = "Step::batch")]
    step: Step,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    delivered: Vec<AssignmentId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    edited_prefix: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prior_transcript: Option<Stamp>,
    items: T,
}

impl<T> Record<T> {
    fn new(run: &str, step: Step, items: T) -> Self {
        Self {
            ts_ms: now(),
            run_id: run.into(),
            replace: false,
            step,
            delivered: vec![],
            edited_prefix: None,
            prior_transcript: None,
            items,
        }
    }
}

const MAX_RECORD: u64 = crate::config::Limits::MAX_CONTEXT_BYTES as u64 + 1024;

pub(super) struct History {
    file: File,
    // Never append past a partial write, even if a parallel agent finishes later.
    failed: Mutex<bool>,
}

impl History {
    pub(super) fn open(dir: &Path) -> Result<Self> {
        Ok(Self {
            file: journal::open(&dir.join("history.jsonl"))?,
            failed: Mutex::new(false),
        })
    }

    pub(super) fn stamp(&self) -> Option<Stamp> {
        Some(stamp(&self.file.metadata().ok()?))
    }

    fn append(&self, record: &impl Serialize) -> Result<()> {
        let mut line = serde_json::to_vec(record)?;
        line.push(b'\n');
        ensure!(
            line.len() as u64 <= MAX_RECORD,
            "session history record too large"
        );
        let mut failed = self.failed.lock().unwrap();
        ensure!(!*failed, "session history write previously failed");
        (&self.file)
            .write_all(&line)
            .inspect_err(|_| *failed = true)?;
        Ok(())
    }
}

impl Session {
    pub(super) fn record(&self, step: Step, items: &[Message]) -> Result<()> {
        if let Some(log) = &self.history {
            log.append(&Record::new(&self.run_id, step, items))?;
        }
        Ok(())
    }

    pub(super) fn commit_history(&self, start: usize, replace: bool, overflow: bool) -> Result<()> {
        if let Some(log) = &self.history
            && (replace || start < self.items.len())
        {
            let prefix = if replace {
                &self.items[..start]
            } else {
                &[][..]
            };
            let (step, skip) = match self.inflight {
                Some(_) if overflow => (Step::Omitted, 0),
                Some(n) => (Step::Commit(prefix.len()), n),
                None => (Step::Batch, 0),
            };
            // Store only new context and the tail. Tool messages already live in the journal.
            let items = prefix
                .iter()
                .chain(&self.items[start + skip..])
                .collect::<Vec<_>>();
            log.append(&Record {
                replace,
                delivered: self.delivered.clone(),
                edited_prefix: self.previous.as_ref().map(|(_, n)| *n),
                prior_transcript: self.stamp().ok(),
                ..Record::new(&self.run_id, step, items)
            })?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Replay {
    pub items: Vec<Message>,
    pub recorded: bool,
    pub prior_transcript: Option<Stamp>,
    pub edited_prefix: Option<usize>,
    pub turn: Option<Turn>,
    pub children: BTreeMap<AssignmentId, Child>,
}

impl History {
    /// A follow-up can replace a child's whole transcript. Stop at the requested
    /// assignment's completion, not the last answer in that agent's journal.
    pub(super) fn replay(&self, until: Option<AssignmentId>) -> Result<Replay> {
        let mut reader = BufReader::new(&self.file);
        let mut line = Vec::new();
        let mut replay = Replay::default();
        loop {
            line.clear();
            if reader
                .by_ref()
                .take(MAX_RECORD)
                .read_until(b'\n', &mut line)?
                == 0
            {
                ensure!(until.is_none(), "agent did not finish this assignment");
                break;
            }
            ensure!(line.ends_with(b"\n"), "session history record too large");
            if line.trim_ascii().is_empty() {
                continue;
            }
            let batch = serde_json::from_slice(&line).context("invalid session history")?;
            if let Some(token) = replay.apply(batch)?
                && until == Some(token)
            {
                ensure!(replay.turn.is_none(), "unfinished child turn");
                break;
            }
        }
        validate(&replay.items)?;
        Ok(replay)
    }
}

impl Replay {
    /// Consume one record. Only a child completion returns an assignment token.
    fn apply(&mut self, batch: Record<Vec<Message>>) -> Result<Option<AssignmentId>> {
        for token in batch.delivered {
            self.children.remove(&token);
        }
        let mut items = batch.items;
        match batch.step {
            Step::Finished(token) => return Ok(Some(token)),
            Step::Child(mut child) => {
                ensure!(self.turn.is_some(), "child outside tool plan");
                child.run = batch.run_id;
                self.children.insert(child.token, child);
                return Ok(None);
            }
            Step::Plan => {
                ensure!(self.turn.is_none() && items.len() == 1, "invalid tool plan");
                self.turn = Some(Turn::new(items.remove(0))?);
                // The provider accepted the previous edit. The live file may now
                // contain another edit made by a tool during this turn.
                self.edited_prefix = None;
                self.prior_transcript = None;
                return Ok(None);
            }
            Step::Start(id) => {
                self.turn
                    .as_mut()
                    .context("tool start without plan")?
                    .start(id)?;
                return Ok(None);
            }
            Step::Result => {
                ensure!(items.len() == 1, "invalid tool result");
                let turn = self.turn.as_mut().context("tool result without plan")?;
                let msg = turn.finish(items.remove(0))?;
                self.children.retain(|_, child| {
                    child.background || Some(&child.call) != msg.tool_call_id.as_ref()
                });
                return Ok(None);
            }
            Step::Batch => ensure!(self.turn.is_none(), "uncommitted tool plan before batch"),
            Step::Omitted => {
                self.turn.take().context("missing oversized tool plan")?;
            }
            Step::Commit(at) => {
                ensure!(at <= items.len(), "invalid tool commit offset");
                let turn = self.turn.take().context("tool commit without plan")?;
                items.splice(at..at, turn.messages());
            }
        }
        self.children.retain(|_, child| child.background);
        if batch.replace {
            self.items = items;
        } else {
            self.items.extend(items);
        }
        self.edited_prefix = batch.edited_prefix;
        self.prior_transcript = batch.prior_transcript;
        self.recorded = true;
        Ok(None)
    }
}
