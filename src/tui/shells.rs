//! One Bash invocation owns a process group, including jobs left behind with `&`.
use super::{
    clean,
    display::duration,
    editor::{MUTED, fit, paint, strong, wrap},
};
use crate::shell::Control;
use crossterm::event::KeyCode as Key;
use rustix::process::{Pid, test_kill_process_group};
use std::time::Instant;

pub(super) struct Shell {
    group: Pid,
    control: Control,
    started: Instant,
    command: String,
    description: String,
    result: Option<String>,
}

impl Shell {
    pub fn new(group: Pid, command: &str, description: &str, control: Control) -> Self {
        Self {
            group,
            control,
            started: Instant::now(),
            command: clean(command).replace('\t', "    "),
            description: clean(description).replace(['\n', '\t'], " "),
            result: None,
        }
    }
}

#[derive(Default)]
pub(super) struct Shells {
    jobs: Vec<Shell>,
    notifications: Vec<String>,
    recent: Vec<(Pid, String)>,
    selected: Option<usize>,
    offset: usize,
}

impl Shells {
    pub fn start(&mut self, shell: Shell) {
        if let Some(i) = &mut self.selected
            && *i >= self.jobs.len()
        {
            *i += 1;
        }
        self.jobs.push(shell);
    }

    pub fn refresh(&mut self) -> usize {
        let selected = self
            .selected
            .and_then(|i| Some((self.group(i)?, i >= self.jobs.len())));
        self.jobs.retain_mut(|s| {
            if !s.control.finished() {
                return true;
            }
            if let Some(text) = s.control.completion() {
                let command = &s.command[..s.command.floor_char_boundary(512)];
                let mut note = format!(
                    "Bash · PGID {} · {command}\n{}",
                    s.group.as_raw_nonzero(),
                    clean(&text)
                );
                if note.len() > 8192 {
                    let end = note.ceil_char_boundary(note.len() - 4096);
                    note.replace_range(note.floor_char_boundary(4000)..end, "\n…[truncated]…\n");
                }
                s.result = Some(note.clone());
                self.notifications.push(note);
            }
            // Jobs left behind with `&` remain visible, never signal a reaped leader.
            if test_kill_process_group(s.group).is_ok() {
                return true;
            }
            if let Some(note) = s.result.take() {
                self.recent.insert(0, (s.group, note));
                self.recent.truncate(16);
            }
            false
        });
        self.selected = selected.and_then(|(group, archived)| {
            if archived {
                self.recent
                    .iter()
                    .position(|(id, _)| *id == group)
                    .map(|i| self.jobs.len() + i)
            } else {
                self.jobs.iter().position(|s| s.group == group)
            }
        });
        self.jobs.len()
    }

    pub fn take_notifications(&mut self) -> Vec<String> {
        self.refresh();
        std::mem::take(&mut self.notifications)
    }

    pub fn running(&self) -> bool {
        !self.jobs.is_empty() || !self.notifications.is_empty()
    }

    fn group(&self, index: usize) -> Option<Pid> {
        if index < self.jobs.len() {
            return Some(self.jobs[index].group);
        }
        self.recent.get(index - self.jobs.len()).map(|r| r.0)
    }

    fn cancel(&self, index: usize) -> bool {
        self.jobs.get(index).is_some_and(|job| job.control.cancel())
    }

    fn background(&self, index: usize) -> bool {
        self.jobs
            .get(index)
            .is_some_and(|job| job.control.background())
    }

    pub fn background_latest(&self) -> bool {
        self.jobs.iter().rev().any(|job| job.control.background())
    }

    pub fn toggle(&mut self) -> bool {
        if self.refresh() == 0 && self.recent.is_empty() {
            return false;
        }
        self.offset = 0;
        self.selected = self.selected.is_none().then_some(0);
        true
    }

    pub fn key(&mut self, key: Key) -> bool {
        let Some(i) = self.selected else { return false };
        self.selected = match key {
            Key::PageUp | Key::PageDown => {
                self.offset = if key == Key::PageUp {
                    self.offset.saturating_sub(5)
                } else {
                    self.offset + 5
                };
                return true;
            }
            Key::Char('b') => {
                self.background(i);
                return true;
            }
            Key::Char('x') => {
                self.cancel(i);
                return true;
            }
            Key::Esc => None,
            Key::Up => Some(i.saturating_sub(1)),
            Key::Down => Some((i + 1).min(self.jobs.len() + self.recent.len() - 1)),
            _ => return false,
        };
        self.offset = 0;
        true
    }

