//! Messages between running agents, after Claude Code's teammate inboxes: a message to a
//! running agent waits in its inbox and arrives as a user message after its current turn.
use crate::{cancel::Cancel, message::AssignmentId};
use anyhow::{Result, ensure};
use std::{
    collections::{HashMap, HashSet},
    sync::{Condvar, Mutex},
    time::Duration,
};

// Drain messages and their durable delivery receipts together under the same lock.
#[derive(Default)]
struct Inbox {
    messages: Vec<String>,
    receipts: Vec<AssignmentId>,
}

#[derive(Default)]
struct State {
    spawned: usize,
    /// Running agents: id -> parent id.
    running: HashMap<usize, usize>,
    names: HashMap<usize, String>,
    inbox: HashMap<usize, Inbox>,
    /// Agents that sent or received a message; they wait for replies before finishing.
    talked: HashSet<usize>,
    idle: HashSet<usize>,
    /// Background agents still running, per launching agent.
    pending: HashMap<usize, usize>,
}

#[derive(Default)]
pub struct Mail {
    state: Mutex<State>,
    wake: Condvar,
}

impl State {
    fn take(&mut self, id: usize) -> Option<(String, Vec<AssignmentId>)> {
        let inbox = self.inbox.remove(&id)?;
        Some((inbox.messages.join("\n\n"), inbox.receipts))
    }

    fn label(&self, id: usize) -> String {
        match (id, self.names.get(&id)) {
            (_, Some(name)) => name.clone(),
            (0, None) => "main".into(),
            (id, None) => id.to_string(),
        }
    }
}

fn attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
}

impl Mail {
    /// Claim the name and publish the inbox before a background worker can start.
    pub fn start(&self, parent: usize, name: Option<&str>, max: usize) -> Result<usize> {
        let mut s = self.state.lock().unwrap();
        if let Some(name) = name {
            ensure!(
                !matches!(name, "main" | "parent" | "*")
                    && !name.chars().all(|c| c.is_ascii_digit())
                    && name.parse::<usize>().is_err()
                    && !s.names.values().any(|n| n == name),
                "agent name {name:?} is taken or reserved"
            );
        }
        ensure!(s.spawned < max, "run reached max_agents");
        s.spawned += 1;
        let id = s.spawned;
        s.running.insert(id, parent);
        if let Some(name) = name {
            s.names.insert(id, name.to_owned());
        }
        Ok(id)
    }

    pub fn resume(&self, id: usize, parent: usize) {
        self.state.lock().unwrap().running.insert(id, parent);
    }

    /// Failed agents cannot be resumed; free the name and discard undeliverable mail.
    pub fn failed(&self, id: usize) {
        let mut s = self.state.lock().unwrap();
        s.running.remove(&id);
        s.idle.remove(&id);
        s.talked.remove(&id);
        s.names.remove(&id);
        s.inbox.remove(&id);
        self.wake.notify_all();
    }

    /// Agents launched with a name are teammates: they get SendMessage even without children.
    pub fn named(&self, id: usize) -> bool {
        self.state.lock().unwrap().names.contains_key(&id)
    }

    pub fn label(&self, id: usize) -> String {
        self.state.lock().unwrap().label(id)
    }

    /// Resolve `to` for `from`: an agentId, a name, "main", "parent" or "*" (every other running agent).
    pub fn resolve(&self, from: usize, to: &str) -> Option<Vec<usize>> {
        let s = self.state.lock().unwrap();
        let to = to.trim();
        match to {
            "*" => Some(s.running.keys().copied().filter(|&i| i != from).collect()),
            "main" => Some(vec![0]),
            "parent" => s.running.get(&from).map(|&p| vec![p]),
            _ => to
                .parse()
                .ok()
                .or_else(|| s.names.iter().find(|(_, n)| *n == to).map(|(&i, _)| i))
                .map(|i| vec![i]),
        }
    }

    /// Queue a message if `to` can take mail now: it is running, or it is the main agent.
    pub fn send(&self, from: usize, to: usize, summary: &str, message: &str) -> bool {
        let mut s = self.state.lock().unwrap();
        if to == from || (to != 0 && !s.running.contains_key(&to)) {
            return false;
        }
        let sender = s.label(from);
        let summary = if summary.trim().is_empty() {
            String::new()
        } else {
            format!(" summary=\"{}\"", attr(summary.trim()))
        };
        s.inbox.entry(to).or_default().messages.push(format!(
            "<teammate-message teammate_id=\"{}\"{summary}>\n{message}\n</teammate-message>",
            attr(&sender)
        ));
        s.talked.insert(from);
        s.talked.insert(to);
        self.wake.notify_all();
        true
    }

