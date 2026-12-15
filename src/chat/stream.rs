//! Decode OpenAI-compatible server-sent events without buffering the wire stream.
use super::{Choice, Response, Usage};
use crate::message::{Call, Function, WireMessage};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::io::{BufRead, BufReader, Read};

#[derive(Deserialize)]
struct Chunk {
    choices: Vec<Part>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Part {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    delta: Delta,
    finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
struct Delta {
    role: Option<String>,
    content: Option<String>,
    reasoning_content: Option<String>,
    tool_calls: Option<Vec<Fragment>>,
}

#[derive(Deserialize)]
struct Fragment {
    index: usize,
    id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    function: Option<FunctionPart>,
}

#[derive(Deserialize)]
struct FunctionPart {
    name: Option<String>,
    arguments: Option<String>,
}

impl Delta {
    fn is_empty(&self) -> bool {
        self.content.as_deref().is_none_or(str::is_empty)
            && self.reasoning_content.as_deref().is_none_or(str::is_empty)
            && self.tool_calls.as_ref().is_none_or(Vec::is_empty)
    }
    fn append(self, msg: &mut WireMessage, emit: &mut dyn FnMut(&str) -> Result<()>) -> Result<()> {
        if let Some(role) = self.role {
            ensure!(role == "assistant", "unexpected streaming role");
        }
        if let Some(reasoning) = self.reasoning_content {
            msg.reasoning_content
                .get_or_insert_default()
                .push_str(&reasoning);
        }
        if let Some(text) = self.content.filter(|s| !s.is_empty()) {
            emit(&text)?;
            msg.push_text(&text);
        }
        for part in self.tool_calls.unwrap_or_default() {
            ensure!(part.index < 32, "invalid streamed tool call index");
            msg.tool_calls
                .resize_with(msg.tool_calls.len().max(part.index + 1), || Call {
                    id: String::new(),
                    kind: "function".into(),
                    function: Function {
                        name: String::new(),
                        arguments: String::new(),
                    },
                });
            let call = &mut msg.tool_calls[part.index];
            if let Some(kind) = part.kind {
                ensure!(kind == "function", "unexpected streamed tool type");
            }
            if let Some(id) = part.id {
                ensure!(
                    call.id.is_empty() || call.id == id,
                    "conflicting streamed tool call IDs"
                );
                call.id = id;
            }
            if let Some(function) = part.function {
                if let Some(name) = function.name {
                    call.function.name.push_str(&name);
                }
                if let Some(args) = function.arguments {
                    call.function.arguments.push_str(&args);
                }
            }
        }
        Ok(())
    }
}

/// The stream broke off (network error, stall or early end) rather than sending
/// something invalid, so the same request may succeed when sent again.
#[derive(Debug)]
pub struct Interrupted;
impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("model stream ended before the reply was complete")
    }
}
impl std::error::Error for Interrupted {}

pub(super) fn retryable(e: &anyhow::Error) -> bool {
    e.is::<Interrupted>() || e.is::<std::io::Error>()
}

/// Feeds each server-sent event's data to `on` until it returns true; returns false at end of stream.
pub(crate) fn events(reader: impl Read, mut on: impl FnMut(&str) -> Result<bool>) -> Result<bool> {
    let mut reader = BufReader::new(reader);
    let (mut line, mut data) = (String::new(), String::new());
    loop {
        line.clear();
        let eof = reader.read_line(&mut line)? == 0;
        let line = line.trim_end_matches(['\r', '\n']);
        if let Some(field) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(field.strip_prefix(' ').unwrap_or(field));
            continue;
        }
        // e.g. comments and keepalives
        if !line.is_empty() {
            continue;
        }
        if !data.is_empty() {
            if on(&data)? {
                return Ok(true);
            }
            data.clear();
        }
        if eof {
            return Ok(false);
        }
    }
}

pub(super) fn read(
    reader: impl Read,
    emit: &mut dyn FnMut(&str) -> Result<()>,
) -> Result<Response> {
    let mut message = WireMessage::assistant();
    let mut finish_reason = None;
    let mut usage = None;
    events(reader, |data| {
        if data.trim() == "[DONE]" {
            return Ok(true);
        }
        let chunk: Chunk = serde_json::from_str(data).context("invalid chat completions stream")?;
        usage = chunk.usage.or(usage);
        for choice in chunk.choices.into_iter().filter(|v| v.index == 0) {
            if finish_reason.is_some() {
                // Some providers (e.g. OpenRouter) repeat finish_reason or send empty trailing deltas.
                ensure!(
                    choice.delta.is_empty(),
                    "received more content after finish_reason"
                );
                continue;
            }
            choice.delta.append(&mut message, emit)?;
            finish_reason = choice.finish_reason;
        }
        Ok(false)
    })?;
    let reason = finish_reason.ok_or(Interrupted)?;
    if !message.tool_calls.is_empty() {
        ensure!(
            matches!(reason.as_str(), "tool_calls" | "stop"),
            "stream stopped early ({reason}); no tools executed"
        );
        for call in &message.tool_calls {
            ensure!(
                !call.function.name.is_empty()
                    && serde_json::from_str::<serde_json::Value>(&call.function.arguments)
                        .is_ok_and(|v| v.is_object()),
                "incomplete streamed tool call; no tools executed"
            );
        }
    }
    Ok(Response {
        choices: vec![Choice {
            message,
            finish_reason: Some(reason),
        }],
        usage,
    })
}

#[cfg(test)]
mod tests {
    use super::read;

    fn run(chunks: &[&str]) -> anyhow::Result<String> {
        let body: String = chunks.iter().map(|c| format!("data: {c}\n\n")).collect();
        let mut out = String::new();
        read(body.as_bytes(), &mut |s| {
            out.push_str(s);
            Ok(())
        })?;
        Ok(out)
    }

    #[test]
    fn ignores_empty_chunks_after_finish_reason() {
        let out = run(&[
            r#"{"choices":[{"index":0,"delta":{"role":"assistant","content":"hi"}}]}"#,
            r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
            r#"{"choices":[{"index":0,"delta":{"content":""},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#,
            "[DONE]",
        ])
        .unwrap();
        assert_eq!(out, "hi");
    }

    #[test]
    fn rejects_content_after_finish_reason() {
        let err = run(&[
            r#"{"choices":[{"index":0,"delta":{"content":"hi"},"finish_reason":"stop"}]}"#,
            r#"{"choices":[{"index":0,"delta":{"content":"more"}}]}"#,
            "[DONE]",
        ])
        .unwrap_err();
        assert!(err.to_string().contains("after finish_reason"));
    }
}
