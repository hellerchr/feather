//! The terminal thread owns the screen; the normal agent loop runs each turn.
mod agents;
mod background;
mod btw;
mod commands;
mod diagrams;
mod display;
mod editor;
mod files;
mod history;
mod images;
mod markdown;
mod shells;
mod theme;
mod turn;
use crate::{
    App,
    store::{self, Mode},
};
use anyhow::Result;
use commands::{command, skill_commands};
pub(crate) use diagrams::render_diagram;
use editor::{Action, Editor, Info, Raw, Submission};
use history::{raw_mode, replay, show, show_with, status};
use std::{
    collections::VecDeque,
    env,
    io::{self, IsTerminal},
    path::Path,
};
pub use turn::Turn;
use uuid::Uuid;

fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}
fn color_enabled() -> bool {
    io::stdout().is_terminal()
        && env::var_os("NO_COLOR").is_none()
        && env::var("TERM").as_deref() != Ok("dumb")
}
/// Context bytes left for new input after the transcript.
fn room(app: &App, mode: &Mode) -> usize {
    app.cfg
        .limits
        .context_bytes
        .saturating_sub(mode.transcript_bytes() + 2048)
}

fn startup(app: &App, cwd: &Path, tty: bool) -> Result<()> {
    let catalog = app.catalog(cwd)?;
    if tty {
        show_with(64, raw_mode(), |width| {
            let h = crossterm::terminal::size().map_or(24, |s| s.1);
            format!("{}\n", display::logo(width, h.into()))
        });
    }
    let mut listed = false;
    let mut list = |label: &'static str, names: Vec<String>| {
        if names.is_empty() {
            return;
        }
        listed = true;
        if tty {
            let size = names.iter().map(String::len).sum();
            show_with(size, raw_mode(), move |w| {
                display::inventory(label, &names, w)
            });
        } else {
            show(&display::inventory(label, &names, usize::MAX));
        }
    };
    if app.role == "root" {
        list(
            "Skills",
            skill_commands(&catalog).map(|(name, _)| name).collect(),
        );
    }
    list("MCP", app.cfg.mcp.keys().cloned().collect());
    if tty && listed {
        show("");
    }
    Ok(())
}

fn model_options(app: &App, options: &mut Vec<(String, String)>) {
    options.retain(|(cmd, _)| !cmd.starts_with("/model "));
    for (k, v) in app.cfg.profile_names() {
        options.push((format!("/model {k}"), clean(&v.id)));
    }
}

fn info(app: &App, mode: &Mode, cwd: &Path) -> Result<Info> {
    let label = match app.cfg.model_for(&app.role) {
        Ok(model) => clean(&format!(
            "{} · {}",
            model.id,
            model.effort().unwrap_or("default")
        )),
        Err(_) => "/login or /model".into(),
    };
    let mut options: Vec<(String, String)> = [
        ("/login codex", "ChatGPT subscription"),
        ("/login claude", "Claude subscription via Claude Code"),
        ("/goal status", "show the objective"),
        ("/goal resume", "continue the saved objective"),
        ("/goal clear", "remove the saved objective"),
    ]
    .map(|(cmd, desc)| (cmd.into(), desc.into()))
    .into();
    for &(name, _) in theme::COLORS {
        let current = if name == theme::name() { "current" } else { "" };
        options.push((format!("/theme {name}"), current.into()));
    }
    model_options(app, &mut options);
    for name in [
        "default", "off", "minimal", "low", "medium", "high", "xhigh", "max",
    ] {
        options.push((format!("/effort {name}"), String::new()));
    }
    if app.role == "root" {
        options.extend(skill_commands(&app.catalog(cwd)?));
    }
    let directory = env::var_os("HOME")
        .and_then(|home| cwd.strip_prefix(home).ok())
        .map(|p| Path::new("~").join(p))
        .unwrap_or_else(|| cwd.to_owned());
    Ok(Info {
        directory: clean(&directory.to_string_lossy()).replace(['\n', '\t'], " "),
        options,
        goal: false,
        label,
        room: room(app, mode),
        percent: (100 * mode.transcript_bytes() / app.cfg.limits.context_bytes).min(100),
    })
}

struct Chat {
    editor: Editor,
    background: background::Background,
    queue: VecDeque<Submission>,
    tty: bool,
    quit: bool,
}
impl Chat {
    fn read(&mut self, app: &mut App, mode: &Mode, cwd: &Path) -> Result<Option<Submission>> {
        if let Some(mut line) = self.queue.pop_front() {
            // Everything queued reaches the model together; slash commands still run alone.
            if !line.text.trim_start().starts_with('/') {
                while self
                    .queue
                    .front()
                    .is_some_and(|s| !s.text.trim_start().starts_with('/'))
                {
                    let next = self.queue.pop_front().unwrap();
                    line.text = format!("{}\n\n{}", line.text.trim_end(), next.text);
                    line.images.extend(next.images);
                }
            }
            return Ok(Some(line));
        }
        if !self.tty {
            let mut s = String::new();
            return Ok((io::stdin().read_line(&mut s)? > 0).then_some(Submission {
                text: s,
                images: vec![],
            }));
        }
        let mut info = info(app, mode, cwd)?;
        let _raw = Raw::start()?;
        let mut loaded = false;
        loop {
            if self.editor.picking_model() && app.cfg.finish_profiles() {
                model_options(app, &mut info.options);
            }
            if !loaded && self.editor.resuming() {
                info.options.extend(store::choices()?);
                loaded = true;
            }
            self.poll_background()?;
            self.editor.draw(&info, None, &self.queue)?;
            match self
                .editor
                .read(&info, false, self.background.question.running())?
            {
                change @ (Action::CycleModel | Action::CycleEffort) => {
                    if matches!(change, Action::CycleModel) && app.cfg.finish_profiles() {
                        model_options(app, &mut info.options);
                    }
                    let mut switch = Switch::default();
                    switch.cycle(&mut info, &change);
                    switch.apply(app)?;
                }
                Action::Submit(s) | Action::Steer(s) => {
                    self.editor.clear()?;
                    return Ok(Some(s));
                }
                Action::Quit => {
                    self.editor.clear()?;
                    return Ok(None);
                }
                Action::Resize => self.resize()?,
                _ => (),
            }
        }
    }
}

