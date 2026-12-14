//! At most one tool plan is open in a session. Child agents have their own journals.
use super::{Message, Session, history::Step};
use anyhow::{Context, Result, ensure};

enum CallState {
    Pending,
    Running,
    Completed(Message),
}

fn validate_plan(reply: &Message) -> Result<()> {
    ensure!(
        (1..=32).contains(&reply.tool_calls.len()),
        "invalid tool plan"
    );
    Ok(())
}

pub(super) struct Turn {
    reply: Message,
    // One state per call, in plan order.
    calls: Vec<CallState>,
}

impl Turn {
    pub(super) fn new(reply: Message) -> Result<Self> {
        validate_plan(&reply)?;
        let calls = reply
            .tool_calls
            .iter()
            .map(|_| CallState::Pending)
            .collect();
        Ok(Self { reply, calls })
    }

    fn state(&mut self, id: &str) -> Result<&mut CallState> {
        let index = self
            .reply
            .tool_calls
            .iter()
            .position(|call| call.id == id)
            .context("unknown tool call ID")?;
        Ok(&mut self.calls[index])
    }

    pub(super) fn start(&mut self, id: String) -> Result<()> {
        let state = self.state(&id)?;
        ensure!(matches!(state, CallState::Pending), "invalid tool start");
        *state = CallState::Running;
        Ok(())
    }

    pub(super) fn finish(&mut self, msg: Message) -> Result<&Message> {
        let id = msg
            .tool_call_id
            .as_deref()
            .context("missing tool result ID")?;
        let state = self.state(id)?;
        ensure!(matches!(state, CallState::Running), "invalid tool result");
        *state = CallState::Completed(msg);
        let CallState::Completed(result) = state else {
            unreachable!()
        };
        Ok(result)
    }

    pub(super) fn messages(self) -> Vec<Message> {
        let ordered = self
            .reply
            .tool_calls
            .iter()
            .zip(self.calls)
            .map(|(call, state)| match state {
                CallState::Completed(msg) => msg,
                CallState::Running => Message::result(
                    &call.id,
                    "[interrupted: may have partially executed; verify before retrying]".into(),
                ),
                CallState::Pending => Session::not_started(&call.id),
            })
            .collect::<Vec<_>>();
        std::iter::once(self.reply).chain(ordered).collect()
    }
}

impl Session {
    pub fn not_started(id: &str) -> Message {
        Message::result(
            id,
            "[not executed: turn interrupted before dispatch]".into(),
        )
    }

    pub fn plan(&mut self, reply: &Message) -> Result<()> {
        ensure!(!self.tools_pending(), "tool plan is still open");
        validate_plan(reply)?;
        self.record(Step::Plan, std::slice::from_ref(reply))?;
        self.inflight = Some(reply.tool_calls.len() + 1);
        Ok(())
    }

    pub fn start_tool(&self, id: &str) -> Result<()> {
        self.record(Step::Start(id.to_owned()), &[])
    }

    pub fn finish_tool(&self, result: &Message) -> Result<()> {
        self.record(Step::Result, std::slice::from_ref(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{Call, Function, WireMessage};

    fn plan(ids: &[&str]) -> WireMessage {
        let mut reply = WireMessage::assistant();
        for id in ids {
            reply.tool_calls.push(Call {
                id: id.to_string(),
                kind: "function".into(),
                function: Function {
                    name: "test".into(),
                    arguments: "{}".into(),
                },
            });
        }
        reply
    }

    #[test]
    fn rejects_malformed_plans() {
        assert!(Turn::new(Message::assistant(String::new())).is_err());
        assert!(Message::try_from(plan(&[""])).is_err());
        assert!(Message::try_from(plan(&["a", "a"])).is_err());
        let mut reply = plan(&["a"]);
        reply.tool_calls[0].kind = "other".into();
        assert!(Message::try_from(reply).is_err());
    }

    #[test]
    fn invalid_transitions_leave_state_unchanged() {
        let mut turn = Turn::new(plan(&["a"]).try_into().unwrap()).unwrap();
        let result = || Message::result("a", "ok".into());
        assert!(turn.start("unknown".into()).is_err());
        assert!(turn.finish(result()).is_err());
        turn.start("a".into()).unwrap();
        assert!(turn.start("a".into()).is_err());
        turn.finish(result()).unwrap();
        assert!(turn.start("a".into()).is_err());
        assert!(
            turn.finish(Message::result("a", "overwrite".into()))
                .is_err()
        );
        assert!(turn.messages()[1] == result());
    }

    #[test]
    fn replay_keeps_plan_order_and_distinguishes_interruption_states() {
        let mut turn = Turn::new(plan(&["a", "b", "c"]).try_into().unwrap()).unwrap();
        turn.start("c".into()).unwrap();
        turn.start("b".into()).unwrap();
        turn.finish(Message::result("c", "ok".into())).unwrap();
        let messages = turn.messages();
        assert!(messages[1] == Session::not_started("a"));
        assert!(
            messages[2]
                .body()
                .unwrap()
                .contains("may have partially executed")
        );
        assert_eq!(messages[3].body(), Some("ok"));
    }
}
