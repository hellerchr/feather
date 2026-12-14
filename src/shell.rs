use crate::cancel::Cancel;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env,
    fs::File,
    io::{Read, Seek, SeekFrom},
    os::unix::process::{CommandExt, ExitStatusExt},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use tempfile::{Builder, NamedTempFile};

mod task;
pub use task::Control;
use task::{Process, State};

#[cfg(has_shell_compact)]
#[rustfmt::skip] // rustfmt follows disabled modules even after directory removal.
mod compact;

const EXCERPT_BYTES: usize = 4_000_000;

// Exact model-facing function from microsoft/freehand 67a9683, runtime/agent.py
// tool_specs(user), wrapped for the Chat Completions API.
pub fn tool() -> Value {
    let mut spec: Value =
        serde_json::from_str(include_str!("bash.json")).expect("embedded Bash schema");
    let user = env::var("USER")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let uid = rustix::process::geteuid().as_raw();
            std::fs::read_to_string("/etc/passwd")
                .ok()
                .and_then(|db| {
                    db.lines().find_map(|line| {
                        let mut fields = line.split(':');
                        let user = fields.next()?;
                        (fields.nth(1)?.parse::<u32>().ok()? == uid).then(|| user.to_owned())
                    })
                })
                .unwrap_or_else(|| uid.to_string())
        });
    spec["description"] = spec["description"]
        .as_str()
        .unwrap()
        .replace("{user}", &user)
        .into();
    json!({"type":"function","function":spec})
}