/// The current request owns its immutable model settings. Apply shortcuts only
/// after it finishes, before dispatching the next queued message.
#[derive(Default)]
struct Switch {
    model: Option<String>,
    effort: Option<String>,
}
impl Switch {
    fn cycle(&mut self, info: &mut Info, action: &Action) {
        let (id, effort) = info
            .label
            .rsplit_once(" · ")
            .unwrap_or((&info.label, "default"));
        if matches!(action, Action::CycleModel) {
            let mut profiles: Vec<_> = info
                .options
                .iter()
                .filter_map(|(cmd, name)| Some((cmd.strip_prefix("/model ")?, name)))
                .collect();
            profiles.dedup_by_key(|(_, id)| *id);
            if profiles.is_empty() {
                return;
            }
            let next = profiles
                .iter()
                .position(|(_, name)| name.as_str() == id)
                .map_or(0, |i| (i + 1) % profiles.len());
            let (alias, name) = profiles[next];
            self.model = Some(alias.into());
            info.label = format!("{name} · {effort}");
        } else {
            let levels = ["default", "off", "low", "medium", "high", "xhigh", "max"];
            let next = levels
                .iter()
                .position(|&s| s == effort || (s == "off" && effort == "none"))
                .map_or(0, |i| (i + 1) % levels.len());
            let level = levels[next];
            self.effort = Some(level.into());
            info.label = format!("{id} · {level}");
        }
    }
    fn apply(self, app: &mut App) -> Result<()> {
        if let Some(name) = self.model {
            app.cfg.select(&name)?;
        }
        if let Some(level) = self.effort {
            app.cfg.set_effort(&level)?;
        }
        Ok(())
    }
}

/// Makes the session for a fresh conversation; with --no-session it lives in a
/// temporary directory kept until exit.
struct Fresh {
    ephemeral: bool,
    temp: Option<tempfile::TempDir>,
}
impl Fresh {
    fn mode(&mut self) -> Result<Mode> {
        if self.ephemeral {
            let dir = tempfile::Builder::new().prefix("feather-").tempdir()?;
            let mode = Mode::Path(dir.path().into());
            self.temp = Some(dir);
            Ok(mode)
        } else {
            Ok(Mode::Managed(Uuid::now_v7()))
        }
    }
}

pub fn run(mut app: App, cwd: &Path, initial: Mode) -> Result<()> {
    let mut fresh = Fresh {
        ephemeral: matches!(initial, Mode::Ephemeral),
        temp: None,
    };
    let mut mode = match initial {
        Mode::Continue => Mode::Resume(store::latest_id()?),
        Mode::New | Mode::Ephemeral => fresh.mode()?,
        other => other,
    };
    let mut chat = Chat {
        editor: Editor::default(),
        background: Default::default(),
        queue: VecDeque::new(),
        tty: io::stdin().is_terminal()
            && io::stdout().is_terminal()
            && env::var("TERM").as_deref() != Ok("dumb"),
        quit: false,
    };
    std::sync::LazyLock::force(&diagrams::WORKER);
    if chat.tty && !fresh.ephemeral && app.cfg.discover_user {
        chat.editor.load_history(cwd);
    }
    theme::load();
    startup(&app, cwd, chat.tty)?;
    if let Mode::Resume(id) = &mode {
        replay(&store::load(
            Uuid::parse_str(id)?,
            cwd,
            app.cfg.limits.context_bytes,
        )?);
    }
    while !chat.quit {
        let Some(line) = chat.read(&mut app, &mode, cwd)? else {
            break;
        };
        let input = line.text.trim();
        if input.is_empty() {
            continue;
        }
        if matches!(command(input).0, "/quit" | "/exit") {
            break;
        }
        if let Err(e) = chat.submit(&mut app, &mut mode, &mut fresh, cwd, input, line.images) {
            status(&format!("error: {e:#}"));
        }
    }
    if mode.transcript().is_some_and(|p| p.is_file()) {
        let flag = match &mode {
            Mode::Managed(id) => Some(format!("--resume {id}")),
            Mode::Resume(id) => Some(format!("--resume {id}")),
            Mode::Path(path) if !fresh.ephemeral => Some(format!("--session {}", path.display())),
            _ => None,
        };
        if let Some(flag) = flag {
            status(&format!("Resume with: feather {flag}"));
        }
    }
    Ok(())
}
