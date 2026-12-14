//! Launch, message and resume child agents within a run.
use super::{Job, Runner};
use crate::{
    catalog::Agents,
    events::Output,
    session::Session,
    subagent::{Assignment, FollowUp},
};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{collections::hash_map::Entry, thread, time::Instant};

#[derive(Debug)]
struct AgentCancelled;

impl std::fmt::Display for AgentCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Agent cancelled by user")
    }
}

impl std::error::Error for AgentCancelled {}

/// A finished agent kept for SendMessage.
pub(super) struct Parked {
    parent: usize,
    role: String,
    model: Option<String>,
    session: Session,
}

impl Job<'_> {
    fn child<'a>(&self, id: usize, role: &'a str, model: Option<String>) -> Job<'a> {
        Job {
            id,
            role,
            depth: self.depth + 1,
            shell: self.shell,
            skill: None,
            model,
        }
    }
}

impl Runner<'_> {
    pub(super) fn delegate<'s, 'e: 's>(
        &'e self,
        job: &Job,
        session: &Session,
        allowed: &Agents<'e>,
        call_id: &str,
        args: Assignment,
        bg: Option<&'s thread::Scope<'s, 'e>>,
    ) -> Result<String> {
        self.cancel.check()?;
        let &role = allowed
            .get(args.subagent_type.as_str())
            .with_context(|| format!("agent not available: {}", args.subagent_type))?;
        ensure!(!args.prompt.trim().is_empty(), "empty subagent prompt");
        let name = args
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty());
        let model = args.model.filter(|m| !m.trim().is_empty());
        if let Some(m) = &model {
            self.config.profile_model(m)?;
        }
        let id = self
            .mail
            .start(job.id, name, self.config.limits.max_agents)?;
        let mut child = session.child(id).inspect_err(|_| self.mail.failed(id))?;
        let next = job.child(id, role, model);
        let worker = bg.and_then(|scope| self.reserve_worker().map(|permit| (scope, permit)));
        let token = session
            .link_child(
                &mut child,
                id,
                call_id,
                worker.is_some(),
                self.config.limits.output_bytes(),
            )
            .inspect_err(|_| self.mail.failed(id))?;
        let Some((scope, permit)) = worker else {
            return self.finish(job.id, next, child, call_id, &args.description, args.prompt);
        };
        let parent = job.id;
        let call = call_id.to_owned();
        let description = args.description;
        self.mail.launch(parent);
        thread::Builder::new()
            .spawn_scoped(scope, move || {
                let _permit = permit;
                let result = self.finish(parent, next, child, &call, &description, args.prompt);
                let ok = result.is_ok();
                let (status, text) = match result {
                    Ok(text) => ("completed", text),
                    Err(e) if e.is::<AgentCancelled>() => ("cancelled", e.to_string()),
                    Err(e) => ("failed", format!("{e:#}")),
                };
                let _ = self.events.tool_event(
                    json!({"type":"agent_result","parent":parent,"id":id,"call_id":call,"ok":ok}),
                    &text,
                );
                self.mail.deliver(
                    parent,
                    Some((token, format!(
                        "<task-notification>\n<task-id>{id}</task-id>\n<status>{status}</status>\n<summary>Agent \"{}\" {status}</summary>\n<result>\n{text}\n</result>\n</task-notification>",
                        description.trim()
                    ))),
                );
            })
            .inspect_err(|_| {
                self.mail.failed(id);
                self.mail.deliver(parent, None);
            })?;
        Ok(format!(
            "Async agent launched successfully.\nagentId: {id} (use SendMessage with to: \"{id}\" to message it while it runs)\nThe agent is working in the background. You will be notified automatically when it completes, in a <task-notification> message. Do not duplicate its work or poll for it; continue with other work or end your turn and tell the person what is running."
        ))
    }

    /// SendMessage: queue mail for running agents, or continue a finished child of this job.
    pub(super) fn message(
        &self,
        job: &Job,
        session: &Session,
        call_id: &str,
        args: FollowUp,
    ) -> Result<String> {
        ensure!(!args.message.trim().is_empty(), "empty message");
        let to = self.mail.resolve(job.id, &args.to).with_context(|| {
            format!(
                "no agent {:?}; use a name, an agentId, \"parent\" or \"*\"",
                args.to
            )
        })?;
        if let [one] = to[..]
            && let Some(child) = self.take_parked(job, session, call_id, one)?
        {
            let (role, _) = self
                .catalog
                .roles
                .get_key_value(&child.role)
                .context("unknown role")?;
            let next = job.child(one, role, child.model);
            self.mail.resume(one, job.id);
            return self.finish(
                job.id,
                next,
                child.session,
                call_id,
                "follow-up",
                args.message,
            );
        }
        let summary = args.summary.unwrap_or_default();
        let sent: Vec<String> = to
            .into_iter()
            .filter(|&i| self.mail.send(job.id, i, &summary, &args.message))
            .map(|i| self.mail.label(i))
            .collect();
        ensure!(
            !sent.is_empty(),
            "{:?} is not running, so nothing was sent; only running agents and your own finished agents can be messaged",
            args.to
        );
        self.events
            .emit(json!({"type":"message","from":job.id,"to":sent,"call_id":call_id}))?;
        Ok(format!(
            "Message sent to {}'s inbox. It arrives after the recipient's current turn; replies come to you the same way.",
            sent.join(", ")
        ))
    }

    /// Keep a finished agent available if linking fails. Release the lock before running it.
    fn take_parked(
        &self,
        job: &Job,
        session: &Session,
        call_id: &str,
        id: usize,
    ) -> Result<Option<Parked>> {
        let mut parked = self.parked.lock().unwrap();
        let Entry::Occupied(mut entry) = parked.entry(id) else {
            return Ok(None);
        };
        self.cancel.check()?;
        ensure!(
            entry.get().parent == job.id,
            "no finished agent {id} of yours to message; it may still be running"
        );
        session.link_child(
            &mut entry.get_mut().session,
            id,
            call_id,
            false,
            self.config.limits.output_bytes(),
        )?;
        Ok(Some(entry.remove()))
    }

    /// Run a delegated agent, keep it for SendMessage and return its answer with its agentId.
    fn finish(
        &self,
        parent: usize,
        next: Job,
        mut child: Session,
        call_id: &str,
        description: &str,
        task: String,
    ) -> Result<String> {
        let (id, role, model) = (next.id, next.role, next.model.clone());
        let started = Instant::now();
        self.events
            .tool_event(
                json!({
                    "type":"agent_start", "parent":parent, "id":id, "agent":role, "call_id":call_id,
                    "depth":next.depth, "path":child.dir, "description":description
                }),
                &task,
            )
            .inspect_err(|_| self.mail.failed(id))?;
        let result = if let Output::Tui(turn) = &self.events.output {
            let cancel = self.cancel.child();
            turn.agent_control(id as u64, cancel.clone());
            let runner = Runner {
                client: self.client.with_cancel(cancel.clone()),
                cancel,
                shared: self.shared.clone(),
            };
            let answer = runner.run(next, &mut child, task.into());
            if runner.cancel.requested() {
                Err(AgentCancelled.into())
            } else {
                answer
            }
        } else {
            self.run(next, &mut child, task.into())
        };
        let result = result.and_then(|answer| {
            child.child_finished()?;
            Ok(answer)
        });
        let end = self.events.emit(json!({
            "type":"agent_end", "parent":parent, "id":id, "agent":role, "call_id":call_id,
            "duration_ms":started.elapsed().as_millis(), "ok":result.is_ok(),
            "error":result.as_ref().err().map(|e| format!("{e:#}"))
        }));
        if result.is_err() || end.is_err() {
            self.mail.failed(id);
        }
        end?;
        let answer = child.bounded_answer(result?, self.config.limits.output_bytes());
        self.parked.lock().unwrap().insert(
            id,
            Parked {
                parent,
                role: role.to_owned(),
                model,
                session: child,
            },
        );
        Ok(format!(
            "{answer}\n\nagentId: {id} (use SendMessage with to: \"{id}\" to continue this agent)"
        ))
    }
}
