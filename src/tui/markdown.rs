//! Render model text, never raw terminal escapes or executable links.
use super::{clean, editor::paint, theme};
use pulldown_cmark::{CowStr, Event::*, Options, Parser, Tag, TagEnd};
use std::fmt::Write as _;

mod table;

pub(super) fn render(input: &str, width: usize) -> String {
    let mut r = Renderer {
        width,
        ..Renderer::default()
    };
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    for ev in Parser::new_ext(input, opts) {
        let text = match ev {
            Start(tag) => r.start(tag),
            End(tag) => r.end(tag),
            TaskListMarker(done) => Some(if done { "☑ " } else { "☐ " }.to_string()),
            Code(s) => Some(paint(theme::accent(), &s)),
            Text(s) if r.code => Some(
                s.lines()
                    .map(|line| format!("    {}", paint(theme::accent(), line)))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Text(s) | Html(s) | InlineHtml(s) => Some(if r.styles.is_empty() {
                s.into_string()
            } else {
                paint(&r.styles.join(";"), &s)
            }),
            HardBreak | SoftBreak => {
                r.newline = 1;
                None
            }
            Rule => Some(paint("2", "──────────────")),
            _ => None,
        };
        if let Some(text) = text {
            r.emit(&text);
        }
    }
    clean_rendered(&r.out)
}

#[derive(Default)]
struct Renderer<'a> {
    width: usize,
    out: String,
    table: Option<table::Table>,
    styles: Vec<String>,
    lists: Vec<Option<u64>>,
    links: Vec<CowStr<'a>>,
    quote: usize,
    code: bool,
    /// Line breaks owed before the next text.
    newline: usize,
}

impl<'a> Renderer<'a> {
    /// Blank line between top-level blocks, single break inside lists.
    fn block_gap(&self) -> usize {
        if self.lists.is_empty() { 2 } else { 1 }
    }
    fn start(&mut self, tag: Tag<'a>) -> Option<String> {
        match tag {
            Tag::Table(align) => {
                self.table = Some(table::Table::new(align, std::mem::take(&mut self.out)));
                self.newline = 0;
            }
            Tag::TableHead | Tag::TableRow => self.table.as_mut().unwrap().rows.push(Vec::new()),
            Tag::Heading { .. } => self.styles.push(super::editor::strong()),
            Tag::Strong => self.styles.push("1".into()),
            Tag::Emphasis => self.styles.push("3".into()),
            Tag::Strikethrough => self.styles.push("9".into()),
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.links.push(dest_url);
                self.styles.push(format!("4;{}", theme::accent()));
            }
            Tag::BlockQuote(_) => self.quote += 1,
            Tag::List(start) => {
                self.newline = self.newline.max(self.block_gap());
                self.lists.push(start);
            }
            Tag::Item => {
                let indent = "  ".repeat(self.lists.len().saturating_sub(1));
                let symbol = if let Some(Some(n)) = self.lists.last_mut() {
                    let label = format!("{n}.");
                    *n = n.saturating_add(1);
                    label
                } else {
                    "•".into()
                };
                return Some(format!("{indent}{} ", paint(theme::accent(), &symbol)));
            }
            Tag::CodeBlock(_) => {
                self.code = true;
                self.newline = self.newline.max(1);
            }
            _ => {}
        }
        None
    }
    fn end(&mut self, tag: TagEnd) -> Option<String> {
        match tag {
            TagEnd::TableCell => {
                let cell = clean_rendered(&self.out);
                self.table
                    .as_mut()
                    .unwrap()
                    .rows
                    .last_mut()
                    .unwrap()
                    .push(cell);
                self.out.clear();
            }
            TagEnd::Table => {
                let mut t = self.table.take().unwrap();
                self.out = std::mem::take(&mut t.before);
                self.newline = 2;
                if !self.out.is_empty() {
                    self.out.push_str("\n\n");
                }
                self.out.push_str(&t.draw(self.width));
            }
            TagEnd::Link | TagEnd::Image => {
                self.styles.pop();
                let url = self.links.pop()?;
                if url.is_empty() || self.out.ends_with(url.as_ref()) {
                    return None;
                }
                return Some(paint("2", &format!(" ({url})")));
            }
            TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Heading(_) => {
                self.styles.pop();
                self.newline = 1;
            }
            TagEnd::BlockQuote(_) => {
                self.quote = self.quote.saturating_sub(1);
                self.newline = 2;
            }
            TagEnd::List(_) => {
                self.lists.pop();
                self.newline = self.block_gap();
            }
            TagEnd::Paragraph => self.newline = self.block_gap(),
            TagEnd::CodeBlock => {
                self.code = false;
                self.newline = self.block_gap();
            }
            TagEnd::Item => self.newline = 1,
            _ => {}
        }
        None
    }
    fn emit(&mut self, text: &str) {
        if !self.out.is_empty() {
            self.out.push_str(&"\n".repeat(self.newline));
        }
        if (self.newline != 0 || self.out.is_empty()) && self.quote > 0 && self.table.is_none() {
            self.out.push_str(&"│ ".repeat(self.quote));
        }
        self.newline = 0;
        self.out.push_str(text);
    }
}