pub fn configure(dir: &Path, cwd: &Path, timeout: u64) -> Result<()> {
    let path = dir.join("config.json");
    if path.try_exists()? {
        let prior: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        ensure!(
            prior.get("workdir").is_some()
                && prior.get("bash_timeout_s").is_some()
                && prior.as_object().is_some_and(|o| o.len() == 2),
            "session config.json is not Feather shell metadata"
        );
        if prior["workdir"] == cwd.to_string_lossy().as_ref() && prior["bash_timeout_s"] == timeout
        {
            return Ok(());
        }
    }
    let tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(
        tmp.as_file(),
        &json!({"workdir":cwd,"bash_timeout_s":timeout}),
    )?;
    tmp.persist(path)?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bash {
    pub command: String,
    timeout_s: Option<Value>,
    #[serde(default)]
    pub description: String,
}

#[derive(Serialize)]
pub struct Outcome {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub background: bool,
    #[serde(skip)]
    pub text: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub output_bytes: u64,
    pub output: Option<std::path::PathBuf>,
}

pub struct Limits {
    pub timeout: u64,
    pub output: Option<usize>,
    #[cfg(has_shell_compact)]
    pub compact: bool,
}

pub fn direct(
    command: &str,
    dir: &Path,
    cwd: &Path,
    limits: Limits,
) -> Result<(rustix::process::Pid, Control)> {
    configure(dir, cwd, limits.timeout)?;
    let (process, log) = launch(
        command,
        dir,
        &dir.join(crate::session::OUTPUTS),
        cwd,
        &Cancel::default(),
    )?;
    let group = process.group();
    let command = command.to_owned();
    let control = Control::start(log.as_file().try_clone()?, true, move |state| {
        wait(
            process,
            log,
            &command,
            limits,
            &Cancel::default(),
            Some(state),
        )
    })?;
    Ok((group, control))
}

type Spawned<'a> = dyn Fn(rustix::process::Pid, &Bash, Control) + 'a;

pub fn run(
    args: Bash,
    session: &crate::session::Session,
    cwd: &Path,
    mut limits: Limits,
    cancel: &Cancel,
    spawned: Option<&Spawned<'_>>,
) -> Result<Outcome> {
    let seconds = match &args.timeout_s {
        None => Some(limits.timeout),
        Some(Value::Number(n)) => Some(n.as_f64().unwrap_or_default() as u64),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    }
    .context("timeout_s must be a number of seconds; nothing was run")?;
    ensure!(
        (1..=86400).contains(&seconds),
        "timeout_s must be between 1 and 86400 seconds, got {seconds}; the command was not run"
    );
    limits.timeout = seconds;
    let (process, log) = launch(&args.command, &session.dir, &session.outputs, cwd, cancel)?;
    let Some(spawned) = spawned else {
        return wait(process, log, &args.command, limits, cancel, None);
    };
    let group = process.group();
    let command = args.command.clone();
    let cancel = cancel.clone();
    let control = Control::start(log.as_file().try_clone()?, false, move |state| {
        wait(process, log, &command, limits, &cancel, Some(state))
    })?;
    let state = control.state.clone();
    spawned(group, &args, control);
    state.reply(group)
}

fn launch(
    command: &str,
    dir: &Path,
    outputs: &Path,
    cwd: &Path,
    cancel: &Cancel,
) -> Result<(Process, NamedTempFile)> {
    std::fs::create_dir_all(outputs)?;
    let log = Builder::new()
        .prefix("bash-")
        .rand_bytes(6)
        .tempfile_in(outputs)?;
    let mut cmd = bash_command(command, cwd, dir, log.as_file())?;
    cancel.check()?;
    Ok((Process(cmd.spawn()?), log))
}

fn wait(
    mut child: Process,
    mut log: NamedTempFile,
    #[cfg_attr(not(has_shell_compact), allow(unused_variables))] command: &str,
    mut limits: Limits,
    cancel: &Cancel,
    state: Option<&State>,
) -> Result<Outcome> {
    let seconds = limits.timeout;
    let started = Instant::now();
    let mut wait = Duration::from_millis(1);
    let (status, exit_code, timed_out) = loop {
        if let Some(status) = child.0.try_wait()? {
            let rc = status
                .code()
                .unwrap_or_else(|| -status.signal().unwrap_or(1));
            break (
                format!("[exit {rc}, {:.1}s]", started.elapsed().as_secs_f32()),
                Some(rc),
                false,
            );
        }
        let remaining = Duration::from_secs(seconds).saturating_sub(started.elapsed());
        let interrupted =
            state.map_or_else(|| cancel.requested(), |state| state.interrupted(cancel));
        if remaining.is_zero() || interrupted {
            crate::cancel::kill_group(&mut child.0)?;
            if !state.is_some_and(State::background) {
                cancel.check()?;
            }
            if interrupted {
                break ("[shell cancelled]".into(), None, false);
            }
            break (format!("[killed after {seconds}s timeout]"), None, true);
        }
        std::thread::sleep(wait.min(remaining));
        wait = (wait * 2).min(Duration::from_millis(25));
    };
    if state.is_some_and(State::background) {
        limits.output = Some(limits.output.unwrap_or(7000).min(7000));
    }
    let limit = limits.output;
    let size = log.as_file().metadata()?.len();
    let mut output = excerpt(log.as_file_mut(), size, EXCERPT_BYTES)?;
    #[cfg(has_shell_compact)]
    let compacted =
        limits.compact && compact::apply(command, &mut output, exit_code, size, limit, log.path());
    #[cfg(not(has_shell_compact))]
    let compacted = false;
    let mut keep = compacted;
    if !compacted && let Some((head, tail)) = cut(&output, limit) {
        keep = true;
        let removed = output[head..tail].chars().count();
        output.replace_range(
            head..tail,
            &format!(
                "\n…[{removed} chars truncated; full output: {}]…\n",
                log.path().display()
            ),
        );
    }
    let path = if keep { Some(log.keep()?.1) } else { None };
    Ok(Outcome {
        background: false,
        text: if output.trim().is_empty() {
            status
        } else {
            format!("{}\n{status}", output.trim_end_matches('\n'))
        },
        exit_code,
        timed_out,
        output_bytes: size,
        output: path,
    })
}

fn bash_command(command: &str, cwd: &Path, dir: &Path, log: &File) -> Result<Command> {
    let mut cmd = Command::new("bash");
    cmd.args(["-lc", command]).env_clear();
    for var in [
        "PATH",
        "HOME",
        "USER",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "LOGNAME",
        "TERM",
        "TMPDIR",
        "TZ",
        "SHELL",
        // Desktop session, so commands can open windows and reach the session bus.
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "XDG_SESSION_TYPE",
        "XDG_CURRENT_DESKTOP",
        "HYPRLAND_INSTANCE_SIGNATURE",
    ] {
        if let Some(value) = env::var_os(var) {
            cmd.env(var, value);
        }
    }
    cmd.current_dir(cwd)
        .env("FEATHER_SESSION", dir)
        .env("FREEHAND_SESSION", dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?);
    // SAFETY: setsid is async-signal-safe and creates the child’s own session and group.
    unsafe {
        cmd.pre_exec(|| {
            rustix::process::setsid()?;
            Ok(())
        });
    }
    Ok(cmd)
}

fn excerpt(file: &mut File, size: u64, limit: usize) -> Result<String> {
    let mut buf = Vec::with_capacity((size as usize).min(limit));
    file.rewind()?;
    if size <= limit as u64 {
        file.take(size).read_to_end(&mut buf)?;
    } else {
        let half = (limit / 2) as u64;
        file.take(half).read_to_end(&mut buf)?;
        buf.extend_from_slice(
            format!("\n... [{} bytes omitted] ...\n", size - 2 * half).as_bytes(),
        );
        file.seek(SeekFrom::Start(size - half))?;
        file.take(half).read_to_end(&mut buf)?;
    }
    Ok(String::from_utf8(buf)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

/// Keep both ends. Freehand counts Unicode characters; an explicit outputBytes
/// instead budgets UTF-8 bytes and rounds the retained halves inward.
fn cut(text: &str, limit: Option<usize>) -> Option<(usize, usize)> {
    if let Some(bytes) = limit {
        return (text.len() > bytes).then(|| {
            (
                text.floor_char_boundary(bytes / 2),
                text.ceil_char_boundary(text.len() - bytes.div_ceil(2)),
            )
        });
    }
    const HALF: usize = 20_000;
    if text.len() <= HALF * 2 {
        return None;
    }
    let mut chars = text.char_indices();
    let (head, _) = chars.nth(HALF)?;
    let (tail, _) = chars.nth_back(HALF - 1)?;
    Some((head, tail))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freehand_default_counts_characters_and_byte_override_keeps_utf8() {
        let text = "界".repeat(40_001);
        assert_eq!(cut(&text[3..], None), None);
        assert_eq!(cut(&text, None), Some((60_000, 60_003)));
        assert_eq!(cut(&text, Some(256)), Some((126, text.len() - 126)));
        assert_eq!(cut("abcdef", Some(5)), Some((2, 3)));
    }
}