    pub fn panel(&mut self, width: usize, height: usize) -> Option<Vec<String>> {
        let i = self.selected?;
        let Some(job) = self.jobs.get(i) else {
            let note = &self.recent[i - self.jobs.len()].1;
            let header = "  Finished shell · PgUp/PgDn scroll · Esc close";
            let mut rows = vec![paint(&strong(), fit(header, width))];
            let text = note.replace('\t', "    ");
            let (lines, _, _) = wrap(&text, 0, width.saturating_sub(4).max(2));
            scroll(&mut rows, lines, height.saturating_sub(1), &mut self.offset);
            rows.truncate(height);
            return Some(rows);
        };
        let state = job.control.status();
        let actions = match state {
            "foreground" => " · b background · x stop",
            "background" => " · x stop",
            _ => "",
        };
        let header = format!(
            "  Shell {}/{} · PGID {} · {} · {state}{actions} · ↑↓ switch · PgUp/PgDn scroll · Esc close",
            i + 1,
            self.jobs.len(),
            job.group.as_raw_nonzero(),
            duration(job.started.elapsed().as_millis() as u64)
        );
        let mut rows = vec![paint(&strong(), fit(&header, width))];
        if !job.description.is_empty() {
            rows.push(paint(MUTED, fit(&format!("  {}", job.description), width)));
        }
        let width = width.saturating_sub(4).max(2);
        let (lines, _, _) = wrap(&job.command, 0, width);
        let text = clean(&job.control.tail().unwrap_or_default()).replace('\t', "    ");
        let (output, _, _) = wrap(text.trim_end_matches('\n'), 0, width);
        let available = height.saturating_sub(rows.len());
        let room = if text.is_empty() {
            available
        } else {
            (available / 3).max(1)
        };
        scroll(&mut rows, lines, room, &mut self.offset);
        if !text.is_empty() {
            let start = output
                .len()
                .saturating_sub(height.saturating_sub(rows.len()));
            rows.extend(
                output[start..]
                    .iter()
                    .map(|line| paint(MUTED, &format!("    {line}"))),
            );
        }
        rows.truncate(height);
        Some(rows)
    }
}

fn scroll(rows: &mut Vec<String>, lines: Vec<&str>, room: usize, offset: &mut usize) {
    *offset = (*offset).min(lines.len().saturating_sub(room));
    rows.extend(
        lines
            .into_iter()
            .skip(*offset)
            .take(room)
            .map(|line| format!("    {line}")),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::{self, Limits};

    fn limits() -> Limits {
        Limits {
            timeout: 5,
            output: None,
            #[cfg(has_shell_compact)]
            compact: false,
        }
    }

    #[test]
    fn background_releases_agent_survives_turn_and_delivers_bounded_output_once() {
        use crate::{cancel::Cancel, session::Session};
        use std::{sync::mpsc, thread, time::Duration};

        let dir = tempfile::tempdir().unwrap();
        let session = Session::open(dir.path(), 100_000, "test", false).unwrap();
        let turn = Cancel::enabled();
        let mut shells = Shells::default();
        let args = serde_json::from_value(serde_json::json!({
            "command": r"printf '%10000d' 1; printf '\033ready'; until test -f go; do sleep .02; done; printf '\033done'; exit 7"
        })).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let (tx, rx) = mpsc::channel();
        thread::scope(|scope| {
            let tool = scope.spawn(|| {
                shell::run(
                    args,
                    &session,
                    dir.path(),
                    limits(),
                    &turn,
                    Some(&|group, args, control| {
                        tx.send(Shell::new(group, &args.command, "", control))
                            .unwrap();
                    }),
                )
            });
            shells.start(rx.recv_timeout(Duration::from_secs(2)).unwrap());
            assert!(shells.toggle());
            loop {
                let tail = shells.jobs[0].control.tail().unwrap();
                assert!(tail.len() <= 8192);
                if tail.ends_with("ready") {
                    break;
                }
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(10));
            }
            assert!(
                shells
                    .panel(80, 8)
                    .unwrap()
                    .last()
                    .unwrap()
                    .contains("ready")
            );
            assert!(shells.background_latest());
            assert!(!shells.background(0));
            let result = tool.join().unwrap().unwrap();
            assert!(result.background && result.text.contains("background"));
        });
        turn.request();
        std::fs::write(dir.path().join("go"), "").unwrap();
        while shells.refresh() != 0 {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        let notes = shells.take_notifications();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].len() <= 8192);
        assert!(!notes[0].contains('\x1b'));
        assert!(notes[0].contains("readydone\n[exit 7,"));
        assert!(!shells.running());
        assert!(!shells.cancel(0));
        assert!(shells.toggle());
        assert!(
            shells
                .panel(80, 200)
                .unwrap()
                .join(" ")
                .contains("[exit 7,")
        );
        assert!(shells.take_notifications().is_empty());
    }

    #[test]
    fn switch_groups_and_remove_finished_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let mut shells = Shells::default();
        assert!(!shells.toggle());
        for name in ["first", "second\nline\nlast"] {
            let (pid, control) =
                shell::direct("exec sleep 5", dir.path(), dir.path(), limits()).unwrap();
            shells.start(Shell::new(pid, name, "", control));
        }
        assert!(shells.toggle());
        assert_eq!(shells.refresh(), 2);
        assert!(shells.key(Key::Down));
        assert!(shells.panel(80, 5).unwrap().join(" ").contains("second"));
        assert!(shells.key(Key::PageDown));
        assert!(shells.panel(80, 2).unwrap().join(" ").contains("last"));
        assert!(shells.key(Key::Esc));
        assert!(shells.panel(80, 5).is_none());
        assert!(shells.toggle());
        assert!(shells.cancel(0));
        assert!(!shells.cancel(0));
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        while shells.refresh() == 2 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(shells.refresh(), 1);
        let notes = shells.take_notifications();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("cancelled"));
        assert!(shells.take_notifications().is_empty());
        assert!(shells.panel(80, 5).is_none());
        let remaining = shells.group(0).unwrap();
        drop(shells);
        assert!(test_kill_process_group(remaining).is_err());
    }
}
