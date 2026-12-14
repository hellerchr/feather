mod acp;
mod ask;
mod cancel;
mod catalog;
mod chat;
mod codemode;
mod codex;
mod config;
mod events;
mod goal;
mod journal;
mod mail;
mod mcp;
mod message;
mod progress;
mod runner;
mod session;
mod shell;
mod store;
mod subagent;
mod tui;
mod usage;
mod web;

use anyhow::{Context, Result, bail, ensure};
use catalog::{Catalog, read_text};
use config::Config;
use events::Output;
use runner::{Job, Runner};
use serde_json::json;
use std::time::Instant;
use std::{
    env,
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    process::ExitCode,
};
use store::{Mode, Store};

const HELP: &str = "feather -p TASK [options]
feather --acp [options]
feather [--tui] [options]
  -i, --tui             Interactive chat (automatic on a terminal without -p)
  --acp                 Serve Agent Client Protocol v1 over stdio
  --stream              Stream root assistant text (default with --acp or --tui)
  --no-stream           Request a single JSON completion instead
  -p, --prompt TASK     Single task; use - to read stdin
  --model NAME          Default model ID or configured profile
  --models              List configured model profiles
  --login PROVIDER      Sign in: codex (ChatGPT) or claude (Claude Code)
  --effort LEVEL        Reasoning effort (default/off/low/medium/high/...)
  --config FILE         Settings JSON (legacy TOML supported)
  --skills DIR          Add a trusted directory of skill folders
  --trust-project       Trust project settings, instructions and skills
  --skill NAME          Activate one skill explicitly
  --agent TYPE          Run a role directly instead of the root
  --session DIR         Use a specific session directory
  --continue, -c        Continue the most recent session here
  --resume ID           Resume a stored session here
  --list-sessions       List stored sessions here, newest first
  --no-session          Use a temporary session and discard it on exit
  --no-shell            Disable Bash for the entire agent tree
  --json                Write JSON Lines events instead of plain output
  --check               Validate config and list agent routes without calling a model
  -V, --version         Print version
  -h, --help            Print help";

#[derive(Default)]
enum Command {
    #[default]
    MissingPrompt,
    Acp,
    Tui(Mode),
    ListSessions,
    Models,
    Check,
    Prompt(String, Mode),
}

#[derive(Default)]
struct Args {
    command: Command,
    path: Option<PathBuf>,
    model: Option<String>,
    skill: Option<String>,
    effort: Option<String>,
    stream: Option<bool>,
    skills: Vec<PathBuf>,
    role: String,
    json: bool,
    trust: bool,
    shell: bool,
}

impl Args {
    /// Returns `None` when an argument was fully handled while parsing.
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Option<Self>> {
        let mut a = Args {
            role: "root".to_owned(),
            shell: true,
            ..Args::default()
        };
        let mut modes = Vec::new();
        let mut prompt = None;
        let mut acp = false;
        let mut tui = false;
        let mut list = false;
        let mut models = false;
        let mut check = false;
        while let Some(arg) = args.next() {
            let mut next = || {
                args.next()
                    .with_context(|| format!("missing value for {arg}"))
            };
            match arg.as_str() {
                "--acp" => acp = true,
                "--tui" | "-i" => tui = true,
                "--stream" => a.stream = Some(true),
                "--no-stream" => a.stream = Some(false),
                "--config" => a.path = Some(PathBuf::from(next()?)),
                "--model" => a.model = Some(next()?),
                "--models" => models = true,
                // Internal layout worker: never load project settings or start a session.
                "--render-diagram" => {
                    tui::render_diagram(next()?.parse()?)?;
                    return Ok(None);
                }
                "--login" => {
                    login(&next()?)?;
                    return Ok(None);
                }
                "--effort" => a.effort = Some(next()?),
                "--skills" => a.skills.push(PathBuf::from(next()?)),
                "--skill" => a.skill = Some(next()?),
                "--agent" => a.role = next()?,
                "--session" => modes.push(Mode::Path(next()?.into())),
                "--no-session" => modes.push(Mode::Ephemeral),
                "--continue" | "-c" => modes.push(Mode::Continue),
                "--resume" => modes.push(Mode::Resume(next()?)),
                "--list-sessions" => list = true,
                "-p" | "--prompt" => prompt = Some(next()?),
                "--trust-project" => a.trust = true,
                "--no-shell" => a.shell = false,
                "--json" => a.json = true,
                "--check" => check = true,
                "--version" | "-V" => {
                    println!("feather {}", env!("CARGO_PKG_VERSION"));
                    return Ok(None);
                }
                "--help" | "-h" => {
                    println!("{HELP}");
                    return Ok(None);
                }
                _ => bail!("unknown argument {arg}; see --help"),
            }
        }
        ensure!(
            modes.len() + usize::from(list) <= 1,
            "choose only one session option"
        );
        let one_shot = list || a.json || check || models || prompt.is_some();
        ensure!(
            !acp || (modes.is_empty() && !one_shot),
            "--acp manages prompts, output, and sessions; do not combine it with -p, --json, --check or session flags"
        );
        ensure!(
            !tui || (!acp && !one_shot),
            "--tui cannot be combined with --acp, --json, -p, --check or --list-sessions"
        );
        let mode = modes.pop().unwrap_or(Mode::New);
        a.command = if list {
            Command::ListSessions
        } else if acp {
            Command::Acp
        } else if models {
            Command::Models
        } else if check {
            Command::Check
        } else if let Some(task) = prompt {
            Command::Prompt(task, mode)
        } else if tui || (!a.json && io::stdin().is_terminal() && io::stdout().is_terminal()) {
            Command::Tui(mode)
        } else {
            Command::MissingPrompt
        };
        Ok(Some(a))
    }

