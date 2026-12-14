//! Transient activity and bounded tool history, independent of the agent transcript.
use super::{
    clean,
    editor::{MUTED, RULE, fit, paint, strong, wrap},
    markdown, theme,
};
use std::{collections::VecDeque, time::Instant};
use unicode_width::UnicodeWidthStr;

/// A small, terminal-only wordmark. No external fonts or startup subprocesses.
pub(super) fn logo(width: usize, height: usize) -> String {
    const VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));
    // Plain ASCII so it renders identically in every font.
    // A quill drawn in strokes, tip up and to the right.
    const MARK: [&str; 6] = [
        "      _.-/",
        "    .'/ //",
        "   / /.'/",
        "  |/.'/'",
        " .'-'",
        "/",
    ];
    const ROW: usize = 2;
    const NAME: &str = "F E A T H E R";
    let mark_width = MARK.iter().map(|m| m.width()).max().unwrap_or(0);
    let label_width = NAME.len() + 3 + VERSION.len();
    let label = format!("{}   {}", paint("1;38;5;255", NAME), paint(MUTED, VERSION));
    if height < 14 || width < mark_width + 3 + label_width {
        return if width > label_width {
            format!(" {label}")
        } else {
            paint(theme::accent(), fit(&format!(" Feather  {VERSION}"), width))
        };
    }
    let mut lines = MARK.map(|mark| paint(theme::accent(), mark));
    // Start the label past the mark's widest row so the tip never overlaps it.
    lines[ROW].push_str(&" ".repeat(mark_width + 3 - MARK[ROW].width()));
    lines[ROW].push_str(&label);
    lines.join("\n")
}

// All command IDs are validated ASCII. Wrap between names, never omit a command.
pub(super) fn inventory(
    label: &str,
    names: impl IntoIterator<Item = impl AsRef<str>>,
    width: usize,
) -> String {
    let mut line = String::new();
    let mut used = 0;
    for id in names {
        let name = id.as_ref();
        if used == 0 {
            line = paint(theme::accent(), &format!("{label:<8}"));
            used = 8;
        } else if used + 2 + name.len() > width {
            line.push_str("\n        ");
            used = 8;
        } else {
            line.push_str("  ");
            used += 2;
        }
        line.push_str(name);
        used += name.len();
    }
    line
}

// Include the gutter in the width budget so wrapped lines stay on the rail.
pub(super) const GUTTER: usize = 5;
fn inner(width: usize) -> usize {
    width.saturating_sub(GUTTER).max(3)
}
fn connect_card(lines: Vec<String>) -> Vec<String> {
    // Row includes one cell of background padding; align its text with the reply.
    attach(lines, " ├─ ", " │  ")
}
fn connect(lines: Vec<String>) -> Vec<String> {
    attach(lines, " ├─  ", " │   ")
}
fn attach(mut lines: Vec<String>, first: &str, rest: &str) -> Vec<String> {
    let mut branch = true;
    for line in &mut lines {
        let prefix = if branch && !line.trim().is_empty() {
            branch = false;
            first
        } else {
            rest
        };
        line.insert_str(0, &paint(RULE, prefix));
    }
    lines
}

fn history_block(mut lines: Vec<String>) -> String {
    lines.push(paint(RULE, " │"));
    lines.join("\n")
}

pub(super) fn block(text: &str, width: usize) -> String {
    reply(markdown::styled_lines(text, inner(width)))
}

pub(super) fn reply(rows: Vec<String>) -> String {
    history_block(connect(rows))
}

pub(super) fn uses(n: usize) -> String {
    if n == 1 {
        "1 tool use".into()
    } else {
        format!("{n} tool uses")
    }
}

