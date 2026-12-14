//! One process owns the session directory lock. JSONL files are append-only;
//! metadata and live transcripts are replaced atomically.
mod cleanup;
use crate::{
    chat::Usage,
    events::{Events, Output},
    journal::{self, now},
    session::{Checkpoint, Session},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    env,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use tempfile::{NamedTempFile, TempDir};
use uuid::Uuid;

#[derive(Default, Serialize, Deserialize)]
struct Meta {
    session_id: String,
    cwd: PathBuf,
    created_ms: u64,
    updated_ms: u64,
    status: String,
    runs: u64,
    requests: usize,
    usage: Usage,
    last_run_id: String,
    agent: String,
    model: String,
    skill: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkpoint: Option<Checkpoint>,
}

impl Meta {
    fn read(dir: &Path) -> Result<Self> {
        let file = File::open(dir.join("meta.json"))?;
        Ok(serde_json::from_reader(file.take(65536))?)
    }
    fn save(&self, dir: &Path) -> Result<()> {
        let mut tmp = NamedTempFile::new_in(dir)?;
        tmp.write_all(&serde_json::to_vec_pretty(self)?)?;
        tmp.persist(dir.join("meta.json"))?;
        Ok(())
    }
}

#[derive(Clone)]
pub enum Mode {
    New,
    Managed(Uuid),
    Ephemeral,
    Path(PathBuf),
    Continue,
    Resume(String),
}

fn sessions_dir() -> Result<PathBuf> {
    Ok(crate::config::home()
        .context("set FEATHER_HOME or HOME, or use --no-session")?
        .join("sessions"))
}

pub fn load(id: Uuid, cwd: &Path, limit: usize) -> Result<Session> {
    let dir = sessions_dir()?.join(id.to_string());
    let meta = Meta::read(&dir).context("session not found")?;
    ensure!(
        meta.cwd == cwd && meta.session_id == id.to_string(),
        "session does not belong to this workspace"
    );
    let mut session = Session::open(&dir, limit, &meta.last_run_id, true)?;
    session.restore(id, meta.checkpoint)?;
    Ok(session)
}

pub fn latest_id() -> Result<String> {
    Ok(recent()?
        .into_iter()
        .next()
        .context("no sessions in this working directory")?
        .session_id)
}

fn recent() -> Result<Vec<Meta>> {
    let root = sessions_dir()?;
    let cwd = env::current_dir()?;
    let mut sessions = vec![];
    if !root.try_exists()? {
        return Ok(sessions);
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let dir = entry.path();
        let Ok(mut meta) = Meta::read(&dir) else {
            continue;
        };
        if meta.cwd != cwd || entry.file_name() != meta.session_id.as_str() {
            continue;
        }
        if meta.status == "running" && File::open(&dir)?.try_lock().is_ok() {
            meta.status = "interrupted".into();
        }
        sessions.push(meta);
    }
    sessions.sort_unstable_by(|a, b| {
        b.updated_ms
            .cmp(&a.updated_ms)
            .then_with(|| b.last_run_id.cmp(&a.last_run_id))
    });
    Ok(sessions)
}

pub fn choices() -> Result<Vec<(String, String)>> {
    Ok(recent()?
        .into_iter()
        .map(|m| {
            (
                format!("/resume {}", m.session_id),
                format!("{} · {} runs", m.model, m.runs),
            )
        })
        .collect())
}

/// What `/context` shows: saved totals and details read from `events.jsonl`.
#[derive(Default)]
pub struct UsageSummary {
    pub model: String,
    pub usage: Usage,
    pub requests: usize,
    pub runs: u64,
    /// Input tokens of the main agent's latest request and the context window.
    pub context: Option<(u64, u64)>,
    /// Bytes of the system prompt, tools, `<context>` block and other messages in that request.
    pub parts: Option<[u64; 4]>,
    /// Usage and request count of the newest run, when there is more than one.
    pub last_run: Option<(Usage, usize)>,
    /// Time spent waiting on the model.
    pub model_ms: u64,
}

impl Mode {
    pub fn transcript(&self) -> Option<PathBuf> {
        let dir = match self {
            Mode::Path(path) => path.clone(),
            Mode::Managed(id) => sessions_dir().ok()?.join(id.to_string()),
            Mode::Resume(id) => sessions_dir().ok()?.join(id),
            _ => return None,
        };
        Some(dir.join("transcript.json"))
    }
    /// Saved token totals for this session, plus per-request details from the event log.
    pub fn usage(&self) -> Option<UsageSummary> {
        let dir = self.transcript()?.parent()?.to_path_buf();
        let meta = Meta::read(&dir).ok()?;
        let mut s = UsageSummary {
            model: meta.model,
            usage: meta.usage,
            requests: meta.requests,
            runs: meta.runs,
            ..UsageSummary::default()
        };
        let mut last = (String::new(), Usage::default(), 0);
        let text = fs::read_to_string(dir.join("events.jsonl")).unwrap_or_default();
        for e in text
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        {
            if e["type"] != "model_end" {
                continue;
            }
            s.model_ms += e["duration_ms"].as_u64().unwrap_or_default();
            let Ok(u) = serde_json::from_value::<Usage>(e["usage"].clone()) else {
                continue;
            };
            if e["id"].as_u64() == Some(0) && e["parts"].is_object() {
                let b = |k: &str| e["parts"][k].as_u64().unwrap_or_default();
                s.parts = Some([b("system"), b("tools"), b("context"), b("messages")]);
            }
            if e["id"].as_u64() == Some(0)
                && let Some(window) = e["context_window"].as_u64()
            {
                s.context = Some((u.prompt_tokens, window));
            }
            let run = e["run_id"].as_str().unwrap_or_default();
            if run != last.0 {
                last = (run.to_owned(), Usage::default(), 0);
            }
            last.1.add(u);
            last.2 += 1;
        }
        if s.runs > 1 && last.2 > 0 {
            s.last_run = Some((last.1, last.2));
        }
        Some(s)
    }
    pub fn transcript_bytes(&self) -> usize {
        self.transcript()
            .and_then(|path| fs::metadata(path).ok())
            .map_or(0, |m| m.len() as usize)
    }
}

pub fn list(json: bool) -> Result<()> {
    for m in recent()? {
        if json {
            let m = Meta {
                checkpoint: None,
                ..m
            };
            println!("{}", serde_json::to_string(&m)?);
        } else {
            println!(
                "{}  {:11}  {}  {}  {} runs",
                m.session_id, m.status, m.agent, m.model, m.runs
            );
        }
    }
    Ok(())
}

pub struct Store {
    pub session: Session,
    meta: Meta,
    temp: Option<TempDir>,
}

impl Store {
    pub fn open(
        mode: Mode,
        cwd: &Path,
        limit: usize,
        agent: &str,
        skill: Option<&str>,
        model: String,
    ) -> Result<Self> {
        let run_id = Uuid::now_v7().to_string();
        let managed = !matches!(mode, Mode::Path(_) | Mode::Ephemeral);
        let session_id = match &mode {
            Mode::Managed(id) => id.to_string(),
            _ => run_id.clone(),
        };
        let mut temp = None;
        let dir = match mode {
            Mode::New | Mode::Managed(_) => sessions_dir()?.join(&session_id),
            Mode::Ephemeral => {
                let d = tempfile::Builder::new().prefix("feather-").tempdir()?;
                let path = d.path().into();
                temp = Some(d);
                path
            }
            Mode::Path(path) => path,
            Mode::Continue => sessions_dir()?.join(latest_id()?),
            Mode::Resume(id) => {
                let id = Uuid::parse_str(&id)
                    .context("invalid session ID")?
                    .to_string();
                let path = sessions_dir()?.join(id);
                ensure!(path.join("meta.json").is_file(), "session not found");
                path
            }
        };
        let mut session = Session::open(&dir, limit, &run_id, temp.is_none())?;
        if managed && let Some(root) = dir.parent() {
            let _ = cleanup::expire_outputs(root);
        }
        let dir = &session.dir;
        let mut meta = if dir.join("meta.json").try_exists()? {
            let m = Meta::read(dir)?;
            ensure!(
                m.cwd == cwd,
                "session belongs to a different working directory"
            );
            m
        } else {
            Meta {
                session_id,
                cwd: cwd.into(),
                created_ms: now(),
                ..Meta::default()
            }
        };
        session.restore(
            Uuid::parse_str(&meta.session_id).context("invalid session ID")?,
            meta.checkpoint.take(),
        )?;
        meta.runs += 1;
        meta.last_run_id = run_id;
        meta.updated_ms = now();
        meta.status = "running".into();
        meta.agent = agent.into();
        meta.model = model;
        meta.skill = skill.map(str::to_owned);
        if temp.is_none() {
            meta.save(&session.dir)?;
        }
        Ok(Self {
            session,
            meta,
            temp,
        })
    }

    pub fn events(&self, output: Output, stream: bool) -> Result<Events> {
        let m = &self.meta;
        let persistent = self.temp.is_none();
        let file = persistent
            .then(|| journal::open(&self.session.dir.join("events.jsonl")))
            .transpose()?;
        let log = Events::new(
            m.session_id.clone(),
            m.last_run_id.clone(),
            output,
            stream,
            file,
        );
        log.emit(json!({
            "type":"session", "schema":1, "path":self.session.dir, "cwd":m.cwd, "persistent":persistent,
            "resumed":m.runs>1 || !self.session.items().is_empty(), "recovered":self.session.recovered(),
            "agent":m.agent, "skill":m.skill, "model":m.model, "run":m.runs
        }))?;
        Ok(log)
    }

    pub fn finish(&mut self, status: &str, usage: Usage, requests: usize) -> Result<()> {
        self.meta.status = status.into();
        self.meta.usage.add(usage);
        self.meta.requests += requests;
        self.meta.updated_ms = now();
        if self.temp.is_none() {
            if status == "done" {
                self.meta.checkpoint = self.session.checkpoint();
            }
            self.meta.save(&self.session.dir)?;
        }
        Ok(())
    }
}
