//! Subagents seen this session: live rows under the reply, and a panel to open one and come back.
use super::{
    display::{Tool, block, duration, uses},
    editor::{MUTED, RULE, fit, paint, strong},
    theme,
};
use crossterm::event::KeyCode as Key;
use std::{collections::VecDeque, time::Instant};

const MAX_AGENTS: usize = 64;
const MAX_TOOLS: usize = 48;

pub(super) struct Agent {
    pub id: u64,
    parent: u64,
    call_id: String,
    depth: usize,
    pub kind: String,
    pub description: String,
    prompt: String,
    path: String,
    started: Instant,
    pub tools: usize,
    recent: VecDeque<Tool>,
    active: Vec<((u64, String), String)>,
    pub done: Option<(bool, u64)>,
    result: String,
    cancel: Option<crate::cancel::Cancel>,
}
impl Agent {
    pub fn title(&self) -> String {
        if self.description.is_empty() {
            self.kind.clone()
        } else {
            format!("{} · {}", self.kind, self.description)
        }
    }
    fn status(&self) -> String {
        let uses = uses(self.tools);
        match self.done {
            None => format!(
                "{} · {uses}",
                duration(u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX))
            ),
            Some((ok, ms)) => format!("{} {} · {uses}", if ok { "✓" } else { "✗" }, duration(ms)),
        }
    }
    fn mark(&self) -> String {
        match self.done {
            None if (self.started.elapsed().as_millis() / 500).is_multiple_of(2) => {
                paint(theme::accent(), "●")
            }
            None => paint(MUTED, "●"),
            Some((true, _)) => paint("38;5;78", "●"),
            Some((false, _)) => paint("38;5;210", "●"),
        }
    }
    /// Always one line, so the live tree keeps a steady height between tools.
    fn doing(&self) -> &str {
        self.active
            .last()
            .map(|(_, t)| t.as_str())
            .or_else(|| self.recent.back().map(|t| t.title.as_str()))
            .and_then(|t| t.lines().next())
            .unwrap_or("Working…")
    }
}

/// What an `agent_start` event says about a new subagent.
pub(super) struct AgentStart {
    pub id: u64,
    pub parent: u64,
    pub call_id: String,
    pub depth: usize,
    pub kind: String,
    pub description: String,
    pub prompt: String,
    pub path: String,
}

#[derive(Debug, Default, PartialEq)]
enum View {
    #[default]
    Closed,
    List,
    Open(usize),
}