    /// A background agent launched by `parent` started; its result arrives with `deliver`.
    pub fn launch(&self, parent: usize) {
        *self
            .state
            .lock()
            .unwrap()
            .pending
            .entry(parent)
            .or_default() += 1;
    }

    /// A background agent finished: queue its notification for the agent that launched it.
    pub fn deliver(&self, parent: usize, notification: Option<(AssignmentId, String)>) {
        let mut s = self.state.lock().unwrap();
        if let Some((token, notification)) = notification {
            let inbox = s.inbox.entry(parent).or_default();
            inbox.receipts.push(token);
            inbox.messages.push(notification);
        }
        if let Some(n) = s.pending.get_mut(&parent) {
            *n = n.saturating_sub(1);
        }
        self.wake.notify_all();
    }

    /// A delivery moves work from pending to the inbox under the same lock.
    pub fn has_work(&self, id: usize) -> bool {
        let s = self.state.lock().unwrap();
        s.inbox.contains_key(&id) || s.pending.get(&id).is_some_and(|&n| n > 0)
    }

    /// Sleep until new mail arrives or the timeout passes.
    pub fn nap(&self, id: usize, timeout: Duration) {
        let s = self.state.lock().unwrap();
        if !s.inbox.contains_key(&id) {
            let _ = self.wake.wait_timeout(s, timeout).unwrap();
        }
    }

    /// Messages waiting for `id`, as one user message.
    pub fn take(&self, id: usize) -> Option<(String, Vec<AssignmentId>)> {
        self.state.lock().unwrap().take(id)
    }

    /// Before an agent that has talked finishes: wait idle until a message arrives or no
    /// agent with the same parent is still working. Returns the messages, if any.
    pub fn wait(&self, id: usize, cancel: &Cancel) -> Result<Option<(String, Vec<AssignmentId>)>> {
        let mut s = self.state.lock().unwrap();
        let parent = s
            .running
            .get(&id)
            .copied()
            .filter(|_| s.talked.contains(&id));
        if parent.is_some() {
            s.idle.insert(id);
            self.wake.notify_all();
        }
        let result = loop {
            if let Some(messages) = s.take(id) {
                break Ok(Some(messages));
            }
            let busy = parent.is_some_and(|parent| {
                s.running
                    .iter()
                    .any(|(&i, &p)| i != id && p == parent && !s.idle.contains(&i))
            });
            if !busy {
                // Close the inbox with the final empty check; never acknowledge late mail.
                if s.running.remove(&id).is_some() {
                    s.talked.remove(&id);
                    self.wake.notify_all();
                }
                break Ok(None);
            }
            if let Err(e) = cancel.check() {
                break Err(e);
            }
            s = self
                .wake
                .wait_timeout(s, Duration::from_millis(200))
                .unwrap()
                .0;
        };
        s.idle.remove(&id);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_delivery_between_wait_and_idle_keeps_root_running() {
        let mail = Mail::default();
        mail.launch(0);
        assert_eq!(mail.wait(0, &Cancel::default()).unwrap(), None);
        assert!(mail.has_work(0));
        let token = AssignmentId::new();
        mail.deliver(0, Some((token, "done".into())));
        assert!(mail.has_work(0));
        assert_eq!(mail.take(0), Some(("done".into(), vec![token])));
        assert!(!mail.has_work(0));
    }

    #[test]
    fn name_claim_publishes_inbox_and_only_spends_one_slot() {
        let mail = Mail::default();
        let claim = || mail.start(0, Some("alice"), 2);
        std::thread::scope(|scope| {
            let first = scope.spawn(claim);
            let other = claim();
            assert_ne!(first.join().unwrap().is_ok(), other.is_ok());
        });
        assert_eq!(mail.resolve(0, "alice"), Some(vec![1]));
        assert!(mail.send(0, 1, "", "hello"));
        assert!(mail.take(1).unwrap().0.contains("hello"));
        assert_eq!(mail.wait(1, &Cancel::default()).unwrap(), None);
        assert!(!mail.send(0, 1, "", "late"));
        assert!(claim().is_err());
        mail.resume(1, 0);
        assert!(mail.send(0, 1, "", "again"));
        mail.failed(1);
        assert!(!mail.has_work(1));
        assert_eq!(claim().unwrap(), 2);
    }
}
