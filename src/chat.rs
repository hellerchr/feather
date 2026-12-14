//! Model request encoding, transport, retries and response validation.
mod claude;
mod stream;
use crate::{
    cancel::Cancel,
    config::{Limits, Model},
    message::{ContextRejected, Message, Role, WireMessage},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
pub use stream::Interrupted;
pub(crate) use stream::events;

#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    messages: Vec<&'a Message>,
    #[serde(skip_serializing_if = "<[Value]>::is_empty")]
    tools: &'a [Value],
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<StreamOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    chat_template_kwargs: Option<Thinking<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'a str>,
}

#[derive(Serialize)]
struct Thinking<'a> {
    enable_thinking: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'a str>,
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

enum Reply {
    Success(Result<Response>),
    Failure(u16, Option<u64>, Vec<u8>),
}

#[derive(Deserialize)]
pub struct Response {
    pub choices: Vec<Choice>,
    pub usage: Option<Usage>,
}

#[derive(Deserialize, Default, Clone, Copy, Serialize)]
#[serde(default)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_tokens_details: Option<PromptDetails>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_hit_tokens: Option<u64>,
}

#[derive(Deserialize, Default, Clone, Copy, Serialize)]
#[serde(default)]
pub struct PromptDetails {
    pub cached_tokens: u64,
}

impl Usage {
    pub fn cached_tokens(&self) -> u64 {
        self.prompt_tokens_details
            .map(|d| d.cached_tokens)
            .filter(|&n| n > 0)
            .or(self.prompt_cache_hit_tokens)
            .unwrap_or_default()
    }
    pub fn add(&mut self, u: Self) {
        let cached = self.cached_tokens().saturating_add(u.cached_tokens());
        self.prompt_tokens = self.prompt_tokens.saturating_add(u.prompt_tokens);
        self.completion_tokens = self.completion_tokens.saturating_add(u.completion_tokens);
        self.prompt_tokens_details = Some(PromptDetails {
            cached_tokens: cached,
        });
        self.prompt_cache_hit_tokens = None;
    }
}

#[derive(Deserialize)]
pub struct Choice {
    pub message: WireMessage,
    pub finish_reason: Option<String>,
}

pub struct Prompt<'a> {
    pub session_id: uuid::Uuid,
    pub system: &'a Message,
    pub history: &'a [Message],
    pub tools: &'a [Value],
}

#[derive(Clone)]
pub struct Client {
    cancel: Cancel,
    agent: ureq::Agent,
    requests: Arc<AtomicUsize>,
    max_requests: usize,
    retries: usize,
    context_bytes: usize,
    timeout: Duration,
}

impl Client {
    pub fn new(limits: &Limits, cancel: Cancel) -> Self {
        // Long agent replies can stream for many minutes; bound only silence.
        Self::build(limits, cancel, None)
    }

    /// One attempt, with a total timeout even if the caller stops waiting.
    pub fn one_shot(limits: &Limits, cancel: Cancel) -> Self {
        let timeout = Duration::from_secs(limits.request_timeout_s);
        let mut client = Self::build(limits, cancel, Some(timeout));
        client.retries = 0;
        client
    }