    fn load(&self, cwd: &Path) -> Result<App> {
        let mut cfg = Config::load(
            self.path.as_deref(),
            self.model.as_deref(),
            cwd,
            self.trust,
            matches!(self.command, Command::Tui(_)),
        )?;
        if let Some(level) = &self.effort {
            cfg.set_effort(level)?;
        }
        cfg.skills.extend(self.skills.iter().cloned());
        Ok(App {
            stream: self
                .stream
                .unwrap_or(matches!(self.command, Command::Acp | Command::Tui(_))),
            cfg,
            role: self.role.clone(),
            skill: self.skill.clone(),
            shell: self.shell,
            trust: self.trust,
        })
    }
}

fn login(provider: &str) -> Result<()> {
    match provider {
        "codex" | codex::PROVIDER => codex::login(),
        "claude" => {
            let status = std::process::Command::new("claude")
                .args(["auth", "login", "--claudeai"])
                .status()
                .context(config::CLAUDE_START_ERROR)?;
            ensure!(status.success(), "Claude login exited with {status}");
            eprintln!("Use /models to see available profiles.");
            Ok(())
        }
        _ => bail!("choose a provider: codex or claude"),
    }
}

fn start() -> Result<ExitCode> {
    let Some(args) = Args::parse(env::args().skip(1))? else {
        return Ok(ExitCode::SUCCESS);
    };
    if matches!(args.command, Command::ListSessions) {
        store::list(args.json)?;
        return Ok(ExitCode::SUCCESS);
    }
    ensure!(
        args.role == "root" || args.skill.is_none(),
        "use either --agent or --skill"
    );
    if matches!(args.command, Command::Acp) {
        acp::serve(&|cwd: &Path| args.load(cwd))?;
        return Ok(ExitCode::SUCCESS);
    }
    let cwd = env::current_dir()?;
    let app = args.load(&cwd)?;
    match args.command {
        Command::Models => list_models(&app, args.json),
        Command::Tui(mode) => tui::run(app, &cwd, mode)?,
        Command::Check => check_routes(&app, &cwd, args.json)?,
        Command::Prompt(task, mode) => return run_task(&app, &cwd, mode, task, args.json),
        Command::MissingPrompt => bail!("missing -p TASK; see --help"),
        Command::ListSessions | Command::Acp => unreachable!(),
    }
    Ok(ExitCode::SUCCESS)
}

fn list_models(app: &App, json: bool) {
    for (name, model) in app.cfg.profile_names() {
        if json {
            println!("{}", json!({"type":"profile","name":name,"model":model.id}));
        } else {
            println!("{name} -> {}", model.id);
        }
    }
}

fn check_routes(app: &App, cwd: &Path, json: bool) -> Result<()> {
    let catalog = app.catalog(cwd)?;
    for id in std::iter::once("root").chain(catalog.roles.keys().map(String::as_str)) {
        let declared = catalog.roles.get(id).and_then(|r| r.model.as_deref());
        let model = app.cfg.role_model(id, declared)?.id;
        if json {
            println!("{}", json!({"type":"route","agent":id,"model":model}));
        } else {
            println!("{id} -> {model}");
        }
    }
    Ok(())
}

