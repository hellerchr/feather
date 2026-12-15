//! Tool availability, execution and scheduling of adjacent agent calls.
use super::{Job, Runner};
use crate::{
    ask,
    catalog::{Agents, GENERAL, ToolFilter},
    codemode,
    events::Output,
    message::{Call, Message},
    session::Session,
    shell, subagent, web,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::Instant,
};

pub(super) struct Worker<'a>(&'a AtomicUsize);
impl Drop for Worker<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Runner<'_> {
    /// A worker slot is returned as soon as the permit drops, including on launch errors.
    pub(super) fn reserve_worker(&self) -> Option<Worker<'_>> {
        let max = self.config.limits.max_parallel;
        self.workers
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < max).then_some(n + 1)
            })
            .ok()
            .map(|_| Worker(&self.workers))
    }

    pub(super) fn permits(&self, job: &Job, name: &str) -> bool {
        if job.shell && name == "compact" {
            return false;
        }
        self.catalog
            .roles
            .get(job.role)
            .is_none_or(|r| r.tools.permits(name))
    }

    /// Apply the role's tool filter: narrows the job's shell, the agents it may launch and its tools.
    pub(super) fn toolset(
        &self,
        job: &mut Job,
        session: &Session,
    ) -> Result<(Agents<'_>, Vec<Value>)> {
        let limits = &self.config.limits;
        let unrestricted = ToolFilter::default();
        let filter = if let Some(role) = self.catalog.roles.get(job.role) {
            job.shell &= role.shell && role.tools.permits("bash");
            &role.tools
        } else {
            &unrestricted
        };
        let mut allowed =
            if job.depth < limits.max_depth && limits.max_agents > 0 && filter.permits("Agent") {
                self.catalog.visible(job.role, job.skill, job.shell)
            } else {
                Agents::new()
            };
        if let Some(types) = filter.agent_types() {
            allowed.retain(|short, id| types.iter().any(|t| t == short || t == id));
        }
        if job.shell {
            shell::configure(&session.dir, self.cwd, limits.shell_timeout_s)?;
        }
        let mut tools = self.tools(job, &allowed);
        tools.retain(|t| filter.permits(t["function"]["name"].as_str().unwrap_or_default()));
        Ok((allowed, tools))
    }

    fn tools(&self, job: &Job, agents: &Agents<'_>) -> Vec<Value> {
        let mut tools = vec![];
        if job.shell {
            tools.push(shell::tool());
        }
        if !self.config.mcp.is_empty() {
            tools.push(codemode::tool(matches!(self.events.output, Output::Acp(_))));
        }
        if !agents.is_empty() {
            let limits = &self.config.limits;
            let profiles: Vec<_> = self.config.profile_names().map(|(name, _)| name).collect();
            let default = self
                .config
                .model_for(GENERAL)
                .map(|m| m.id)
                .unwrap_or_default();
            tools.push(subagent::tool(
                agents,
                &self.catalog,
                limits.max_parallel > 1 && limits.max_agents > 1,
                job.id == 0 && matches!(self.events.output, Output::Tui(_)),
                &profiles,
                &self.config.profile_lines(&default),
            ));
        }
        if !agents.is_empty() || self.mail.named(job.id) {
            tools.push(subagent::send_tool());
        }
        if self.config.web.is_some() {
            tools.extend(web::tools());
        }
        if job.depth == 0 && self.events.can_ask() {
            tools.push(ask::tool());
        }
        tools
    }

    pub(super) fn compact_tool() -> Value {
        json!({"type":"function", "function": {
            "name":"compact",
            "description":"Replace earlier context with your summary. Preserve the task, evidence and remaining work. The current turn stays.",
            "parameters": {
                "type":"object", "required":["summary"], "additionalProperties":false,
                "properties":{"summary":{"type":"string"}}
            }
        }})
    }

    fn run_shell(&self, bash: shell::Bash, session: &Session) -> Result<shell::Outcome> {
        let limits = (&self.config.limits).into();
        let Output::Tui(turn) = &self.events.output else {
            return shell::run(bash, session, self.cwd, limits, &self.cancel, None);
        };
        shell::run(
            bash,
            session,
            self.cwd,
            limits,
            &self.cancel,
            Some(&|group, args, control| {
                turn.shell_started(group, &args.command, &args.description, control);
            }),
        )
    }

    fn tool<'s, 'e: 's>(
        &'e self,
        job: &Job,
        session: &Session,
        allowed: &Agents<'e>,
        call: &Call,
        bg: Option<&'s thread::Scope<'s, 'e>>,
    ) -> Result<Message> {
        if self.cancel.requested() {
            return Ok(Session::not_started(&call.id));
        }
        let name = &call.function.name;
        let start = Instant::now();
        let (args, bad) = split(arguments(&call.function.arguments));
        let description = args
            .get("description")
            .or_else(|| args.get("agent"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let heading = if name == "bash" {
            args["command"].as_str()
        } else {
            args.get("query")
                .or_else(|| args.get("url"))
                .and_then(Value::as_str)
        }
        .unwrap_or(description);
        session.start_tool(&call.id)?;
        self.events.tool_event(json!({
            "type":"tool_start", "id":job.id, "name":name, "call_id":call.id, "description":description
        }),heading)?;
        let limits = &self.config.limits;
        let mut end = json!({"type":"tool_end","id":job.id,"name":name,"call_id":call.id});
        let result: Result<String> = (|| match name.as_str() {
            _ if !self.permits(job, name) => bail!("tool not available: {name}"),
            _ if let Some(e) = bad => Err(e),
            "bash" if job.shell => {
                let bash: shell::Bash = serde_json::from_value(args)?;
                self.events.approve(job.id, &call.id, &bash.command)?;
                let output = self.run_shell(bash, session)?;
                end["shell"] = serde_json::to_value(&output)?;
                Ok(output.text)
            }
            "codemode" if !self.config.mcp.is_empty() => {
                let code = args["code"].as_str().context("missing JavaScript code")?;
                codemode::Engine {
                    config: self.config,
                    cwd: self.cwd,
                    cancel: &self.cancel,
                    events: &self.events,
                    agent: job.id,
                    call_id: &call.id,
                }
                .run(&self.mcp, code)
            }
            ask::NAME if job.depth == 0 && self.events.can_ask() => {
                let questions = ask::parse(args)?;
                let answers = self.events.ask(&questions)?;
                Ok(ask::result(&questions, &answers))
            }
            web::SEARCH | web::FETCH if self.config.web.is_some() => {
                let model = self
                    .config
                    .profile_model(self.config.web.as_deref().unwrap())?;
                web::run(&model, name, &args, limits.request_timeout_s)
            }
            "compact" if session.items().len() > 1 => {
                let summary = args["summary"].as_str().context("missing summary")?;
                session.compact(summary.to_owned())?;
                Ok("Context summarized.".into())
            }
            "SendMessage" if !allowed.is_empty() || self.mail.named(job.id) => {
                self.message(job, session, &call.id, serde_json::from_value(args)?)
            }
            name if subagent::is_call(name) => self.delegate(
                job,
                session,
                allowed,
                &call.id,
                serde_json::from_value(args)?,
                bg,
            ),
            _ => bail!("tool not available: {name}"),
        })();
        end["duration_ms"] = json!(start.elapsed().as_millis());
        end["ok"] = result.is_ok().into();
        let text = result.unwrap_or_else(|e| {
            end["error"] = format!("{e:#}").into();
            if self.cancel.requested() {
                format!("{name} interrupted: {e:#}; verify any partial effects before retrying")
            } else {
                format!("{name} error: {e:#}")
            }
        });
        let msg = Message::result(&call.id, text);
        session.finish_tool(&msg)?;
        self.events
            .tool_event(end, msg.body().unwrap_or_default())?;
        Ok(msg)
    }

    // Only adjacent subagent calls may overlap. Never block waiting for a worker
    // (nested delegation could deadlock); the current thread handles overflow.
    pub(super) fn execute<'s, 'e: 's>(
        &'e self,
        job: &Job,
        session: &Session,
        allowed: &Agents<'e>,
        calls: &[Call],
        bg: Option<&'s thread::Scope<'s, 'e>>,
    ) -> Result<Vec<Message>> {
        let run = |call: &Call| self.tool(job, session, allowed, call, bg);
        if bg.is_some() {
            // Agent calls return at once; their work runs in the background scope.
            return calls.iter().map(run).collect();
        }
        enum Pending<'a> {
            Inline(Result<Message>),
            Background(thread::ScopedJoinHandle<'a, Result<Message>>),
        }
        let mut results = Vec::with_capacity(calls.len());
        for batch in calls.chunk_by(|a, b| {
            subagent::is_call(&a.function.name) && subagent::is_call(&b.function.name)
        }) {
            if batch.len() == 1 {
                results.push(run(&batch[0])?);
                continue;
            }
            thread::scope(|scope| -> Result<()> {
                let mut handles = Vec::new();
                for (i, call) in batch.iter().enumerate() {
                    if i + 1 < batch.len()
                        && let Some(permit) = self.reserve_worker()
                    {
                        handles.push(Pending::Background(scope.spawn(move || {
                            let _permit = permit;
                            run(call)
                        })));
                    } else {
                        handles.push(Pending::Inline(run(call)));
                    }
                }
                for h in handles {
                    results.push(match h {
                        Pending::Inline(msg) => msg,
                        Pending::Background(worker) => {
                            worker.join().expect("agent worker panicked")
                        }
                    }?);
                }
                Ok(())
            })?;
        }
        Ok(results)
    }
}