pub(super) fn duration(ms: u64) -> String {
    let secs = ms / 1000;
    match secs {
        0 => format!("{:.1}s", ms as f64 / 1000.),
        1..60 => format!("{secs}s"),
        60..3600 => format!("{}m {}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3600, secs / 60 % 60),
    }
}

pub(super) fn completion(status: &str, ms: u64) -> String {
    let (mark, style, label) = match status {
        "done" => ("✓", "38;5;78", "Worked for"),
        "complete" => ("✓", "38;5;78", "Goal complete ·"),
        "blocked" => ("!", "38;5;221", "Goal blocked ·"),
        "paused" => ("‖", "38;5;221", "Goal paused ·"),
        "cancelled" => ("⊘", "38;5;221", "Turn cancelled after"),
        _ => ("✗", "38;5;210", "Failed after"),
    };
    format!(
        "{}  {} {}",
        paint(RULE, " ╰─"),
        paint(style, mark),
        paint(MUTED, &format!("{label} {}", duration(ms)))
    )
}

const PREVIEW: usize = 5;
const MAX_RECENT: usize = 16;
const MAX_ROWS: usize = 4096;

#[derive(Clone)]
pub(super) struct Tool {
    pub key: (u64, String),
    pub title: String,
    pub body: String,
    pub failed: bool,
    pub elapsed_ms: u64,
}

fn row(s: &str, width: usize, style: &str, background: &str) -> String {
    let s = fit(s, width.saturating_sub(2));
    let padding = width.saturating_sub(s.width() + 1);
    paint(
        &format!("{style};48;2;{background}"),
        &format!(" {s}{}", " ".repeat(padding)),
    )
}

pub(super) fn user(input: &str, width: usize) -> String {
    let text = clean(input).replace('\t', "    ");
    let (lines, _, _) = wrap(&text, text.len(), width.saturating_sub(4).max(2));
    let rows = lines
        .into_iter()
        .enumerate()
        .map(|(i, line)| {
            let marker = if i == 0 { "›" } else { " " };
            let pad = width.saturating_sub(3 + line.width());
            format!(
                "{}{}",
                paint(
                    &format!("1;{};48;5;235", theme::accent()),
                    &format!(" {marker} ")
                ),
                paint("1;38;5;189;48;5;235", &format!("{line}{}", " ".repeat(pad)))
            )
        })
        .collect();
    history_block(rows)
}

impl Tool {
    pub(super) fn card(&self, width: usize, full: bool) -> Vec<String> {
        let bg = if self.failed { "61;40;48" } else { "46;46;49" };
        let mut lines = vec![row("", width, MUTED, bg)];
        let title = self.title.replace('\t', "    ");
        let cols = width.saturating_sub(2).max(2);
        let (heading, _, _) = wrap(&title, title.len(), cols);
        let body = self.body.trim_end().replace('\t', "    ");
        let (output, _, _) = wrap(&body, body.len(), cols);
        let (hidden, title_rows) = if full {
            (0, heading.len().min(128))
        } else {
            (output.len().saturating_sub(PREVIEW), heading.len().min(2))
        };
        let strong = strong();
        for s in &heading[..title_rows] {
            lines.push(row(s, width, &strong, bg));
        }
        if hidden > 0 || heading.len() > title_rows {
            let hint = if hidden > 0 {
                format!("… ({hidden} earlier lines, Ctrl+O to expand)")
            } else {
                "… (Ctrl+O to expand)".to_owned()
            };
            lines.push(row(&hint, width, MUTED, bg));
        }
        if !body.is_empty() {
            let from = hidden.max(output.len().saturating_sub(MAX_ROWS));
            lines.extend(output[from..].iter().map(|s| row(s, width, "38;5;189", bg)));
        }
        let result = if self.failed { "Failed · " } else { "" };
        lines.push(row("", width, MUTED, bg));
        lines.push(row(
            &format!("{result}Took {:.1}s", self.elapsed_ms as f64 / 1000.),
            width,
            if self.failed { "38;5;210" } else { MUTED },
            bg,
        ));
        lines.push(row("", width, MUTED, bg));
        lines
    }
}

/// The collapsed card committed to history after a tool finishes.
pub(super) fn compact(tool: &Tool, width: usize) -> String {
    let mut lines = tool.card(inner(width) + 1, false);
    lines.remove(0);
    history_block(connect_card(lines))
}

#[derive(Default)]
pub(super) struct Details {
    cards: VecDeque<Tool>,
    offset: Option<usize>,
    cache: Vec<String>,
    width: usize,
}
impl Details {
    pub fn push(&mut self, tool: Tool) {
        let size = |c: &Tool| c.title.len() + c.body.len();
        let mut bytes = self.cards.iter().map(size).sum::<usize>() + size(&tool);
        while !self.cards.is_empty() && (self.cards.len() >= MAX_RECENT || bytes > 1024 * 1024) {
            bytes -= self.cards.pop_front().as_ref().map_or(0, size);
        }
        self.cards.push_back(tool);
        self.width = 0;
    }
    pub fn invalidate(&mut self) {
        self.width = 0;
    }
    pub fn toggle(&mut self) -> bool {
        if self.cards.is_empty() {
            return false;
        }
        if self.offset.take().is_none() {
            self.offset = Some(0);
        } else {
            self.cache.clear();
        }
        true
    }
    pub fn page(&mut self, up: bool) -> bool {
        let Some(n) = &mut self.offset else {
            return false;
        };
        *n = if up {
            n.saturating_add(5)
        } else {
            n.saturating_sub(5)
        };
        true
    }
    pub fn preview(&mut self, width: usize, n: usize) -> Option<Vec<String>> {
        let offset = self.offset.as_mut()?;
        if self.width != width || self.cache.is_empty() {
            self.cache.clear();
            for card in self.cards.iter().rev() {
                // Bound the expanded view even when a command printed millions of newlines.
                let mut lines = card.card(width, true);
                lines.reverse();
                self.cache
                    .extend(lines.into_iter().take(MAX_ROWS - self.cache.len()));
                if self.cache.len() >= MAX_ROWS {
                    break;
                }
            }
            self.cache.reverse();
            self.width = width;
        }
        let rows = n.saturating_sub(1);
        *offset = (*offset).min(self.cache.len().saturating_sub(rows));
        let end = self.cache.len() - *offset;
        let mut visible = self.cache[end.saturating_sub(rows)..end].to_vec();
        visible.push(paint(
            MUTED,
            fit("  Ctrl+O collapse · PgUp / PgDn scroll tool output", width),
        ));
        Some(visible)
    }
}

pub(super) struct Live {
    pub started: Instant,
    pub active: Vec<((u64, String), String)>,
    pub agents: usize,
    /// The main agent has replied and only waits for its background agents.
    pub waiting: bool,
    pub rows: Vec<String>,
    pub stream: markdown::Stream,
}
impl Live {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            active: Vec::new(),
            agents: 0,
            waiting: false,
            rows: Vec::new(),
            stream: markdown::Stream::default(),
        }
    }
    pub fn preview(&mut self, width: usize, n: usize) -> Vec<String> {
        if n == 0 {
            return vec![];
        }
        // A streaming reply keeps the status line under it, so the screen never looks stuck.
        let mut lines = if self.stream.is_empty() {
            let mut rows = self.rows.clone();
            rows.truncate(n.saturating_sub(2));
            rows
        } else {
            connect(self.stream.preview(inner(width), n - 1))
        };
        let state = if self.waiting {
            match self.agents {
                0 => "Waiting for agents".to_owned(),
                1 => "Waiting for 1 agent".to_owned(),
                n => format!("Waiting for {n} agents"),
            }
        } else if let Some((_, title)) = self.active.last() {
            if n > 1 && self.stream.is_empty() {
                lines.extend(connect_card(vec![row(
                    &title
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .replace('\t', "    "),
                    inner(width) + 1,
                    &strong(),
                    "46;46;49",
                )]));
            }
            "Running".to_owned()
        } else {
            // The input has already committed the rail spacer. The placeholder
            // occupies the same row and text column as the first response.
            "Thinking".to_owned()
        };
        let t = self.started.elapsed();
        let color = if (t.as_millis() / 500).is_multiple_of(2) {
            theme::accent()
        } else {
            MUTED
        };
        let elapsed = if t.as_secs() < 60 {
            format!("{}s", t.as_secs())
        } else {
            duration(t.as_secs() * 1000)
        };
        let agents = match self.agents {
            0 => String::new(),
            1 => " · ctrl+t view agent".into(),
            n => format!(" · {n} agents · ctrl+t view"),
        };
        let msg = format!("{state}…   {elapsed} · esc to interrupt{agents}");
        lines.push(format!(
            " {}   {}",
            paint(color, "●"),
            paint(MUTED, fit(&msg, width.saturating_sub(5)))
        ));
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn logo_and_input_fit_their_rows() {
        assert_eq!(logo(80, 24).lines().count(), 6);
        let label = concat!("F E A T H E R   v", env!("CARGO_PKG_VERSION"));
        assert_eq!(
            logo(80, 24).lines().nth(2).unwrap(),
            format!("   / /.'/    {label}")
        );
        assert_eq!(
            logo(22, 24),
            concat!(" Feather  v", env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(logo(110, 9), format!(" {label}"));
        assert!(logo(48, 24).lines().all(|l| l.width() <= 48));
        assert_eq!(user("hi", 20), format!("{:<20}\n │", " › hi"));
    }
    #[test]
    fn thinking_and_first_text_share_a_row_and_column() {
        let mut live = Live::new();
        let idle = live.preview(80, 10);
        live.stream.push("Hello");
        let writing = live.preview(80, 10);
        assert_eq!(idle.len(), 1);
        // The reply takes the status row's place and the status moves below it.
        assert_eq!(writing.len(), 2);
        assert!(writing[1].contains("Thinking"));
        assert_eq!(
            idle[0].split_once("Thinking").unwrap().0.width(),
            writing[0].split_once("Hello").unwrap().0.width()
        );
    }
    #[test]
    fn trace_wraps_content_inside_the_gutter() {
        assert_eq!(
            block("abc界d\n\nnext", 10),
            " ├─  abc界\n │   d\n │   \n │   next\n │"
        );
    }
    #[test]
    fn successful_turn_has_a_compact_tail() {
        assert_eq!(completion("done", 253_263), " ╰─  ✓ Worked for 4m 13s");
        assert_eq!(duration(479), "0.5s");
        assert_eq!(duration(4_321_000), "1h 12m");
        assert!(!completion("cancelled", 587).contains('✓'));
    }
}
