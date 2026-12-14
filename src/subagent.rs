//! One Claude-style delegation tool, independent of the model serving the turn.
use crate::catalog::{Agents, Catalog};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fmt::Write;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assignment {
    // The original delegate({agent, task}) had no display label.
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_agent", alias = "agent")]
    pub subagent_type: String,
    #[serde(alias = "task")]
    pub prompt: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

fn default_agent() -> String {
    crate::catalog::GENERAL.to_owned()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowUp {
    pub to: String,
    pub message: String,
    #[serde(default)]
    pub summary: Option<String>,
}

/// Claude Code's SendMessage: continue a finished agent with its full context.
pub fn send_tool() -> Value {
    json!({"type":"function", "function": {
        "name": "SendMessage",
        "description": "Send a message to another agent.\n\n| `to` | |\n|---|---|\n| `\"researcher\"` | A running agent by its name |\n| `\"3\"` | An agent by its agentId |\n| `\"parent\"` | The agent that launched you |\n| `\"*\"` | Every other running agent (use sparingly) |\n\nA running agent gets the message in its inbox after its current turn, as a <teammate-message> block, and replies the same way; this call returns at once. Your plain text is not visible to other agents, so use this tool to talk to them. Messages to you are delivered automatically; you don't check an inbox.\n\nAn agent you launched that has finished continues with its full previous context, so say only what is new; the call returns its new final message. Prefer this to launching a new agent when the earlier agent already has the relevant context.\n\nExample: {\"to\": \"researcher\", \"summary\": \"assign task 1\", \"message\": \"start on task #1\"}",
        "parameters": {
            "type":"object", "required":["to", "message"], "additionalProperties":false,
            "properties": {
                "to": {"type":"string", "description":"Recipient: an agent's name or agentId, \"parent\", or \"*\""},
                "summary": {"type":"string", "description":"A 5-10 word preview of the message"},
                "message": {"type":"string", "description":"The message for the agent"}
            }
        }
    }})
}

pub fn is_call(name: &str) -> bool {
    matches!(name, "Agent" | "Task" | "delegate")
}

pub fn tool(
    agents: &Agents<'_>,
    catalog: &Catalog,
    parallel: bool,
    background: bool,
    profiles: &[&str],
    lines: &[String],
) -> Value {
    let mut description = String::from(
        "Launch a new agent to handle complex, multi-step tasks autonomously.\n\n\
The Agent tool launches specialized agents that autonomously handle complex tasks in the same workspace, each with fresh context. Available agent types:",
    );
    for (short, &id) in agents {
        let role = &catalog.roles[id];
        let tools = if role.shell && role.tools.permits("bash") {
            "Bash"
        } else {
            "no tools"
        };
        let text = if role.description.is_empty() {
            "No description."
        } else {
            &role.description
        };
        let _ = write!(description, "\n- {short}: {text} (Tools: {tools})");
    }
    description.push_str("\n\nWhen NOT to use the Agent tool:\n\
- If you want to read a specific file path or search for a specific symbol in 2-3 known files, do it directly; it is faster.\n\
- For simple tasks you can finish in a few tool calls.\n\n\
Usage notes:\n");
    if parallel {
        description.push_str("- Launch multiple agents concurrently whenever possible: send several Agent calls in a single message.\n");
    }
    description.push_str("- When the agent is done, it returns a single message back to you. The result is not visible to the user; to show it, send the user a concise summary.\n\
");
    if background {
        description.push_str("- The call returns at once and the agent works in the background: its result arrives later as a <task-notification> message. Keep working or end your turn meanwhile; do not poll for it or redo its work.\n");
    }
    description.push_str("- The agent cannot ask you anything while it works, so your prompt must contain a highly detailed task description and say exactly what information the agent should return in its final message. Each result ends with an agentId; use SendMessage with it to continue that agent with its context. Agents launched together can message each other by name or agentId while they run.\n\
- The agent's outputs should generally be trusted.\n\
- Clearly tell the agent whether you expect it to write code or just to do research, since it does not know the user's intent.\n\
- If an agent description says it should be used proactively, use it without waiting for the user to ask.");
    let mut tool = json!({"type":"function", "function": {
        "name": "Agent",
        "description":description,
        "parameters": {
            "type":"object", "required":["description", "subagent_type", "prompt"], "additionalProperties":false,
            "properties": {
                "description": {"type":"string", "description":"A short (3-5 word) description of the task"},
                "prompt": {"type":"string", "description":"The task for the agent to perform"},
                "name": {"type":"string", "description":"Optional name so other agents can address it with SendMessage while it runs"},
                "subagent_type": {"type":"string", "enum":agents.keys().collect::<Vec<_>>(), "description":"The type of specialized agent to use for this task"}
            }
        }
    }});
    if !profiles.is_empty() {
        tool["function"]["parameters"]["properties"]["model"] = json!({
            "type":"string", "enum":profiles,
            "description":format!("Model profile to run this agent on. Omit it to use the agent's configured model. Pick one when the person asks for a model or the task suits it. Profiles:\n{}", lines.join("\n"))
        });
    }
    tool
}
