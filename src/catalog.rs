use crate::config::Config;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fmt::Write,
    fs,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

pub const DOC_LIMIT: usize = 128 * 1024;

pub fn read_text(reader: impl Read, limit: usize) -> Result<String> {
    let mut text = String::new();
    reader.take(limit as u64 + 1).read_to_string(&mut text)?;
    ensure!(text.len() <= limit, "input exceeds {limit} bytes");
    Ok(text)
}

pub fn document(path: &Path) -> Result<String> {
    read_text(fs::File::open(path)?, DOC_LIMIT).with_context(|| path.display().to_string())
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct Header {
    name: Option<String>,
    description: String,
    disable_model_invocation: Option<yaml_serde::Value>,
    shell: Option<bool>,
    model: Option<String>,
    tools: Option<Names>,
    #[serde(alias = "disallowedTools")]
    disallowed_tools: Option<Names>,
}

/// A tool list as Claude Code writes it: `Read, Bash` or a YAML list.
#[derive(Deserialize)]
#[serde(untagged)]
enum Names {
    Text(String),
    List(Vec<String>),
}

impl Names {
    fn split(self) -> Vec<String> {
        let text = match self {
            Names::Text(text) => text,
            Names::List(items) => items.join(","),
        };
        // Commas inside `Agent(a, b)` belong to the entry, not the list.
        let (mut out, mut depth, mut cur) = (Vec::new(), 0, String::new());
        for c in text.chars() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                ',' if depth == 0 => {
                    out.push(std::mem::take(&mut cur));
                    continue;
                }
                _ => {}
            }
            cur.push(c);
        }
        out.push(cur);
        out.into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect()
    }
}

/// Which tools an agent may see and call, from `tools` and `disallowedTools`.
#[derive(Clone, Default)]
pub struct ToolFilter {
    allow: Option<Vec<String>>,
    deny: Vec<String>,
}

fn base(entry: &str) -> &str {
    entry.split('(').next().unwrap().trim()
}

fn matches(pattern: &str, tool: &str) -> bool {
    let pattern = base(pattern);
    let canon = |n: &str| match n.to_ascii_lowercase().as_str() {
        "bash" => "bash".to_owned(),
        "task" | "delegate" | "agent" => "agent".to_owned(),
        other => other.to_owned(),
    };
    match pattern.strip_suffix('*') {
        Some(prefix) => tool
            .to_ascii_lowercase()
            .starts_with(&prefix.to_ascii_lowercase()),
        None => canon(pattern) == canon(tool),
    }
}

impl ToolFilter {
    pub fn permits(&self, tool: &str) -> bool {
        // MCP tools run through `codemode`; `mcp__...` patterns govern it.
        let probe = if tool == "codemode" { "mcp__" } else { tool };
        let hit = |p: &String| matches(p, probe) || (tool == "codemode" && base(p) == "codemode");
        !self
            .deny
            .iter()
            .any(|p| base(p).eq_ignore_ascii_case(tool) || hit(p))
            && self.allow.as_ref().is_none_or(|a| a.iter().any(hit))
    }

    /// Agent types named in `Agent(a, b)`; `None` when every visible agent is allowed.
    pub fn agent_types(&self) -> Option<Vec<String>> {
        let entry = self.allow.as_ref()?.iter().find(|p| matches(p, "Agent"))?;
        let inner = entry.split_once('(')?.1.trim_end().strip_suffix(')')?;
        Some(
            inner
                .split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
        )
    }
}

// Names offered to the model -> canonical role names used for configuration.
pub type Agents<'a> = BTreeMap<&'a str, &'a str>;

fn parse(text: &str) -> Result<(Header, &str)> {
    let mut lines = text.split_inclusive('\n');
    if lines.next().map(str::trim) != Some("---") {
        return Ok((Header::default(), text));
    }
    let start = text.find('\n').context("missing frontmatter terminator")? + 1;
    let mut end = start;
    for line in lines {
        if line.trim_end() == "---" {
            let header = yaml_serde::from_str(&text[start..end]).context("invalid frontmatter")?;
            return Ok((header, text[end + line.len()..].trim()));
        }
        end += line.len();
    }
    anyhow::bail!("missing frontmatter terminator")
}