/// Decodes a call's arguments. A parse failure is reported to the model rather than
/// read as null, which would surface as a misleading schema error.
fn arguments(raw: &str) -> Result<Value> {
    if raw.trim().is_empty() {
        return Ok(json!({}));
    }
    let value = serde_json::from_str::<Value>(raw).map_err(|e| {
        // Only an early end of input means the call was cut off. Anything else is
        // malformed JSON, most often a backslash escape JSON does not allow (\. or \d).
        if e.is_eof() {
            anyhow::anyhow!(
                "invalid JSON arguments ({} bytes, truncated): {e}; resend the complete call",
                raw.len()
            )
        } else {
            anyhow::anyhow!(
                "invalid JSON arguments: {e}; a backslash in a JSON string must be \\\\, \\\" or \\n; fix the escaping and resend"
            )
        }
    })?;
    ensure!(value.is_object(), "tool arguments must be a JSON object");
    Ok(value)
}

fn split(parsed: Result<Value>) -> (Value, Option<anyhow::Error>) {
    parsed.map_or_else(|e| (Value::Null, Some(e)), |v| (v, None))
}

#[cfg(test)]
mod tests {
    use super::arguments;

    #[test]
    fn truncated_arguments_name_the_cause() {
        let err = arguments(r#"{"agent":"x","prompt":"cut of"#).unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("invalid JSON arguments"), "{text}");
        assert!(text.contains("resend the complete call"), "{text}");
    }

    #[test]
    fn bad_escape_is_not_called_truncated() {
        let err = arguments(r#"{"command":"grep '\./scs' README.md"}"#).unwrap_err();
        let text = format!("{err:#}");
        assert!(!text.contains("truncated"), "{text}");
        assert!(text.contains("invalid escape"), "{text}");
    }

    #[test]
    fn accepts_objects_and_empty() {
        assert_eq!(arguments(r#"{"a":1}"#).unwrap()["a"], 1);
        assert!(arguments("").unwrap().as_object().unwrap().is_empty());
        assert!(arguments("null").is_err());
    }
}
