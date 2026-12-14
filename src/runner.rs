mod delegation;
mod prompt;
mod status;
mod tools;

use self::delegation::Parked;
pub use self::status::commas;
use crate::{
    cancel::Cancel,
    catalog::Catalog,
    chat::{Client, Prompt, Usage},
    config::{Config, Model},
    events::{Events, Output},
    goal::{Goal, State},
    mail::Mail,
    mcp,
    message::Message,
    session::Session,
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, atomic::AtomicUsize},
    thread,
    time::Instant,
};

pub struct Runner<'a> {
    pub cancel: Cancel,
    pub client: Client,
    shared: Arc<Shared<'a>>,
}

impl<'a> std::ops::Deref for Runner<'a> {
    type Target = Shared<'a>;

    fn deref(&self) -> &Self::Target {
        &self.shared
    }
}

/// The whole agent tree shares one run, but each agent has its own cancellation scope.
pub struct Shared<'a> {
    pub config: &'a Config,
    cwd: &'a std::path::Path,
    pub catalog: Catalog,
    pub events: Events,
    usage: Mutex<Usage>,
    mcp: Mutex<Option<mcp::Hub>>,
    workers: AtomicUsize,
    parked: Mutex<HashMap<usize, Parked>>,
    mail: Mail,
}

/// Bash agents edit the transcript directly; only non-shell agents can compact.
#[derive(PartialEq)]
enum ContextMode {
    Editable,
    Compact,
    Fixed,
}

/// Per-run state of one agent loop, shared by its steps.
struct Run<'g> {
    id: usize,
    context: ContextMode,
    model: Model,
    goal: Option<&'g str>,
    started: Instant,
    local: Usage,
    reminded: bool,
    progress: Option<crate::progress::Reminder>,
}

pub struct Job<'a> {
    pub id: usize,
    pub role: &'a str,
    pub depth: usize,
    pub shell: bool,
    pub skill: Option<&'a str>,
    /// A profile chosen by the parent's Agent call; overrides the role's model.
    pub model: Option<String>,
}

impl<'a> Runner<'a> {
    pub fn new(
        config: &'a Config,
        cwd: &'a std::path::Path,
        catalog: Catalog,
        events: Events,
    ) -> Self {
        let cancel = events.cancel();
        let client = Client::new(&config.limits, cancel.clone());
        Self {
            cancel,
            client,
            shared: Arc::new(Shared {
                cwd,
                config,
                catalog,
                events,
                usage: Mutex::default(),
                mcp: Mutex::default(),
                workers: AtomicUsize::new(1),
                parked: Mutex::default(),
                mail: Mail::default(),
            }),
        }
    }

    pub fn usage(&self) -> Usage {
        *self.usage.lock().unwrap()
    }

    pub fn run(&self, job: Job, session: &mut Session, task: Message) -> Result<String> {
        // Like Claude Code, the root agent in the terminal runs its agents in the background
        // and stays free to talk; their results arrive as task notifications.
        if job.id == 0 && matches!(self.events.output, Output::Tui(_)) {
            thread::scope(|bg| self.run_in(job, session, task, Some(bg)))
        } else {
            self.run_in(job, session, task, None)
        }
    }

