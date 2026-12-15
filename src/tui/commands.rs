//! Slash commands and dispatch of submitted prompts, both idle and mid-turn.
use super::{
    App, Chat, Fresh, Mode, clean, color_enabled,
    editor::{MUTED, paint},
    files,
    history::{raw_mode, repaint, replay, show, show_input, status},
    images, room, startup, store, theme,
    turn::Running,
};
use crate::goal::{Goal, State};
use anyhow::{Context, Result, ensure};
use std::{env, path::Path};
use uuid::Uuid;

pub(super) const COMMANDS: &[(&str, &str)] = &[
    ("/new", "start a fresh conversation"),
    ("/goal", "start an objective, show it, resume or clear"),
    ("/model", "switch the model"),
    ("/model default", "save a profile as the startup model"),
    ("/models", "list configured profiles"),
    ("/login", "sign in to a provider"),
    ("/effort", "change reasoning effort"),
    ("/theme", "choose the accent color"),
    ("/btw", "ask a separate, read-only question"),
    ("/agents", "browse this session's subagents (Ctrl+T)"),
    ("/shells", "inspect live and recent shells (Ctrl+B)"),
    ("/skills", "list available skills"),
    ("/mcp", "list MCP servers"),
    ("/resume", "resume a session"),
    ("/sessions", "list saved sessions"),
    ("/status", "show model and session"),
    ("/usage", "show Claude and Codex subscription limits"),
    ("/image", "attach an image file (Ctrl+V to paste)"),
    ("/context", "show what fills the context window"),
    ("/context edit", "edit the session transcript in $EDITOR"),
    ("/clear", "clear the screen, keep context"),
    ("/help", "show controls"),
    ("/quit", "exit Feather"),
];

/// Split `/cmd arg` into the command and its trimmed argument.
pub(super) fn command(input: &str) -> (&str, &str) {
    let (cmd, arg) = input
        .split_once(char::is_whitespace)
        .map_or((input, ""), |(cmd, arg)| (cmd, arg.trim()));
    if cmd == "/model" && arg.split_whitespace().next() == Some("default") {
        return ("/model default", arg["default".len()..].trim_start());
    }
    (cmd, arg)
}
pub(super) fn skill_commands(
    catalog: &crate::catalog::Catalog,
) -> impl Iterator<Item = (String, String)> + '_ {
    catalog.skills().filter_map(|(id, description)| {
        let cmd = format!("/{id}");
        if matches!(id, "exit" | "skill") || COMMANDS.iter().any(|(name, _)| *name == cmd) {
            return None;
        }
        Some((
            cmd,
            clean(description)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        ))
    })
}

fn show_status(app: &App, mode: &Mode, cwd: &Path) -> Result<()> {
    let session = match mode {
        Mode::Managed(id) => id.to_string(),
        Mode::Resume(id) => id.clone(),
        Mode::Path(path) => path.display().to_string(),
        _ => "temporary".into(),
    };
    let catalog = app.catalog(cwd)?;
    let shell = app.shell && catalog.roles.get(&app.role).is_none_or(|r| r.shell);
    let declared = catalog
        .roles
        .get(&app.role)
        .and_then(|r| r.model.as_deref());
    let model = app.cfg.role_model(&app.role, declared)?;
    status(&format!(
        "Feather · {} · effort {} · {} · {}",
        model.id,
        model.effort().unwrap_or("default"),
        app.skill.as_deref().unwrap_or(&app.role),
        cwd.display()
    ));
    status(&format!("session {session} · /help"));
    if shell || !app.cfg.mcp.is_empty() {
        let tools = match (shell, app.cfg.mcp.is_empty()) {
            (true, true) => "Bash",
            (true, false) => "Bash and MCP",
            _ => "MCP",
        };
        status(&format!("{tools} enabled without confirmation."));
    }
    Ok(())
}

