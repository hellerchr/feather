//! Render model text. Only Feather may emit terminal escapes.
use super::{clean, editor::paint, theme};
use pulldown_cmark::{CowStr, Event::*, Options, Parser, Tag, TagEnd};
use std::fmt::Write as _;

mod table;

pub(super) fn render(input: &str, width: usize) -> String {
    render_with_links(input, width, super::color_enabled())
}

fn render_with_links(input: &str, width: usize, hyperlinks: bool) -> String {
    let mut r = Renderer {
        width,
        hyperlinks,
        ..Renderer::default()
    };
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    for ev in Parser::new_ext(input, opts) {
        let text = match ev {
            Start(tag) => r.start(tag),
            End(tag) => r.end(tag),
            TaskListMarker(done) => Some(if done { "☑ " } else { "☐ " }.to_string()),
            Code(s) => Some(paint(theme::accent(), &clean(&s))),
            Text(s) if r.code => Some(
                clean(&s)
                    .lines()
                    .map(|line| format!("    {}", paint(theme::accent(), line)))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Text(s) | Html(s) | InlineHtml(s) => Some(if r.styles.is_empty() {
                clean(&s)
            } else {
                paint(&r.styles.join(";"), &clean(&s))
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
    r.out
}

#[derive(Default)]
struct Renderer<'a> {
    width: usize,
    out: String,
    table: Option<table::Table>,
    styles: Vec<String>,
    lists: Vec<Option<u64>>,
    hyperlinks: bool,
    links: Vec<(CowStr<'a>, bool)>,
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
        let is_link = matches!(tag, Tag::Link { .. });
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
                let active = self.hyperlinks && is_link && web_url(&dest_url);
                self.links.push((dest_url, active));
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
                let cell = std::mem::take(&mut self.out);
                self.table
                    .as_mut()
                    .unwrap()
                    .rows
                    .last_mut()
                    .unwrap()
                    .push(cell);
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
                let (url, active) = self.links.pop()?;
                if active || url.is_empty() || self.out.ends_with(url.as_ref()) {
                    return None;
                }
                return Some(paint("2", &format!(" ({})", clean(&url))));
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
        if let Some((url, true)) = self.links.last() {
            let _ = write!(self.out, "{LINK}{url}\x07{text}{CLOSE}");
        } else {
            self.out.push_str(text);
        }
    }
}

const LINK: &str = "\x1b]8;;";
const CLOSE: &str = "\x1b]8;;\x07";

// Check the original spelling, including fragments, before embedding it in OSC 8.
pub(super) fn web_url(url: &str) -> bool {
    url.len() <= 4096
        && url.bytes().all(|b| b.is_ascii_graphic() && b != b'\\')
        && url.parse::<ureq::http::Uri>().is_ok_and(|uri| {
            matches!(uri.scheme_str(), Some("http" | "https"))
                && uri.host().is_some_and(|host| !host.is_empty())
                && uri.authority().is_some_and(|a| !a.as_str().contains('@'))
        })
}

#[cfg(test)]
mod tests {
    use super::{CLOSE, LINK, cells, link_at, render_with_links, styled_lines, web_url};

    #[test]
    fn links_wrap_by_label_and_close_on_each_row() {
        let url = "https://example.com/a?x=3&y=4#part";
        let text = render_with_links(&format!("[界abcde]({url})!"), 4, true);
        let rows = styled_lines(&text, 4);
        assert_eq!(rows.len(), 2, "{rows:?}");
        for row in &rows {
            assert_eq!(cells(row), 4);
            assert_eq!(link_at(row, 1).as_deref(), Some(url));
            assert_eq!(row.matches(CLOSE).count(), 1);
        }
        assert_eq!(link_at(&rows[1], 3), None);
        let t = render_with_links(
            "| Name | Qty |\n|---|---|\n| [abc](https://example.com) | 2 |",
            30,
            true,
        );
        assert!(
            t.lines()
                .all(|row| cells(row) == cells(t.lines().next().unwrap()))
        );
        assert_eq!(
            link_at(t.lines().nth(3).unwrap(), 2).as_deref(),
            Some("https://example.com")
        );
    }

    #[test]
    fn restricts_terminal_links_to_web_urls_and_sanitizes_entities() {
        for url in [
            "file:///tmp/x",
            "javascript:alert",
            "https://a@b",
            "https://",
            "https://a/\x07",
            "https://a/\x1b]52;;",
            "https://a/\u{9c}",
        ] {
            assert!(!web_url(url), "{url:?}");
        }
        let t = render_with_links(
            "[x](file:///tmp/x) &#27;]8;;https://bad&#7; `\x1b[2J`",
            80,
            true,
        );
        assert!(!t.contains(LINK) && !t.contains('\x07') && !t.contains("\x1b[2J"));
        assert_eq!(
            render_with_links("[web](https://example.com)", 80, false),
            "web (https://example.com)"
        );
    }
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
    Link(&'a str),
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
            && let Some((url, s)) = piece
                .strip_prefix("]8;;")
                .and_then(|s| s.split_once('\x07'))
        {
            part = s;
            pieces.push(Piece::Link(url));
        } else if i > 0
            && let Some((code, s)) = piece.split_once('m')
        {
            part = s;
            pieces.push(Piece::Style(code));
        }
        pieces.extend(part.graphemes(true).map(|g| Piece::Text(g, g.width())));
    }
    pieces
}

pub(super) fn cells(text: &str) -> usize {
    pieces(text)
        .iter()
        .map(|p| if let Piece::Text(_, n) = p { *n } else { 0 })
        .sum()
}

pub(super) fn link_at(text: &str, col: usize) -> Option<String> {
    let mut link = "";
    let mut x = 0;
    for p in pieces(text) {
        match p {
            Piece::Link(url) => link = url,
            Piece::Text(_, n) => {
                x += n;
                if x > col {
                    return web_url(link).then(|| link.to_owned());
                }
            }
            Piece::Style(_) => (),
        }
    }
    None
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
    let mut link = "";
    for logical in pieces.split(|p| matches!(p, Piece::Text("\n", _))) {
        wrap_line(logical, width, &mut style, &mut link, &mut rows);
    }
    while rows.last().is_some_and(|l| l.is_empty()) {
        rows.pop();
    }
    rows
}

/// Wrap one logical line into `rows`, carrying the active `style` across lines.
fn wrap_line<'a>(
    logical: &[Piece<'a>],
    width: usize,
    style: &mut &'a str,
    link: &mut &'a str,
    rows: &mut Vec<String>,
) {
    let plain: String = logical
        .iter()
        .filter_map(|p| match p {
            Piece::Text(g, _) => Some(*g),
            Piece::Style(_) | Piece::Link(_) => None,
        })
        .collect();
    let indent = Some(hanging_indent(&plain))
        .filter(|&n| n * 2 <= width)
        .unwrap_or(0);
    let mut line = String::new();
    if !style.is_empty() {
        let _ = write!(line, "\x1b{style}m");
    }
    if !link.is_empty() {
        let _ = write!(line, "{LINK}{link}\x07");
    }
    let mut col = 0;
    let break_line =
        |line: &mut String, col: &mut usize, style: &str, link: &str, rows: &mut Vec<String>| {
            line.truncate(line.trim_end_matches(' ').len());
            if !link.is_empty() {
                line.push_str(CLOSE);
            }
            if !style.is_empty() {
                line.push_str("\x1b[0m");
            }
            rows.push(std::mem::take(line));
            line.push_str(&" ".repeat(indent));
            if !style.is_empty() {
                let _ = write!(line, "\x1b{style}m");
            }
            if !link.is_empty() {
                let _ = write!(line, "{LINK}{link}\x07");
            }
            *col = indent;
        };
    for word in words(logical) {
        let wraps = col + word.cells > width && col > indent;
        if wraps {
            break_line(&mut line, &mut col, style, link, rows);
        }
        for p in word.pieces {
            match p {
                Piece::Link(url) => {
                    *link = url;
                    let _ = write!(line, "{LINK}{url}\x07");
                }
                Piece::Style(code) => {
                    *style = if *code == "[0" { "" } else { code };
                    line.push('\x1b');
                    line.push_str(code);
                    line.push('m');
                }
                Piece::Text(" ", _) if wraps && !word.visible => {}
                Piece::Text(g, n) => {
                    if col + n > width && col > 0 {
                        break_line(&mut line, &mut col, style, link, rows);
                    }
                    line.push_str(g);
                    col += n;
                }
            }
        }
    }
    if !link.is_empty() {
        line.push_str(CLOSE);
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