    fn run_in<'s, 'e: 's>(
        &'e self,
        mut job: Job<'e>,
        session: &mut Session,
        task: Message,
        bg: Option<&'s thread::Scope<'s, 'e>>,
    ) -> Result<String> {
        let model = self.model(&job)?;
        let (allowed, mut tools) = self.toolset(&mut job, session)?;
        let goal = match &self.events.output {
            Output::Tui(t) if job.id == 0 => t.goal.as_deref(),
            _ => None,
        };
        if let Some(objective) = goal {
            Goal::save(&session.dir, objective, State::Paused)?;
            self.events.emit(json!({"type":"goal","state":"active"}))?;
            tools.push(Goal::tool());
        }
        let system = self.prompt(
            &job,
            !tools.is_empty() || !session.items().is_empty(),
            goal.is_some(),
        )?;
        let official = job.shell && goal.is_none();
        let mut run = Run {
            id: job.id,
            context: if job.shell {
                ContextMode::Editable
            } else if self.permits(&job, "compact") {
                ContextMode::Compact
            } else {
                ContextMode::Fixed
            },
            model,
            goal,
            started: Instant::now(),
            local: Usage::default(),
            reminded: false,
            // Interactive Freehand sessions default to progress updates: prompt section plus bounded reminders.
            progress: (official && self.interactive(&job)).then(crate::progress::Reminder::new),
        };
        self.open(&job, session, task, official)?;
        let limits = &self.config.limits;
        let mut compact_available = false;
        for turn in 1.. {
            if limits.max_turns > 0 && turn > limits.max_turns {
                break;
            }
            self.cancel.check()?;
            if run.context == ContextMode::Compact
                && !compact_available
                && session.items().len() > 1
            {
                compact_available = true;
                tools.push(Self::compact_tool());
            }
            let Some((mut reply, usage, request_bytes)) =
                self.call_model(&job, &run, session, &system, &tools, turn)?
            else {
                continue;
            };
            run.local.add(usage);
            self.usage.lock().unwrap().add(usage);
            if let Some(objective) = goal
                && let Some(finish) = Goal::finish(&reply)?
            {
                return self.finish_goal(
                    session,
                    objective,
                    &reply,
                    finish.summary,
                    finish.status,
                    turn,
                );
            }
            if reply.tool_calls.is_empty() {
                match self.answered(&mut run, session, reply, turn, bg.is_some())? {
                    Some(answer) => return Ok(answer),
                    None => continue,
                }
            }
            if let Some(p) = run.progress.as_mut() {
                p.observe(reply.body().unwrap_or_default());
            }
            // Some gateways require an empty string instead of null on tool turns.
            reply.push_text("");
            session.plan(&reply)?;
            let results = self.execute(&job, session, &allowed, &reply.tool_calls, bg)?;
            let note =
                self.turn_note(&mut run, session, turn, usage, request_bytes, results.len())?;
            let steer = if job.id == 0 {
                self.events.steer()
            } else {
                vec![]
            };
            session.commit_tools(
                std::iter::once(reply)
                    .chain(results)
                    .chain([Message::note(note)])
                    .chain(steer),
            )?;
        }
        bail!("{} reached max_turns={}", job.role, limits.max_turns)
    }

    /// The job's model: a profile picked by the parent, else the role's configured model.
    fn model(&self, job: &Job) -> Result<Model> {
        match &job.model {
            Some(name) => self.config.profile_model(name),
            None => self.config.role_model(
                job.role,
                self.catalog
                    .roles
                    .get(job.role)
                    .and_then(|r| r.model.as_deref()),
            ),
        }
    }

    /// Append the task, noting a transcript edited or lost since the last run.
    fn open(
        &self,
        job: &Job,
        session: &mut Session,
        mut task: Message,
        official: bool,
    ) -> Result<()> {
        let notes = match &self.events.output {
            Output::Tui(turn) if job.id == 0 => turn.take_shell_notes(),
            _ => None,
        };
        if session.edited() || session.restored_snapshot() {
            let note = if session.edited() {
                "[harness] loaded your edited transcript.json between turns."
            } else {
                "[harness] transcript.json could not be loaded; the previous transcript is used."
            };
            self.events.emit(
                json!({"type":"context_edit","id":job.id,"accepted":session.edited(),"detail":note}),
            )?;
            return session.append(notes.into_iter().chain([Message::note(note.into()), task]));
        }
        if official && session.items().is_empty() {
            task.prepend_text(&self.catalog.context_block(self.cwd, job.depth == 0)?);
            // Freehand writes a headless task to task.md with a trailing newline.
            if job.depth == 0 && matches!(self.events.output, Output::Plain | Output::Json) {
                task.push_text("\n");
            }
        }
        session.append(notes.into_iter().chain([task]))
    }

    /// One model request with its events. `None` means a rejected context edit was reverted
    /// and the turn should be retried.
    fn call_model(
        &self,
        job: &Job,
        run: &Run,
        session: &mut Session,
        system: &Message,
        tools: &[Value],
        turn: usize,
    ) -> Result<Option<(Message, Usage, usize)>> {
        let (id, model) = (run.id, &run.model);
        self.events.emit(json!({
            "type":"model_call", "id":id, "agent":job.role, "model":model.id,
            "turn":turn, "items":session.items().len(), "effort":model.effort()
        }))?;
        let parts = parts(system, session.items(), tools);
        let t = Instant::now();
        let retry = |attempt: usize, reason: &str, delay: std::time::Duration| {
            self.events.emit(json!({
                "type":"retry", "id":id, "turn":turn, "attempt":attempt,
                "reason":reason, "wait_ms":delay.as_millis()
            }))
        };
        let delta =
            (id == 0 && self.events.stream).then_some(|text: &str| self.events.delta(turn, text));
        let prompt = Prompt {
            session_id: session.id,
            system,
            history: session.items(),
            tools,
        };
        let response = self.client.complete(model, prompt, retry, delta);
        let (reply, usage, request_bytes) = match response {
            Ok(reply) => reply,
            Err(e) => {
                self.events.emit(json!({
                    "type":"model_end", "id":id, "turn":turn, "duration_ms":t.elapsed().as_millis(),
                    "ok":false, "error":format!("{e:#}")
                }))?;
                if session.edited() && e.is::<crate::message::ContextRejected>() {
                    session.revert(&e.to_string())?;
                    self.events.emit(json!({
                        "type":"context_edit", "id":id, "turn":turn, "accepted":false,
                        "detail":"Rejected edit; restored prior context"
                    }))?;
                    return Ok(None);
                }
                return Err(e).with_context(|| format!("{} ({}), turn {turn}", job.role, model.id));
            }
        };
        self.cancel.check()?;
        session.accepted();
        self.events.emit(json!({
            "type":"model_end", "id":id, "turn":turn, "duration_ms":t.elapsed().as_millis(),
            "ok":true, "usage":usage, "calls":reply.tool_calls.len(), "request_bytes":request_bytes, "context_window":model.context_window,
            "parts":parts
        }))?;
        Ok(Some((reply, usage, request_bytes)))
    }

    /// The model called finish_goal: record the outcome and return its summary.
    fn finish_goal(
        &self,
        session: &mut Session,
        objective: &str,
        reply: &Message,
        summary: String,
        status: State,
        turn: usize,
    ) -> Result<String> {
        session.append([Message::assistant(summary.clone())])?;
        let state = status.label();
        Goal::save(&session.dir, objective, status)?;
        self.events
            .emit(json!({"type":"goal","state":state,"turn":turn}))?;
        // Some providers emit the summary as both text and a tool argument.
        if self.events.stream && !reply.body().is_some_and(|s| s.contains(summary.trim())) {
            self.events.delta(turn, &summary)?;
        }
        Ok(summary)
    }

    /// A reply without tool calls. Returns the final answer, or `None` when new input
    /// (steering, mail, a goal reminder) continues the loop.
    fn answered(
        &self,
        run: &mut Run,
        session: &mut Session,
        reply: Message,
        turn: usize,
        background: bool,
    ) -> Result<Option<String>> {
        let id = run.id;
        // An external editor may have changed the prefix while waiting for the reply.
        if session.reload().unwrap_or(false) {
            self.events.emit(json!({"type":"context_edit","id":id,"accepted":true,"detail":"Loaded edited transcript before appending the answer."}))?;
        }
        let answer = reply.body().unwrap_or_default().to_owned();
        session.append([reply])?;
        let steer = if id == 0 { self.events.steer() } else { vec![] };
        if !steer.is_empty() {
            session.append(steer)?;
            return Ok(None);
        }
        if let Some((mail, receipts)) = self.mail.wait(id, &self.cancel)? {
            session.received(receipts);
            session.append([Message::note(mail)])?;
            return Ok(None);
        }
        if background && self.mail.has_work(id) {
            let next = self.idle(id, session)?;
            if !next.is_empty() {
                session.append(next)?;
                return Ok(None);
            }
        }
        if run.goal.is_some() {
            let limits = &self.config.limits;
            if !run.reminded
                && (limits.max_turns == 0 || turn < limits.max_turns)
                && (limits.max_requests == 0 || self.client.count() < limits.max_requests)
            {
                run.reminded = true;
                session.append([Message::note("[harness] Continue working toward the goal, or call finish_goal with the verified result or concrete blocker.".into())])?;
                self.events
                    .emit(json!({"type":"goal","state":"continuing","turn":turn}))?;
                return Ok(None);
            }
            self.events
                .emit(json!({"type":"goal","state":"paused","turn":turn}))?;
        }
        Ok(Some(answer))
    }

    /// Idle until an agent reports back or the person says something.
    fn idle(&self, id: usize, session: &mut Session) -> Result<Vec<Message>> {
        self.events.set_idle(true);
        let next = loop {
            if let Err(e) = self.cancel.check() {
                break Err(e);
            }
            let steer = self.events.steer();
            if !steer.is_empty() {
                break Ok(steer);
            }
            if let Some((mail, receipts)) = self.mail.take(id) {
                session.received(receipts);
                break Ok(vec![Message::note(mail)]);
            }
            if !self.mail.has_work(id) {
                break Ok(vec![]);
            }
            self.mail.nap(id, std::time::Duration::from_millis(100));
        };
        self.events.set_idle(false);
        next
    }
}

/// Serialized bytes of each part of a request, for the `/context` breakdown: system prompt,
/// tool definitions, the `<context>` block opening the first message, and the other messages.
fn parts(system: &Message, items: &[Message], tools: &[Value]) -> Value {
    fn bytes(v: &impl serde::Serialize) -> usize {
        serde_json::to_vec(v).map_or(0, |b| b.len())
    }
    let context = items
        .first()
        .and_then(|m| m.body())
        .filter(|b| b.starts_with("<context>"))
        .and_then(|b| b.find("</context>"))
        .map_or(0, |i| i + "</context>".len());
    json!({
        "system": bytes(system),
        "tools": bytes(&tools),
        "context": context,
        "messages": bytes(&items).saturating_sub(context),
    })
}
