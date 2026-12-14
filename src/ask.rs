//! Claude Code's AskUserQuestion: multiple-choice questions answered in the terminal.
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

pub const NAME: &str = "AskUserQuestion";

#[derive(Clone, Deserialize)]
pub struct Choice {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub question: String,
    #[serde(default)]
    pub header: String,
    pub options: Vec<Choice>,
    #[serde(default)]
    pub multi_select: bool,
}

#[derive(Deserialize)]
struct Input {
    questions: Vec<Question>,
}

pub fn parse(args: Value) -> Result<Vec<Question>> {
    let Input { questions } = serde_json::from_value(args)?;
    ensure!(
        (1..=4).contains(&questions.len()),
        "questions must have 1-4 items"
    );
    for q in &questions {
        ensure!(!q.question.trim().is_empty(), "empty question");
        ensure!(
            (2..=4).contains(&q.options.len()),
            "each question needs 2-4 options"
        );
    }
    Ok(questions)
}

pub fn result(questions: &[Question], answers: &[String]) -> String {
    let pairs: Vec<_> = questions
        .iter()
        .zip(answers)
        .map(|(q, a)| format!("\"{}\"=\"{}\"", q.question, a))
        .collect();
    format!(
        "User has answered your questions: {}. You can now continue with the user's answers in mind.",
        pairs.join(", ")
    )
}

pub fn tool() -> Value {
    let option = json!({
        "type":"object", "required":["label","description"], "additionalProperties":false,
        "properties":{
            "label":{"type":"string","description":"The display text for this option that the user will see and select. Should be concise (1-5 words) and clearly describe the choice."},
            "description":{"type":"string","description":"Explanation of what this option means or what will happen if chosen. Useful for providing context about trade-offs or implications."}
        }
    });
    json!({"type":"function", "function": {
        "name": NAME,
        "description": "Use this tool when you need to ask the user questions during execution. This allows you to:\n1. Gather user preferences or requirements\n2. Clarify ambiguous instructions\n3. Get decisions on implementation choices as you work\n4. Offer choices to the user about what direction to take.\n\nUsage notes:\n- Users will always be able to select \"Other\" to provide custom text input\n- Use multiSelect: true to allow multiple answers to be selected for a question\n- If you recommend a specific option, make that the first option in the list and add \"(Recommended)\" at the end of the label\n",
        "parameters": {
            "type":"object", "required":["questions"], "additionalProperties":false,
            "properties":{"questions":{
                "type":"array", "minItems":1, "maxItems":4,
                "description":"Questions to ask the user (1-4 questions)",
                "items":{
                    "type":"object", "required":["question","header","options","multiSelect"], "additionalProperties":false,
                    "properties":{
                        "question":{"type":"string","description":"The complete question to ask the user. Should be clear, specific, and end with a question mark. Example: \"Which library should we use for date formatting?\" If multiSelect is true, phrase it accordingly, e.g. \"Which features do you want to enable?\""},
                        "header":{"type":"string","description":"Very short label displayed as a chip/tag (max 12 chars). Examples: \"Auth method\", \"Library\", \"Approach\"."},
                        "options":{"type":"array","minItems":2,"maxItems":4,"items":option,
                            "description":"The available choices for this question. Must have 2-4 options. Each option should be a distinct, mutually exclusive choice (unless multiSelect is enabled). There should be no 'Other' option, that will be provided automatically."},
                        "multiSelect":{"type":"boolean","description":"Set to true to allow the user to select multiple options instead of just one. Use when choices are not mutually exclusive."}
                    }
                }
            }}
        }
    }})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_and_formats_like_claude() {
        let q = parse(
            json!({"questions":[{"question":"Color?","header":"Color","multiSelect":false,
            "options":[{"label":"Red","description":""},{"label":"Blue","description":""}]}]}),
        )
        .unwrap();
        assert_eq!(
            result(&q, &["Blue".into()]),
            "User has answered your questions: \"Color?\"=\"Blue\". You can now continue with the user's answers in mind."
        );
        assert!(parse(json!({"questions":[]})).is_err());
    }
}
