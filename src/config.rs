use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    #[serde(alias = "defaultModel")]
    model: Option<ModelSpec>,
    models: BTreeMap<String, ModelSpec>,
    profiles: BTreeMap<String, Model>,
    #[serde(skip)]
    pending_claude: Option<std::thread::JoinHandle<Vec<(String, Model)>>>,
    #[serde(skip)]
    selected: Option<Model>,
    #[serde(skip)]
    effort: Option<String>,
    #[serde(skip)]
    token_limit: Option<u32>,
    #[serde(skip)]
    pub discover_user: bool,
    #[serde(skip)]
    settings_path: Option<PathBuf>,
    pub skills: Vec<PathBuf>,
    pub agents: Option<PathBuf>,
    pub limits: Limits,
    /// The profile whose Anthropic Messages endpoint runs WebSearch and WebFetch; the tools are off without it.
    pub web: Option<String>,
    #[serde(rename = "mcpServers", alias = "mcp")]
    pub mcp: BTreeMap<String, crate::mcp::Server>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ModelSpec {
    Id(String),
    Custom(Model),
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Model {
    pub id: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(alias = "context_window")]
    pub context_window: Option<u32>,
    #[serde(default)]
    pub chat_template: bool,
    #[serde(alias = "base_url")]
    pub base_url: Option<String>,
    /// `openai-codex` uses the ChatGPT subscription from `feather --login openai-codex`.
    pub provider: Option<String>,
    #[serde(alias = "api_key_env")]
    pub api_key_env: Option<String>,
    #[serde(alias = "max_completion_tokens")]
    pub max_completion_tokens: Option<u32>,
    #[serde(alias = "reasoning_effort")]
    pub reasoning_effort: Option<String>,
    /// When to pick this profile; shown to agents choosing a model for a subagent.
    pub description: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Limits {
    #[serde(alias = "max_turns")]
    pub max_turns: usize,
    #[serde(alias = "max_requests")]
    pub max_requests: usize,
    #[serde(alias = "max_agents")]
    pub max_agents: usize,
    #[serde(alias = "max_depth")]
    pub max_depth: usize,
    #[serde(alias = "max_parallel")]
    pub max_parallel: usize,
    #[serde(alias = "shell_timeout_s")]
    pub shell_timeout_s: u64,
    #[serde(alias = "code_timeout_s")]
    pub code_timeout_s: u64,
    #[serde(alias = "request_timeout_s")]
    pub request_timeout_s: u64,
    pub retries: usize,
    #[serde(alias = "compact_output")]
    pub compact_output: bool,
    #[serde(alias = "output_bytes")]
    pub output_bytes: Option<usize>,
    #[serde(alias = "context_bytes")]
    pub context_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_turns: 0,
            max_requests: 0,
            max_agents: 12,
            max_depth: 2,
            max_parallel: 4,
            shell_timeout_s: 120,
            code_timeout_s: 30,
            request_timeout_s: 180,
            retries: 2,
            compact_output: false,
            output_bytes: None,
            context_bytes: 1_000_000,
        }
    }
}

impl From<&Limits> for crate::shell::Limits {
    fn from(limits: &Limits) -> Self {
        Self {
            timeout: limits.shell_timeout_s,
            output: limits.output_bytes,
            #[cfg(has_shell_compact)]
            compact: limits.compact_output,
        }
    }
}

impl Limits {
    pub const MAX_CONTEXT_BYTES: usize = 32_000_000;

    /// Non-shell results always have a byte budget. Bash defaults to Freehand's character budget.
    pub fn output_bytes(&self) -> usize {
        self.output_bytes.unwrap_or(32_000)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.max_depth <= 8 && (1..=64).contains(&self.max_parallel),
            "need depth 0..8, parallelism 1..64"
        );
        ensure!(
            [
                self.code_timeout_s,
                self.shell_timeout_s,
                self.request_timeout_s
            ]
            .iter()
            .all(|t| (1..=86400).contains(t))
                && self.retries <= 8,
            "timeouts must be 1..86400 seconds, retries 0..8"
        );
        ensure!(
            (256..=1_000_000).contains(&self.output_bytes())
                && (4096..=Self::MAX_CONTEXT_BYTES).contains(&self.context_bytes)
                && self.output_bytes() < self.context_bytes,
            "invalid output_bytes or context_bytes"
        );
        Ok(())
    }
}