// Discovery reads frontmatter only. A skill body is loaded on explicit selection,
// or by the model through the path in the index.
fn skill_header(path: &Path) -> Result<Header> {
    let mut reader = BufReader::new(fs::File::open(path)?.take(DOC_LIMIT as u64));
    let mut header = String::new();
    reader.read_line(&mut header)?;
    if header.trim() != "---" {
        return Ok(Header::default());
    }
    loop {
        let start = header.len();
        ensure!(
            reader.read_line(&mut header)? != 0,
            "missing frontmatter terminator"
        );
        if header[start..].trim_end() == "---" {
            break;
        }
    }
    Ok(parse(&header)?.0)
}

fn hidden(value: Option<yaml_serde::Value>) -> bool {
    match value {
        Some(yaml_serde::Value::Bool(b)) => b,
        Some(yaml_serde::Value::Number(n)) => n.as_u64() == Some(1),
        Some(yaml_serde::Value::String(s)) => {
            matches!(s.to_ascii_lowercase().as_str(), "yes" | "true" | "1")
        }
        _ => false,
    }
}

fn name(path: &Path, fallback: &Path, header: &Header) -> Result<String> {
    let id = header
        .name
        .as_deref()
        .or_else(|| fallback.file_stem()?.to_str())
        .unwrap_or_default();
    ensure!(
        !id.is_empty()
            && id.len() <= 80
            && id != "root"
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "invalid name {id:?} for {}",
        path.display()
    );
    Ok(id.into())
}

struct Skill {
    path: PathBuf,
    description: String,
    hidden: bool,
}

pub const GENERAL: &str = "general-purpose";

/// The `<environment>` lines: cwd, OS, shell, date and git root.
fn environment(cwd: &Path) -> String {
    let os = rustix::system::uname();
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "sh".into());
    let shell = Path::new(&shell)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sh")
        .to_owned();
    let date = std::process::Command::new("date")
        .arg("+%Y-%m-%d")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default();
    let mut env = format!(
        "cwd: {}\nos: {} {} ({})\nshell: {shell} (commands run in bash -lc)\ndate: {date}",
        cwd.display(),
        std::env::consts::OS,
        os.release().to_string_lossy(),
        std::env::consts::ARCH
    );
    if let Some(root) = cwd.ancestors().find(|p| p.join(".git").exists()) {
        let _ = write!(env, "\ngit repository: {}", root.display());
    }
    env
}

fn general() -> Role {
    Role {
        description: "General-purpose agent for researching complex questions, searching for code, and executing multi-step tasks. When you are searching for a keyword or file and are not confident that you will find the right match in the first few tries, use this agent to perform the search for you. (Tools: *)".into(),
        instructions: "Use the tools available to complete the task fully, neither gold-plating nor leaving it half-done. Search broadly when you do not know where something lives. Prefer editing existing files to creating new ones and never create documentation files unless asked. In your final answer share relevant file paths (always absolute) and code snippets; avoid emojis.".into(),
        shell: true,
        model: None,
        tools: ToolFilter::default(),
    }
}

pub struct Role {
    pub description: String,
    pub instructions: String,
    pub shell: bool,
    /// Profile name or model ID from the agent's frontmatter; settings `models` override it.
    pub model: Option<String>,
    pub tools: ToolFilter,
}

#[derive(Default)]
pub struct Catalog {
    skills: BTreeMap<String, Skill>,
    pub roles: BTreeMap<String, Role>,
    pub project: String,
    instruction_files: Vec<(PathBuf, bool)>,
}

