//! One agent turn: send updates from the worker and handle them on the terminal thread.
use super::{
    App, Chat, Mode, Switch,
    agents::AgentStart,
    clean,
    display::{self, Live, Tool},
    editor::{self, Action, Info, Raw, Submission},
    files,
    history::{commit_reply, line, note, screen_width, show_input, show_with},
    info,
    shells::Shell,
    store,
};
use crate::{cancel::Cancel, events::Output};
use anyhow::Result;
use serde_json::Value;
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

pub struct Turn {
    pub goal: Option<String>,
    pub cancel: Cancel,
    tx: SyncSender<Update>,
    notices: Arc<Mutex<String>>,
    steer: Arc<Mutex<Vec<Submission>>>,
    /// The agent is only waiting on background agents: Enter goes straight to it.
    pub idle: Arc<AtomicBool>,
    cwd: PathBuf,
}
enum Update {
    Text(String),
    Note(String),
    Goal(String),
    Shell(Shell),
    AgentControl(u64, Cancel),
    Start((u64, String), String),
    End(Tool),
    AgentStart(Box<AgentStart>),
    AgentEnd(u64, bool, u64, String),
    AgentResult(u64, String, String),
    Finish(String, u64),
    /// The main agent's model request finished: its streamed reply is complete.
    ModelEnd,
    Ask(Vec<crate::ask::Question>, mpsc::Sender<Vec<String>>),
}
impl Turn {
    /// Messages sent with Ctrl+Enter since the last call, for the agent's next request.
    pub fn steer(&self) -> Vec<crate::message::Message> {
        let taken = std::mem::take(&mut *self.steer.lock().unwrap());
        self.take_shell_notes()
            .into_iter()
            .chain(taken.into_iter().map(|s| {
                crate::message::Message::user(files::expand(&s.text, &self.cwd), s.images)
            }))
            .collect()
    }
    pub fn take_shell_notes(&self) -> Option<crate::message::Message> {
        let notes = std::mem::take(&mut *self.notices.lock().unwrap());
        (!notes.is_empty()).then(|| crate::message::Message::note(notes))
    }
    fn send(&self, u: Update) -> Result<()> {
        self.tx
            .send(u)
            .map_err(|_| anyhow::anyhow!("terminal closed"))
    }
    pub fn agent_control(&self, id: u64, cancel: Cancel) {
        let _ = self.send(Update::AgentControl(id, cancel));
    }
    pub fn shell_started(
        &self,
        group: rustix::process::Pid,
        command: &str,
        description: &str,
        control: crate::shell::Control,
    ) {
        let _ = self.send(Update::Shell(Shell::new(
            group,
            command,
            description,
            control,
        )));
    }
    pub fn delta(&self, text: &str) -> Result<()> {
        self.cancel.check()?;
        self.send(Update::Text(clean(text)))
    }
    /// Blocks the agent until the person answers; Esc cancels the turn.
    pub fn ask(&self, questions: &[crate::ask::Question]) -> Result<Vec<String>> {
        let (tx, rx) = mpsc::channel();
        self.send(Update::Ask(questions.to_vec(), tx))?;
        self.cancel.wait(&rx, None)
    }
    pub fn update(&self, event: &Value, stream: bool, detail: Option<&str>) -> Result<()> {
        let field = |k: &str| event[k].as_str().unwrap_or_default();
        let number = |k: &str| event[k].as_u64().unwrap_or_default();
        let key = || (number("id"), field("call_id").to_owned());
        let update = match field("type") {
            "tool_start" => {
                let desc = field("description");
                let name = field("name");
                let title = if name == "bash" {
                    detail.unwrap_or(desc).into()
                } else if let Some(arg) = detail.filter(|d| !d.is_empty() && *d != desc) {
                    format!("{name} · {arg}")
                } else if desc.is_empty() || desc == name {
                    name.into()
                } else {
                    format!("{name} · {desc}")
                };
                Update::Start(key(), clean(&title))
            }
            "tool_end" => {
                let mut text = detail.unwrap_or_else(|| field("error"));
                let shell = &event["shell"];
                if shell.is_object()
                    && !shell["timed_out"].as_bool().unwrap_or(false)
                    && let Some((body, last)) = text.rsplit_once('\n')
                    && last.starts_with("[exit 0,")
                {
                    text = body;
                }
                Update::End(Tool {
                    key: key(),
                    title: clean(field("name")),
                    body: clean(text),
                    failed: event["ok"] == false
                        || shell.is_object()
                            && shell["background"] != true
                            && shell["exit_code"] != 0,
                    elapsed_ms: number("duration_ms"),
                })
            }
            "agent_start" => Update::AgentStart(Box::new(AgentStart {
                id: number("id"),
                parent: number("parent"),
                call_id: field("call_id").into(),
                depth: event["depth"].as_u64().unwrap_or(1) as usize,
                kind: clean(field("agent")),
                description: clean(field("description")),
                prompt: clean(detail.unwrap_or_default()),
                path: clean(field("path")),
            })),
            "agent_result" => Update::AgentResult(
                number("parent"),
                field("call_id").into(),
                clean(detail.unwrap_or_default()),
            ),
            "agent_end" => Update::AgentEnd(
                number("id"),
                event["ok"] != false,
                number("duration_ms"),
                clean(field("error")),
            ),
            "goal" => match field("state") {
                "active" => return Ok(()),
                "continuing" => Update::Note("Goal continuing".into()),
                state => Update::Goal(state.into()),
            },
            "retry" => Update::Note(format!(
                "  · retry {}: {}",
                event["attempt"],
                field("reason")
            )),
            "context_edit" => Update::Note(field("detail").to_owned()),
            "model_end" if number("id") == 0 => Update::ModelEnd,
            "result" => {
                let status = field("status");
                if !stream && status == "done" {
                    self.delta(field("summary"))?;
                }
                if status == "error" {
                    self.send(Update::Note(format!("error: {}", field("summary"))))?;
                }
                Update::Finish(status.to_owned(), number("duration_ms"))
            }
            _ => return Ok(()),
        };
        self.send(update)
    }
}

