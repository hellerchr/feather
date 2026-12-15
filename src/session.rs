//! A locked session owns the editable transcript. History is committed before the
//! snapshot is replaced; recovery never dispatches tools or restarts children.
mod agents;
mod history;
mod turn;
use crate::{
    catalog::read_text,
    message::{AssignmentId, Message, validate},
};
use anyhow::{Context, Result, ensure};
use history::{History, Replay};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};
use tempfile::NamedTempFile;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
struct Transcript<T> {
    items: T,
}

type Stamp = (u64, i64, i64, u64);

fn stamp(meta: &fs::Metadata) -> Stamp {
    (meta.ino(), meta.ctime(), meta.ctime_nsec(), meta.len())
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[derive(Serialize, Deserialize, PartialEq)]
pub struct Checkpoint {
    transcript: Stamp,
    history: Stamp,
}

#[derive(PartialEq)]
enum Recovery {
    None,
    Snapshot,
    Turn,
}

pub struct Session {
    /// Conversation identity, independent of the run and its filesystem location.
    pub id: Uuid,
    pub dir: PathBuf,
    pub transcript: PathBuf,
    pub outputs: PathBuf,
    recovery: Recovery,
    run_id: String,
    assignment: Option<AssignmentId>,
    items: Vec<Message>,
    // While an edit is pending keep only the old prefix, not a second copy of
    // the whole context. A rejected edit must never replay a tool call.
    previous: Option<(Vec<Message>, usize)>,
    fingerprint: Option<Stamp>,
    limit: usize,
    history: Option<History>,
    inflight: Option<usize>,
    delivered: Vec<AssignmentId>,
    background: AtomicUsize,
    _lock: File,
}

pub const OUTPUTS: &str = ".bash-output";

impl Session {
    pub fn open(dir: &Path, limit: usize, run_id: &str, persistent: bool) -> Result<Self> {
        private_dir(dir)?;
        let dir = dir.canonicalize()?;
        let lock = File::open(&dir)?;
        lock.try_lock().context("session is already in use")?;
        let transcript = dir.join("transcript.json");
        let history = persistent.then(|| History::open(&dir)).transpose()?;
        Ok(Self {
            // Children retain this ID across SendMessage; roots restore theirs from metadata.
            id: Uuid::now_v7(),
            outputs: dir.join(OUTPUTS),
            dir,
            transcript,
            history,
            inflight: None,
            background: Default::default(),
            delivered: vec![],
            items: vec![],
            limit,
            run_id: run_id.into(),
            assignment: None,
            fingerprint: None,
            previous: None,
            recovery: Recovery::None,
            _lock: lock,
        })
    }

    pub fn recovered(&self) -> bool {
        self.recovery != Recovery::None
    }

    pub fn restored_snapshot(&self) -> bool {
        self.recovery == Recovery::Snapshot
    }

    pub fn checkpoint(&self) -> Option<Checkpoint> {
        if self.edited() || self.tools_pending() || self.background.load(Ordering::Relaxed) != 0 {
            return None;
        }
        Some(Checkpoint {
            transcript: self.fingerprint?,
            history: self.history.as_ref()?.stamp()?,
        })
    }

    // On a clean resume only parse the live context, regardless of how much
    // history the model has already summarized. Edited or missing files and
    // interrupted runs fall back to replay, keeping the previous prefix.
    pub fn restore(&mut self, id: Uuid, saved: Option<Checkpoint>) -> Result<()> {
        self.id = id;
        self.fingerprint = self.stamp().ok();
        if saved.is_some()
            && self.checkpoint() == saved
            && let Ok(items) = self.read()
        {
            self.items = items;
            return Ok(());
        }
        let replay = self
            .history
            .as_ref()
            .map(|log| log.replay(None))
            .transpose()?
            .unwrap_or_default();
        self.restore_history(replay)
    }

    fn restore_history(&mut self, replay: Replay) -> Result<()> {
        let Replay {
            items,
            recorded,
            prior_transcript,
            edited_prefix,
            mut turn,
            children,
        } = replay;
        self.items = items;
        if let Some(prefix) = edited_prefix {
            ensure!(prefix <= self.items.len(), "invalid pending prefix");
            self.previous = Some((Self::read_path(&self.good_path(), self.limit)?, prefix));
        }
        // Flush followed by a crash before rename leaves exactly the previous snapshot.
        let interrupted = prior_transcript.is_some() && prior_transcript == self.fingerprint;
        if recorded || self.transcript.try_exists()? {
            match self.read() {
                Ok(items) if recorded && items == self.items => (),
                Ok(items) if recorded && !interrupted => self.stage(items),
                _ if recorded => {
                    self.recovery = Recovery::Snapshot;
                    if turn.is_none() {
                        self.save(self.items.len(), false)?;
                    }
                }
                Ok(items) => {
                    self.items = items;
                    self.save(0, true)?;
                }
                Err(err) => return Err(err.context("invalid saved transcript")),
            }
            self.fingerprint = self.stamp().ok();
        }
        let reports = self.recover_children(children, turn.as_mut())?;
        if let Some(turn) = turn {
            self.recovery = Recovery::Turn;
            let messages = turn.messages();
            self.inflight = Some(messages.len());
            let note = "[harness] Recovered an interrupted tool turn. No tools were rerun. Verify uncertain effects before retrying.";
            self.commit_tools(
                messages
                    .into_iter()
                    .chain([Message::note(note.into())])
                    .chain(reports),
            )?;
        } else if !reports.is_empty() {
            self.recovery = Recovery::Turn;
            self.append(reports)?;
        }
        Ok(())
    }

    pub fn child(&self, id: usize) -> Result<Self> {
        let mut child = Self::open(
            &self
                .dir
                .join("agents")
                .join(format!("{}-{id}", self.run_id)),
            self.limit,
            &self.run_id,
            self.history.is_some(),
        )?;
        child.outputs.clone_from(&self.outputs);
        Ok(child)
    }

    pub fn items(&self) -> &[Message] {
        &self.items
    }
    pub fn edited(&self) -> bool {
        self.previous.is_some()
    }
    pub fn accepted(&mut self) {
        self.previous = None;
    }

    fn stamp(&self) -> Result<Stamp> {
        let meta = self.transcript.symlink_metadata()?;
        ensure!(meta.is_file(), "transcript must be a regular file");
        Ok(stamp(&meta))
    }

    fn good_path(&self) -> PathBuf {
        self.dir.join(".state/transcript.last_good.json")
    }

    pub(crate) fn read_path(path: &Path, limit: usize) -> Result<Vec<Message>> {
        ensure!(
            path.symlink_metadata()?.is_file(),
            "expected a regular transcript file"
        );
        let size = path.metadata()?.len();
        ensure!(
            size <= limit as u64,
            "transcript is {size} bytes, over context_bytes={limit}; shorten it below the limit"
        );
        let raw = read_text(File::open(path)?, limit)?;
        let items = if raw.trim_start().starts_with('[') {
            serde_json::from_str(&raw)?
        } else {
            serde_json::from_str::<Transcript<Vec<Message>>>(&raw)?.items
        };
        validate(&items)?;
        Ok(items)
    }

    fn read(&self) -> Result<Vec<Message>> {
        Self::read_path(&self.transcript, self.limit)
    }

    fn stage(&mut self, items: Vec<Message>) {
        let len = items.len();
        let mut prior = std::mem::replace(&mut self.items, items);
        if let Some((mut good, prefix)) = self.previous.take() {
            good.extend(prior.drain(prefix..));
            prior = good;
        }
        self.previous = Some((prior, len));
    }

    pub fn reload(&mut self) -> Result<bool> {
        if Some(self.stamp()?) == self.fingerprint {
            return Ok(false);
        }
        self.stage(self.read()?);
        Ok(true)
    }

    // With --no-shell, summaries use the same edit path as a Bash file edit.
    pub fn compact(&self, summary: String) -> Result<()> {
        ensure!(!summary.trim().is_empty(), "empty summary");
        self.snapshot(&[Message::note(summary)])?
            .persist(&self.transcript)?;
        Ok(())
    }

    pub fn revert(&mut self, reason: &str) -> Result<()> {
        let (mut original, prefix) = self.previous.take().context("no pending edit")?;
        let start = original.len();
        original.extend(self.items.drain(prefix..));
        self.items = original;
        let note = format!(
            "[harness] the API rejected your edited transcript; the last accepted transcript was restored. Error: {}",
            &reason[..reason.floor_char_boundary(1500)]
        );
        self.items.push(Message::note(note));
        self.save(start, true)
    }

    pub fn tools_pending(&self) -> bool {
        self.inflight.is_some()
    }

    pub fn append(&mut self, messages: impl IntoIterator<Item = Message>) -> Result<()> {
        ensure!(!self.tools_pending(), "tool plan is still open");
        self.append_messages(messages)
    }

    pub fn commit_tools(&mut self, messages: impl IntoIterator<Item = Message>) -> Result<()> {
        ensure!(self.tools_pending(), "no tool plan to commit");
        self.append_messages(messages)
    }

    fn append_messages(&mut self, messages: impl IntoIterator<Item = Message>) -> Result<()> {
        let start = self.items.len();
        self.items.extend(messages);
        self.save(start, self.edited())
    }

    fn snapshot(&self, items: &[Message]) -> Result<NamedTempFile> {
        let mut file = NamedTempFile::new_in(&self.dir)?;
        let mut buf = BufWriter::new(&mut file);
        serde_json::to_writer(&mut buf, &Transcript { items })?;
        buf.flush()?;
        drop(buf);
        if file.as_file().metadata()?.len() > self.limit as u64 {
            return Err(crate::message::ContextRejected(format!(
                "transcript exceeds context_bytes={}; shorten transcript or increase limit",
                self.limit
            ))
            .into());
        }
        Ok(file)
    }

    fn save(&mut self, start: usize, replace: bool) -> Result<()> {
        let mut overflow = None;
        let file = match self.snapshot(&self.items) {
            Err(e) if self.edited() && e.is::<crate::message::ContextRejected>() => {
                return self.revert(&e.to_string());
            }
            Err(e)
                if self.tools_pending()
                    && e.is::<crate::message::ContextRejected>()
                    && self.history.is_some() =>
            {
                // Don't strand an unresumable plan if its results alone exceed the budget.
                self.items.truncate(start);
                let note = Message::note("[harness] Tool turn exceeded context_bytes. Its plan and results are in history.jsonl. Inspect them before retrying; commands may have run.".into());
                self.items.push(note);
                overflow = Some(e);
                self.snapshot(&self.items)?
            }
            result => result?,
        };
        // Only a journal record with edited_prefix needs a separate rollback snapshot.
        // Persist it first: a restart may need the old prefix as soon as the batch is flushed.
        if self.history.is_some()
            && let Some((before, _)) = &self.previous
        {
            private_dir(&self.dir.join(".state"))?;
            self.snapshot(before)?.persist(self.good_path())?;
        }
        self.commit_history(start, replace, overflow.is_some())?;
        file.persist(&self.transcript)?;
        self.delivered.clear();
        self.inflight = None;
        self.fingerprint = Some(self.stamp()?);
        if let Some(err) = overflow {
            return Err(err);
        }
        Ok(())
    }
}