impl Catalog {
    pub fn discover(cfg: &Config, trust_project: bool, cwd: &Path) -> Result<Self> {
        let mut catalog = Self::default();
        // Skill and agent directories under `base`, where they exist.
        let add = |lists: &mut [Vec<PathBuf>; 2], base: &Path| {
            for (list, kind) in lists.iter_mut().zip(["skills", "agents"]) {
                list.extend(Some(base.join(kind)).filter(|d| d.is_dir()));
            }
        };
        let mut lists = [Vec::new(), Vec::new()];
        if cfg.discover_user {
            if let Some(home) = std::env::var_os("HOME") {
                add(&mut lists, &Path::new(&home).join(".agents"));
            }
            if let Some(home) = crate::config::home() {
                catalog.instructions(&home)?;
                add(&mut lists, &home);
            }
        }
        lists[0].extend(cfg.skills.iter().cloned());
        lists[1].extend(cfg.agents.iter().cloned());
        if trust_project {
            let root = crate::config::project_root(cwd);
            let ancestors: Vec<_> = cwd
                .ancestors()
                .take_while(|p| p.starts_with(root))
                .collect();
            for dir in ancestors.into_iter().rev() {
                catalog.instructions(dir)?;
                for scope in [".agents", ".freehand", ".feather"] {
                    add(&mut lists, &dir.join(scope));
                }
            }
        }
        let [dirs, agent_dirs] = lists;
        // Resolve shadowing before collecting subagents. A replaced skill must
        // never leak an obsolete role into its replacement.
        catalog.load_skills(dirs)?;
        for (id, skill) in &catalog.skills {
            let agents = skill.path.with_file_name("agents");
            if agents.is_dir() {
                Self::load_roles(&mut catalog.roles, &agents, &format!("{id}/"))?;
            }
        }
        catalog.load_shared_roles(agent_dirs)?;
        // Like Claude Code, delegation always has a general worker; a user role may replace it.
        catalog.roles.entry(GENERAL.into()).or_insert_with(general);
        Ok(catalog)
    }

    fn load_skills(&mut self, dirs: Vec<PathBuf>) -> Result<()> {
        for dir in dirs {
            let dir = dir
                .canonicalize()
                .with_context(|| format!("skills directory {}", dir.display()))?;
            let mut entries = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
            entries.sort_by_key(fs::DirEntry::file_name);
            for entry in entries {
                let folder = entry.path();
                let path = folder.join("SKILL.md");
                if !path.is_file() {
                    continue;
                }
                let header = skill_header(&path).with_context(|| path.display().to_string())?;
                let id = name(&path, &folder, &header)?;
                let skill = Skill {
                    path,
                    description: header
                        .description
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(500)
                        .collect(),
                    hidden: hidden(header.disable_model_invocation),
                };
                self.skills.insert(id, skill);
            }
        }
        Ok(())
    }

    /// Shared agents shadow like skills: a later directory replaces a role of the same name.
    fn load_shared_roles(&mut self, dirs: Vec<PathBuf>) -> Result<()> {
        let mut seen = Vec::new();
        for dir in dirs {
            let dir = dir
                .canonicalize()
                .with_context(|| format!("agents directory {}", dir.display()))?;
            if seen.contains(&dir) {
                continue;
            }
            let mut roles = BTreeMap::new();
            Self::load_roles(&mut roles, &dir, "")?;
            self.roles.extend(roles);
            seen.push(dir);
        }
        Ok(())
    }

    fn instructions(&mut self, dir: &Path) -> Result<()> {
        let user = crate::config::home().is_some_and(|h| h == dir);
        for file in ["AGENTS.md", "CLAUDE.md"] {
            let path = dir.join(file);
            if path.is_file() {
                self.instruction_files.push((path.clone(), user));
                writeln!(
                    self.project,
                    "\n{}:\n{}",
                    path.display(),
                    document(&path)?.trim()
                )?;
                break;
            }
        }
        Ok(())
    }

    fn load_roles(roles: &mut BTreeMap<String, Role>, dir: &Path, prefix: &str) -> Result<()> {
        for entry in
            fs::read_dir(dir).with_context(|| format!("agents directory {}", dir.display()))?
        {
            let path = entry?.path();
            if !path.is_file() || path.extension().is_none_or(|ext| ext != "md") {
                continue;
            }
            let text = document(&path)?;
            let (header, instructions) =
                parse(&text).with_context(|| path.display().to_string())?;
            let id = format!("{prefix}{}", name(&path, &path, &header)?);
            ensure!(!instructions.is_empty(), "empty agent prompt: {id}");
            let role = Role {
                description: header.description,
                instructions: instructions.into(),
                shell: header.shell.unwrap_or(true),
                model: header.model.filter(|m| !m.trim().is_empty()),
                tools: ToolFilter {
                    allow: header.tools.map(Names::split),
                    deny: header
                        .disallowed_tools
                        .map(Names::split)
                        .unwrap_or_default(),
                },
            };
            ensure!(
                roles.insert(id.clone(), role).is_none(),
                "duplicate agent {id}"
            );
        }
        Ok(())
    }

    pub fn skills(&self) -> impl Iterator<Item = (&str, &str)> {
        self.skills
            .iter()
            .map(|(name, skill)| (name.as_str(), skill.description.as_str()))
    }