/// One turn in flight: what the agent was given and what the screen tracks meanwhile.
pub(super) struct Running<'a> {
    pub(super) app: &'a App,
    pub(super) mode: &'a Mode,
    pub(super) cwd: &'a Path,
    cancel: Cancel,
    steer: Arc<Mutex<Vec<Submission>>>,
    idle: Arc<AtomicBool>,
    /// The turn pursues a goal.
    active: bool,
    info: Info,
    live: Live,
    goal_status: Option<String>,
    pub(super) switch: Switch,
    asked: Option<mpsc::Sender<Vec<String>>>,
}
impl Running<'_> {
    /// Count a message sent mid-turn against the room left for input.
    fn reserve(&mut self, s: &Submission) {
        self.info.room = self.info.room.saturating_sub(s.byte_len());
    }
}

impl Chat {
    pub(super) fn turn(
        &mut self,
        app: &mut App,
        mode: &Mode,
        cwd: &Path,
        task: crate::message::Message,
        goal: Option<String>,
    ) -> Result<()> {
        let (tx, rx) = mpsc::sync_channel(64);
        let cancel = Cancel::enabled();
        let active = goal.is_some();
        let steer = Arc::new(Mutex::new(Vec::new()));
        let idle = Arc::new(AtomicBool::new(false));
        let output = Output::Tui(Turn {
            goal,
            cancel: cancel.clone(),
            tx,
            notices: self.background.notices.clone(),
            steer: steer.clone(),
            idle: idle.clone(),
            cwd: cwd.to_path_buf(),
        });
        let mut info = info(app, mode, cwd)?;
        if active {
            info.options
                .insert(0, ("/goal pause".into(), "pause now (Esc)".into()));
        }
        let _raw = self.tty.then(Raw::start).transpose()?;
        info.goal = active;
        let agent = &*app;
        let mut t = Running {
            app: agent,
            mode,
            cwd,
            cancel,
            steer,
            idle,
            active,
            info,
            live: Live::new(),
            goal_status: None,
            switch: Switch::default(),
            asked: None,
        };
        thread::scope(|scope| -> Result<()> {
            let worker = scope.spawn(move || agent.run(cwd, mode.clone(), task, output));
            self.pump(&mut t, &rx)?;
            self.editor.picker = None;
            self.editor.agents.finish();
            if self.tty {
                self.editor.clear()?;
            }
            commit_reply(&mut t.live.stream, self.tty);
            let result = worker.join().unwrap();
            // A steer that arrived after the last request runs next instead of being lost.
            for s in std::mem::take(&mut *t.steer.lock().unwrap())
                .into_iter()
                .rev()
            {
                self.queue.push_front(s);
            }
            result?;
            Ok(())
        })?;
        t.switch.apply(app)
    }