fn run_task(app: &App, cwd: &Path, mode: Mode, mut task: String, json: bool) -> Result<ExitCode> {
    if task == "-" {
        task = read_text(io::stdin().lock(), app.cfg.limits.context_bytes)?;
    }
    ensure!(!task.trim().is_empty(), "empty task");
    let output = if json { Output::Json } else { Output::Plain };
    let result = app.run(cwd, mode, task, output)?;
    let done = result.status == "done";
    if !json {
        if !done {
            eprintln!("error: {}", result.summary);
        } else if app.stream {
            println!();
        } else {
            println!("{}", result.summary);
        }
    }
    Ok(if done {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

struct App {
    stream: bool,
    cfg: Config,
    role: String,
    skill: Option<String>,
    shell: bool,
    trust: bool,
}
struct Outcome {
    status: &'static str,
    summary: String,
}

impl App {
    fn catalog(&self, cwd: &Path) -> Result<Catalog> {
        let catalog = Catalog::discover(&self.cfg, self.trust, cwd)?;
        ensure!(
            self.role == "root" || catalog.roles.contains_key(&self.role),
            "unknown agent {}",
            self.role
        );
        if let Some(id) = &self.skill {
            catalog.check_skill(id)?;
        }
        Ok(catalog)
    }

    fn run(
        &self,
        cwd: &Path,
        mode: Mode,
        task: impl Into<message::Message>,
        output: Output,
    ) -> Result<Outcome> {
        let catalog = self.catalog(cwd)?;
        let mut store = Store::open(
            mode,
            cwd,
            self.cfg.limits.context_bytes,
            &self.role,
            self.skill.as_deref(),
            self.cfg
                .role_model(
                    &self.role,
                    catalog
                        .roles
                        .get(&self.role)
                        .and_then(|r| r.model.as_deref()),
                )?
                .id,
        )?;
        let runner = Runner::new(&self.cfg, cwd, catalog, store.events(output, self.stream)?);
        let started = Instant::now();
        let job = Job {
            id: 0,
            role: &self.role,
            depth: 0,
            shell: self.shell,
            skill: self.skill.as_deref(),
            model: None,
        };
        let result = runner.run(job, &mut store.session, task.into());
        let status = if runner.cancel.requested() {
            "cancelled"
        } else if result.is_ok() {
            "done"
        } else {
            "error"
        };
        // Leave a trace so the next message reads as a follow-up to a stopped turn,
        // not as a second request run together with the first.
        if status == "cancelled" && !store.session.tools_pending() {
            store.session.append([message::Message::note("[harness] The person stopped this turn before it finished. Anything streamed in the stopped reply was not kept.".into(),
            )])?;
        }
        let summary = result.unwrap_or_else(|e| format!("{e:#}"));
        let usage = runner.usage();
        let requests = runner.client.count();
        runner
            .events
            .emit(json!({"type":"result", "status":status, "summary":summary,
            "usage":usage, "requests":requests, "duration_ms":started.elapsed().as_millis()}))?;
        store.finish(status, usage, requests)?;
        Ok(Outcome { status, summary })
    }
}

fn main() -> ExitCode {
    start().unwrap_or_else(|e| {
        eprintln!("error: {e:#}");
        ExitCode::from(2)
    })
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    fn command(flags: &[&str]) -> Result<Command> {
        Ok(Args::parse(flags.iter().map(|s| (*s).to_owned()))?
            .unwrap()
            .command)
    }

    #[test]
    fn one_shot_precedence_and_last_prompt_win() {
        assert!(matches!(
            command(&["--list-sessions", "--models"]),
            Ok(Command::ListSessions)
        ));
        assert!(matches!(
            command(&["--models", "--check"]),
            Ok(Command::Models)
        ));
        assert!(matches!(
            command(&["--check", "-p", "task"]),
            Ok(Command::Check)
        ));
        let prompt = command(&["-p", "old", "-c", "--prompt", "new"]);
        assert!(matches!(prompt, Ok(Command::Prompt(task, Mode::Continue)) if task == "new"));
    }

    #[test]
    fn conflicting_modes_are_rejected() {
        for flags in [
            ["--acp", "-c"],
            ["-i", "--models"],
            ["--acp", "--json"],
            ["--list-sessions", "--no-session"],
        ] {
            assert!(command(&flags).is_err(), "{flags:?}");
        }
    }
}