impl Chat {
    /// Run one line from the composer: a command, or a turn for the agent.
    pub(super) fn submit(
        &mut self,
        app: &mut App,
        mode: &mut Mode,
        fresh: &mut Fresh,
        cwd: &Path,
        input: &str,
        images: Vec<String>,
    ) -> Result<()> {
        if self.tty
            && let Some(command) = input.strip_prefix('!')
        {
            return self.direct(app, cwd, command, &images);
        }
        let (cmd, arg) = command(input);
        if matches!(cmd, "/model" | "/models" | "/model default" | "/login") {
            app.cfg.finish_profiles();
        }
        if immediate(self, app, mode, cwd, cmd, arg, false)? {
            return Ok(());
        }
        match cmd {
            "/goal" if arg == "clear" => {
                Goal::clear(mode)?;
                status("Goal cleared.");
            }
            "/login" => {
                ensure!(self.tty, "/login requires an interactive terminal");
                ensure!(images.is_empty(), "/login does not take attachments");
                crate::login(arg)?;
                app.cfg.add_subscription_profiles(false, None);
            }
            "/model" => app.cfg.select(arg)?,
            "/effort" => app.cfg.set_effort(arg)?,
            "/new" => {
                *mode = fresh.mode()?;
                self.reset_background();
                self.clear_screen()?;
                if self.tty {
                    startup(app, cwd, true)?;
                }
            }
            "/resume" => {
                ensure!(
                    !fresh.ephemeral,
                    "--no-session cannot resume saved sessions"
                );
                let id = Uuid::parse_str(arg)?;
                replay(&store::load(id, cwd, app.cfg.limits.context_bytes)?);
                self.editor.details = Default::default();
                self.reset_background();
                *mode = Mode::Resume(id.to_string());
            }
            "/image" => {
                ensure!(self.tty, "/image requires an interactive terminal");
                let limit = room(app, mode);
                let image = if arg.is_empty() {
                    images::clipboard(limit)?
                } else {
                    images::file(arg.trim_matches(['\'', '"']), limit)?
                };
                self.editor.attach(image);
            }
            "/context" if arg == "edit" => edit_context(mode, self.tty)?,
            _ => self.prompt(app, mode, cwd, input, images)?,
        }
        Ok(())
    }

    /// Send the input to the agent, as a goal or a skill invocation when it starts with one.
    fn prompt(
        &mut self,
        app: &mut App,
        mode: &Mode,
        cwd: &Path,
        input: &str,
        images: Vec<String>,
    ) -> Result<()> {
        ensure!(
            input.len() <= app.cfg.limits.context_bytes,
            "input exceeds context limit"
        );
        let (cmd, arg) = command(input);
        let goal = goal_objective(mode, cmd, arg)?;
        let mut task = goal.as_deref().unwrap_or(input);
        let invocation = cmd
            .strip_prefix('/')
            .filter(|name| !name.is_empty() && !name.contains('/'));
        let original = if let Some(name) = invocation.filter(|_| goal.is_none()) {
            ensure!(
                app.role == "root" && skill_commands(&app.catalog(cwd)?).any(|(c, _)| c == cmd),
                "unknown command {cmd}; see /help or /skills"
            );
            if !arg.is_empty() {
                task = arg;
            }
            Some(app.skill.replace(name.into()))
        } else {
            None
        };
        if self.tty {
            show_input(input, raw_mode());
        }
        let task = crate::message::Message::user(files::expand(task, cwd), images);
        self.poll_background()?;
        app.cfg.finish_profiles();
        let result = self.turn(app, mode, cwd, task, goal);
        if let Some(previous) = original {
            app.skill = previous;
        }
        result
    }

    /// Run a slash command during a turn; false when it has to wait in the queue.
    pub(super) fn busy_command(&mut self, t: &mut Running, input: &str) -> Result<bool> {
        let (cmd, arg) = command(input);
        self.editor.clear()?;
        Ok(match (cmd, arg.is_empty()) {
            ("/model", false) => {
                t.switch.model = Some(arg.into());
                true
            }
            ("/effort", false) => {
                t.switch.effort = Some(arg.into());
                true
            }
            _ => immediate(self, t.app, t.mode, t.cwd, cmd, arg, true).unwrap_or_else(|e| {
                status(&format!("error: {e:#}"));
                true
            }),
        })
    }
}

fn show_models(app: &App) {
    if let Ok(model) = app.cfg.model_for(&app.role) {
        status(&format!("Current: {}", model.id));
    } else {
        status("No model selected · /login or /model");
    }
    for (name, m) in app.cfg.profile_names() {
        let title = m.description.iter().map(|d| format!(" · {d}"));
        let context = m
            .context_window
            .map(|c| format!(" · {}k context", c / 1000));
        let details: String = title.chain(context).collect();
        status(&format!("  {name} → {}{details}", m.id));
    }
}

fn show_help() {
    for (name, desc) in COMMANDS {
        status(&format!("  {name:<12} {desc}"));
    }
    status(
        "F2 click web link · Ctrl+R search · Ctrl+S stash · Ctrl+_ undo · Ctrl+Y yank\n!command run locally · Ctrl+X Ctrl+B background shell\n↑↓ select/history · Tab model · Shift+Tab effort · Tab completes slash commands\nAlt+Enter newline · Ctrl+Enter steers with draft or next queued message · @ file · Ctrl+V image · Ctrl+O expand tools · Ctrl+T subagents · Ctrl+B shells · Alt+1-9 open running agent · PgUp/PgDn scroll\nEnter queues messages (slash commands run at once) · Esc stops this turn · Ctrl+C clears draft or quits if empty · Ctrl+D exits on empty input",
    );
}