    fn build(limits: &Limits, cancel: Cancel, total: Option<Duration>) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(total)
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(limits.request_timeout_s)))
            .timeout_per_read(Some(Duration::from_secs(limits.request_timeout_s)))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        Self {
            cancel,
            agent,
            requests: Arc::default(),
            max_requests: limits.max_requests,
            retries: limits.retries,
            context_bytes: limits.context_bytes,
            timeout: Duration::from_secs(limits.request_timeout_s),
        }
    }

    /// Share the connection pool and request budget across independently stoppable agents.
    pub fn with_cancel(&self, cancel: Cancel) -> Self {
        Self {
            cancel,
            ..self.clone()
        }
    }

    pub fn count(&self) -> usize {
        self.requests.load(Ordering::Relaxed)
    }

    /// One Claude CLI request, retried when the CLI goes silent.
    fn claude(
        &self,
        model: &Model,
        input: &claude::Prompt<'_>,
        retry: impl Fn(usize, &str, Duration) -> Result<()>,
    ) -> Result<Response> {
        for attempt in 0.. {
            self.cancel.check()?;
            self.count_request()?;
            match claude::complete(model, input, &self.cancel, self.timeout) {
                Err(e) if e.is::<claude::Stalled>() && attempt < self.retries => {
                    let delay = Duration::from_millis(250 << attempt);
                    retry(attempt + 1, &format!("{e:#}"), delay)?;
                    self.cancel.sleep(delay)?;
                }
                result => return result,
            }
        }
        unreachable!()
    }

    pub fn complete(
        &self,
        model: &Model,
        prompt: Prompt<'_>,
        retry: impl Fn(usize, &str, Duration) -> Result<()>,
        mut delta: Option<impl FnMut(&str) -> Result<()>>,
    ) -> Result<(Message, Usage, usize)> {
        if model.is_claude() {
            let mut input = claude::Prompt::new(prompt.system, prompt.history, prompt.tools)?;
            self.check_size(input.bytes)?;
            if let Some(reminder) = self.reminder(input.bytes, prompt.tools) {
                input.remind(&reminder, self.context_bytes);
            }
            let data = self.claude(model, &input, &retry)?;
            let usage = data.usage.unwrap_or_default();
            let msg = accept(data)?.context("empty Claude reply")?;
            if let (Some(emit), Some(text)) = (&mut delta, msg.body())
                && !text.is_empty()
            {
                emit(text)?;
            }
            return Ok((msg, usage, input.bytes));
        }
        let stream = delta.is_some();
        let codex = model.is_codex();
        let body = std::sync::Arc::new(self.encode(model, &prompt, stream)?);
        let url = model.url()?;
        let mut key = model.key()?;
        for attempt in 0..=self.retries {
            self.cancel.check()?;
            self.count_request()?;
            let mut request = self
                .agent
                .post(&url)
                .header("Content-Type", "application/json");
            if codex {
                let (token, account) = crate::codex::credentials()?;
                // ChatGPT routes by session-id. Match the body cache key on every retry.
                request = request
                    .header("session-id", prompt.session_id.to_string())
                    .header("chatgpt-account-id", account)
                    .header("OpenAI-Beta", "responses=experimental")
                    .header("originator", "pi")
                    .header("accept", "text/event-stream");
                key = Some(token);
            }
            if let Some(key) = &key {
                request = request.header("Authorization", format!("Bearer {key}"));
            }
            let mut delay = Duration::from_millis(250 << attempt);
            let bytes = body.clone();
            let mut emitted = false;
            let mut publish = |text: &str| {
                if let Some(f) = &mut delta {
                    f(text)?;
                    emitted = true;
                }
                Ok(())
            };
            let result = self.cancel.http(
                move |emit| send(request, &bytes, codex, stream, emit),
                &mut publish,
            )?;
            let reason = match result {
                Ok(Reply::Success(Err(e))) if stream::retryable(&e) => {
                    format!("model stream failed: {e:#}")
                }
                Ok(Reply::Success(data)) => {
                    let data = data?;
                    let usage = data.usage.unwrap_or_default();
                    if let Some(msg) = accept(data)? {
                        // Some gateways ignore stream=true and send one JSON reply.
                        if !emitted
                            && let (Some(emit), Some(text)) = (&mut delta, msg.body())
                            && !text.is_empty()
                        {
                            emit(text)?;
                        }
                        return Ok((msg, usage, body.len()));
                    }
                    "empty model reply".to_owned()
                }
                Ok(Reply::Failure(status, retry_after, raw)) => {
                    if let Some(s) = retry_after {
                        delay = Duration::from_secs(s.min(30));
                    }
                    failure(status, &raw, key.as_deref())?
                }
                Err(
                    e @ (ureq::Error::ConnectionFailed
                    | ureq::Error::Io(_)
                    | ureq::Error::Timeout(_)),
                ) => e.to_string(),
                Err(e) => return Err(e.into()),
            };
            ensure!(attempt < self.retries, "{reason} (no retries left)");
            // Nothing from a failed attempt is kept or executed, so retrying is safe;
            // the reason tells viewers that any text already shown was discarded.
            let suffix = if emitted {
                "; partial reply discarded"
            } else {
                ""
            };
            retry(attempt + 1, &format!("{reason}{suffix}"), delay)?;
            self.cancel.sleep(delay)?;
        }
        unreachable!()
    }

    /// The request body in the provider's wire format, with a context reminder near the limit.
    fn encode(&self, model: &Model, prompt: &Prompt<'_>, stream: bool) -> Result<Vec<u8>> {
        let mut request = Request {
            model: &model.id,
            messages: std::iter::once(prompt.system)
                .chain(prompt.history)
                .collect(),
            tools: prompt.tools,
            stream,
            stream_options: stream.then_some(StreamOptions {
                include_usage: true,
            }),
            max_completion_tokens: model.max_completion_tokens.filter(|_| !model.chat_template),
            max_tokens: model.max_completion_tokens.filter(|_| model.chat_template),
            reasoning_effort: model.effort().filter(|_| !model.chat_template),
            chat_template_kwargs: model
                .effort()
                .filter(|_| model.chat_template)
                .map(|effort| Thinking {
                    enable_thinking: effort != "none",
                    reasoning_effort: (effort != "none").then_some(effort),
                }),
        };
        let encode = |request: &Request<'_>| {
            if model.is_codex() {
                serde_json::to_vec(&crate::codex::request(
                    request.model,
                    &request.messages,
                    request.tools,
                    model.effort(),
                    prompt.session_id,
                ))
            } else {
                serde_json::to_vec(request)
            }
        };
        let body = encode(&request)?;
        self.check_size(body.len())?;
        // A reminder is optional and its wire size depends on the provider.
        if let Some(reminder) = self.reminder(body.len(), prompt.tools) {
            request.messages.push(&reminder);
            let warned = encode(&request)?;
            if warned.len() <= self.context_bytes {
                return Ok(warned);
            }
        }
        Ok(body)
    }

    fn check_size(&self, bytes: usize) -> Result<()> {
        if bytes > self.context_bytes {
            return Err(ContextRejected(format!(
                "request exceeds context_bytes={}; shorten transcript or increase limit",
                self.context_bytes
            ))
            .into());
        }
        Ok(())
    }

    /// A nudge to shrink the transcript once a request passes 80% of the byte limit,
    /// if the agent has a tool to do so.
    fn reminder(&self, len: usize, tools: &[Value]) -> Option<Message> {
        if len * 5 < self.context_bytes * 4 || len >= self.context_bytes {
            return None;
        }
        let can = |name| tools.iter().any(|t| t["function"]["name"] == name);
        let action = can("bash")
            .then_some("trim transcript.json")
            .or_else(|| can("compact").then_some("use compact"))?;
        let percent = len * 100 / self.context_bytes;
        Some(Message::note(format!(
            "[harness] {percent}% of local request byte limit: {action} before more work."
        )))
    }

    fn count_request(&self) -> Result<()> {
        self.requests
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (self.max_requests == 0 || n < self.max_requests).then_some(n + 1)
            })
            .map_err(|_| anyhow::anyhow!("run reached max_requests={}", self.max_requests))?;
        Ok(())
    }
}

