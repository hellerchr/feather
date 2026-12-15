# Feather

`feather` is a standalone Rust agent. Use interactive chat in a terminal, pass a headless task on the command line or stdin, or connect an IDE over ACP. It runs a model loop, executes tool calls, and returns a final answer or a stream of JSON Lines events. No Docker, daemon, or database required.

Bash is the default tool. Add Markdown skills and named agents to let the model delegate tasks, including to other models. Each agent can edit its own context without losing the saved conversation history.

## Quickstart

Build on Linux or macOS with Rust 1.95 or newer and a C compiler for bundled QuickJS. On macOS, install the Xcode Command Line Tools (`xcode-select --install`). On Windows, use WSL 2 and run these commands inside your Linux distribution; native Windows builds are not supported. The executable is `target/release/feather`.

```sh
cargo build --locked --release
FEATHER="$PWD/target/release/feather"
"$FEATHER" --help
```

Use an OpenAI-compatible Chat Completions endpoint with tool calling. Set `OPENAI_API_KEY` if needed and `OPENAI_BASE_URL` for a different endpoint. A model ID is enough for a single task:

```sh
"$FEATHER" --model gpt-4.1 --no-shell -p 'Summarize these notes: Launch moved to Friday. QA owns sign-off.'
```

To try skills and subagents, use the example config. `--check` shows model assignments without sending a request.

```sh
CFG="$PWD/examples/settings.json"
"$FEATHER" --config "$CFG" --check
printf '%s\n' 'Launch moved to Friday. QA owns sign-off.' | \
  "$FEATHER" --config "$CFG" --skill brief --no-shell --json -p -
```

The model-facing Bash schema is taken from Microsoft Freehand (`67a9683`). Feather runs `bash -lc` with a filtered environment that keeps the desktop session variables (display, D-Bus, Hyprland) so commands can open apps, which means login profiles can still set variables. `config.json` in each shell session records its workdir and default timeout. `timeout_s` overrides the default (1–86400 seconds). ACP approvals are enforced independently.

**Optional Bash output compaction** is off by default. To enable it, merge this into `~/.feather/settings.json` (set `false` to disable):

```json
{ "limits": { "compactOutput": true } }
```

Only successful direct commands are eligible. Each compact result reports what changed and links to the original log. Use `sed` on that log to read specific lines. For a one-off unfiltered run, use a pipeline such as `set -o pipefail; cargo test 2>&1 | cat`.

| Command | What can be shortened |
| --- | --- |
| `pytest -v`, `python -m pytest -v`, `python -m unittest -v` (also `python3`) | Recognized passing tests |
| `node --test` | Passing lines from the built-in spec reporter only when their count matches the summary; no TAP or package scripts |
| `go test`, `go test .`, `go test ./...` | Successful package rows become a count; packages without tests remain visible |
| `cargo test`, `cargo build`, `cargo check`, `cargo clippy` | Passing tests and routine dependency progress |
| `git status` | Group repeated labels without dropping paths or changing their order |

To remove the implementation and its tests, delete `src/shell/compact/` and rebuild. Existing `compactOutput` settings are then accepted but have no effect.

Compaction skips failures, timeouts, pipelines, compound commands, unsupported flags, Git diffs/logs/porcelain, and output over 4 MB. It requires at least 1 KiB of input, a reduction of at least 512 bytes before the notice, and a complete result that fits the normal output budget. The normal truncation rules below still apply when compaction is off or skipped.

