//! System prompts and role instructions for each kind of job.
use super::{Job, Runner};
use crate::{codemode, events::Output, message::Message};
use anyhow::Result;
use std::fmt::Write;

impl Runner<'_> {
    pub(super) fn prompt(&self, job: &Job, has_tools: bool, goal: bool) -> Result<Message> {
        let diagrams = if job.depth == 0 && matches!(self.events.output, Output::Tui(_)) {
            "\nTop-level `mermaid` fences render diagrams.\n"
        } else {
            ""
        };
        if job.shell && !goal {
            // Same system prompt as Microsoft Freehand (Chat Completions format).
            let mut prompt = include_str!("../prompt.md")
                // The same text for every session and agent keeps the system prompt cacheable;
                // the shell resolves the variable to this agent's session folder.
                .replace("{transcript_path}", "$FEATHER_SESSION/transcript.json")
                .replace("{image_part}", "an image_url part");
            if self.interactive(job) {
                prompt.push_str("\nThis is an interactive session with a person. A reply without a tool call ends your turn and is shown to them; their next message continues the session.\n");
                prompt.push_str(include_str!("../progress.md"));
            }
            prompt.push_str(diagrams);
            prompt.push_str(&codemode::prompt(self.config));
            if job.depth > 0 || job.role != "root" || job.skill.is_some() {
                prompt.push_str(&self.instructions(job)?);
            }
            return Ok(Message::system(prompt));
        }
        let mut prompt = String::from("Work accurately and efficiently.");
        if has_tools {
            prompt.push_str(
                " You manage the task and context. Each turn, the loop runs your tool calls and appends results, token counts and elapsed time.",
            );
        }
        if job.shell {
            if matches!(self.events.output, Output::Acp(_)) {
                prompt.push_str(" Bash requires client approval.");
            }
            let _ = write!(
                prompt,
                "\nWorkspace: {}. Your editable context is \"$FEATHER_SESSION/transcript.json\". Each turn it is rewritten. Remove, shorten or reorganize items; your edit is sent next with the current turn appended. Trim obsolete context before it fills; keep tool calls and results paired. To view an image, add an image_url part (data URL) to a user message.",
                self.cwd.display()
            );
        }
        if goal {
            prompt.push_str("\nGoal mode: pursue the user's objective until verified or genuinely blocked. Do not stop at a plan. Respect scope and permissions. Call finish_goal alone with your final result or blocker.");
        } else if has_tools {
            let end = if matches!(self.events.output, Output::Acp(_) | Output::Tui(_)) {
                "turn"
            } else {
                "run"
            };
            let _ = write!(
                prompt,
                "\nA reply without tool calls ends this {end}. Give the result in the requested format."
            );
        }
        prompt.push_str(diagrams);
        prompt.push_str(&codemode::prompt(self.config));
        prompt.push_str(&self.catalog.project);
        prompt.push_str(&self.instructions(job)?);
        Ok(Message::system(prompt))
    }

    /// The job's own instructions: the subagent note and role, a role run directly, or the root's skills.
    fn instructions(&self, job: &Job) -> Result<String> {
        if job.depth > 0 {
            let mut note = self.subagent_note(job.role);
            if self.mail.named(job.id) {
                let name = self.mail.label(job.id);
                let _ = write!(
                    note,
                    "\n## Team\n\nYour name is {name}.\n\nOther agents may be running beside you. SendMessage reaches them by name or agentId, \"parent\" for the agent that launched you, or \"*\" for all of them. Messages to you arrive as <teammate-message> blocks between your turns; reply with SendMessage, since your plain text is not visible to them. After you send or receive a message, ending your turn waits for replies until the other agents finish.\n"
                );
            }
            return Ok(note);
        }
        if job.role != "root" {
            let text = self.catalog.roles[job.role].instructions.trim();
            return Ok(format!("\n## Role: {}\n\n{text}\n", job.role));
        }
        self.catalog
            .root_instructions(job.skill, job.shell, self.cwd)
    }

    /// What a delegated agent needs to know, after Claude Code's subagent prompt: who asked,
    /// that nobody can answer questions, and what its one reply must contain. Then its role.
    fn subagent_note(&self, role: &str) -> String {
        format!(
            "\n## Subagent\n\nYou are a subagent. Another agent delegated the task in the first message to you; the person does not see your work. Do what was asked, nothing more and nothing less. Nobody can answer questions: when something is unclear, make a reasonable choice and say so. Your final reply is the only thing returned to that agent, so make it complete and self-contained: what you found or changed, with absolute file paths and the relevant details, and anything you could not do or verify.\n\n## Role: {role}\n\n{}\n",
            self.catalog.roles[role].instructions.trim()
        )
    }

    /// A person is watching this agent: the root of a TUI or ACP session.
    pub(super) fn interactive(&self, job: &Job) -> bool {
        job.depth == 0 && matches!(self.events.output, Output::Acp(_) | Output::Tui(_))
    }
}