#[derive(Default)]
pub(super) struct Agents {
    list: VecDeque<Agent>,
    view: View,
    selected: usize,
}
impl Agents {
    // Ids restart each turn, so the latest record with an id is the live one.
    fn find(&mut self, id: u64) -> Option<&mut Agent> {
        self.list.iter_mut().rev().find(|a| a.id == id)
    }
    pub fn start(&mut self, a: AgentStart) {
        if self.list.len() >= MAX_AGENTS {
            self.list.pop_front();
            self.selected = self.selected.saturating_sub(1);
        }
        self.list.push_back(Agent {
            id: a.id,
            parent: a.parent,
            call_id: a.call_id,
            depth: a.depth,
            kind: a.kind,
            description: a.description,
            prompt: a.prompt,
            path: a.path,
            started: Instant::now(),
            tools: 0,
            recent: VecDeque::new(),
            active: vec![],
            done: None,
            result: String::new(),
            cancel: None,
        });
    }
    pub fn control(&mut self, id: u64, cancel: crate::cancel::Cancel) {
        if let Some(agent) = self.find(id) {
            agent.cancel = Some(cancel);
        }
    }
    pub fn tool_start(&mut self, key: (u64, String), title: String) {
        if let Some(agent) = self.find(key.0) {
            agent.tools += 1;
            agent.active.push((key, title));
        }
    }
    pub fn tool_end(&mut self, mut tool: Tool) {
        if let Some(agent) = self.find(tool.key.0) {
            if let Some(i) = agent.active.iter().position(|(k, _)| k == &tool.key) {
                tool.title = agent.active.remove(i).1;
            }
            if agent.recent.len() >= MAX_TOOLS {
                agent.recent.pop_front();
            }
            agent.recent.push_back(tool);
        }
    }
    /// A failed agent shows its error until (or instead of) the parent's tool result.
    pub fn end(&mut self, id: u64, ok: bool, ms: u64, error: String) {
        if let Some(agent) = self.find(id) {
            agent.done = Some((ok, ms));
            agent.active.clear();
            if !ok && agent.result.is_empty() {
                agent.result = error;
            }
        }
    }
    /// The turn ended: an agent with no end event (its process failed) is not running anymore.
    pub fn finish(&mut self) {
        let ms = |a: &Agent| u64::try_from(a.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        for agent in self.list.iter_mut().filter(|a| a.done.is_none()) {
            agent.done = Some((false, ms(agent)));
            agent.active.clear();
            if agent.result.is_empty() {
                agent.result = "Stopped: the turn ended before this agent reported back.".into();
            }
        }
    }
    /// The final answer arrives as the parent's Agent tool result.
    pub fn answer(&mut self, parent: u64, call_id: &str, text: &str) -> Option<&Agent> {
        let agent = self
            .list
            .iter_mut()
            .rev()
            .find(|a| a.parent == parent && a.call_id == call_id)?;
        text.clone_into(&mut agent.result);
        Some(agent)
    }
    pub fn running(&self) -> usize {
        self.list.iter().filter(|a| a.done.is_none()).count()
    }
    pub fn toggle(&mut self) -> bool {
        if self.list.is_empty() {
            return false;
        }
        if self.view == View::Closed {
            // A lone running agent opens directly; otherwise list, running ones first.
            let running = self.running_ids();
            self.selected = running.last().copied().unwrap_or(self.list.len() - 1);
            self.view = if running.len() == 1 {
                View::Open(0)
            } else {
                View::List
            };
        } else {
            self.view = View::Closed;
        }
        true
    }
    /// List indices of running agents, oldest first: the order of the live rows.
    fn running_ids(&self) -> Vec<usize> {
        self.ids(false)
    }
    fn ids(&self, done: bool) -> Vec<usize> {
        (0..self.list.len())
            .filter(|&i| self.list[i].done.is_some() == done)
            .collect()
    }
    /// Display order of the list: running agents, then finished ones.
    fn order(&self) -> Vec<usize> {
        let mut order = self.running_ids();
        order.extend(self.ids(true));
        order
    }
    /// Move the selection within `order`; false at either end.
    fn step(&mut self, order: &[usize], forward: bool, wrap: bool) -> bool {
        let n = order.len();
        let Some(at) = order.iter().position(|&i| i == self.selected) else {
            let Some(&first) = order.first() else {
                return false;
            };
            self.selected = first;
            return true;
        };
        let next = match (forward, wrap) {
            (true, _) if at + 1 < n => at + 1,
            (false, _) if at > 0 => at - 1,
            (true, true) => 0,
            (false, true) => n - 1,
            _ => return false,
        };
        self.selected = order[next];
        true
    }
    /// Open the n-th running agent (0-based, as numbered in the live rows).
    pub fn open_running(&mut self, n: usize) -> bool {
        let Some(&i) = self.running_ids().get(n) else {
            return false;
        };
        self.selected = i;
        self.view = View::Open(0);
        true
    }
    /// Keys the open panel consumes; everything else still edits the composer.
    pub fn key(&mut self, key: Key) -> bool {
        let order = self.order();
        match (&mut self.view, key) {
            (View::Closed, _) => return false,
            (_, Key::Char('x')) => {
                if let Some(agent) = self.list.get(self.selected)
                    && agent.done.is_none()
                    && let Some(control) = &agent.cancel
                {
                    control.request();
                }
            }
            (View::List, Key::Up | Key::Down) => {
                self.step(&order, key == Key::Down, false);
            }
            (View::List, Key::Enter | Key::Right) => self.view = View::Open(0),
            (View::List, Key::Esc) => self.view = View::Closed,
            (View::Open(_), Key::Esc | Key::Left) => self.view = View::List,
            (View::Open(_), Key::Up | Key::Down) => {
                if self.step(&order, key == Key::Down, false) {
                    self.view = View::Open(0);
                }
            }
            (View::Open(_), Key::Tab | Key::BackTab) => {
                let running = self.running_ids();
                if self.step(&running, key == Key::Tab, true) {
                    self.view = View::Open(0);
                }
            }
            (View::Open(n), Key::PageUp) => *n = n.saturating_add(5),
            (View::Open(n), Key::PageDown) => *n = n.saturating_sub(5),
            _ => return false,
        }
        true
    }

    /// Rows for agents still working, shown above the spinner.
    pub fn live(&self, width: usize, n: usize) -> Vec<String> {
        let mut lines = vec![];
        for (k, agent) in self.list.iter().filter(|a| a.done.is_none()).enumerate() {
            if lines.len() + 2 > n {
                break;
            }
            let indent = "   ".repeat(agent.depth.saturating_sub(1));
            let head = format!("{indent}{} {}", agent.title(), agent.status());
            let number = if k < 9 {
                (k + 1).to_string()
            } else {
                " ".into()
            };
            lines.push(format!(
                "{} {} {} {}",
                paint(RULE, " ├─"),
                paint(MUTED, &number),
                agent.mark(),
                paint(&strong(), fit(&head, width.saturating_sub(8)))
            ));
            let doing = format!("{indent}  ⎿  {}", agent.doing().replace('\t', " "));
            lines.push(format!(
                "{} {}",
                paint(RULE, " │"),
                paint(MUTED, fit(&doing, width.saturating_sub(3)))
            ));
        }
        lines
    }

    /// The panel replaces the live area while open.
    pub fn panel(&mut self, width: usize, n: usize) -> Option<Vec<String>> {
        let rows = n.saturating_sub(1);
        let (mut lines, hint) = match self.view {
            View::Closed => return None,
            View::List => (
                self.rows(width, rows),
                "  ↑↓ select · Enter open · x stop · Alt+1-9 open running · Esc close",
            ),
            View::Open(_) => {
                let all = self.transcript(width);
                let View::Open(offset) = &mut self.view else {
                    unreachable!()
                };
                *offset = (*offset).min(all.len().saturating_sub(rows));
                let end = all.len() - *offset;
                (
                    all[end.saturating_sub(rows)..end].to_vec(),
                    "  Esc back · x stop · ↑↓ prev/next agent · Tab next running · PgUp/PgDn scroll",
                )
            }
        };
        lines.push(paint(MUTED, fit(hint, width)));
        Some(lines)
    }
    fn rows(&self, width: usize, rows: usize) -> Vec<String> {
        let running = self.running();
        let mut lines = vec![paint(
            &strong(),
            fit(&format!(" Subagents · {running} running"), width),
        )];
        let split = usize::from(running > 0 && running < self.list.len());
        let rows = rows.saturating_sub(1 + split).max(1);
        let order = self.order();
        let at = order.iter().position(|&i| i == self.selected).unwrap_or(0);
        let start = (at + 1).saturating_sub(rows);
        for (pos, &i) in order.iter().enumerate().skip(start).take(rows) {
            if pos == running && running > 0 && pos > start {
                lines.push(paint(MUTED, " Finished"));
            }
            let agent = &self.list[i];
            let on = i == self.selected;
            let indent = "  ".repeat(agent.depth.saturating_sub(1));
            let text = format!("{indent}{}   {}", agent.title(), agent.status());
            let text = fit(&text, width.saturating_sub(6));
            let style = if on { theme::accent() } else { "38;5;189" };
            lines.push(format!(
                " {} {} {}",
                paint(theme::accent(), if on { "❯" } else { " " }),
                agent.mark(),
                paint(style, text)
            ));
        }
        lines
    }
    fn transcript(&self, width: usize) -> Vec<String> {
        let Some(agent) = self.list.get(self.selected) else {
            return vec![];
        };
        let mut lines = vec![
            format!(
                " {} {}",
                agent.mark(),
                paint(&strong(), fit(&agent.title(), width.saturating_sub(3)))
            ),
            paint(MUTED, fit(&format!("   {}", agent.status()), width)),
            paint(MUTED, fit(&format!("   {}", agent.path), width)),
            String::new(),
            paint(MUTED, " Prompt"),
        ];
        let text = |s: &str| {
            block(s, width)
                .lines()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        lines.extend(text(&agent.prompt));
        let hidden = agent.tools - agent.recent.len() - agent.active.len();
        if hidden > 0 {
            lines.push(String::new());
            lines.push(paint(MUTED, &format!(" … {hidden} earlier tool uses")));
        }
        for tool in &agent.recent {
            lines.push(String::new());
            lines.extend(tool.card(width, false));
        }
        for (_, title) in &agent.active {
            lines.push(String::new());
            lines.push(format!(
                " {} {}",
                paint(theme::accent(), "●"),
                paint(
                    MUTED,
                    fit(&format!("Running {title}"), width.saturating_sub(3))
                )
            ));
        }
        lines.push(String::new());
        match agent.done {
            None => lines.push(paint(MUTED, " Working…")),
            Some(_) if agent.result.is_empty() => lines.push(paint(MUTED, " No answer.")),
            Some((ok, _)) => {
                lines.push(paint(MUTED, if ok { " Answer" } else { " Error" }));
                lines.extend(text(&agent.result));
            }
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tool(id: u64, call: &str) -> Tool {
        Tool {
            key: (id, call.into()),
            title: "bash".into(),
            body: "ok".into(),
            failed: false,
            elapsed_ms: 5,
        }
    }
    fn spawn(id: u64, parent: u64, depth: usize, kind: &str, description: &str) -> AgentStart {
        AgentStart {
            id,
            parent,
            call_id: format!("c{id}"),
            depth,
            kind: kind.into(),
            description: description.into(),
            prompt: "look".into(),
            path: "/s".into(),
        }
    }
    #[test]
    fn tracks_tools_answer_and_navigation() {
        let mut a = Agents::default();
        assert!(!a.toggle());
        a.start(spawn(1, 0, 1, "general-purpose", "Find bug"));
        a.start(spawn(2, 1, 2, "read", ""));
        a.tool_start((1, "t1".into()), "grep foo".into());
        assert!(a.live(80, 10).iter().any(|l| l.contains("⎿  grep foo")));
        a.tool_end(tool(1, "t1"));
        a.end(2, true, 10, String::new());
        a.end(1, true, 1500, String::new());
        assert_eq!(a.answer(0, "c1", "found it").unwrap().tools, 1);
        assert_eq!(a.running(), 0);
        assert!(a.toggle());
        assert_eq!(a.selected, 1);
        assert!(a.key(Key::Up));
        assert!(a.key(Key::Enter));
        let view = a.panel(80, 40).unwrap().join("\n");
        assert!(
            view.contains("grep foo") && view.contains("found it") && view.contains("1 tool use")
        );
        assert!(a.key(Key::Esc) && a.view == View::List);
        assert!(a.key(Key::Esc) && a.view == View::Closed);
        assert!(!a.key(Key::Esc));
    }
    #[test]
    fn stop_only_the_selected_agent() {
        use crate::cancel::Cancel;
        let mut agents = Agents::default();
        let parent = Cancel::enabled();
        let first = parent.child();
        let second = parent.child();
        agents.start(spawn(1, 0, 1, "read", "first"));
        agents.start(spawn(2, 0, 1, "read", "second"));
        agents.control(1, first.clone());
        agents.control(2, second.clone());
        assert!(!agents.key(Key::Char('x')));
        assert!(agents.toggle());
        assert!(agents.key(Key::Up));
        assert!(agents.key(Key::Down));
        assert!(agents.key(Key::Char('x')));
        assert!(second.requested() && !first.requested() && !parent.requested());
    }

    #[test]
    fn jumps_between_running_agents() {
        let mut a = Agents::default();
        for id in 1..=3 {
            a.start(spawn(id, 0, 1, "k", &format!("a{id}")));
        }
        a.end(2, true, 5, String::new());
        // Two running: list opens on the newest running one.
        assert!(a.toggle());
        assert_eq!((a.selected, &a.view), (2, &View::List));
        let list = a.panel(80, 40).unwrap().join("\n");
        assert!(list.find("a3").unwrap() < list.find("Finished").unwrap());
        assert!(a.key(Key::Enter));
        assert!(a.key(Key::Tab) && a.selected == 0);
        assert!(a.key(Key::BackTab) && a.selected == 2);
        assert!(a.open_running(0) && a.selected == 0 && a.view == View::Open(0));
        assert!(!a.open_running(2));
        // One running: Ctrl+T opens it directly.
        a.end(1, true, 5, String::new());
        a.view = View::Closed;
        assert!(a.toggle());
        assert_eq!((a.selected, &a.view), (2, &View::Open(0)));
    }
    #[test]
    fn failed_and_orphaned_agents_stop_running() {
        let mut a = Agents::default();
        for id in [1, 2] {
            a.start(spawn(id, 0, 1, "gp", "x"));
        }
        a.end(1, false, 5, "No space left on device".into());
        assert_eq!(a.running(), 1);
        assert_eq!(a.list[0].result, "No space left on device");
        a.finish();
        assert_eq!(a.running(), 0);
        assert_eq!(a.list[1].done.map(|d| d.0), Some(false));
    }
}