Like [Freehand](https://github.com/microsoft/freehand/blob/67a9683/src/freehand/runtime/agent.py#L1566-L1582), Bash keeps the first and last 20,000 Unicode characters by default and links to the full output when truncated. Setting `limits.outputBytes` explicitly replaces that character limit with a UTF-8 byte budget, split between the two ends. The truncation notice and exit status are extra. For outputs over 4 MB, only the first and last 2 MB are decoded before truncation.

**In normal CLI mode, Bash runs without confirmation** in the current working directory, using programs available on `PATH`. Tool output may be sent to the configured model. Run in an isolated workspace with only the files needed for the task, or pass `--no-shell` to disable Bash for the whole agent tree.

## Subscription login

Type `/login` in chat and choose a provider. You can also use `/login codex` or `/login claude` directly. From a shell, use `feather --login codex` or `feather --login claude`.

Use `/models` to list available profiles and `/model NAME` to switch for this session. `/model default NAME` saves a profile for future launches in `~/.feather/settings.json` (or the explicit JSON config), leaving the current session unchanged. For example, `/model default opus` saves `"model": "claude/claude-opus-5-5"` for the built-in Claude Opus profile. Signing in does not change the current model.

- **Codex (ChatGPT):** open the device login URL and enter the code. Feather saves tokens in `~/.feather/auth.json` (mode 600) and refreshes them automatically. With no conflicting settings or existing Codex profile, `/model astra` selects `gpt-6.3-astra` without a settings edit. For a different model use `/model openai-codex/<id>` or configure a profile as below. `--login openai-codex` remains supported. Codex requests use the conversation UUID for `session-id` and `prompt_cache_key` to help reuse cached prompts across turns and resumes. Each subagent has a separate UUID. Requests still use `store: false`.
- **Claude:** [install Claude Code](https://code.claude.com/docs/en/setup) and make sure `claude` is on `PATH`. If already signed in, skip login. With no conflicting profile or model setting, select Sonnet with `/model claude` or `feather --model claude -p "Hello"`. Use `/model opus`, `/model fable` or `/model haiku` for the others, or set `"model": "claude/sonnet"` in settings. Feather passes the transcript to `claude -p` for each turn, without reading subscription credentials. Claude Code's own tools are disabled; Feather runs tool calls with its usual permissions. Replies arrive one turn at a time rather than token by token.

Example Codex profile in `settings.json`:

```json
{ "profiles": { "astra": { "id": "gpt-6.3-astra", "provider": "openai-codex", "contextWindow": 272000 } } }
```

## Web search

Set `"web": "<profile>"` to give every agent `WebSearch` and `WebFetch` (Claude Code's names and parameters). Each call is one Anthropic Messages request to that profile's endpoint (`baseUrl` with `/messages`) using Anthropic's server-side `web_search` / `web_fetch` tools; the agent gets the answer plus cited sources. To use the Anthropic Messages API directly, set `ANTHROPIC_API_KEY` in your environment. Claude subscription sign-in does not supply this key:

```json
{ "web": "sonnet", "profiles": { "sonnet": { "id": "claude-sonnet-5-5", "baseUrl": "https://api.anthropic.com/v1", "apiKeyEnv": "ANTHROPIC_API_KEY" } } }
```

## Settings and environment

No file is required. With a key supplied through your environment or secret manager, this works from any directory:

```sh
export OPENAI_MODEL=gpt-4.1
# OPENAI_API_KEY is supplied by the calling environment.
"$FEATHER" --no-shell -p 'Summarize: Friday launch approved.'
```

When no file is specified, settings are read in this order (last wins):

1. `~/.feather/settings.json` and optional `~/.feather/mcp.json`. `FEATHER_HOME` replaces `~/.feather` for settings and sessions.
2. **Only with `--trust-project`**: `.feather/settings.json`, `.feather/mcp.json`, then `.feather/settings.local.json` at the Git root (otherwise the working directory). Keep the local file out of Git. ACP resolves settings separately for each workspace. Trust only reviewed projects: settings may redirect model data or launch MCP programs.

`--config FILE` or `FEATHER_CONFIG` selects **one file instead** of auto-discovery; the CLI flag wins. Legacy `.toml` files remain supported explicitly. JSON uses camelCase. Paths to skill and agent directories resolve from the file defining them. Skill directories accumulate; `models`, `limits` and `mcpServers` merge by key, replacing entire entries rather than mixing credentials. `model` also accepts the alias `defaultModel`.

| Setting | Priority, highest first |
| --- | --- |
| Default model ID | `--model`, `FEATHER_MODEL`, `OPENAI_MODEL`, `model` |
| Endpoint | model `baseUrl`, `FEATHER_BASE_URL`, `OPENAI_BASE_URL`, `https://api.openai.com/v1` |
| Bearer key | `apiKeyEnv` names an environment variable. With a JSON `baseUrl`, no implicit key is sent. Otherwise `FEATHER_API_KEY`, then `OPENAI_API_KEY`. |
| Default model output limit | `FEATHER_MAX_COMPLETION_TOKENS`, `maxCompletionTokens` |
| Default model reasoning effort | `--effort`, `FEATHER_REASONING_EFFORT`, `reasoningEffort` |

Use a trusted environment: setting a base URL through the environment redirects requests **and the selected default key**. For multiple providers, pair each explicit `baseUrl` with its own `apiKeyEnv`. Never put raw tokens in the config, command line or prompts. No `.env` files are read implicitly. Feather does not import Claude or Pi credentials; see [Subscription login](#subscription-login).

## Terminal chat

```sh
"$FEATHER" --model gpt-4.1 --no-shell     # interactive when stdin and stdout are terminals
"$FEATHER" --tui --config "$CFG"          # explicit; -i is the short form
"$FEATHER" --tui --config "$CFG" -c       # continue the latest session in this directory
```

The inline UI preserves terminal scrollback. Type `/` for suggestions, ↑/↓ to select or recall history, Tab to complete, Enter to submit (queued while a turn runs), Ctrl+Enter to steer the running turn (the message reaches the model at its next request; needs a terminal with the kitty keyboard protocol) and Alt+Enter or Ctrl+J for a new line. Markdown renders as the answer streams. Tables honor column alignment, wrap wide cells, and switch to labeled rows on very narrow screens. Matching gray rules frame the input. A compact thinking indicator shows elapsed time and the interrupt shortcut. Each turn closes its own timeline with a short duration. The versioned Feather wordmark appears once at interactive startup only. `feather --version` prints the installed version. Session details are available with `/status`. The footer shows the selected model, effort, working directory and the **saved transcript size as a percentage of `limits.contextBytes`**, not a provider token estimate. Startup lists every available skill and configured MCP server, wrapping across rows without launching servers.

- Markdown web links use OSC 8. Use your terminal’s normal link shortcut, or press **F2** and click a visible link to open it with `xdg-open` (**Esc** cancels). In Foot, **Ctrl+Shift+O** also opens links by keyboard, including in scrollback. Plain output and `NO_COLOR` keep the destination visible.
- **Enter** while busy queues a message. **Ctrl+Enter** steers with the current draft, or with the next queued message if the draft is empty. Queued slash commands stay queued. **Esc** stops the current turn, preserving the draft and queued messages; the next message runs automatically. **Ctrl+C** clears the draft. On an empty prompt it quits immediately, cancelling the active turn and dropping queued messages. **Ctrl+D** on an empty line or `/quit` exits. Interrupting cannot undo a completed tool call.
- **Tab** cycles configured model profiles and **Shift+Tab** cycles thinking effort. During a response, changes take effect on the next prompt. In the slash menu these keys complete the command or navigate backwards instead. Changing providers sends retained context to the new provider. Use `/new` to start clean.
- Tool cards show the command, last five output rows and duration. **Ctrl+O** expands or collapses recent tool output. **PgUp/PgDn** scroll the expanded view. The viewer is bounded (up to 16 cards and 4,096 rows) and shows model-visible output, not raw intermediate MCP data.
- **@** opens a fuzzy file picker (Git-tracked and untracked, non-ignored files; otherwise a directory walk). Type to filter, **Tab** or **Enter** inserts `@path`. On submit, each mentioned file that exists is appended as a `<file path="…">` block; files over 64 KiB or binary are noted instead of inlined.
- **Ctrl+B** or **`/shells`** shows the running Bash command, description, process group and elapsed time. Use ↑/↓ to switch, PgUp/PgDn to scroll and Esc to close. The footer shows `● N shells · Ctrl+B` while jobs run, including subagents and local `&` jobs in the original process group. Jobs in a new session or on a remote host are not tracked after the launcher exits.
- **Ctrl+T** opens subagents: straight into the only running one, else a list with running agents first. Inside an agent, **Tab/Shift+Tab** jump between running agents and ↑/↓ step through all. **Alt+1…9** opens the running agent with that number in the live rows. The footer shows `● N agents · Ctrl+T` while any run.
- **Ctrl+V** inserts a numbered clipboard PNG marker on Linux (`wl-paste` or `xclip`). If the terminal intercepts the shortcut, use `/image PATH` for PNG, JPEG, GIF or WebP. Remove a marker before submitting to exclude its attachment. Images require a vision-capable provider. Image data is sent with the message and retained in saved context and history. Base64 image bytes count against `limits.contextBytes`. With ImageMagick (`magick`) installed, Feather automatically shrinks large PNG and JPEG attachments to JPEG to leave room for the conversation. GIF and WebP are sent unchanged. The source file or clipboard is never modified. The input limit is 32 MiB per image.
- **↑/↓** move through wrapped lines before history. On an empty draft while busy, **↑** takes the newest queued message back for editing, including images. **Alt+←/→** move by word. **Ctrl+_** undoes an edit, **Ctrl+Y** restores the last text cut with Ctrl+U/K/W and **Ctrl+S** swaps the draft with a stash.
- **Ctrl+R** searches recent prompts. Repeat to go back, Enter to edit, Esc to cancel. Normal interactive sessions store the last 100 text-only prompts (up to 64 KiB each) under `$FEATHER_HOME/prompts` per project, excluding `!` commands and `/btw` questions. With `--no-session` or an explicit configuration file, prompt recall stays in memory. `--no-session` uses temporary conversation storage. `NO_COLOR=1` disables styling. Use `--no-stream` to wait for complete replies.

### Working alongside the agent

Type `!git status` to run a local Bash command immediately, even during a turn. This does **not** make a model request. The command runs without confirmation in the workspace; `--no-shell` and role restrictions still apply. Bounded results are shown in the terminal and passed to the next main-model request as command output. Avoid commands that print credentials.

**Ctrl+X Ctrl+B** moves the latest foreground tool shell into the background. In `/shells`, press `b` to background a foreground shell or `x` to stop it. The last 16 background results remain available after completion. In `/agents`, press `x` to stop the selected agent and its descendants. Backgrounding doesn't remove the timeout. Completion reports include failures. The terminal owns these tasks: switching sessions or exiting is not a way to leave managed work running. Stopping a task cannot undo its side effects.

### Inline diagrams

Feather draws top-level `mermaid` fences as selectable Unicode text in completed replies and replayed sessions, including in tmux. Diagrams use the current theme and reflow on resize. During streaming, each block switches from source to a Unicode diagram as soon as its closing fence arrives. Failed layouts and diagrams too wide for the terminal show the source instead. The transcript always retains the Markdown.

Rendering uses [mermaid-text](https://crates.io/crates/mermaid-text) in a time-limited worker. Flowcharts, sequence and state diagrams need no Node or graphics support. Set `FEATHER_DIAGRAMS=off` for source only. Feather attempts up to ten diagrams per reply, each with at most 16 KiB of source.

### Chat commands

| Command | Action |
| --- | --- |
| `/shells`, `/agents` | Inspect and control shells or subagents. |
| `/btw QUESTION` | Ask the current model separately using a snapshot of the saved conversation. One request at a time; no tools, no insertion of the question or answer into the main transcript. |
| `/theme`, `/theme mint` | Pick an accent with ↑/↓ and Enter or set it directly. The choice is saved in `$FEATHER_HOME/theme` (default: purple). |
| `/goal <objective>` | Start a bounded goal run immediately |
| `/goal`, `/goal resume`, `/goal clear` | Inspect, resume, or forget this session’s objective |
| `/help`, `/status` | Show controls or current model, session and workspace |
| `/login` | Choose a provider to sign in |
| `/models`, `/model NAME` | List configured profiles or switch models for subsequent prompts |
| `/model default NAME` | Save a profile for future launches without switching this session |
| `/effort LEVEL` | Change reasoning effort, or use `/effort default` to omit the override |
| `/new` | Clear the screen and scrollback, start a new conversation, and redraw the banner |
| `/clear` | Clear the screen, tool previews and terminal scrollback where supported. Keep the conversation and saved history. |
| `/context` | Show how full the context window is, split into system prompt, tools, project context (AGENTS.md, skills, environment) and messages, plus token totals for the session |
| `/context edit` | Open the retained transcript in `$VISUAL` or `$EDITOR` (`vi` by default) |
| `/usage` | Show Claude and Codex subscription limits (5-hour and weekly windows) and when they reset |
| `/image PATH` | Attach an image to the next prompt |
| `/mcp` | List configured MCP servers |
| `/sessions`, `/resume ID` | List or resume saved sessions in this workspace |
| `/skills` | List available skill commands and descriptions |
| `/<name> [task]` | Run a skill for this message only, e.g. `/brief Summarize the notes above` |

Skills appear directly in the `/` menu. Tab completes a name so you can add instructions; Enter invokes it. Built-in commands take precedence. `--skill NAME` still sets a default for the whole run.

Chat uses the same permissions as the headless CLI: Bash and configured MCP tools run without confirmation. Use `--no-shell` and omit MCP servers for text-only conversations. `-p`, `--json` and `--acp` never auto-start the terminal UI.

### Goal mode

`/goal Compare these reports and verify each discrepancy` starts work immediately. The root model alone receives a `finish_goal` tool: it must report `complete` with evidence or `blocked` with what is missing. Completion is model-reported, not independently certified. A plain progress reply triggers at most one continuation reminder; another plain reply pauses the goal. The normal turn, time and request limits still apply.

Press **Esc** or send `/goal pause` to interrupt. `/goal` shows the saved objective and status. `/goal resume` explicitly starts another bounded run from a paused or blocked goal. `/goal clear` removes the objective, not the conversation. `/new` starts a separate session. The objective survives context edits and restarts in the session’s `goal.json`; no background work starts on session load. With `--no-session` it is temporary.

## IDEs and meta-harnesses (ACP)

Launch the same binary as an [Agent Client Protocol](https://agentclientprotocol.com/) v1 agent. For example, in a client that accepts a command and arguments:

```json
{
  "command": "/absolute/path/to/feather",
  "args": ["--acp", "--config", "/absolute/path/to/settings.json"]
}
```

Pass credentials via the process environment. No `-p` or `--json`: stdin/stdout are reserved for newline-delimited JSON-RPC. Use `--no-shell` to disable Bash. Each session has a client-supplied absolute working directory. Relative configuration paths are still relative to the config file.

- Supports `initialize`, `session/new`, `session/prompt`, `session/cancel`, `session/load` (replay retained messages) and `session/resume` (no replay). One active prompt per session. Different sessions can run concurrently.
- Tool progress and final answers arrive via `session/update`. Bash and MCP tool calls require one-time `session/request_permission` approval, including in child agents. Declines and missing approvals do not execute the command. No client filesystem or terminal APIs are needed.
- Text and resource-link inputs only; a link is passed as a URI, not fetched. Root assistant text streams as `agent_message_chunk` updates by default. Pass `--no-stream` for providers without SSE support. Cancelling during model I/O discards late results; the underlying HTTP request may finish up to its timeout. The client should send `mcpServers: []`: servers are configured by the operator, not launched from client input.

## Code Mode and MCP

Code Mode is the only model-facing interface to MCP. Add trusted stdio servers to `settings.json` or an optional `mcp.json`:

```json
{
  "mcpServers": {
    "notes": {
      "description": "Notebook records",
      "command": "/absolute/path/to/notes-mcp",
      "args": ["--stdio"],
      "tools": ["list-items", "count"],
      "env": ["NOTES_API_KEY"]
    }
  }
}
```

`env` lists variable names to pass through, not secret values. Omit `tools` to expose all tools or set `"tools": []` to disable a server. Connections are lazy. Without configured servers there is no Code Mode tool, prompt, or VM.

The system prompt names the configured servers and gives a short guideline:

```text
Use codemode for MCP. Chain related calls and filter results in one script.
Servers: notes (Notebook records)
```

Only operator-supplied names and first-line descriptions appear here, never server commands, environment variables, or schemas. The list is bounded to keep the system prompt small.

The model sees **one** `codemode` function with a `code` string, not every MCP schema. Inspired by [Pi's Code Mode](https://github.com/earendil-works/pi), scripts run as async JavaScript function bodies. For example, the model can first `return searchTools('notes')`, inspect `return describeTool('mcp__notes__list_items')`, then request and reduce a result locally:

```js
const page = await tools.mcp__notes__list_items({size: 100});
if (page.isError) throw new Error('Could not load notes');
return page.structuredContent.items.filter(item => item.open).length;
```

`ALL_TOOLS` contains names and descriptions. `searchTools(query, {limit: 8})` matches keywords. `describeTool(name)` returns the original schema with the script-visible name. Non-alphanumeric characters in server and tool names become `_`; collisions are rejected. Tool calls return the MCP `CallToolResult` object. The model receives only `return`, `text(value)`, `console.log(...)` and error messages. Code itself, selected output and ordinary chat messages are retained. Nested tool events report names, timing, `parent_call_id` and status, not intermediate response bodies.

- QuickJS is linked into the Rust executable, not Node.js. No VM or MCP process starts until the first script. Servers are initialized once per run (one ACP prompt), shared across its agents, and shut down on exit. Scripts and server requests are serialized in this version. JS variables do not persist across calls.
- Each script has a 16 MiB JS heap limit, 32 tool calls, a 128 KiB source limit, `limits.outputBytes` for returned text and `limits.codeTimeoutS` (default 30) including server I/O. MCP messages and the tool catalog are capped at 2 MB each. Limits on JavaScript are not OS process limits.
- No Node APIs, timers, direct filesystem, network or Bash bindings inside JS. `--no-shell` removes Bash, **not** explicitly configured MCP access. A server is a real process running with the agent's OS privileges in the workspace; trust its executable and configuration. It inherits PATH, HOME, LANG, TMPDIR and the explicitly named environment variables. CLI tool calls run without confirmation. Use an isolated environment when appropriate. Calls already made cannot be rolled back if a script fails.

## Model selection

[examples/settings.json](examples/settings.json):

```json
{
  "model": "gpt-4.1",
  "models": {
    "extractor": "gpt-4.1-mini"
  },
  "skills": ["skills"],
  "agents": "agents"
}
```

Lookup order: `skill/role`, `role`, default. A string override uses the default connection with the specified ID. For a different endpoint, use a model object with `id` and `baseUrl` (also supported for the default). The following example sends no API key to the local endpoint:

```json
{
  "model": "gpt-4.1",
  "models": {
    "brief/extractor": {"id": "qwen3:8b", "baseUrl": "http://127.0.0.1:11434/v1"}
  }
}
```

### Switching models and reasoning effort

To give different providers short names, add `profiles` to `settings.json`. Profiles are optional and separate from the `models` map that routes subagent roles.

```json
{
  "model": "main",
  "profiles": {
    "main": {"id": "gpt-4.1", "aliases": ["fast", "work"], "apiKeyEnv": "OPENAI_API_KEY"},
    "local": {"id": "qwen3:8b", "baseUrl": "http://127.0.0.1:8000/v1", "chatTemplate": true}
  }
}
```

An optional `aliases` list gives a profile extra names. Here `/model fast`, `--model work` and `/model main` use the same connection. `/model default fast` saves `main`. Use unique, single-word aliases.

`feather --models` lists configured profiles offline. Use `--model local --effort low` or `/model local` followed by `/effort low` in chat. The full model ID also resolves a matching profile. Otherwise a literal model ID uses the configured default connection. Model changes preserve history: the next provider receives the retained conversation. Use `/new` before switching to avoid sharing prior messages. Changes apply to the current process only; explicitly routed roles keep their own settings.

Effort values are `default`, `off`, `minimal`, `low`, `medium`, `high`, `xhigh` and `max`. Support depends on the provider. Standard requests use `reasoning_effort` (`off` sends `none`); `chatTemplate: true` sends `chat_template_kwargs.enable_thinking` and, when enabled, `chat_template_kwargs.reasoning_effort`, plus `max_tokens` instead of `max_completion_tokens` when a token limit is set. `default` omits effort fields.

## Write a skill

See [brief/SKILL.md](examples/skills/brief/SKILL.md) and its [extractor](examples/skills/brief/agents/extractor.md). A skill is a Markdown file with optional frontmatter:

```markdown
---
description: Turn notes into a decision brief.
---
Separate decisions from proposals. For long notes ask the extractor for a second reading.
```

Names come from the folder or filename. Markdown alone works; optional frontmatter can supply `name`, `description`, and for an agent `shell: false` or `model:` (a profile name or model ID). A `models` entry in settings overrides an agent's `model:`. The model sees descriptions; a child receives its own prompt and the task sent to it. Only its final answer or an error comes back. Independent handoffs in the same reply can run in parallel. Avoid concurrent edits to the same files.

- `--skill brief` loads that skill and offers short names like `extractor`. A role can ask siblings and shared agents for help, but not itself or another skill's private roles. Shared agents see other shared agents. If a local and shared name collide, the local name stays qualified.
- Without `--skill`, the shell-enabled root gets Microsoft Freehand's `<context>` block at the start of its first message: environment, instruction files and one `- name: description (path)` line per skill. It reads matching instructions with Bash. `disable-model-invocation: true` hides a skill until explicitly selected. `--skills DIR` adds a trusted folder of skills.
- By default Feather reads personal instructions from `~/.feather/AGENTS.md` (fallback `CLAUDE.md`) and discovers `~/.agents/skills/*/SKILL.md` and `~/.feather/skills/*/SKILL.md` before configured skill directories, plus shared agents in `~/.agents/agents/*.md` and `~/.feather/agents/*.md` before the configured `agents` directory. `FEATHER_HOME` replaces `~/.feather`. Explicit `--config` or `FEATHER_CONFIG` skips these personal defaults.
- `--trust-project` also reads `AGENTS.md` (fallback `CLAUDE.md`) at every level from the Git root to the working directory. Without a Git root, only the current directory is considered. Each level adds `.agents/skills`, `.freehand/skills`, then `.feather/skills`, and likewise `.agents/agents`, `.freehand/agents`, then `.feather/agents`. Later directories replace earlier skills of the same name, including their private agents, and earlier shared agents of the same name. Only trust reviewed workspaces.
- Discovery reads only the skill header. `disable-model-invocation: true` (also `yes` or `1`) keeps the skill and its agents out of automatic suggestions, not out of the user's slash commands.
- **Migration:** replace `[routes]` and alias tables with direct `models` entries. Remove `preflight` and `delegates` from Markdown; they no longer enforce execution or restrict delegation. Express intent in prose. To require a particular role to run, call `--agent` directly.

## Subagent tool

Every model sees the same Claude Code–style `Agent` tool when roles are available. Skills can just say “Ask the extractor to list any open decisions.” The corresponding tool arguments look like this:

```json
{
  "description": "Extract open decisions",
  "subagent_type": "extractor",
  "prompt": "List decisions and open questions in these notes: …"
}
```

`description` labels the task in progress events. `subagent_type` selects a visible role; the operator's configuration determines its model. `prompt` is the task the child receives in a fresh conversation. The call returns the child's final answer followed by its `agentId`. Independent calls can run in parallel.

`SendMessage {to, message}` continues a finished child with its full context, like Claude Code: the parent passes the `agentId` and only what is new, and gets the child's next final answer back. Running teammates can also receive messages in their inbox. Only the launching agent can continue a finished child. Children and their live inboxes are kept for the rest of the run.

Each child has its own editable transcript and execution journal. The parent records a unique assignment for every launch and follow-up. If a process stops before the parent saves a foreground result or background notification, recovery checks the matching child completion record. It returns the bounded final answer or reports the assignment as interrupted; it never restarts the child or copies its private tool history into the parent. Agent IDs and names are local to the run, not reusable handles across restarts. Older `Task` and `delegate` calls are accepted but not advertised.

## Sessions and monitoring

Runs persist by default under `$FEATHER_HOME/sessions/<id>` (default `~/.feather/sessions/`, container `/state/sessions/`). No database or daemon. `--session DIR` uses an explicit directory instead; reuse the same flag to resume it. `--no-session` discards temporary state on normal exit. Resume preserves conversation, not runtime settings: pass the same skill, model and shell flags if needed.

```sh
"$FEATHER" --list-sessions --json                   # current working directory, newest first
"$FEATHER" --config "$CFG" -c -p 'Continue'          # most recent here
"$FEATHER" --config "$CFG" --resume ID -p 'Follow up'
```

Plain `-p` prints only the answer on success. Errors go to stderr. Session events are still recorded unless you pass `--no-session`; use `--json` for live progress. Add `--stream` to receive root assistant text as it arrives (including any text before tools). With `--json --stream`, `text_delta` events precede the complete `result`; don't append the summary to the streamed text. Child replies and reasoning are not streamed. Tool arguments are collected and validated before execution. Providers that ignore the stream request and return ordinary JSON yield one chunk. `--json` streams the same JSON Lines as `events.jsonl`. Each event has `session_id`, `run_id`, `ts_ms` (Unix milliseconds), and a per-run `seq`. Root agent ID is 0. `agent_start`/`agent_end` link children by `parent` and `call_id`. Model events carry model ID, turn, latency and usage; tool events carry call ID, description, duration and dispatch status. For Bash, check `shell.exit_code` and `shell.timed_out` separately from dispatch success. `retry` and `context_edit` explain changes. `result` gives status, summary, duration, HTTP attempts and total reported usage. Exit codes: 0 complete, 1 run failed, 2 startup error (stderr, possibly before any events).

```text
<session>/
  meta.json           # workspace, last status, run count and cumulative usage
  events.jsonl        # ordered monitoring stream, including child activity
  history.jsonl       # append-only conversation and tool execution journal
  transcript.json     # current editable model context
  agents/<run>-<id>/  # independent child history and transcript
  .bash-output/       # full logs for filtered or truncated Bash results, including child agents
```

At most once a day, opening a managed session automatically removes full Bash logs older than 30 days from unlocked managed sessions idle for at least 30 days. Saved output excerpts and conversation history remain available, but old full-output links may expire. Custom `--session` directories and legacy logs outside `.bash-output/` are not swept.

**Session isolation.** Multiple Feather instances can work in the same repository. Each session has its own directory lock, journal and editable transcript. Resuming a locked session fails, including when `--continue` selects it; Feather never silently substitutes another session. These locks do not coordinate writes to shared project files. An unlocked session still marked running is listed as interrupted.

**Process interruption.** Before running tools, Feather journals the assistant's plan, then each dispatch and result. A completed turn commits the results in the model's call order, even when agents finish out of order. Clean resumes load just the active transcript. On reopening an interrupted session, Feather discards an unterminated journal tail, replays that session's history and closes any unfinished plan. It restores completed results, marks dispatched calls without results as possibly executed, and marks undispatched calls as not executed. Valid edits to the live context are preserved ahead of the recovered turn. A missing or malformed transcript can be rebuilt from history.

Recovery **never reruns commands** or restarts background agents. Check the workspace before repeating interrupted work: a shell command can outlive Feather. These are process-crash safeguards, not transactions around external effects or a guarantee against power loss. `--no-session` has no persistent journal.

**Model-directed compaction.** After tool turns the model sees the previous input token count (if reported by the provider) and the percentage of `limits.contextBytes` used by the serialized request. Add `"contextWindow": 128000` to a model or profile to show token capacity and percentage. Use the actual provider limit. The two budgets are independent. At 80% of a known token window or local byte budget, Feather prompts the model to trim its context while it still has room. No independent summarizer runs, so a model that ignores the warning or a single oversized turn can still reach a hard limit. `/context edit` lets you trim manually.

**Context is not history.** A model with Bash can edit `$FEATHER_SESSION/transcript.json` (`$FREEHAND_SESSION` also works). Use `{"items":[...]}` or a bare array of Chat Completions messages. Preserve tool-call/result pairs. Messages support text and `image_url` parts. `.state/transcript.last_good.json` provides a separate rollback snapshot for unaccepted edits, including across restart. Without Bash, after the first exchange the `compact` tool lets it replace prior context with a summary. Both retain the current turn. Invalid edits are ignored; a provider rejection can restore the old prefix without repeating tools. Full command output is retained separately when the excerpt is filtered or truncated.

**Journal format.** Records without `step` are ordinary message batches, including older histories: append `items` unless `replace` is true. A `"plan"` opens one tool turn. `{"start":"CALL_ID"}` and `"result"` refer to calls within that plan. `{"commit":N}` inserts the plan and ordered results at index `N` in the commit's `items` before applying the batch. An `"omitted"` record closes an oversized plan with a warning instead; its results remain in history. Edit `transcript.json`, not the journal.

Treat logs and volumes as sensitive: prompts, model output, command arguments, results and errors may contain private data. This is not a tamper-proof audit trail; a shell has the same file access as the runtime. Set storage quotas and a retention policy outside the runner.

Optional `limits` defaults: no turn or request limit (`maxTurns` and `maxRequests` 0 mean unlimited), 12 children, depth 2, 4 workers. Keys: `maxTurns`, `maxRequests`, `maxAgents`, `maxDepth`, `maxParallel`, `shellTimeoutS` (120), `requestTimeoutS` (180; the longest wait for a model reply to start or for the next streamed bytes. A reply that keeps streaming has no total limit, and a stream that drops or stalls is retried), `retries` (2), `outputBytes` (32000 for non-shell results; Bash defaults to 40000 characters), `contextBytes` (1000000). Context overflow stops the run rather than silently dropping history.

## Development

Run `cargo test --locked` for unit and integration tests. They use a local scripted model, not Docker or provider credentials.

For the interactive UI, install Python 3 and tmux and run `cargo test --locked --test terminal -- --ignored`. Cargo builds Feather and passes the binary to the isolated terminal test. CI runs both suites on Linux and macOS.

Run `./scripts/check.sh` before committing. CI runs its lint checks separately from the tests. It needs Rust with Clippy and rustfmt, `cargo-machete` (`cargo install cargo-machete --locked`), `uvx` and `npx`. The first run downloads Ruff and jscpd. These tools are not needed to run Feather.

The checks reject compiler and Clippy warnings (including cognitive complexity, long functions and excessive boolean flags), unused dependencies, and exact duplicates of at least 8 lines and 70 tokens in `src/` and `scripts/`. Tests are outside the duplication scan. `tests/architecture.rs` checks direct Rust imports and qualified paths against the core modules' dependency allowlists. It does not expand macros or follow re-exports.

`python3 scripts/bench.py` measures the release binary with GNU time.

## Optional: run in Docker

The [Dockerfile](Dockerfile) is one example of packaging the same binary with skills and shell utilities. It uses Alpine, BusyBox, Bash, Python 3, ripgrep and jq. These are deployment choices, not requirements for the Rust runtime.

```sh
docker build -t feather .
docker run --rm feather --check

# Example: supply a read-only input directory to the logs skill.
docker run --rm --init --read-only --cap-drop=ALL --security-opt=no-new-privileges \
  -v "$PWD/logs:/work:ro" -v agent-state:/state -e OPENAI_API_KEY \
  feather --json --skill logs -p 'Summarize events.jsonl. Cite timestamps and counts.'
```

The example image runs as UID/GID 65532 and needs writable storage at `/state`. To check the packaging on a Linux Docker host, run `python3 scripts/test_container.py` after building the image.

Independent implementation of the headless core of [Microsoft Freehand](https://github.com/microsoft/freehand/tree/67a968330f376e5b3791e2778caf27cd908c5781), not a drop-in replacement. Text Chat Completions only; no graphical UI, OAuth or automatic compaction. See [LICENSE](LICENSE).
