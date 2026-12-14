//! ChatGPT subscription models through the Codex backend, as Pi and the Codex CLI use them:
//! a device-code OAuth login, refreshed tokens in `~/.feather/auth.json`, and the Responses API.
use crate::{
    chat::{Choice, Response, Usage},
    message::{Call, Content, Function, Message, Part, Role, WireMessage},
};
use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    fs,
    io::{Read, Write},
    path::PathBuf,
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const PROVIDER: &str = "openai-codex";
pub const BASE_URL: &str = "https://chatgpt.com/backend-api";
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const AUTH: &str = "https://auth.openai.com";

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .http_status_as_error(false)
        .build()
        .into()
}

fn auth_file() -> Result<PathBuf> {
    Ok(crate::config::home().context("no HOME")?.join("auth.json"))
}

/// Discover saved logins offline. Refresh only when the model is used.
pub fn signed_in() -> bool {
    auth_file()
        .ok()
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .is_some_and(|auth| {
            auth[PROVIDER]["refresh"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn account_id(access: &str) -> Result<String> {
    let payload = access
        .split('.')
        .nth(1)
        .context("access token is not a JWT")?;
    let raw =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('='))?;
    let claims: Value = serde_json::from_slice(&raw)?;
    claims["https://api.openai.com/auth"]["chatgpt_account_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .context("no ChatGPT account ID in token")
}

fn read_json(mut response: ureq::http::Response<ureq::Body>, what: &str) -> Result<Value> {
    let status = response.status();
    let body = response
        .body_mut()
        .with_config()
        .limit(1_000_000)
        .read_to_string()?;
    ensure!(status.is_success(), "{what} failed (HTTP {status}): {body}");
    serde_json::from_str(&body).with_context(|| format!("invalid {what} response"))
}

/// Saves the token response under the provider's key, keeping any other entries.
fn save(token: &Value) -> Result<Value> {
    let access = token["access_token"]
        .as_str()
        .context("token response lacks access_token")?;
    let refresh = token["refresh_token"]
        .as_str()
        .context("token response lacks refresh_token")?;
    let expires = token["expires_in"]
        .as_u64()
        .context("token response lacks expires_in")?;
    let cred = json!({"type": "oauth", "access": access, "refresh": refresh,
        "expires": now_ms() + expires * 1000, "accountId": account_id(access)?});
    let path = auth_file()?;
    fs::create_dir_all(path.parent().unwrap())?;
    let mut all: Value = fs::read(&path)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_else(|| json!({}));
    all[PROVIDER] = cred.clone();
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    tmp.write_all(serde_json::to_string_pretty(&all)?.as_bytes())?;
    tmp.persist(&path)?;
    Ok(cred)
}

/// `feather --login openai-codex`: the device-code flow, so it also works over SSH.
pub fn login() -> Result<()> {
    let agent = agent();
    let start = read_json(
        agent
            .post(format!("{AUTH}/api/accounts/deviceauth/usercode"))
            .header("content-type", "application/json")
            .send(json!({"client_id": CLIENT_ID}).to_string())?,
        "device code request",
    )?;
    let id = start["device_auth_id"]
        .as_str()
        .context("no device_auth_id")?;
    let code = start["user_code"].as_str().context("no user_code")?;
    let interval = match &start["interval"] {
        Value::String(s) => s.trim().parse().unwrap_or(5),
        v => v.as_u64().unwrap_or(5),
    };
    println!("Open {AUTH}/codex/device and enter the code {code}");
    println!(
        "(If the page refuses it, enable device code login for Codex in ChatGPT security settings.)"
    );
    let deadline = now_ms() + 15 * 60 * 1000;
    let grant = loop {
        ensure!(now_ms() < deadline, "login timed out");
        std::thread::sleep(Duration::from_secs(interval.max(1)));
        let mut response = agent
            .post(format!("{AUTH}/api/accounts/deviceauth/token"))
            .header("content-type", "application/json")
            .send(json!({"device_auth_id": id, "user_code": code}).to_string())?;
        match response.status().as_u16() {
            200 => break read_json(response, "device authorization")?,
            // Still waiting for the user.
            403 | 404 => (),
            _ => {
                let body = response.body_mut().read_to_string().unwrap_or_default();
                if body.contains("authorization_pending") || body.contains("slow_down") {
                    continue;
                }
                bail!("device authorization failed: {body}");
            }
        }
    };
    let token = read_json(
        agent.post(format!("{AUTH}/oauth/token")).send_form([
            ("grant_type", "authorization_code"),
            ("client_id", CLIENT_ID),
            (
                "code",
                grant["authorization_code"]
                    .as_str()
                    .context("no authorization_code")?,
            ),
            (
                "code_verifier",
                grant["code_verifier"]
                    .as_str()
                    .context("no code_verifier")?,
            ),
            ("redirect_uri", &format!("{AUTH}/deviceauth/callback")),
        ])?,
        "token exchange",
    )?;
    save(&token)?;
    println!("Logged in; credentials saved to {}", auth_file()?.display());
    Ok(())
}

/// A current access token and account ID, refreshed when within five minutes of expiry.
/// Refresh tokens are single-use, so refreshes are serialized across threads and processes.
pub fn credentials() -> Result<(String, String)> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let path = auth_file()?;
    let missing = || format!("not logged in to {PROVIDER}; run feather --login {PROVIDER}");
    let lock = fs::File::open(&path).with_context(missing)?;
    lock.lock().context("locking auth.json")?;
    let all: Value = serde_json::from_slice(&fs::read(&path)?).context("invalid auth.json")?;
    let mut cred = all.get(PROVIDER).cloned().with_context(missing)?;
    if cred["expires"].as_u64().unwrap_or(0) < now_ms() + 5 * 60 * 1000 {
        let refresh = cred["refresh"].as_str().context("no refresh token")?;
        let token = read_json(
            agent().post(format!("{AUTH}/oauth/token")).send_form([
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
                ("client_id", CLIENT_ID),
            ])?,
            "token refresh (run feather --login openai-codex if this persists)",
        )?;
        cred = save(&token)?;
    }
    let get = |k: &str| {
        cred[k]
            .as_str()
            .map(str::to_owned)
            .context("invalid auth.json entry")
    };
    Ok((get("access")?, get("accountId")?))
}

fn text(msg: &Message) -> Cow<'_, str> {
    match &msg.content {
        Some(Content::Text(s)) => Cow::Borrowed(s),
        Some(Content::Parts(parts)) => parts
            .iter()
            .filter_map(|p| match p {
                Part::Text { text } => Some(text.as_str()),
                Part::ImageUrl { .. } => None,
            })
            .collect::<String>()
            .into(),
        None => Cow::Borrowed(""),
    }
}

/// Converts the transcript and function schemas to a Codex Responses request.
pub fn request(
    model: &str,
    messages: &[&Message],
    tools: &[Value],
    effort: Option<&str>,
    session_id: uuid::Uuid,
) -> Value {
    let mut input = Vec::new();
    for msg in messages {
        match msg.role {
            Role::System => input.push(json!({"role": "developer",
                "content": [{"type": "input_text", "text": text(msg)}]})),
            Role::Tool => input.push(json!({"type": "function_call_output",
                "call_id": msg.tool_call_id, "output": text(msg)})),
            Role::Assistant => {
                let body = text(msg);
                if !body.is_empty() {
                    input.push(json!({"role": "assistant",
                        "content": [{"type": "output_text", "text": body}]}));
                }
                for call in &msg.tool_calls {
                    input.push(json!({"type": "function_call", "call_id": call.id,
                        "name": call.function.name, "arguments": call.function.arguments}));
                }
            }
            _ => {
                let content: Vec<Value> = match &msg.content {
                    Some(Content::Parts(parts)) => parts
                        .iter()
                        .map(|p| match p {
                            Part::Text { text } => json!({"type": "input_text", "text": text}),
                            Part::ImageUrl { image_url } => {
                                json!({"type": "input_image", "image_url": image_url.url})
                            }
                        })
                        .collect(),
                    _ => vec![json!({"type": "input_text", "text": text(msg)})],
                };
                let mut user = json!({"role": "user"});
                user["content"] = Value::Array(content);
                input.push(user);
            }
        }
    }
    let tools: Vec<Value> = tools
        .iter()
        .map(|t| {
            let f = &t["function"];
            json!({"type": "function", "name": f["name"], "description": f["description"],
                "parameters": f["parameters"], "strict": false})
        })
        .collect();
    let mut body = json!({"model": model, "store": false, "stream": true,
        "prompt_cache_key": session_id,
        "tool_choice": "auto", "parallel_tool_calls": true,
        "include": ["reasoning.encrypted_content"], "text": {"verbosity": "low"}});
    body["input"] = Value::Array(input);
    body["tools"] = Value::Array(tools);
    match effort {
        None | Some("none") => (),
        Some(level) => {
            let level = if level == "minimal" { "low" } else { level };
            body["reasoning"] = json!({"effort": level, "summary": "auto"});
        }
    }
    body
}

/// Reads a Codex SSE stream into the same response shape Chat Completions produces.
pub fn read(reader: impl Read, emit: &mut dyn FnMut(&str) -> Result<()>) -> Result<Response> {
    let mut message = WireMessage::assistant();
    let mut done = None;
    crate::chat::events(reader, |data| {
        let event: Value = serde_json::from_str(data).context("invalid Codex stream")?;
        match event["type"].as_str().unwrap_or_default() {
            "response.output_text.delta" => {
                let delta = event["delta"].as_str().unwrap_or_default();
                if !delta.is_empty() {
                    emit(delta)?;
                    message.push_text(delta);
                }
            }
            "response.reasoning_summary_text.delta" => message
                .reasoning_content
                .get_or_insert_default()
                .push_str(event["delta"].as_str().unwrap_or_default()),
            "response.output_item.done" if event["item"]["type"] == "function_call" => {
                message.tool_calls.push(call(&event["item"]));
            }
            "error" => bail!(
                "Codex error: {}",
                event["message"].as_str().unwrap_or_default()
            ),
            "response.failed" => bail!(
                "Codex response failed: {}",
                event["response"]["error"]["message"]
                    .as_str()
                    .unwrap_or("unknown error")
            ),
            kind @ ("response.completed" | "response.done" | "response.incomplete") => {
                let incomplete =
                    kind == "response.incomplete" || event["response"]["status"] == "incomplete";
                done = Some((usage(&event["response"]["usage"])?, incomplete));
                return Ok(true);
            }
            _ => (),
        }
        Ok(false)
    })?;
    let (usage, incomplete) = done.ok_or(crate::chat::Interrupted)?;
    let reason = if incomplete {
        "length"
    } else if message.tool_calls.is_empty() {
        "stop"
    } else {
        "tool_calls"
    };
    Ok(Response {
        choices: vec![Choice {
            message,
            finish_reason: Some(reason.into()),
        }],
        usage: Some(usage),
    })
}

fn call(item: &Value) -> Call {
    let field = |k: &str| item[k].as_str().unwrap_or_default().into();
    Call {
        id: field("call_id"),
        kind: "function".into(),
        function: Function {
            name: field("name"),
            arguments: field("arguments"),
        },
    }
}

fn usage(u: &Value) -> Result<Usage> {
    Ok(serde_json::from_value(json!({
        "prompt_tokens": u["input_tokens"].as_u64().unwrap_or(0),
        "completion_tokens": u["output_tokens"].as_u64().unwrap_or(0),
        "prompt_tokens_details": {"cached_tokens":
            u["input_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0)},
    }))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_transcript_and_reads_stream() {
        let system = Message::system("sys".into());
        let user = Message::user("hi".into(), vec!["data:image/png;base64,abc".into()]);
        let assistant = Message::try_from(WireMessage {
            tool_calls: vec![call(
                &json!({"call_id":"c1", "name":"bash", "arguments":"{}"}),
            )],
            ..WireMessage::assistant()
        })
        .unwrap();
        let output = Message::result("c1", "ok".into());
        let tools = [json!({"type":"function", "function":{"name":"bash", "parameters":{}}})];
        let body = request(
            "m",
            &[&system, &user, &assistant, &output],
            &tools,
            Some("minimal"),
            uuid::Uuid::now_v7(),
        );
        assert_eq!(body["input"][0]["role"], "developer");
        assert_eq!(
            body["input"][1]["content"],
            json!([
                {"type":"input_text", "text":"hi"},
                {"type":"input_image", "image_url":"data:image/png;base64,abc"}
            ])
        );
        assert_eq!(body["input"][2]["type"], "function_call");
        assert_eq!(body["input"][3]["call_id"], "c1");
        assert_eq!(body["tools"][0]["name"], "bash");
        assert_eq!(body["reasoning"]["effort"], "low");

        let sse = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"He\"}\n\n\
            data: {\"type\":\"response.output_text.delta\",\"delta\":\"y\"}\n\n\
            data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"function_call\",\"call_id\":\"c2\",\"name\":\"bash\",\"arguments\":\"{}\"}}\n\n\
            data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":5,\"output_tokens\":2,\"input_tokens_details\":{\"cached_tokens\":3}}}}\n\n";
        let mut seen = String::new();
        let r = read(sse.as_bytes(), &mut |d| {
            seen.push_str(d);
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, "Hey");
        let c = &r.choices[0];
        assert_eq!(c.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(c.message.tool_calls[0].id, "c2");
        assert_eq!(r.usage.unwrap().cached_tokens(), 3);
        assert!(
            read(
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"x\"}\n\n".as_bytes(),
                &mut |_| Ok(())
            )
            .is_err()
        );
    }
}
