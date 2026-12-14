//! Text-only prompt recall. No disk access until the caller opts in.
use super::{Editor, Key, Mod, event};
use crate::config;
use rustix::fs::{Mode, OFlags, open};
use std::{
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    path::{Path, PathBuf},
};

const COUNT: usize = 100;
const MAX_PROMPT: usize = 64 * 1024;

fn path(home: &Path, cwd: &Path) -> PathBuf {
    let mut hash = DefaultHasher::new();
    config::project_root(cwd).hash(&mut hash);
    home.join("prompts")
        .join(format!("{:016x}.json", hash.finish()))
}

fn read(path: &Path) -> io::Result<Vec<String>> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = match open(path, flags, Mode::empty()) {
        Err(rustix::io::Errno::NOENT) => return Ok(vec![]),
        other => fs::File::from(other?),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > (COUNT * MAX_PROMPT * 3) as u64 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut entries: Vec<String> = serde_json::from_reader(io::BufReader::new(file))?;
    entries.retain(|s| {
        !s.is_empty() && s.len() <= MAX_PROMPT && !s.chars().any(|c| c.is_control() && c != '\n')
    });
    entries.drain(..entries.len().saturating_sub(COUNT));
    Ok(entries)
}

fn push(entries: &mut Vec<String>, text: &str) {
    if entries.last().is_none_or(|last| last != text) {
        if entries.len() == COUNT {
            entries.remove(0);
        }
        entries.push(text.to_owned());
    }
}

fn save(path: &Path, text: &str) -> io::Result<()> {
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    // Merge concurrent terminals' history under the directory lock.
    let lock = fs::File::open(dir)?;
    lock.lock()?;
    let mut entries = read(path)?;
    push(&mut entries, text);
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    let data = serde_json::to_vec(&entries)?;
    io::Write::write_all(&mut file, &data)?;
    file.persist(path)?;
    Ok(())
}

#[derive(Default)]
pub(super) struct Search {
    query: String,
    found: Option<usize>,
}

impl Editor {
    pub fn load_history(&mut self, cwd: &Path) {
        if let Some(home) = config::home() {
            let path = path(&home, cwd);
            self.history = read(&path).unwrap_or_default();
            self.history_pos = self.history.len();
            self.history_file = Some(path);
        }
    }
    pub(super) fn remember(&mut self, text: &str) {
        if text.is_empty() || !self.images.is_empty() {
            return;
        }
        push(&mut self.history, text);
        // Shell arguments can contain credentials. Keep them out of persistent recall.
        if let Some(path) = &self.history_file
            && !text.starts_with('!')
            && text.split_whitespace().next() != Some("/btw")
            && text.len() <= MAX_PROMPT
            && save(path, text).is_err()
        {
            self.notice = Some("Could not save prompt history".into());
        }
    }
    pub(super) fn search_key(&mut self, k: event::KeyEvent) {
        let ctrl = k.modifiers.contains(Mod::CONTROL);
        match k.code {
            Key::Esc => self.search = None,
            Key::Char('c') if ctrl => self.search = None,
            Key::Enter => {
                if let Some(i) = self.search.take().and_then(|s| s.found) {
                    self.checkpoint();
                    self.images.clear();
                    self.replace(self.history[i].clone());
                    self.dismissed = true;
                }
            }
            Key::Char('r') if ctrl => self.search_for("", -1),
            Key::Up => self.search_for("", -1),
            Key::Down => self.search_for("", 1),
            Key::Backspace => {
                self.search.as_mut().unwrap().query.pop();
                self.search_for("", 0);
            }
            Key::Char(c) if !ctrl && !c.is_control() => self.search_for(&c.to_string(), 0),
            _ => (),
        }
    }
    pub(super) fn search_for(&mut self, text: &str, step: i32) {
        let search = self.search.get_or_insert_default();
        search.query.push_str(text);
        let query = search.query.to_lowercase();
        let matches: Vec<_> = self
            .history
            .iter()
            .enumerate()
            .filter(|(_, s)| s.to_lowercase().contains(&query))
            .map(|(i, _)| i)
            .collect();
        let current = matches.iter().position(|&i| Some(i) == search.found);
        let count = matches.len();
        search.found = if count == 0 {
            None
        } else {
            let index = match (current, step) {
                (Some(i), -1) => (i + count - 1) % count,
                (Some(i), 1) => (i + 1) % count,
                _ => count - 1,
            };
            Some(matches[index])
        };
    }
}

impl Search {
    pub(super) fn result<'a>(&self, history: &'a [String]) -> &'a str {
        self.found.map_or("", |i| history[i].as_str())
    }
    pub(super) fn hint(&self) -> String {
        let hint = if self.found.is_none() {
            "no match"
        } else {
            "Ctrl+R older · Enter edit · Esc cancel"
        };
        format!("History: {} · {hint}", self.query.replace('\n', " "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn history_is_private_project_scoped_and_text_only() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("work");
        fs::create_dir_all(project.join(".git")).unwrap();
        let file = path(home.path(), &project);
        assert_eq!(file, path(home.path(), &project.join("src")));
        assert_ne!(file, path(home.path(), &home.path().join("other")));
        let mut editor = Editor::default();
        editor.insert("not saved");
        editor.submit();
        assert!(!file.exists());
        editor.history_file = Some(file.clone());
        editor.attach("secret".into());
        editor.submit();
        assert!(!file.exists());
        for prompt in [
            "!private",
            "/btw private",
            "first\nline",
            "first\nline",
            "second",
        ] {
            editor.insert(prompt);
            editor.submit();
        }
        assert_eq!(read(&file).unwrap(), ["first\nline", "second"]);
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o077, 0);
    }

    #[test]
    fn search_cycles_accepts_for_editing_or_preserves_draft() {
        let mut e = Editor::default();
        for text in ["older match", "unrelated", "New MATCH"] {
            e.insert(text);
            e.submit();
        }
        e.attach("red".into());
        e.edit_key('r');
        e.search_for("match", 0);
        assert_eq!(e.search.as_ref().unwrap().result(&e.history), "New MATCH");
        e.search_key(Key::Esc.into());
        assert_eq!(e.input, "[Image #1] ");
        e.search_for("match", 0);
        e.search_key(event::KeyEvent::new(Key::Char('r'), Mod::CONTROL));
        e.search_key(Key::Enter.into());
        assert_eq!(e.input, "older match");
        assert!(e.images.is_empty());
        e.undo();
        assert_eq!(e.images[0].as_str(), "red");
    }
}