fn clean_rendered(text: &str) -> String {
    // Input is cleaned before rendering. Character entities can decode to controls,
    // so only let our own SGR styles through.
    let mut out = String::new();
    for (i, s) in text.split('\x1b').enumerate() {
        if i != 0
            && super::color_enabled()
            && let Some((attrs, _)) = s.strip_prefix('[').and_then(|s| s.split_once('m'))
            && attrs.len() < 32
            && attrs.chars().all(|c| c.is_ascii_digit() || c == ';')
        {
            out.push('\x1b');
        }
        out.push_str(&clean(s));
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn wraps_words_with_hanging_indent_and_spaces_blocks() {
        let text = super::render("Intro:\n\n- **One:** alpha beta gamma delta\n\nAfter.", 20);
        let rows: Vec<_> = super::styled_lines(&text, 20)
            .iter()
            .map(|r| crate::tui::clean(&r.replace("\x1b[1m", "").replace("\x1b[0m", "")))
            .collect();
        assert!(
            rows.iter()
                .all(|r| !r.ends_with(' ') || r.trim().is_empty()),
            "{rows:?}"
        );
        assert!(rows.contains(&"  gamma delta".to_string()), "{rows:?}");
        assert_eq!(rows[1], "", "{rows:?}");
        assert_eq!(rows[rows.len() - 2], "", "{rows:?}");
    }
    #[test]
    fn renders_code_lists_and_headings() {
        let text = super::render(
            "## Title\n\n- **item**\n\n```py\nprint('**literal**')\n```\n",
            80,
        );
        assert!(
            text.contains("Title")
                && text.contains("• item")
                && text.contains("    print('**literal**')"),
            "{text:?}"
        );
        assert!(!text.contains("##") && !text.contains("```"));
    }
}

/// Reparse only changed text. Complete Markdown is committed once, after streaming.
#[derive(Default)]
pub(super) struct Stream {
    source: String,
    diagrams: super::diagrams::Preview,
    rows: Vec<String>,
    width: usize,
}
impl Stream {
    pub fn push(&mut self, s: &str) {
        self.source.push_str(s);
        self.width = 0;
    }
    pub fn is_empty(&self) -> bool {
        self.source.is_empty()
    }
    /// End the stream and hand back its Markdown source.
    pub fn take(&mut self) -> String {
        std::mem::take(self).source
    }
    pub fn preview(&mut self, width: usize, n: usize) -> Vec<String> {
        if self.width != width {
            // Bound the live pass for long answers. Render the entire response once on commit.
            let start = self
                .source
                .ceil_char_boundary(self.source.len().saturating_sub(32 * 1024));
            self.rows = self.diagrams.rows(&self.source[start..], width);
            self.width = width;
        }
        self.rows[self.rows.len().saturating_sub(n)..].to_vec()
    }
}

// Rendered ANSI colors have no cell width. Reset and reapply them across wraps
// so even a clipped first row is styled and never colors the composer below it.
// Wrap at word boundaries and hang continuation rows under list and quote text.
enum Piece<'a> {
    Style(&'a str),
    Text(&'a str, usize),
}

/// Split text into SGR styles and graphemes with their cell widths.
fn pieces(text: &str) -> Vec<Piece<'_>> {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    let mut pieces = vec![];
    for (i, piece) in text.split('\x1b').enumerate() {
        let mut part = piece;
        if i > 0
            && let Some((code, s)) = piece.split_once('m')
        {
            part = s;
            pieces.push(Piece::Style(code));
        }
        pieces.extend(part.graphemes(true).map(|g| Piece::Text(g, g.width())));
    }
    pieces
}

/// A run of all-space or all-non-space graphemes, with any styles inside it.
struct Word<'p, 'a> {
    pieces: &'p [Piece<'a>],
    cells: usize,
    visible: bool,
}