/// Commands that only show something or change the view. They run at once,
/// even while a turn is busy, instead of waiting in the queue.
fn immediate(
    chat: &mut Chat,
    app: &App,
    mode: &Mode,
    cwd: &Path,
    cmd: &str,
    arg: &str,
    busy: bool,
) -> Result<bool> {
    match cmd {
        "/help" => show_help(),
        "/clear" if !busy => chat.clear_screen()?,
        "/theme" if arg.is_empty() => {
            for &(name, color) in theme::COLORS {
                let current = if name == theme::name() {
                    " · current"
                } else {
                    ""
                };
                show(&format!("  {} {name}{current}", paint(color, "●")));
            }
        }
        "/theme" => {
            let old = theme::accent();
            theme::select(arg)?;
            chat.editor.details.invalidate();
            if chat.tty && color_enabled() {
                repaint(old)?;
            }
            show(&format!(
                "  {} {}",
                paint(theme::accent(), "●"),
                theme::name()
            ));
        }
        "/goal" if matches!(arg, "" | "status" | "pause") => {
            if let Some(goal) = Goal::load(mode)? {
                status(&format!("Goal {} · {}", goal.state.label(), goal.objective));
            } else {
                status("/goal <objective>  ·  /goal resume  ·  /goal clear");
            }
        }
        "/status" => show_status(app, mode, cwd)?,
        "/context" if arg != "edit" => show_context(mode),
        "/usage" => show_usage(),
        "/model default" if !arg.is_empty() => {
            app.cfg.save_default(arg)?;
            status(&format!(
                "Startup model saved: {arg} · current session unchanged"
            ));
        }
        "/models" | "/model" | "/model default" if arg.is_empty() => show_models(app),
        "/effort" if arg.is_empty() => {
            let selected = app.cfg.model_for(&app.role)?;
            status(&format!(
                "effort {}",
                selected.effort().unwrap_or("default")
            ));
        }
        "/sessions" | "/resume" if arg.is_empty() => store::list(false)?,
        "/skills" => {
            ensure!(app.role == "root", "skills are unavailable with --agent");
            let catalog = app.catalog(cwd)?;
            let mut skills = skill_commands(&catalog).peekable();
            if skills.peek().is_none() {
                status("No skills configured.");
            }
            for (cmd, description) in skills {
                status(&format!("  {cmd:<14} {description}"));
            }
        }
        "/btw" => {
            ensure!(chat.tty, "/btw requires an interactive terminal");
            chat.background.question.start(app, mode, arg)?;
            status("/btw · asking separately…");
        }
        "/shells" => {
            if !chat.editor.shells.toggle() {
                status("No shells yet.");
            }
        }
        "/agents" => {
            if !chat.editor.agents.toggle() {
                status("No subagents yet.");
            }
        }
        "/mcp" => {
            if app.cfg.mcp.is_empty() {
                status("No MCP servers configured.");
            }
            for (name, server) in &app.cfg.mcp {
                status(&format!(
                    "  {name}  {}",
                    server.description.as_deref().unwrap_or("")
                ));
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn show_context(mode: &Mode) {
    let Some(u) = mode.usage() else {
        status("No usage yet.");
        return;
    };
    let n = crate::runner::commas;
    status(&format!("Context · {}", u.model));
    if let Some((used, window)) = u.context {
        status(&format!(
            "  Used      {}  {} / {} ({}%)",
            bar(used, window, 20),
            n(used),
            n(window),
            percent(used, window)
        ));
        if let Some(bytes) = u.parts {
            let labels = ["System", "Tools", "Project", "Messages"];
            for (label, tokens) in labels.into_iter().zip(split(used, bytes)) {
                status(&format!(
                    "    {label:<8}{}  ~{} ({}%)",
                    bar(tokens, window, 20),
                    n(tokens),
                    percent(tokens, window)
                ));
            }
            let free = window.saturating_sub(used);
            status(&format!(
                "    {:<8}{}  {} ({}%)",
                "Free",
                bar(free, window, 20),
                n(free),
                percent(free, window)
            ));
            status("    ~ estimated by size · Project: AGENTS.md, skills, environment");
        }
    }
    let cached = u.usage.cached_tokens();
    status(&format!(
        "  Input     {}  (cached {} · {}%)",
        n(u.usage.prompt_tokens),
        n(cached),
        percent(cached, u.usage.prompt_tokens)
    ));
    status(&format!("  Output    {}", n(u.usage.completion_tokens)));
    status(&format!(
        "  Requests  {} · runs {} · model time {}",
        n(u.requests as u64),
        n(u.runs),
        duration(u.model_ms)
    ));
    if let Some((last, requests)) = u.last_run {
        status(&format!(
            "  Last run  in {} (cached {}) · out {} · {} requests",
            n(last.prompt_tokens),
            n(last.cached_tokens()),
            n(last.completion_tokens),
            n(requests as u64)
        ));
    }
}

/// Split `total` tokens across parts in proportion to their bytes.
fn split(total: u64, bytes: [u64; 4]) -> [u64; 4] {
    let sum = u128::from(bytes.iter().sum::<u64>());
    bytes.map(|b| {
        (u128::from(total) * u128::from(b))
            .checked_div(sum)
            .map_or(0, |t| u64::try_from(t).unwrap_or(u64::MAX))
    })
}

/// Subscription limits for Claude and Codex.
fn show_usage() {
    for (provider, plan) in crate::usage::report() {
        let plan = match plan {
            Ok(plan) => plan,
            Err(e) => {
                status(&format!("{provider} · {e:#}"));
                continue;
            }
        };
        let heading = plan.name.map_or_else(
            || provider.to_owned(),
            |name| format!("{provider} · {name}"),
        );
        show(&paint(theme::accent(), &clean(&heading)));
        if plan.limits.is_empty() {
            status("  no limits reported");
        }
        for l in plan.limits {
            let reset = l
                .resets_in
                .map(|s| format!("  resets in {}", crate::usage::until(s)))
                .unwrap_or_default();
            let detail = format!(
                "{}  {:>3.0}%{reset}",
                bar(l.percent.clamp(0.0, 100.0) as u64, 100, 20),
                l.percent
            );
            show(&format!(
                "  {:<14}{}",
                clean(&l.label),
                paint(MUTED, &clean(&detail))
            ));
        }
    }
}

fn percent(part: u64, whole: u64) -> u64 {
    part.saturating_mul(100)
        .checked_div(whole)
        .unwrap_or_default()
}

/// A `width`-cell bar filled to `part / whole`.
fn bar(part: u64, whole: u64, width: usize) -> String {
    let filled = (percent(part, whole).min(100) as usize * width + 50) / 100;
    "█".repeat(filled) + &"░".repeat(width - filled)
}

fn duration(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m {}s", s / 60, s % 60),
        _ => format!("{}h {}m", s / 3600, s / 60 % 60),
    }
}

/// The objective a `/goal` input starts or resumes, if it is one.
fn goal_objective(mode: &Mode, cmd: &str, arg: &str) -> Result<Option<String>> {
    let objective = match (cmd, arg) {
        ("/goal", "resume") => {
            let goal = Goal::load(mode)?.context("no saved goal")?;
            ensure!(
                !matches!(goal.state, State::Complete),
                "goal is already complete"
            );
            goal.objective
        }
        ("/goal", objective) => objective.to_owned(),
        _ => return Ok(None),
    };
    ensure!(
        objective.len() <= 8192 && !objective.trim().is_empty(),
        "goal must be 1–8192 bytes"
    );
    Ok(Some(objective))
}

/// Open the session transcript in the person's editor.
fn edit_context(mode: &Mode, tty: bool) -> Result<()> {
    let Some(path) = mode.transcript().filter(|p| p.is_file()) else {
        status("No context yet.");
        return Ok(());
    };
    status(&path.display().to_string());
    if tty {
        let editor = env::var_os("VISUAL")
            .or_else(|| env::var_os("EDITOR"))
            .unwrap_or_else(|| "vi".into());
        ensure!(
            std::process::Command::new(editor)
                .arg(path)
                .status()?
                .success(),
            "editor exited unsuccessfully"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{bar, duration, percent, split};

    #[test]
    fn usage_formatting() {
        assert_eq!(percent(1, 0), 0);
        assert_eq!(percent(42_414, 272_000), 15);
        assert_eq!(bar(0, 0, 4), "░░░░");
        assert_eq!(bar(1, 2, 4), "██░░");
        assert_eq!(bar(9, 4, 4), "████");
        assert_eq!(duration(5_400), "5s");
        assert_eq!(duration(246_000), "4m 6s");
        assert_eq!(duration(3_720_000), "1h 2m");
        assert_eq!(split(100, [1, 1, 2, 0]), [25, 25, 50, 0]);
        assert_eq!(split(5, [0; 4]), [0; 4]);
    }
}