fn subscription(name: &str) -> Option<Model> {
    let (provider, id) = name.split_once('/')?;
    matches!(provider, "claude" | crate::codex::PROVIDER).then(|| Model {
        id: id.into(),
        provider: Some(provider.into()),
        ..Model::default()
    })
}

pub const CLAUDE_START_ERROR: &str =
    "could not start Claude Code; install `claude` and ensure it is on PATH";

fn claude_signed_in() -> bool {
    std::process::Command::new("claude")
        .args(["auth", "status"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| serde_json::from_slice::<Value>(&out.stdout).ok())
        .is_some_and(|status| status["loggedIn"] == true && status["authMethod"] == "claude.ai")
}

fn variable(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.trim().is_empty())
}

pub fn home() -> Option<PathBuf> {
    variable("FEATHER_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".feather")))
}

/// The enclosing git work tree, or `cwd` itself outside one.
pub fn project_root(cwd: &Path) -> &Path {
    cwd.ancestors()
        .find(|p| p.join(".git").exists())
        .unwrap_or(cwd)
}

// Only these maps merge by key. In particular a replacement provider or MCP
// server must never accidentally inherit credentials from an earlier layer.
fn layer(settings: &mut Value, path: &Path) -> Result<()> {
    let raw = fs::read_to_string(path)?;
    let mut obj: serde_json::Map<String, Value> = serde_json::from_str(&raw)?;
    if let Some(default) = obj.remove("defaultModel") {
        ensure!(
            obj.insert("model".into(), default).is_none(),
            "use either defaultModel or model"
        );
    }
    let base = path.parent().unwrap_or(Path::new("."));
    for (name, mut field) in obj {
        match name.as_str() {
            "skills" => {
                let dirs: Vec<PathBuf> = serde_json::from_value(field)?;
                let mut merged = settings
                    .get_mut("skills")
                    .and_then(Value::as_array_mut)
                    .map(std::mem::take)
                    .unwrap_or_default();
                for dir in dirs {
                    let dir = json!(base.join(dir));
                    if !merged.contains(&dir) {
                        merged.push(dir);
                    }
                }
                field = Value::Array(merged);
            }
            "agents" => {
                field = json!(base.join(field.as_str().context("agents must be a directory")?));
            }
            "models" | "profiles" | "limits" | "mcpServers" => {
                let merged = field
                    .as_object_mut()
                    .with_context(|| format!("{name} must be an object"))?;
                if let Some(old) = settings.get_mut(&name).and_then(Value::as_object_mut) {
                    old.append(merged);
                    continue;
                }
            }
            _ => (),
        }
        settings[&name] = field;
    }
    Ok(())
}

fn settings(path: Option<&Path>, cwd: &Path, trust: bool) -> Result<Config> {
    let mut cfg = json!({});
    let mut files = Vec::new();
    if let Some(path) = path {
        if path.extension().is_some_and(|ext| ext == "toml") {
            let mut cfg: Config = toml::from_str(&fs::read_to_string(path)?)?;
            for dir in cfg.skills.iter_mut().chain(cfg.agents.iter_mut()) {
                *dir = path.parent().unwrap().join(&*dir);
            }
            return Ok(cfg);
        }
        files.push(path.to_owned());
    } else {
        if let Some(dir) = home() {
            files.extend([dir.join("settings.json"), dir.join("mcp.json")]);
        }
        if trust {
            let dir = project_root(cwd).join(".feather");
            files.extend([
                dir.join("settings.json"),
                dir.join("mcp.json"),
                dir.join("settings.local.json"),
            ]);
        }
    }
    for file in files {
        if path.is_some() || file.try_exists()? {
            layer(&mut cfg, &file).with_context(|| format!("reading {}", file.display()))?;
        }
    }
    serde_json::from_value(cfg).context("invalid Feather settings")
}

impl Config {
    pub fn load(
        path: Option<&Path>,
        model: Option<&str>,
        cwd: &Path,
        trust: bool,
        interactive: bool,
    ) -> Result<Self> {
        let env_path = variable("FEATHER_CONFIG").map(PathBuf::from);
        let source = path.or(env_path.as_deref());
        let mut cfg = settings(source, cwd, trust)?;
        cfg.discover_user = source.is_none();
        cfg.settings_path = source
            .map(Path::to_owned)
            .or_else(|| home().map(|dir| dir.join("settings.json")));
        let id = model
            .map(str::to_owned)
            .or_else(|| variable("FEATHER_MODEL"))
            .or_else(|| variable("OPENAI_MODEL"));
        let mut names = std::collections::BTreeSet::new();
        for model in cfg.profiles.values() {
            for alias in &model.aliases {
                ensure!(
                    !alias.is_empty()
                        && !alias.contains(char::is_whitespace)
                        && alias != "default"
                        && subscription(alias).is_none(),
                    "invalid model alias {alias:?}"
                );
                ensure!(
                    names.insert(alias)
                        && !cfg.profiles.contains_key(alias)
                        && !cfg.profiles.values().any(|m| m.answers_to(alias)),
                    "conflicting model alias {alias:?}"
                );
            }
        }
        cfg.add_subscription_profiles(interactive, id.as_deref());
        cfg.token_limit = variable("FEATHER_MAX_COMPLETION_TOKENS")
            .map(|v| v.parse::<u32>())
            .transpose()
            .context("FEATHER_MAX_COMPLETION_TOKENS must be a positive integer")?;
        ensure!(
            cfg.token_limit != Some(0),
            "FEATHER_MAX_COMPLETION_TOKENS must be positive"
        );
        for (alias, model) in &cfg.profiles {
            ensure!(!alias.trim().is_empty(), "empty profile name");
            model.validate()?;
        }
        if let Some(web) = &cfg.web {
            cfg.profile_model(web).context("web")?;
        }
        if let Some(name) = id {
            cfg.select(&name)?;
        }
        if let Some(effort) = variable("FEATHER_REASONING_EFFORT") {
            cfg.set_effort(&effort)?;
        }
        cfg.check_models()?;
        cfg.check_mcp()?;
        cfg.limits.validate()?;
        Ok(cfg)
    }

    /// Expose a saved subscription through the normal picker without writing settings.
    pub fn add_subscription_profiles(&mut self, interactive: bool, selected: Option<&str>) {
        // Profiles from settings replace the built-in ones of their provider.
        let configured: Vec<_> = self.profiles.values().map(|m| m.provider.clone()).collect();
        let mut claude = Vec::new();
        for (alias, reference, context, title) in [
            (
                "astra",
                "openai-codex/gpt-6.3-astra",
                272_000,
                "GPT-6.3 Astra",
            ),
            (
                "claude",
                "claude/claude-sonnet-5-5",
                1_000_000,
                "Claude Sonnet 5.5",
            ),
            (
                "opus",
                "claude/claude-opus-5-5",
                1_000_000,
                "Claude Opus 5.5",
            ),
            (
                "fable",
                "claude/claude-fable-5-2",
                1_000_000,
                "Claude Fable 5.2",
            ),
            (
                "haiku",
                "claude/claude-haiku-5-5",
                1_000_000,
                "Claude Haiku 5.5",
            ),
        ] {
            let model = Model {
                context_window: Some(context),
                description: Some(title.into()),
                ..subscription(reference).unwrap()
            };
            // A bare ID in settings already has a route; don't turn it into an alias.
            let reserved = self.model.iter().chain(self.models.values()).any(
                |spec| matches!(spec, ModelSpec::Id(name) if name == alias || model.answers_to(name)),
            );
            if !reserved
                && !configured.contains(&model.provider)
                && self.profile(alias).is_none()
                && self.profile(&model.id).is_none()
            {
                if model.is_claude() {
                    claude.push((alias.to_owned(), model));
                } else if crate::codex::signed_in() {
                    self.profiles.insert(alias.into(), model);
                }
            }
        }
        if claude.is_empty() {
            return;
        }
        // Explicit model and web routes must resolve before config validation.
        let needed = selected.into_iter().chain(self.web.as_deref()).any(|name| {
            claude
                .iter()
                .any(|(alias, model)| alias == name || model.answers_to(name))
        });
        if interactive && !needed {
            self.pending_claude = Some(std::thread::spawn(move || {
                if claude_signed_in() {
                    claude
                } else {
                    Vec::new()
                }
            }));
        } else if claude_signed_in() {
            self.profiles.extend(claude);
        }
    }

    /// Wait only when the picker or an agent needs the complete profile list.
    pub fn finish_profiles(&mut self) -> bool {
        let Some(pending) = self.pending_claude.take() else {
            return false;
        };
        let profiles = pending.join().unwrap_or_default();
        let changed = !profiles.is_empty();
        self.profiles.extend(profiles);
        changed
    }

    fn check_models(&self) -> Result<()> {
        ensure!(
            !self.models.contains_key("root"),
            "use top-level model for root"
        );
        for spec in self.model.iter().chain(self.models.values()) {
            let id = match spec {
                ModelSpec::Id(id) => id,
                ModelSpec::Custom(model) => {
                    model.validate()?;
                    &model.id
                }
            };
            ensure!(!id.trim().is_empty(), "empty model ID");
        }
        Ok(())
    }

    fn check_mcp(&mut self) -> Result<()> {
        // An explicitly empty allowlist disables a server, including startup.
        self.mcp
            .retain(|_, server| !matches!(&server.tools, Some(tools) if tools.is_empty()));
        for (alias, server) in &self.mcp {
            ensure!(
                !alias.is_empty()
                    && alias
                        .bytes()
                        .all(|v| v.is_ascii_alphanumeric() || matches!(v, b'-' | b'_')),
                "invalid MCP server name: {alias}"
            );
            ensure!(
                !server.command.trim().is_empty(),
                "empty command for MCP server {alias}"
            );
        }
        Ok(())
    }

    pub fn profile_names(&self) -> impl Iterator<Item = (&str, &Model)> {
        self.profiles.iter().flat_map(|(name, model)| {
            std::iter::once(name)
                .chain(&model.aliases)
                .map(move |n| (n.as_str(), model))
        })
    }

    fn named_profile(&self, name: &str) -> Option<(&String, &Model)> {
        self.profiles.get_key_value(name).or_else(|| {
            self.profiles
                .iter()
                .find(|(_, m)| m.aliases.iter().any(|a| a == name))
        })
    }

    fn profile(&self, name: &str) -> Option<&Model> {
        self.named_profile(name)
            .map(|(_, model)| model)
            .or_else(|| self.profiles.values().find(|p| p.answers_to(name)))
    }

    fn default_model(&self) -> Option<Model> {
        match self.model.as_ref()? {
            ModelSpec::Custom(default) => Some(default.clone()),
            ModelSpec::Id(id) if let Some(model) = subscription(id) => Some(model),
            ModelSpec::Id(id) => Some(self.profile(id).cloned().unwrap_or_else(|| Model {
                id: id.clone(),
                ..Model::default()
            })),
        }
    }

    pub fn save_default(&self, name: &str) -> Result<()> {
        let path = self
            .settings_path
            .as_deref()
            .context("no settings directory")?;
        ensure!(
            path.extension().is_none_or(|ext| ext != "toml"),
            "edit model in the TOML config directly"
        );
        let mut settings: serde_json::Map<String, Value> = if path.try_exists()? {
            serde_json::from_slice(&fs::read(path)?)?
        } else {
            serde_json::Map::new()
        };
        let key = if settings.contains_key("defaultModel") {
            "defaultModel"
        } else {
            "model"
        };
        ensure!(
            !settings.get(key).is_some_and(Value::is_object),
            "move the inline model to profiles before changing the default"
        );
        let (name, model) = self
            .named_profile(name)
            .context("unknown profile; see /models")?;
        // Built-in aliases are reserved as bare API IDs when read from settings.
        let reference = if settings
            .get("profiles")
            .is_some_and(|p| p.get(name).is_some())
        {
            name.to_owned()
        } else {
            let provider = model
                .provider
                .as_deref()
                .context("profile is not in user settings")?;
            format!("{provider}/{}", model.id)
        };
        settings.insert(key.into(), json!(reference));
        let dir = path.parent().context("invalid settings path")?;
        fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(&file, &settings)?;
        std::io::Write::write_all(&mut file, b"\n")?;
        file.persist(path)?;
        Ok(())
    }

    pub fn select(&mut self, name: &str) -> Result<()> {
        ensure!(!name.trim().is_empty(), "empty model ID");
        if let Some(model) = subscription(name) {
            model.validate()?;
            self.selected = Some(model);
            return Ok(());
        }
        ensure!(
            name != "claude"
                || self.profile(name).is_some()
                || matches!(&self.model, Some(ModelSpec::Id(id)) if id == name),
            "Claude profile unavailable; install Claude Code and run `feather --login claude`"
        );
        // Always fall back to the original connection, never the last active one.
        self.selected = Some(self.profile(name).cloned().unwrap_or_else(|| Model {
            id: name.to_owned(),
            context_window: None,
            ..self.default_model().unwrap_or_default()
        }));
        Ok(())
    }

    pub fn set_effort(&mut self, level: &str) -> Result<()> {
        const LEVELS: [&str; 9] = [
            "default", "off", "none", "minimal", "low", "medium", "high", "xhigh", "max",
        ];
        ensure!(
            LEVELS.contains(&level),
            "expected default, off, minimal, low, medium, high, xhigh or max"
        );
        self.effort = Some(level.into());
        Ok(())
    }

    /// A configured profile by name or model ID, for an Agent call that picks one.
    pub fn profile_model(&self, name: &str) -> Result<Model> {
        let mut model = self.profile(name).cloned().with_context(|| {
            let names: Vec<_> = self.profile_names().map(|(name, _)| name).collect();
            format!(
                "unknown model profile {name:?}; configured: {}",
                names.join(", ")
            )
        })?;
        model.max_completion_tokens = self.token_limit.or(model.max_completion_tokens);
        Ok(model)
    }

    /// One line per profile for the Agent tool: name, model ID, where it runs, context and description.
    /// `default` is the model ID a subagent gets when no profile is named.
    pub fn profile_lines(&self, default: &str) -> Vec<String> {
        self.profiles
            .iter()
            .map(|(name, m)| {
                let mut line = format!("- {name}: {}", m.id);
                if let Some(host) = m.base_url.as_deref().and_then(|u| u.split('/').nth(2)) {
                    let _ = write!(line, " at {host}");
                }
                if let Some(c) = m.context_window {
                    let _ = write!(line, ", {}k context", c / 1000);
                }
                if m.id == default {
                    line.push_str(" (default)");
                }
                if let Some(d) = m.description.as_deref().filter(|d| !d.trim().is_empty()) {
                    let _ = write!(line, ". {}", d.trim());
                }
                line
            })
            .collect()
    }

    pub fn model_for(&self, role: &str) -> Result<Model> {
        self.role_model(role, None)
    }

    /// Like `model_for`, with the agent file's own `model:` used when settings name none.
    pub fn role_model(&self, role: &str, declared: Option<&str>) -> Result<Model> {
        let kind = role.rsplit('/').next().unwrap();
        let declared = declared.map(|id| ModelSpec::Id(id.into()));
        if let Some(spec) = self
            .models
            .get(role)
            .or_else(|| self.models.get(kind))
            .or(declared.as_ref())
        {
            return Ok(match spec {
                ModelSpec::Custom(model) => model.clone(),
                ModelSpec::Id(id) if let Some(model) = subscription(id) => model,
                ModelSpec::Id(id) => self.profile(id).cloned().unwrap_or_else(|| {
                    let default = self.default_model().unwrap_or_default();
                    Model {
                        id: id.clone(),
                        base_url: default.base_url,
                        api_key_env: default.api_key_env,
                        chat_template: default.chat_template,
                        provider: default.provider,
                        ..Model::default()
                    }
                }),
            });
        }
        let mut model = self
            .selected
            .clone()
            .or_else(|| self.default_model())
            .with_context(|| {
                format!("no model for {role}; set model, --model, FEATHER_MODEL or OPENAI_MODEL")
            })?;
        model.max_completion_tokens = self.token_limit.or(model.max_completion_tokens);
        if let Some(level) = &self.effort {
            model.reasoning_effort = (level != "default").then(|| level.clone());
        }
        Ok(model)
    }
}

impl Model {
    pub fn is_claude(&self) -> bool {
        self.provider.as_deref() == Some("claude")
    }

    /// Its ID, or for a Claude model also the family name, such as `sonnet`.
    fn answers_to(&self, name: &str) -> bool {
        let family = || self.id.strip_prefix("claude-")?.strip_prefix(name);
        self.id == name || self.is_claude() && family().is_some_and(|v| v.starts_with('-'))
    }

    pub fn is_codex(&self) -> bool {
        self.provider.as_deref() == Some(crate::codex::PROVIDER)
    }

    fn validate(&self) -> Result<()> {
        ensure!(!self.id.trim().is_empty(), "empty model ID");
        ensure!(
            self.max_completion_tokens != Some(0),
            "maxCompletionTokens must be positive"
        );
        ensure!(
            self.context_window != Some(0),
            "contextWindow must be positive"
        );
        if self.is_claude() {
            ensure!(
                self.base_url.is_none() && self.api_key_env.is_none(),
                "Claude CLI profiles do not use baseUrl or apiKeyEnv"
            );
            return Ok(());
        }
        ensure!(
            self.provider.is_none() || self.is_codex(),
            "unknown provider; expected openai-codex or claude"
        );
        self.url()?;
        Ok(())
    }

    pub fn effort(&self) -> Option<&str> {
        match self.reasoning_effort.as_deref() {
            Some("off" | "none") => Some("none"),
            Some("default") => None,
            other => other,
        }
    }

    pub fn url(&self) -> Result<String> {
        ensure!(!self.is_claude(), "Claude CLI has no HTTP endpoint");
        if self.is_codex() {
            let base = self.base_url.as_deref().unwrap_or(crate::codex::BASE_URL);
            return Ok(format!("{}/codex/responses", base.trim_end_matches('/')));
        }
        let base = self
            .base_url
            .clone()
            .or_else(|| variable("FEATHER_BASE_URL"))
            .or_else(|| variable("OPENAI_BASE_URL"))
            .unwrap_or_else(|| "https://api.openai.com/v1".into());
        let url = format!("{}/chat/completions", base.trim_end_matches('/'));
        let uri: ureq::http::Uri = url.parse().context("invalid model base_url")?;
        ensure!(
            matches!(uri.scheme_str(), Some("http" | "https"))
                && uri.host().is_some()
                && !uri.authority().unwrap().as_str().contains('@')
                && uri.query().is_none(),
            "invalid model base_url"
        );
        Ok(url)
    }

    pub fn key(&self) -> Result<Option<String>> {
        if self.is_codex() {
            return Ok(None);
        }
        match &self.api_key_env {
            Some(var) => Ok(Some(
                env::var(var)
                    .ok()
                    .filter(|v| !v.is_empty())
                    .with_context(|| format!("missing API key environment variable {var}"))?,
            )),
            None if self.base_url.is_some() => Ok(None),
            None => Ok(variable("FEATHER_API_KEY").or_else(|| variable("OPENAI_API_KEY"))),
        }
    }
}
