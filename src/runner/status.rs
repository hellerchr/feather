//! The harness note appended to the transcript after each tool turn.
use super::{ContextMode, Run, Runner};
use crate::{chat::Usage, session::Session};
use anyhow::Result;
use serde_json::json;
use std::fmt::Write;

impl Runner<'_> {
    /// The user message closing a tool turn: edit notice, status line, goal, progress reminder and mail.
    pub(super) fn turn_note(
        &self,
        run: &mut Run,
        session: &mut Session,
        turn: usize,
        usage: Usage,
        request_bytes: usize,
        results: usize,
    ) -> Result<String> {
        let id = run.id;
        let before = session.items().len();
        let mut note = match session.reload() {
            Ok(false) => String::new(),
            Ok(true) => format!(
                "[harness] loaded your edited transcript.json ({before} -> {} items; the {} items of the current turn were appended after them).\n",
                session.items().len(),
                results + 1
            ),
            Err(e) => format!(
                "[harness] transcript.json was edited but could not be loaded ({e}); the previous transcript is used.\n"
            ),
        };
        if !note.is_empty() {
            self.events.emit(
                json!({"type":"context_edit","id":id,"turn":turn,"accepted":session.edited(),
                "before":before,"after":session.items().len(),"detail":note}),
            )?;
        }
        if run.context == ContextMode::Editable && run.goal.is_none() {
            self.official_status(&mut note, run, turn, usage.prompt_tokens, session.edited());
        } else {
            self.status(
                &mut note,
                run,
                turn,
                usage.prompt_tokens,
                request_bytes,
                session.edited(),
            );
        }
        if let Some(objective) = run.goal
            && session.edited()
        {
            let _ = write!(note, "\nActive goal: {objective}");
        }
        if let Some(p) = run.progress.as_mut()
            && let Some(reminder) = p.note()
        {
            note.push('\n');
            note.push_str(reminder);
            self.events
                .emit(json!({"type":"progress_reminder","id":id,"turn":turn,"count":p.sent}))?;
        }
        if let Some((mail, receipts)) = self.mail.take(id) {
            session.received(receipts);
            note.push_str("\n\n");
            note.push_str(&mail);
        }
        Ok(note)
    }

    /// Microsoft Freehand's status line, word for word.
    fn official_status(
        &self,
        note: &mut String,
        run: &Run,
        turn: usize,
        tokens: u64,
        edited: bool,
    ) {
        let window = run
            .model
            .context_window
            .map(|w| format!(" / {}", commas(u64::from(w))))
            .unwrap_or_default();
        let total = self.usage();
        let _ = write!(
            note,
            "[harness] turn {turn} | context {}{window} tokens | total in {} (cached {}) out {} | {:.1} min elapsed",
            commas(tokens),
            commas(total.prompt_tokens),
            commas(total.cached_tokens()),
            commas(total.completion_tokens),
            run.started.elapsed().as_secs_f32() / 60.
        );
        // Same token warning as the other status line; the byte check in chat.rs stays as the backstop.
        if run
            .model
            .context_window
            .is_some_and(|w| tokens * 100 >= u64::from(w) * 80)
            && !edited
        {
            note.push_str(
                " | over 80% of the context window: trim transcript.json before more work",
            );
        }
    }

    fn status(
        &self,
        note: &mut String,
        run: &Run,
        turn: usize,
        tokens: u64,
        request_bytes: usize,
        edited: bool,
    ) {
        let limits = &self.config.limits;
        let mut context = format!(
            "{}% local bytes",
            request_bytes * 100 / limits.context_bytes
        );
        let mut warning = "";
        if tokens > 0 {
            context = match run.model.context_window {
                Some(window) => {
                    let percent = tokens.saturating_mul(100) / u64::from(window);
                    if percent >= 80 && !edited {
                        warning = match run.context {
                            ContextMode::Editable => " | trim transcript.json before more work",
                            ContextMode::Compact => " | use compact before more work",
                            ContextMode::Fixed => "",
                        };
                    }
                    format!("{tokens}/{window} tokens ({percent}%), {context}")
                }
                None => format!("{tokens} tokens, {context}"),
            };
        }
        let max = if limits.max_turns > 0 {
            format!("/{}", limits.max_turns)
        } else {
            String::new()
        };
        let _ = write!(
            note,
            "[harness] turn {turn}{max} | last input {context} | total in {} out {} | {:.1}s elapsed{warning}",
            run.local.prompt_tokens,
            run.local.completion_tokens,
            run.started.elapsed().as_secs_f32()
        );
    }
}

pub fn commas(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}
