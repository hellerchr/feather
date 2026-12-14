//! Link a dispatch to a child journal, not to an agent number reused on the next run.
use super::{AssignmentId, Message, Ordering, Session, history::Step, turn::Turn};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt::Write, fs};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
pub(super) struct Child {
    id: usize,
    pub(super) call: String,
    pub(super) background: bool,
    limit: usize,
    pub(super) token: AssignmentId,
    #[serde(skip)]
    pub(super) run: String,
}

impl Session {
    pub fn link_child(
        &self,
        session: &mut Session,
        id: usize,
        call: &str,
        background: bool,
        limit: usize,
    ) -> Result<AssignmentId> {
        let token = AssignmentId::new();
        self.record(
            Step::Child(Child {
                id,
                call: call.into(),
                background,
                limit,
                token,
                run: String::new(),
            }),
            &[],
        )?;
        session.assignment = Some(token);
        if background {
            self.background.fetch_add(1, Ordering::Relaxed);
        }
        Ok(token)
    }

    pub fn child_finished(&mut self) -> Result<()> {
        let token = self.assignment.take().context("missing agent assignment")?;
        self.record(Step::Finished(token), &[])
    }

    pub fn received(&mut self, tokens: Vec<AssignmentId>) {
        self.background.fetch_sub(tokens.len(), Ordering::Relaxed);
        self.delivered.extend(tokens);
    }

    pub(super) fn recover_children(
        &mut self,
        children: BTreeMap<AssignmentId, Child>,
        mut turn: Option<&mut Turn>,
    ) -> Result<Vec<Message>> {
        let mut reports = vec![];
        for (token, child) in children {
            let answer = self.child_answer(&child).unwrap_or_else(|| {
                "Interrupted before a final result was recorded. Check for partial work before retrying.".into()
            });
            let text = format!(
                "[harness] Agent {} from the previous run is no longer active.\n{answer}",
                child.id
            );
            if child.background {
                reports.push(Message::note(text));
                self.delivered.push(token);
            } else if let Some(plan) = turn.as_deref_mut() {
                self.finish_tool(plan.finish(Message::result(&child.call, text))?)?;
            }
        }
        Ok(reports)
    }

    fn child_answer(&self, child: &Child) -> Option<String> {
        let run = Uuid::parse_str(&child.run).ok()?;
        let dir = self.dir.join("agents").join(format!("{run}-{}", child.id));
        if !fs::symlink_metadata(dir.parent()?).ok()?.is_dir()
            || !fs::symlink_metadata(&dir).ok()?.is_dir()
            || !fs::symlink_metadata(dir.join("history.jsonl"))
                .ok()?
                .is_file()
        {
            return None;
        }
        let saved = Self::open(&dir, self.limit, &child.run, true).ok()?;
        let replay = saved.history.as_ref()?.replay(Some(child.token)).ok()?;
        let last = replay.items.last()?;
        if last.role != crate::message::Role::Assistant || !last.tool_calls.is_empty() {
            return None;
        }
        Some(saved.bounded_answer(last.body()?.to_owned(), child.limit.min(self.limit / 2)))
    }

    /// Live delivery and recovery use the same UTF-8 boundary. A long answer is kept whole
    /// in answer.md, which the parent can read as text, unlike the transcript's JSON.
    pub fn bounded_answer(&self, mut answer: String, limit: usize) -> String {
        if answer.len() > limit {
            let full = self.dir.join("answer.md");
            let link = match fs::write(&full, &answer) {
                Ok(()) => full,
                Err(_) => self.transcript.clone(),
            };
            answer.truncate(answer.floor_char_boundary(limit));
            let _ = write!(answer, "\n[truncated; full answer in {}]", link.display());
        }
        answer
    }
}