    pub fn check_skill(&self, id: &str) -> Result<()> {
        ensure!(self.skills.contains_key(id), "unknown skill: {id}");
        Ok(())
    }

    pub fn visible(&self, role: &str, skill: Option<&str>, shell: bool) -> Agents<'_> {
        let scope = role.split_once('/').map(|(scope, _)| scope).or(skill);
        let mut agents = Agents::new();
        for id in self.roles.keys().map(String::as_str) {
            if id == role {
                continue;
            }
            let name = match id.split_once('/') {
                None if id == GENERAL && !shell => continue,
                None => id,
                Some((owner, short)) if Some(owner) == scope => {
                    if self.roles.contains_key(short) {
                        id
                    } else {
                        short
                    }
                }
                Some((owner, _))
                    if role == "root" && scope.is_none() && shell && !self.skills[owner].hidden =>
                {
                    id
                }
                _ => continue,
            };
            agents.insert(name, id);
        }
        agents
    }

    /// Microsoft Freehand's first-message context: environment, AGENTS.md files and skills.
    /// `skills` lists the skill catalog; children get their task and role instead.
    pub fn context_block(&self, cwd: &Path, skills: bool) -> Result<String> {
        let env = environment(cwd);
        // Stable text first, per-day text last, so prompt caches share the longest prefix:
        // user instructions and skills rarely change; the environment carries cwd and date.
        let mut parts = vec![];
        let mut files: Vec<_> = self.instruction_files.iter().collect();
        files.sort_by_key(|(_, user)| !*user);
        for (path, user) in files {
            let tag = if *user {
                "user_instructions"
            } else {
                "project_instructions"
            };
            let mut text = document(path)?;
            if let Some((end, _)) = text.char_indices().nth(40000) {
                text.truncate(end);
                write!(text, "\n…[truncated; full file: {}]", path.display())?;
            }
            parts.push(format!(
                "<{tag} path=\"{}\">\n{}\n</{tag}>",
                path.display(),
                text.trim()
            ));
        }
        let rows: Vec<String> = self
            .skills
            .iter()
            .filter(|(_, s)| !s.hidden)
            .map(|(id, s)| match s.description.as_str() {
                "" => format!("- {id} ({})", s.path.display()),
                d => format!("- {id}: {d} ({})", s.path.display()),
            })
            .collect();
        if skills && !rows.is_empty() {
            parts.push(format!("<skills>\nInstructions the person keeps for particular kinds of task, one file each. Read a file when your task matches its description.\n{}\n</skills>", rows.join("\n")));
        }
        parts.push(format!("<environment>\n{env}\n</environment>"));
        Ok(format!("<context>\n{}\n</context>\n\n", parts.join("\n")))
    }

    pub fn root_instructions(
        &self,
        skill: Option<&str>,
        shell: bool,
        cwd: &Path,
    ) -> Result<String> {
        if let Some(id) = skill {
            let path = &self.skills.get(id).context("unknown skill")?.path;
            let text = document(path)?;
            let body = parse(&text)?.1;
            return Ok(if shell {
                format!(
                    "\nSkill {id} ({}):\n{body}",
                    path.strip_prefix(cwd).unwrap_or(path).display()
                )
            } else {
                format!("\nSkill {id}:\n{body}")
            });
        }
        if !shell {
            return Ok(String::new());
        }

        // Spell out the shared path once. A frontmatter alias may not match its
        // directory, so those entries need their actual file path instead.
        let mut groups = BTreeMap::new();
        for (id, skill) in &self.skills {
            if skill.hidden {
                continue;
            }
            let path = skill.path.strip_prefix(cwd).unwrap_or(&skill.path);
            let folder = path.parent().unwrap();
            let pattern = if folder.file_name().and_then(|n| n.to_str()) == Some(id) {
                folder.with_file_name("<name>").join("SKILL.md")
            } else {
                path.to_owned()
            };
            let rows: &mut String = groups.entry(pattern).or_default();
            if skill.description.is_empty() {
                writeln!(rows, "{id}")?;
            } else {
                writeln!(rows, "{id}: {}", skill.description)?;
            }
        }
        let mut out = String::new();
        if !groups.is_empty() {
            out.push_str("\nSkills: read when relevant.\n");
        }
        for (pattern, rows) in groups {
            writeln!(out, "{}", pattern.display())?;
            out.push_str(&rows);
        }
        Ok(out)
    }
}