    /// Show agent updates and handle keys until the agent hangs up.
    fn pump(&mut self, t: &mut Running, rx: &mpsc::Receiver<Update>) -> Result<()> {
        let mut dirty = true;
        let mut last_tick = Instant::now();
        loop {
            let update = if self.tty {
                match rx.try_recv() {
                    Ok(update) => update,
                    Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                    Err(mpsc::TryRecvError::Empty) => {
                        if dirty || last_tick.elapsed() >= Duration::from_millis(100) {
                            last_tick = Instant::now();
                            self.draw_live(t)?;
                            dirty = false;
                        }
                        dirty |= self.busy_key(t)?;
                        continue;
                    }
                }
            } else {
                let Ok(update) = rx.recv() else {
                    return Ok(());
                };
                update
            };
            // Stream fragments arrive through the same bounded channel as tool events.
            self.show_update(t, update)?;
            dirty = true;
        }
    }

    fn draw_live(&mut self, t: &mut Running) -> Result<()> {
        if self.editor.resuming()
            && !t
                .info
                .options
                .iter()
                .any(|(s, _)| s.starts_with("/resume "))
        {
            t.info.options.extend(store::choices()?);
        }
        self.poll_background()?;
        t.live.agents = self.editor.agents.running();
        t.live.waiting = t.idle.load(Ordering::Relaxed);
        t.live.rows = self.editor.agents.live(screen_width(), 12);
        self.editor.draw(&t.info, Some(&mut t.live), &self.queue)?;
        Ok(())
    }

    /// Handle one key while the agent works; false when there was none.
    fn busy_key(&mut self, t: &mut Running) -> Result<bool> {
        // While background agents run, Enter reaches the agent at its next step.
        let action = match self.editor.read(&t.info, true, false)? {
            Action::Submit(s) | Action::Steer(s) if s.text.starts_with('!') => {
                self.editor.clear()?;
                if let Err(e) = self.direct(t.app, t.cwd, &s.text[1..], &s.images) {
                    super::status(&format!("error: {e:#}"));
                }
                return Ok(true);
            }
            Action::Submit(s)
                if (t.idle.load(Ordering::Relaxed) || self.editor.agents.running() > 0)
                    && !s.text.is_empty()
                    && self.queue.is_empty()
                    && !s.text.trim_start().starts_with('/') =>
            {
                Action::Steer(s)
            }
            action => action,
        };
        match action {
            Action::Idle => return Ok(false),
            Action::Retrieve => {
                let queued = self.queue.pop_back();
                if let Some(s) = &queued {
                    t.info.room = t.info.room.saturating_add(s.byte_len());
                }
                self.editor.retrieve(queued);
            }
            Action::Quit => {
                self.quit = true;
                t.cancel.request();
            }
            Action::Interrupt => t.cancel.request(),
            Action::Submit(s)
                if t.active && matches!(s.text.trim(), "/goal pause" | "/goal clear") =>
            {
                t.cancel.request();
                if s.text.trim() == "/goal clear" {
                    self.queue.push_front(s);
                }
            }
            change @ (Action::CycleModel | Action::CycleEffort) => {
                t.switch.cycle(&mut t.info, &change);
            }
            Action::Answered(pairs) => {
                self.editor.clear()?;
                for (question, answer) in &pairs {
                    note(&format!("· {question} → {answer}"));
                }
                if let Some(reply) = t.asked.take() {
                    let _ = reply.send(pairs.into_iter().map(|p| p.1).collect());
                }
            }
            Action::Resize => self.resize()?,
            Action::Submit(s) if s.text.trim().starts_with('/') => {
                if !self.busy_command(t, s.text.trim())? {
                    t.reserve(&s);
                    self.queue.push_back(s);
                }
            }
            Action::Steer(s) => {
                let s = if s.text.is_empty() {
                    // Queued input was already reserved. Never send a slash command as text.
                    let Some(next) = self.queue.pop_front_if(|s| !s.text.starts_with('/')) else {
                        return Ok(true);
                    };
                    next
                } else {
                    t.reserve(&s);
                    s
                };
                self.editor.clear()?;
                commit_reply(&mut t.live.stream, self.tty);
                show_input(&s.text, true);
                t.steer.lock().unwrap().push(s);
            }
            Action::Submit(s) if !s.text.is_empty() => {
                t.reserve(&s);
                self.queue.push_back(s);
            }
            _ => (),
        }
        Ok(true)
    }

