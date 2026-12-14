//! `WebSearch` and `WebFetch`, as in harness2: each call is one Anthropic Messages request with Anthropic's
//! server-side web tool, sent to the profile named by the `web` setting. The provider
//! searches or fetches and answers; the agent reads that answer and its cited sources.
use crate::config::Model;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{fmt::Write, time::Duration};

pub const SEARCH: &str = "WebSearch";
pub const FETCH: &str = "WebFetch";

/// The answering model's limit: enough for a page summary, short enough to stay quick.
const MAX_TOKENS: u32 = 4096;

pub fn tools() -> [Value; 2] {
    let domains = |what: &str| json!({"type":"array","items":{"type":"string"},"description":what});
    [
        json!({"type":"function","function":{
            "name": SEARCH,
            "description": "Search the web and get an answer from the results with its sources. Use it for current information beyond your training: releases, docs, news, error messages. Cite the sources you rely on in your reply.",
            "parameters":{"type":"object","required":["query"],"additionalProperties":false,"properties":{
                "query":{"type":"string","description":"The search query"},
                "allowed_domains": domains("Only include results from these domains"),
                "blocked_domains": domains("Never include results from these domains")
            }}
        }}),
        json!({"type":"function","function":{
            "name": FETCH,
            "description": "Fetch a URL and answer a prompt from its content (a summary, an extract, a specific fact). Use it to read a page the user or a search pointed to; the answer comes from the page, not the whole page itself.",
            "parameters":{"type":"object","required":["url","prompt"],"additionalProperties":false,"properties":{
                "url":{"type":"string","description":"The URL to fetch"},
                "prompt":{"type":"string","description":"What to get from the page"}
            }}
        }}),
    ]
}

/// The Messages body and beta header for a tool call, from its name and arguments.
pub fn request(name: &str, args: &Value) -> Result<(Value, Option<&'static str>)> {
    let text = |k: &str| {
        args[k]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .with_context(|| format!("missing {k}"))
    };
    let (content, tool, beta) = if name == SEARCH {
        let mut tool = json!({"type":"web_search_20250305","name":"web_search","max_uses":5});
        for key in ["allowed_domains", "blocked_domains"] {
            if args[key].as_array().is_some_and(|a| !a.is_empty()) {
                tool[key] = args[key].clone();
            }
        }
        let content = format!("Perform a web search for the query: {}", text("query")?);
        (content, tool, None)
    } else {
        let content = format!(
            "Fetch {} and answer from its content:\n\n{}",
            text("url")?,
            text("prompt")?
        );
        let tool = json!({"type":"web_fetch_20250910","name":"web_fetch","max_uses":2});
        (content, tool, Some("web-fetch-2025-09-10"))
    };
    Ok((
        json!({"messages":[{"role":"user","content":content}],"tools":[tool]}),
        beta,
    ))
}

/// What the agent reads of a reply: the answer, then the cited sources; an error when there is no answer.
pub fn answer(reply: &Value) -> Result<String> {
    if let Some(e) = reply.get("error") {
        bail!(
            "web request failed: {}",
            e["message"].as_str().unwrap_or("unknown error")
        );
    }
    let blocks = reply["content"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let text: String = blocks
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect();
    let text = text.trim();
    if text.is_empty() {
        let codes: Vec<&str> = blocks
            .iter()
            .filter(|b| {
                b["content"]["type"]
                    .as_str()
                    .is_some_and(|t| t.ends_with("_error"))
            })
            .filter_map(|b| b["content"]["error_code"].as_str())
            .collect();
        bail!(
            "web request returned nothing{}",
            if codes.is_empty() {
                String::new()
            } else {
                format!(" ({})", codes.join(", "))
            }
        );
    }
    let mut urls: Vec<&str> = vec![];
    let mut out = format!("{text}\n\nSources:");
    for c in blocks
        .iter()
        .filter_map(|b| b["citations"].as_array())
        .flatten()
    {
        if let Some(url) = c["url"].as_str()
            && !urls.contains(&url)
        {
            urls.push(url);
            let title = c["title"].as_str().unwrap_or(url);
            let _ = write!(out, "\n- [{title}]({url})");
        }
    }
    Ok(if urls.is_empty() { text.into() } else { out })
}

/// Runs a WebSearch or WebFetch call against `model`'s Messages endpoint (its baseUrl with `/v1` → `/v1/messages`).
pub fn run(model: &Model, name: &str, args: &Value, timeout_s: u64) -> Result<String> {
    let (mut body, beta) = request(name, args)?;
    body["model"] = json!(model.id);
    body["max_tokens"] = json!(MAX_TOKENS);
    let chat = model.url()?;
    let url = format!("{}/messages", chat.trim_end_matches("/chat/completions"));
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(timeout_s)))
        .http_status_as_error(false)
        .build()
        .into();
    let mut req = agent
        .post(&url)
        .header("content-type", "application/json")
        .header("anthropic-version", "2023-06-01");
    if let Some(beta) = beta {
        req = req.header("anthropic-beta", beta);
    }
    if let Some(key) = model.key()? {
        req = req
            .header("x-api-key", &key)
            .header("Authorization", format!("Bearer {key}"));
    }
    let mut response = req.send(serde_json::to_vec(&body)?)?;
    let status = response.status();
    let raw = response.body_mut().read_to_string().unwrap_or_default();
    let reply: Value = serde_json::from_str(&raw).unwrap_or_default();
    if !status.is_success() && reply.get("error").is_none() {
        bail!("web request failed: HTTP {status}");
    }
    answer(&reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_request_carries_domains() {
        let (body, beta) = request(
            SEARCH,
            &json!({"query":"rex","allowed_domains":["aur.archlinux.org"],"blocked_domains":[]}),
        )
        .unwrap();
        assert!(beta.is_none());
        assert_eq!(
            body["tools"][0]["allowed_domains"],
            json!(["aur.archlinux.org"])
        );
        assert!(body["tools"][0].get("blocked_domains").is_none());
        assert_eq!(
            body["messages"][0]["content"],
            "Perform a web search for the query: rex"
        );
    }

    #[test]
    fn answer_lists_sources_once() {
        let reply = json!({"content":[
            {"type":"server_tool_use"},
            {"type":"text","text":"A ","citations":[{"url":"https://a","title":"A"}]},
            {"type":"text","text":"B","citations":[{"url":"https://a","title":"A"}]}
        ]});
        assert_eq!(answer(&reply).unwrap(), "A B\n\nSources:\n- [A](https://a)");
    }

    #[test]
    fn answer_reports_tool_errors() {
        let reply = json!({"content":[{"type":"web_search_tool_result","content":{"type":"web_search_tool_result_error","error_code":"max_uses_exceeded"}}]});
        assert!(
            answer(&reply)
                .unwrap_err()
                .to_string()
                .contains("max_uses_exceeded")
        );
    }
}