fn words<'p, 'a>(logical: &'p [Piece<'a>]) -> Vec<Word<'p, 'a>> {
    let word = |pieces: &'p [Piece<'a>]| Word {
        pieces,
        cells: pieces
            .iter()
            .map(|p| if let Piece::Text(_, n) = p { *n } else { 0 })
            .sum(),
        visible: pieces
            .iter()
            .any(|p| matches!(p, Piece::Text(g, _) if *g != " ")),
    };
    let mut words = vec![];
    let mut start = 0;
    for (j, p) in logical.iter().enumerate() {
        if let Piece::Text(g, _) = p {
            let space = *g == " ";
            let prev = logical[start..j].iter().rev().find_map(|p| match p {
                Piece::Text(g, _) => Some(*g == " "),
                _ => None,
            });
            if prev.is_some_and(|s| s != space) {
                words.push(word(&logical[start..j]));
                start = j;
            }
        }
    }
    words.push(word(&logical[start..]));
    words
}

// Rendered ANSI colors have no cell width. Reset and reapply them across wraps
// so even a clipped first row is styled and never colors the composer below it.
// Wrap at word boundaries and hang continuation rows under list and quote text.
pub(super) fn styled_lines(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let text = text.replace('\t', "    ");
    let pieces = pieces(&text);
    let mut rows = Vec::new();
    let mut style = "";
    for logical in pieces.split(|p| matches!(p, Piece::Text("\n", _))) {
        wrap_line(logical, width, &mut style, &mut rows);
    }
    while rows.last().is_some_and(|l| l.is_empty()) {
        rows.pop();
    }
    rows
}

/// Wrap one logical line into `rows`, carrying the active `style` across lines.
fn wrap_line<'a>(logical: &[Piece<'a>], width: usize, style: &mut &'a str, rows: &mut Vec<String>) {
    let plain: String = logical
        .iter()
        .filter_map(|p| match p {
            Piece::Text(g, _) => Some(*g),
            Piece::Style(_) => None,
        })
        .collect();
    let indent = Some(hanging_indent(&plain))
        .filter(|&n| n * 2 <= width)
        .unwrap_or(0);
    let mut line = String::new();
    if !style.is_empty() {
        let _ = write!(line, "\x1b{style}m");
    }
    let mut col = 0;
    let break_line = |line: &mut String, col: &mut usize, style: &str, rows: &mut Vec<String>| {
        line.truncate(line.trim_end_matches(' ').len());
        if !style.is_empty() {
            line.push_str("\x1b[0m");
        }
        rows.push(std::mem::take(line));
        line.push_str(&" ".repeat(indent));
        if !style.is_empty() {
            let _ = write!(line, "\x1b{style}m");
        }
        *col = indent;
    };
    for word in words(logical) {
        let wraps = col + word.cells > width && col > indent;
        if wraps {
            break_line(&mut line, &mut col, style, rows);
        }
        for p in word.pieces {
            match p {
                Piece::Style(code) => {
                    *style = if *code == "[0" { "" } else { code };
                    line.push('\x1b');
                    line.push_str(code);
                    line.push('m');
                }
                Piece::Text(" ", _) if wraps && !word.visible => {}
                Piece::Text(g, n) => {
                    if col + n > width && col > 0 {
                        break_line(&mut line, &mut col, style, rows);
                    }
                    line.push_str(g);
                    col += n;
                }
            }
        }
    }
    if !style.is_empty() && !line.is_empty() {
        line.push_str("\x1b[0m");
    }
    rows.push(line);
}

/// Width of a row's leading space, quote bars and list marker.
fn hanging_indent(line: &str) -> usize {
    let mut rest = line;
    loop {
        let trimmed = rest.trim_start_matches(' ');
        if let Some(r) = trimmed.strip_prefix("│ ") {
            rest = r;
        } else {
            rest = trimmed;
            break;
        }
    }
    for marker in ["• ", "☐ ", "☑ "] {
        rest = rest.strip_prefix(marker).unwrap_or(rest);
    }
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if digits > 0 && rest[digits..].starts_with(". ") {
        rest = &rest[digits + 2..];
    }
    unicode_width::UnicodeWidthStr::width(&line[..line.len() - rest.len()])
}