/// Sends one attempt and decodes the reply: Codex always streams Responses events,
/// Chat Completions streams only when asked and the server agrees.
fn send(
    request: ureq::RequestBuilder<ureq::typestate::WithBody>,
    bytes: &[u8],
    codex: bool,
    stream: bool,
    emit: &mut dyn FnMut(&str) -> Result<()>,
) -> std::result::Result<Reply, ureq::Error> {
    let mut response = request.send(bytes)?;
    let status = response.status();
    if !status.is_success() {
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok());
        let raw = response
            .body_mut()
            .with_config()
            .limit(2048)
            .read_to_vec()
            .unwrap_or_default();
        return Ok(Reply::Failure(status.as_u16(), retry_after, raw));
    }
    let sse = response
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .is_some_and(|h| {
            h.split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("text/event-stream")
        });
    let body = response.body_mut().with_config();
    let data = if codex {
        crate::codex::read(body.limit(8_000_000).reader(), emit)
    } else if stream && sse {
        stream::read(body.limit(8_000_000).reader(), emit)
    } else {
        let raw = body.limit(2_000_000).read_to_vec()?;
        serde_json::from_slice(&raw).context("invalid chat completions response")
    };
    Ok(Reply::Success(data))
}

/// Validates a decoded reply; `None` means it was empty and worth retrying.
fn accept(data: Response) -> Result<Option<Message>> {
    let choice = data
        .choices
        .into_iter()
        .next()
        .context("no choices in chat response")?;
    let msg = choice.message;
    ensure!(
        msg.role == Role::Assistant && msg.tool_call_id.is_none(),
        "expected assistant response"
    );
    ensure!(
        !matches!(
            choice.finish_reason.as_deref(),
            Some("length" | "content_filter")
        ),
        "model stopped early ({:?}); no tools executed",
        choice.finish_reason
    );
    ensure!(msg.tool_calls.len() <= 32, "too many tool calls in a turn");
    if msg.tool_calls.is_empty() && msg.body().is_none_or(|s| s.trim().is_empty()) {
        return Ok(None);
    }
    Ok(Some(msg.try_into()?))
}

/// The retry reason for a retryable HTTP status; any other status is a final error.
fn failure(status: u16, raw: &[u8], key: Option<&str>) -> Result<String> {
    if matches!(status, 408 | 429 | 500..=599) {
        return Ok(format!("model HTTP {status}"));
    }
    let mut detail = format!("model HTTP {status}: {}", String::from_utf8_lossy(raw));
    if let Some(key) = key {
        detail = detail.replace(key, "[redacted]");
    }
    if matches!(status, 400 | 413 | 422) {
        return Err(ContextRejected(detail).into());
    }
    bail!("{detail}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_context_limit_counts_wire_body_and_optional_reminder() {
        let model: Model =
            serde_json::from_value(json!({"id":"m", "provider":"openai-codex"})).unwrap();
        let system = Message::system("sys".into());
        let history = [Message::from("x".repeat(2000))];
        let tools = [json!({"type":"function", "function":{"name":"bash"}})];
        let prompt = Prompt {
            session_id: uuid::Uuid::now_v7(),
            system: &system,
            history: &history,
            tools: &tools,
        };
        let encode = |context_bytes| {
            let limits = Limits {
                context_bytes,
                ..Limits::default()
            };
            Client::new(&limits, Cancel::default()).encode(&model, &prompt, false)
        };
        let base = encode(10000).unwrap();
        assert!(encode(base.len() - 1).unwrap_err().is::<ContextRejected>());
        assert_eq!(encode(base.len()).unwrap(), base);

        let warned = encode(base.len() * 5 / 4).unwrap();
        let body: Value = serde_json::from_slice(&warned).unwrap();
        assert_eq!(body["prompt_cache_key"], prompt.session_id.to_string());
        assert!(
            body["input"][2]["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("[harness] 80%")
        );
        assert_eq!(encode(warned.len()).unwrap().len(), warned.len());
        assert_eq!(encode(warned.len() - 1).unwrap(), base);
    }
}
