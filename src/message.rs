//! Shared conversation format for model requests, editable transcripts and journal replay.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug)]
pub struct ContextRejected(pub String);
impl std::fmt::Display for ContextRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ContextRejected {}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

/// Providers may send empty replies or incomplete calls. Only validated messages
/// can enter the runner, an editable transcript or a replayed journal.
#[derive(Serialize, Deserialize, PartialEq)]
pub struct WireMessage {
    pub role: Role,
    #[serde(default)]
    pub content: Option<Content>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "nullable_calls",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub tool_calls: Vec<Call>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Content {
    Text(String),
    Parts(Vec<Part>),
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    Text { text: String },
    ImageUrl { image_url: ImageUrl },
}
#[derive(Serialize, Deserialize, PartialEq)]
pub struct ImageUrl {
    pub(crate) url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AssignmentId(uuid::Uuid);

impl AssignmentId {
    pub fn new() -> Self {
        Self(uuid::Uuid::now_v7())
    }
}

/// Keep the external JSON flat; never expose mutable access to the wire fields.
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(try_from = "WireMessage")]
pub struct Message(WireMessage);

impl std::ops::Deref for Message {
    type Target = WireMessage;
    fn deref(&self) -> &WireMessage {
        &self.0
    }
}

impl TryFrom<WireMessage> for Message {
    type Error = anyhow::Error;
    fn try_from(raw: WireMessage) -> Result<Self> {
        ensure!(
            raw.content.is_some() || !raw.tool_calls.is_empty(),
            "missing message content"
        );
        ensure!(
            (raw.role == Role::Tool) == raw.tool_call_id.is_some()
                && raw.tool_call_id.as_ref().is_none_or(|id| !id.is_empty()),
            "invalid tool_call_id"
        );
        ensure!(
            raw.tool_calls.is_empty() || raw.role == Role::Assistant,
            "only assistants call tools"
        );
        let mut ids = HashSet::new();
        for call in &raw.tool_calls {
            ensure!(
                call.kind == "function" && !call.id.is_empty() && ids.insert(&call.id),
                "invalid tool call ID or type"
            );
        }
        Ok(Self(raw))
    }
}

impl From<String> for Message {
    fn from(s: String) -> Self {
        Self::note(s)
    }
}

fn nullable_calls<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Call>, D::Error> {
    Ok(Option::<Vec<Call>>::deserialize(d)?.unwrap_or_default())
}

impl WireMessage {
    pub fn assistant() -> Self {
        Self {
            role: Role::Assistant,
            content: None,
            tool_call_id: None,
            tool_calls: vec![],
            reasoning_content: None,
        }
    }

    pub fn body(&self) -> Option<&str> {
        match self.content.as_ref()? {
            Content::Text(s) => Some(s),
            Content::Parts(parts) => parts.iter().find_map(|p| match p {
                Part::Text { text } => Some(text.as_str()),
                Part::ImageUrl { .. } => None,
            }),
        }
    }
    pub fn push_text(&mut self, delta: &str) {
        if let Content::Text(s) = self
            .content
            .get_or_insert_with(|| Content::Text(String::new()))
        {
            s.push_str(delta);
        }
    }
}

impl Message {
    pub fn push_text(&mut self, delta: &str) {
        self.0.push_text(delta);
    }

    pub fn user(text: String, images: Vec<String>) -> Self {
        if images.is_empty() {
            return text.into();
        }
        let mut parts = vec![Part::Text { text }];
        parts.extend(images.into_iter().map(|url| Part::ImageUrl {
            image_url: ImageUrl { url, detail: None },
        }));
        Self(WireMessage {
            role: Role::User,
            content: Some(Content::Parts(parts)),
            ..WireMessage::assistant()
        })
    }

    pub fn prepend_text(&mut self, prefix: &str) {
        match &mut self.0.content {
            Some(Content::Text(s)) => s.insert_str(0, prefix),
            Some(Content::Parts(parts)) => match parts.first_mut() {
                Some(Part::Text { text }) => text.insert_str(0, prefix),
                _ => parts.insert(
                    0,
                    Part::Text {
                        text: prefix.into(),
                    },
                ),
            },
            None => self.0.content = Some(Content::Text(prefix.into())),
        }
    }

    pub fn note(content: String) -> Self {
        Self::text(Role::User, content, None)
    }
    pub fn system(content: String) -> Self {
        Self::text(Role::System, content, None)
    }
    pub fn assistant(content: String) -> Self {
        Self::text(Role::Assistant, content, None)
    }
    pub fn result(id: &str, content: String) -> Self {
        Self::text(Role::Tool, content, Some(id.into()))
    }

    fn text(role: Role, content: String, tool_call_id: Option<String>) -> Self {
        Self(WireMessage {
            role,
            content: Some(Content::Text(content)),
            tool_call_id,
            ..WireMessage::assistant()
        })
    }
}

#[derive(Deserialize, Serialize, PartialEq)]
pub struct Call {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: Function,
}

#[derive(Deserialize, Serialize, PartialEq)]
pub struct Function {
    pub name: String,
    pub arguments: String,
}

pub fn validate(items: &[Message]) -> Result<()> {
    let mut pending = HashSet::new();
    for msg in items {
        ensure!(msg.role != Role::System, "unsupported transcript role");
        if let Some(id) = &msg.tool_call_id {
            ensure!(pending.remove(id.as_str()), "unexpected tool result");
        } else {
            ensure!(pending.is_empty(), "missing tool result");
            pending.extend(msg.tool_calls.iter().map(|call| call.id.as_str()));
        }
    }
    ensure!(pending.is_empty(), "unanswered tool calls");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preserves_flat_json_and_rejects_mismatched_fields() {
        let result = json!({"role":"tool","tool_call_id":"a","content":"ok"});
        let msg: Message = serde_json::from_value(result.clone()).unwrap();
        assert_eq!(serde_json::to_value(msg).unwrap(), result);
        for bad in [
            json!({"role":"tool","content":"x"}),
            json!({"role":"tool","tool_call_id":"","content":"x"}),
            json!({"role":"assistant"}),
            json!({"role":"user","content":"x","tool_call_id":"a"}),
            json!({"role":"user","tool_calls":[{"id":"a","type":"function","function":{"name":"x","arguments":"{}"}}]}),
        ] {
            assert!(serde_json::from_value::<Message>(bad).is_err());
        }
    }
}
