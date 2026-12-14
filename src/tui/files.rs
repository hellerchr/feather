//! `@path` mentions: list project files for completion, inline them on submit.
use std::{collections::HashSet, fs::File, io::Read, path::Path, process::Command};

const MAX_FILES: usize = 20_000;
const MAX_SHOWN: usize = 50;
const MAX_BYTES: usize = 64 * 1024;

/// Tracked and untracked-but-not-ignored files, else a shallow-ish directory walk.
fn list() -> Vec<String> {
    let git = Command::new("git")
        .args(["ls-files", "--cached", "--others", "--exclude-standard"])
        .output();
    if let Ok(out) = git
        && out.status.success()
    {
        return String::from_utf8_lossy(&out.stdout)
            .lines()
            .take(MAX_FILES)
            .map(str::to_owned)
            .collect();
    }
    let mut files = vec![];
    walk(Path::new("."), 0, &mut files);
    files
}
fn walk(dir: &Path, depth: usize, files: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if files.len() >= MAX_FILES {
            return;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || matches!(name.as_str(), "target" | "node_modules") {
            continue;
        }
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() && depth < 8 {
            walk(&path, depth + 1, files);
        } else if kind.is_file() {
            let p = path.to_string_lossy();
            files.push(p.strip_prefix("./").unwrap_or(&p).to_owned());
        }
    }
}

/// Keep the original spelling for insertion and normalize once, not on every redraw.
pub(super) struct Index(Vec<(String, String)>);

impl Index {
    pub fn load() -> Self {
        Self::new(list())
    }

    fn new(mut paths: Vec<String>) -> Self {
        // Tie-break once, before ranking queries: shortest path, then alphabetical.
        paths.sort_unstable_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
        paths.dedup();
        Self(
            paths
                .into_iter()
                .map(|path| {
                    let lower = path.to_lowercase();
                    (path, lower)
                })
                .collect(),
        )
    }

    pub fn rank(&self, query: &str) -> Vec<&str> {
        let q = query.to_lowercase();
        // Each score is already in tie-break order. No need to sort all hits.
        let mut hits = [const { Vec::new() }; 4];
        for (path, lower) in &self.0 {
            if let Some(score) = score(lower, &q)
                && hits[score].len() < MAX_SHOWN
            {
                hits[score].push(path.as_str());
                if hits[0].len() == MAX_SHOWN {
                    break;
                }
            }
        }
        hits.into_iter().flatten().take(MAX_SHOWN).collect()
    }
}

fn score(lower: &str, q: &str) -> Option<usize> {
    let name = lower.rsplit('/').next().unwrap_or(lower);
    if name.starts_with(q) {
        return Some(0);
    }
    if lower.starts_with(q) || name.contains(q) {
        return Some(1);
    }
    if lower.contains(q) {
        return Some(2);
    }
    let mut chars = lower.chars();
    q.chars().all(|c| chars.any(|f| f == c)).then_some(3)
}

/// Append the contents of each `@file` the text mentions, once each.
pub(super) fn expand(text: &str, cwd: &Path) -> String {
    let mut out = text.to_owned();
    let mut seen = HashSet::new();
    for word in text.split_whitespace() {
        let Some(name) = word.strip_prefix('@') else {
            continue;
        };
        let name = name.trim_end_matches([',', '.', ';', ':', ')', '?', '!']);
        if name.is_empty() || !seen.insert(name) {
            continue;
        }
        let path = cwd.join(name);
        let Ok(meta) = path.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let mut bytes = vec![];
        if meta.len() <= MAX_BYTES as u64
            && File::open(&path)
                .and_then(|f| f.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes))
                .is_err()
        {
            continue;
        }
        let size = meta.len().max(bytes.len() as u64);
        let block = match std::str::from_utf8(&bytes) {
            _ if size > MAX_BYTES as u64 => format!(
                "<file path=\"{name}\">\n(not inlined: {size} bytes; read it with a tool if needed)\n</file>"
            ),
            Ok(s) => format!("<file path=\"{name}\">\n{s}\n</file>"),
            Err(_) => format!("<file path=\"{name}\">\n(binary file, not inlined)\n</file>"),
        };
        out.push_str("\n\n");
        out.push_str(&block);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ranks_names_before_fuzzy_hits() {
        let files: Vec<String> = [
            "src/tui/editor.rs",
            "src/main.rs",
            "README.md",
            "docs/edit.md",
        ]
        .map(String::from)
        .into();
        let files = Index::new(files);
        assert_eq!(files.rank("edit"), ["docs/edit.md", "src/tui/editor.rs"]);
        assert_eq!(files.rank("smr"), ["src/main.rs"]);
        assert_eq!(files.rank("").len(), 4);
    }
    #[test]
    fn broad_search_preserves_spelling_and_prefers_late_filename_hits() {
        let mut paths: Vec<_> = (0..100).map(|i| format!("a/{i:02}")).collect();
        paths.reverse();
        paths.push("a/00".into());
        paths.push("longer/Alpha".into());
        let files = Index::new(paths);
        let hits = files.rank("A");
        assert_eq!(hits.len(), MAX_SHOWN);
        assert_eq!(hits[0], "longer/Alpha");
        assert_eq!(hits[49], "a/48");
        assert_eq!(files.rank("")[49], "a/49");
    }
    #[test]
    fn skips_oversized_files() {
        let dir = tempfile::tempdir().unwrap();
        File::create(dir.path().join("big"))
            .unwrap()
            .set_len(10_000_000)
            .unwrap();
        let out = expand("@big", dir.path());
        assert!(out.contains("not inlined: 10000000 bytes"));
    }
    #[test]
    fn expands_existing_files_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello").unwrap();
        let out = expand("see @a.txt, and @a.txt and @missing.rs", dir.path());
        assert_eq!(
            out.matches("<file path=\"a.txt\">\nhello\n</file>").count(),
            1
        );
        assert!(!out.contains("missing.rs\">"));
        assert_eq!(expand("no mentions", dir.path()), "no mentions");
    }
}