    fn show_update(&mut self, t: &mut Running, update: Update) -> Result<()> {
        match update {
            Update::AgentControl(id, cancel) => self.editor.agents.control(id, cancel),
            Update::Shell(shell) => self.editor.shells.start(shell),
            Update::Goal(state) => t.goal_status = Some(state),
            // Subagent activity stays out of the scrollback; Ctrl+T shows it.
            Update::Start(key, title) if key.0 != 0 && self.tty => {
                self.editor.agents.tool_start(key, title);
            }
            Update::End(tool) if tool.key.0 != 0 && self.tty => {
                if crate::subagent::is_call(&tool.title) {
                    self.editor
                        .agents
                        .answer(tool.key.0, &tool.key.1, &tool.body);
                }
                self.editor.agents.tool_end(tool);
            }
            Update::AgentStart(a) => self.editor.agents.start(*a),
            Update::AgentEnd(id, ok, ms, error) => self.editor.agents.end(id, ok, ms, error),
            Update::AgentResult(parent, call_id, text) => {
                self.editor.agents.answer(parent, &call_id, &text);
            }
            Update::Text(s) => {
                if self.tty {
                    t.live.stream.push(&s);
                } else {
                    print!("{s}");
                    io::stdout().flush()?;
                }
            }
            update => {
                if self.tty {
                    self.editor.clear()?;
                }
                commit_reply(&mut t.live.stream, self.tty);
                self.commit_update(t, update)?;
            }
        }
        Ok(())
    }

    /// Updates that end the streamed reply and add to the scrollback.
    fn commit_update(&mut self, t: &mut Running, update: Update) -> Result<()> {
        match update {
            Update::Start(key, title) => {
                if !self.tty {
                    line(&title, false);
                }
                t.live.active.push((key, title));
            }
            Update::End(tool) => self.commit_tool(&mut t.live, tool),
            Update::Note(text) => {
                if self.tty {
                    note(&clean(&text));
                } else {
                    line(&clean(&text), false);
                }
            }
            Update::Ask(questions, reply) => {
                if self.tty {
                    self.editor.picker = Some(editor::Picker::new(questions));
                    t.asked = Some(reply);
                } else {
                    let _ = reply.send(ask_plain(&questions)?);
                }
            }
            Update::Finish(state, ms) => {
                if self.tty {
                    let status = t.goal_status.as_deref().unwrap_or(&state);
                    line(&display::completion(status, ms), true);
                    line("", true);
                } else {
                    println!();
                    if let Some(state) = &t.goal_status {
                        println!("Goal {state}");
                    }
                }
            }
            _ => (),
        }
        Ok(())
    }

    fn commit_tool(&mut self, live: &mut Live, mut tool: Tool) {
        let delegated = crate::subagent::is_call(&tool.title);
        if let Some(index) = live.active.iter().position(|(key, _)| key == &tool.key) {
            tool.title = live.active.remove(index).1;
        }
        if delegated
            && let Some(agent) = self
                .editor
                .agents
                .answer(tool.key.0, &tool.key.1, &tool.body)
        {
            tool.title = format!("Agent · {} · {}", agent.title(), display::uses(agent.tools));
        }
        if self.tty {
            let size = tool.title.len() + tool.body.len();
            let card = tool.clone();
            self.editor.details.push(tool);
            show_with(size, true, move |w| display::compact(&card, w));
        } else if tool.failed {
            line(&tool.body, false);
        }
    }
}

/// Without a terminal, list the options and read one line per question:
/// an option number, several comma-separated numbers, or free text.
fn ask_plain(questions: &[crate::ask::Question]) -> Result<Vec<String>> {
    let mut answers = vec![];
    for q in questions {
        line(&q.question, false);
        for (i, o) in q.options.iter().enumerate() {
            line(
                format!("  {}. {} {}", i + 1, o.label, o.description).trim_end(),
                false,
            );
        }
        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        let input = input.trim();
        let picked: Option<Vec<_>> = input
            .split(',')
            .map(|n| {
                n.trim()
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| q.options.get(n.wrapping_sub(1)))
            })
            .map(|o| o.map(|o| o.label.as_str()))
            .collect();
        answers.push(match picked {
            Some(labels) if !labels.is_empty() => labels.join(", "),
            _ => input.to_owned(),
        });
    }
    Ok(answers)
}
