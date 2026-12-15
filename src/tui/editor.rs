//! Inline composer: only redraw the area below the last committed output.
mod edit;
mod history;
mod links;
use super::{
    agents::Agents,
    clean, color_enabled,
    commands::COMMANDS,
    display::{Details, Live},
    files,
    shells::Shells,
    theme,
};
use crossterm::{
    cursor::{Hide, MoveDown, MoveToColumn, MoveUp, Show},
    event::{
        self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode as Key, KeyEventKind,
        KeyModifiers as Mod, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
        PushKeyboardEnhancementFlags,
    },
    execute, queue,
    terminal::{self, Clear, ClearType},
};
use std::{
    collections::VecDeque,
    fmt::Write as _,
    io::{self, Write},
    path::PathBuf,
    rc::Rc,
    time::Duration,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

fn move_rows(out: &mut impl Write, from: usize, to: usize) -> io::Result<()> {
    if from > to {
        queue!(out, MoveUp((from - to) as u16))?;
    }
    if from < to {
        queue!(out, MoveDown((to - from) as u16))?;
    }
    Ok(())
}

pub(super) fn paint(color: &str, s: &str) -> String {
    if color_enabled() {
        format!("\x1b[{color}m{s}\x1b[0m")
    } else {
        s.to_owned()
    }
}
pub(super) const MUTED: &str = "38;5;246";
pub(super) const RULE: &str = "38;5;240";
/// Bold accent, for titles and the prompt marker.
pub(super) fn strong() -> String {
    format!("1;{}", theme::accent())
}
pub(super) fn fit(s: &str, n: usize) -> &str {
    let mut width = 0;
    for (i, c) in s.grapheme_indices(true) {
        width += c.width();
        if width > n {
            return &s[..i];
        }
    }
    s
}

pub(super) struct Info {
    pub directory: String,
    pub label: String,
    pub goal: bool,
    pub percent: usize,
    pub room: usize,
    pub options: Vec<(String, String)>,
}
impl Info {
    fn footer(&self, width: usize, pending: usize, agents: usize, shells: usize) -> String {
        let mut running = String::new();
        for (n, kind, key) in [(shells, "shell", "B"), (agents, "agent", "T")] {
            if n > 0 {
                let plural = if n == 1 { "" } else { "s" };
                let _ = write!(running, "● {n} {kind}{plural} · Ctrl+{key}   ");
            }
        }
        let running = fit(&running, width.saturating_sub(4));
        let width = width - running.width();
        let bar = width.saturating_sub(self.label.width() + 48).min(28);
        let fill = bar * self.percent / 100;
        let meter = if bar >= 6 {
            format!(
                "{}{} ",
                paint(theme::accent(), &"━".repeat(fill)),
                paint(RULE, &"━".repeat(bar - fill))
            )
        } else {
            String::new()
        };
        let pct = format!("{}%", self.percent);
        let tag = if width >= 42 { "context " } else { "" };
        let avail =
            width.saturating_sub(tag.len() + pct.len() + if bar >= 6 { bar + 1 } else { 0 });
        let mut left = self.label.clone();
        if self.goal {
            left.insert_str(0, "Goal · ");
        }
        if pending > 0 {
            let _ = write!(left, "   {pending} queued");
        }
        let room = avail.saturating_sub(left.width() + 4);
        if room >= 4 {
            left.push_str("   ");
            if self.directory.width() <= room {
                left.push_str(&self.directory);
            } else {
                let mut len = 1;
                let mut start = self.directory.len();
                for (i, c) in self.directory.grapheme_indices(true).rev() {
                    len += c.width();
                    if len > room {
                        break;
                    }
                    start = i;
                }
                left.push('…');
                left.push_str(&self.directory[start..]);
            }
        }
        let left = fit(&left, avail.saturating_sub(1));
        format!(
            "{}{}{}{}{meter}{}",
            paint(MUTED, left),
            " ".repeat(avail - left.width()),
            paint(theme::accent(), running),
            paint(MUTED, tag),
            paint(MUTED, &pct)
        )
    }
}

#[derive(Default)]
pub(super) struct Editor {
    pub details: Details,
    pub agents: Agents,
    pub shells: Shells,
    prefix: Option<Key>,
    input: String,
    images: Vec<Rc<String>>,
    notice: Option<String>,
    capture: Option<links::Capture>,
    pos: usize,
    selected: usize,
    dismissed: bool,
    history: Vec<String>,
    history_pos: usize,
    history_file: Option<PathBuf>,
    search: Option<history::Search>,
    draft: edit::Draft,
    stash: edit::Draft,
    undo: VecDeque<edit::Draft>,
    kill: String,
    above: u16,
    visible: bool,
    previous: Vec<String>,
    width: usize,
    col: usize,
    pub picker: Option<Picker>,
    files: Option<files::Index>,
}

/// One AskUserQuestion call: questions answered in order, each with an "Other" row.
pub(super) struct Picker {
    questions: Vec<crate::ask::Question>,
    answers: Vec<String>,
    cursor: usize,
    checked: Vec<bool>,
}
impl Picker {
    pub fn new(questions: Vec<crate::ask::Question>) -> Self {
        let checked = vec![false; questions[0].options.len()];
        Self {
            questions,
            answers: vec![],
            cursor: 0,
            checked,
        }
    }
    fn current(&self) -> &crate::ask::Question {
        &self.questions[self.answers.len()]
    }
    fn other(&self) -> usize {
        self.current().options.len()
    }
}

/// Terminal rows `line` takes at `width` columns once the terminal rewraps it.
fn rows(line: &str, width: usize) -> usize {
    super::markdown::cells(line).div_ceil(width.max(1)).max(1)
}

pub(super) struct Submission {
    pub text: String,
    pub images: Vec<String>,
}
impl Submission {
    pub fn byte_len(&self) -> usize {
        self.text.len() + self.images.iter().map(String::len).sum::<usize>()
    }
}

fn referenced<T>(text: &str, images: impl IntoIterator<Item = T>) -> impl Iterator<Item = T> {
    images.into_iter().enumerate().filter_map(move |(i, data)| {
        text.contains(&format!("[Image #{}]", i + 1))
            .then_some(data)
    })
}

pub(super) enum Action {
    Submit(Submission),
    /// Ctrl+Enter: send into the running turn instead of queueing after it.
    Steer(Submission),
    Retrieve,
    Interrupt,
    CycleModel,
    CycleEffort,
    Quit,
    Redraw,
    Resize,
    Answered(Vec<(String, String)>),
    Idle,
}

pub(super) struct Raw;
impl Raw {
    pub fn start() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self;
        execute!(io::stdout(), EnableBracketedPaste)?;
        // Lets the terminal report Ctrl+Enter apart from Enter; terminals without it ignore this.
        let _ = execute!(
            io::stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        );
        Ok(guard)
    }
}
impl Drop for Raw {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
        let _ = execute!(io::stdout(), Show, DisableBracketedPaste);
        let _ = terminal::disable_raw_mode();
    }
}

impl Editor {
    pub fn picking_model(&self) -> bool {
        self.input.starts_with("/model ")
    }
    pub fn resuming(&self) -> bool {
        self.input.starts_with("/resume ")
    }
    pub fn attach(&mut self, url: String) {
        self.checkpoint();
        self.images.push(Rc::new(url));
        self.insert_raw(&format!("[Image #{}] ", self.images.len()));
    }
    /// The `@word` the cursor is in: its byte start and the text typed after `@`.
    fn mention(&self) -> Option<(usize, &str)> {
        let before = &self.input[..self.pos];
        let token = before.rsplit(char::is_whitespace).next()?;
        let start = before.len() - token.len();
        let word = token.strip_prefix('@')?;
        let after = self.input[self.pos..].chars().next();
        (after.is_none_or(char::is_whitespace)).then_some((start, word))
    }
    fn matches(&mut self, info: &Info) -> Vec<(String, String)> {
        if self.dismissed || self.search.is_some() || self.input.trim_start().starts_with('!') {
            return vec![];
        }
        if let Some((_, query)) = self.mention() {
            let query = query.to_owned();
            let files = self.files.get_or_insert_with(files::Index::load);
            return files
                .rank(&query)
                .into_iter()
                .map(|f| (format!("@{f}"), String::new()))
                .collect();
        }
        if !self.input.starts_with('/') || self.input.contains('\n') {
            return vec![];
        }
        if let Some(prefix) = self.input.strip_prefix("/model default ") {
            return info
                .options
                .iter()
                .filter_map(|(cmd, desc)| {
                    let name = cmd.strip_prefix("/model ")?;
                    name.starts_with(prefix)
                        .then(|| (format!("/model default {name}"), desc.clone()))
                })
                .collect();
        }
        let args = self.input.contains(' ');
        let choices = COMMANDS.iter().copied().chain(
            info.options
                .iter()
                .map(|(cmd, desc)| (cmd.as_str(), desc.as_str())),
        );
        let mut matches = Vec::new();
        for (cmd, desc) in choices {
            if cmd == self.input {
                return vec![(cmd.into(), desc.into())];
            }
            if cmd.contains(' ') == args && cmd.starts_with(&self.input) {
                matches.push((cmd.into(), desc.into()));
            }
        }
        matches
    }
    fn erase(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.visible {
            // After a resize the terminal may have rewrapped the old frame onto more rows.
            let w = terminal::size().map_or(0, |(w, _)| w as usize);
            let w = if w == 0 { self.width + 1 } else { w };
            let above = self.previous[..self.above as usize]
                .iter()
                .map(|line| rows(line, w))
                .sum::<usize>()
                + self.col / w;
            if above > 0 {
                queue!(out, MoveUp(above as u16))?;
            }
            queue!(out, MoveToColumn(0), Clear(ClearType::FromCursorDown))?;
            self.visible = false;
        }
        Ok(())
    }
    pub fn clear(&mut self) -> io::Result<()> {
        let mut out = io::stdout().lock();
        self.erase(&mut out)?;
        out.flush()
    }
    pub fn draw(
        &mut self,
        info: &Info,
        preview: Option<&mut Live>,
        pending: &std::collections::VecDeque<Submission>,
    ) -> io::Result<()> {
        let (w, h) = terminal::size().unwrap_or((80, 24));
        let width = (if w == 0 { 80 } else { w as usize }).max(8) - 1;
        let height = (if h == 0 { 24 } else { h as usize }).max(5);
        if self.picker.is_some() {
            return self.draw_picker(width, height, preview);
        }
        let choices = self.matches(info);
        let (input, pos) = self
            .search
            .as_ref()
            .map(|search| search.result(&self.history))
            .map_or((self.input.as_str(), self.pos), |s| (s, s.len()));
        let (lines, row, col) = wrap(input, pos, width - 3);
        let count = choices.len().min(6).min(height.saturating_sub(5));
        self.selected = self.selected.min(choices.len().saturating_sub(1));
        let rows = lines.len().min((height - 3 - count).min(10));
        let start = (row + 1).saturating_sub(rows);
        let available = height.saturating_sub(4 + rows + count + usize::from(!pending.is_empty()));
        let shells = self.shells.refresh();
        let mut frame = self
            .shells
            .panel(width, available)
            .or_else(|| self.agents.panel(width, available))
            .or_else(|| self.details.preview(width, available))
            .or_else(|| preview.map(|live| live.preview(width, available)))
            .unwrap_or_default();
        if let Some(first) = pending.front()
            && frame.len() + rows + count + 4 < height
        {
            let short = first.text.lines().next().unwrap_or_default();
            frame.push(paint(MUTED, fit(&format!("  ↳ next: {short}"), width)));
        }
        let rule = paint(RULE, &"─".repeat(width));
        frame.push(rule.clone());
        let cursor = frame.len() + row - start;
        for (i, line) in lines.iter().enumerate().skip(start).take(rows) {
            let p = if i == 0 {
                paint(&strong(), "›")
            } else {
                " ".to_string()
            };
            frame.push(format!(" {p} {line}"));
        }
        frame.push(rule);
        let offset = (self.selected + 1).saturating_sub(count);
        let pad = choices
            .iter()
            .map(|(c, _)| c.width())
            .max()
            .unwrap_or(0)
            .min(24)
            + 2;
        for (i, (cmd, detail)) in choices.iter().enumerate().skip(offset).take(count) {
            let on = i == self.selected;
            let s = format!(
                " {} {cmd}{}{detail}",
                if on { "❯" } else { " " },
                " ".repeat(pad.saturating_sub(cmd.width()).max(1))
            );
            let swatch = theme::COLORS
                .iter()
                .find(|(name, _)| cmd.strip_prefix("/theme ") == Some(*name));
            let style = swatch.map_or(if on { theme::accent() } else { MUTED }, |(_, s)| *s);
            frame.push(paint(style, fit(&s, width)));
        }
        frame.push(format!(
            "   {}",
            self.search
                .as_ref()
                .map(history::Search::hint)
                .as_ref()
                .or(self.notice.as_ref())
                .map_or_else(
                    || info.footer(width - 3, pending.len(), self.agents.running(), shells),
                    |s| fit(s, width - 3).into()
                )
        ));
        self.present(frame, cursor, col + 3, width, true)
    }
    fn present(
        &mut self,
        frame: Vec<String>,
        cursor: usize,
        col: usize,
        width: usize,
        show: bool,
    ) -> io::Result<()> {
        let mut out = io::stdout().lock();
        queue!(out, Hide)?;
        if self.visible && width == self.width && frame.len() == self.previous.len() {
            // A spinner tick or a single token usually changes just one row.
            let mut y = self.above as usize;
            for (index, (row, old)) in frame.iter().zip(&self.previous).enumerate() {
                if row == old {
                    continue;
                }
                move_rows(&mut out, y, index)?;
                y = index;
                queue!(out, MoveToColumn(0), Clear(ClearType::CurrentLine))?;
                write!(out, "{row}")?;
            }
            move_rows(&mut out, y, cursor)?;
        } else {
            self.erase(&mut out)?;
            write!(out, "{}", frame.join("\r\n"))?;
            move_rows(&mut out, frame.len() - 1, cursor)?;
        }
        queue!(out, MoveToColumn(col as u16))?;
        if show {
            queue!(out, Show)?;
        }
        self.previous = frame;
        self.above = cursor as u16;
        self.width = width;
        self.col = col;
        self.visible = true;
        out.flush()
    }
    /// After a resize, forget the old frame: the caller has repainted the screen.
    pub fn forget(&mut self) {
        self.visible = false;
    }
    fn draw_picker(
        &mut self,
        width: usize,
        height: usize,
        preview: Option<&mut Live>,
    ) -> io::Result<()> {
        let p = self.picker.as_ref().unwrap();
        let q = p.current();
        let mut body = vec![paint(RULE, &"─".repeat(width))];
        let total = p.questions.len();
        let mut chip = format!(
            " {} ",
            if q.header.is_empty() {
                "Question"
            } else {
                &q.header
            }
        );
        if total > 1 {
            let _ = write!(chip, " {}/{total}", p.answers.len() + 1);
        }
        body.push(format!(" {}", paint(&strong(), fit(&chip, width - 1))));
        for l in wrap(&q.question, 0, width - 1).0 {
            body.push(format!(" {}", paint("1", l)));
        }
        body.push(String::new());
        let other = p.other();
        let mut typing_at = None;
        for i in 0..=other {
            if let Some(at) = self.picker_option(&mut body, i, width) {
                typing_at = Some(at);
            }
        }
        body.push(String::new());
        let keys = if q.multi_select {
            "Space to toggle · Enter to confirm · ↑/↓ to navigate · Esc to cancel"
        } else {
            "Enter to select · ↑/↓ to navigate · Esc to cancel"
        };
        body.push(paint(MUTED, fit(&format!("   {keys}"), width)));
        let available = height.saturating_sub(body.len() + 1);
        let mut frame = preview
            .map(|live| live.preview(width, available))
            .unwrap_or_default();
        let mut dropped = 0;
        if body.len() >= height {
            dropped = body.len() + 1 - height;
            body.drain(..dropped);
        }
        let above = frame.len();
        frame.extend(body);
        let typing = p.cursor == other;
        let (cursor, col) = match typing_at {
            Some((row, col)) => (
                (above + row).saturating_sub(dropped).min(frame.len() - 1),
                col.min(width),
            ),
            None => (frame.len() - 1, 0),
        };
        self.present(frame, cursor, col, width, typing)
    }
    /// Push the rows for option `i` (the last is the "Other" text field) onto `body`.
    /// Returns the cursor's row and column when the user is typing into it.
    fn picker_option(
        &self,
        body: &mut Vec<String>,
        i: usize,
        width: usize,
    ) -> Option<(usize, usize)> {
        let p = self.picker.as_ref().unwrap();
        let q = p.current();
        let other = p.other();
        let on = i == p.cursor;
        let mark = if on { "❯" } else { " " };
        let check = if !q.multi_select || i == other {
            ""
        } else if p.checked[i] {
            "[✓] "
        } else {
            "[ ] "
        };
        let (label, detail) = if i < other {
            (
                q.options[i].label.as_str(),
                q.options[i].description.as_str(),
            )
        } else if on || !self.input.is_empty() {
            (self.input.as_str(), "")
        } else {
            ("Type something.", "")
        };
        let muted = i == other && !on && self.input.is_empty();
        let prefix = format!(" {mark} {}. {check}", i + 1);
        let indent = prefix.width();
        let style = if on { theme::accent() } else { "0" };
        let pos = if i == other { self.pos } else { 0 };
        let (lines, row, col) = wrap(label, pos, width.saturating_sub(indent).max(1));
        let typing_at = (i == other && on).then_some((body.len() + row, indent + col));
        for (n, l) in lines.iter().enumerate() {
            let l = if muted {
                paint(MUTED, l)
            } else {
                (*l).to_owned()
            };
            let lead = if n == 0 {
                prefix.clone()
            } else {
                " ".repeat(indent)
            };
            body.push(paint(style, &format!("{lead}{l}")));
        }
        if !detail.is_empty() {
            for l in wrap(detail, 0, width.saturating_sub(7).max(1)).0 {
                body.push(paint(MUTED, &format!("      {l}")));
            }
        }
        typing_at
    }
    fn pick(&mut self, k: event::KeyEvent) -> Action {
        let ctrl = k.modifiers.contains(Mod::CONTROL);
        let p = self.picker.as_mut().unwrap();
        let other = p.other();
        let n = other + 1;
        let multi = p.current().multi_select;
        let typing = p.cursor == other;
        let mut choose = None;
        match k.code {
            Key::Char('c') if ctrl => return self.ctrl_c(),
            Key::Esc => return Action::Interrupt,
            Key::Up | Key::BackTab => p.cursor = (p.cursor + n - 1) % n,
            Key::Down | Key::Tab => p.cursor = (p.cursor + 1) % n,
            Key::Char(' ') if multi && !typing => p.checked[p.cursor] ^= true,
            Key::Char(c @ '1'..='9') if !typing && !ctrl && c as usize - '0' as usize <= n => {
                p.cursor = c as usize - '1' as usize;
                if multi && p.cursor < other {
                    p.checked[p.cursor] ^= true;
                } else if p.cursor < other {
                    choose = Some(p.cursor);
                }
            }
            Key::Enter => choose = Some(p.cursor),
            Key::Backspace if typing => {
                let i = self.prev();
                self.input.drain(i..self.pos);
                self.pos = i;
            }
            Key::Left if typing => self.pos = self.prev(),
            Key::Right if typing => self.pos = self.next(),
            Key::Char(c) if typing && !ctrl && !c.is_control() => {
                self.input.insert(self.pos, c);
                self.pos += c.len_utf8();
            }
            _ => (),
        }
        let Some(i) = choose else {
            return Action::Redraw;
        };
        let p = self.picker.as_mut().unwrap();
        let q = p.current();
        let typed = self.input.trim().to_owned();
        let mut picked: Vec<String> = if multi {
            q.options
                .iter()
                .zip(&p.checked)
                .filter(|(_, c)| **c)
                .map(|(o, _)| o.label.clone())
                .collect()
        } else {
            vec![]
        };
        if i == other {
            if typed.is_empty() && picked.is_empty() {
                return Action::Redraw;
            }
            if !typed.is_empty() {
                picked.push(typed);
            }
        } else if picked.is_empty() {
            picked.push(q.options[i].label.clone());
        }
        p.answers.push(picked.join(", "));
        self.input.clear();
        self.pos = 0;
        if p.answers.len() < p.questions.len() {
            p.cursor = 0;
            p.checked = vec![false; p.current().options.len()];
            return Action::Redraw;
        }
        let p = self.picker.take().unwrap();
        Action::Answered(
            p.questions
                .into_iter()
                .map(|q| q.question)
                .zip(p.answers)
                .collect(),
        )
    }
    /// Handle a composer key press. `None` means redraw and keep reading.
    fn key(&mut self, k: event::KeyEvent, info: &Info, busy: bool) -> Option<Action> {
        let ctrl = k.modifiers.contains(Mod::CONTROL);
        let prefix = self.prefix.take();
        let list = match k.code {
            Key::Tab | Key::BackTab | Key::Up | Key::Down | Key::Enter => self.matches(info),
            _ => Vec::new(),
        };
        match k.code {
            Key::Char('v') if ctrl => self.paste_image(info),
            Key::Char('c') if ctrl => return Some(self.ctrl_c()),
            Key::Char(c @ '1'..='9') if k.modifiers.contains(Mod::ALT) => {
                if !self.agents.open_running(c as usize - '1' as usize) {
                    self.notice = Some(format!("No running subagent {c}"));
                }
            }
            Key::Char('x') if ctrl => {
                self.prefix = Some(k.code);
                self.notice = Some("Ctrl+X · Ctrl+B background shell".into());
            }
            Key::Char('b') if ctrl && prefix == Some(Key::Char('x')) => {
                self.notice = Some(
                    if self.shells.background_latest() {
                        "Shell moved to background"
                    } else {
                        "No foreground shell"
                    }
                    .into(),
                );
            }
            Key::Char('b') if ctrl => {
                self.notice = (!self.shells.toggle()).then(|| "No shells yet".into());
            }
            Key::Char('t') if ctrl => {
                self.notice = (!self.agents.toggle()).then(|| "No subagents yet".into());
            }
            Key::Char('o') if ctrl => {
                if !self.details.toggle() {
                    self.notice = Some("No tool output yet".into());
                }
            }
            Key::PageUp | Key::PageDown => {
                self.details.page(k.code == Key::PageUp);
            }
            Key::Tab | Key::BackTab if list.is_empty() => {
                return Some(
                    if k.code == Key::BackTab || k.modifiers.contains(Mod::SHIFT) {
                        Action::CycleEffort
                    } else {
                        Action::CycleModel
                    },
                );
            }
            Key::Char('d') if ctrl && self.input.is_empty() => return Some(Action::Quit),
            Key::Char('d') if ctrl => self.delete(),
            Key::Char(c) if ctrl => self.edit_key(c),
            Key::Enter
                if ctrl
                    && (list.is_empty() || busy && !self.input.trim_start().starts_with('/')) =>
            {
                return Some(self.steer());
            }
            Key::Enter if k.modifiers.intersects(Mod::SHIFT | Mod::ALT) => self.insert("\n"),
            Key::Char(c) if !ctrl && !c.is_control() => self.insert(&c.to_string()),
            Key::Esc if busy => return Some(Action::Interrupt),
            Key::Esc => self.dismissed = true,
            Key::Up | Key::Down | Key::BackTab if !list.is_empty() => {
                let n = list.len();
                self.selected = (self.selected + if k.code == Key::Down { 1 } else { n - 1 }) % n;
            }
            Key::Tab | Key::Enter if !list.is_empty() => {
                let cmd = &list[self.selected.min(list.len() - 1)].0;
                return self.complete(cmd, k.code == Key::Enter);
            }
            Key::Enter => return Some(self.submit()),
            Key::Up if busy && self.input.is_empty() => return Some(Action::Retrieve),
            Key::Up | Key::Down => self.vertical(k.code == Key::Up),
            Key::Left if k.modifiers.contains(Mod::ALT) => self.pos = self.word_left(),
            Key::Right if k.modifiers.contains(Mod::ALT) => self.pos = self.word_right(),
            Key::Home => self.pos = 0,
            Key::End => self.pos = self.input.len(),
            Key::Left => self.pos = self.prev(),
            Key::Right => self.pos = self.next(),
            Key::Backspace => self.backspace(),
            Key::Delete => self.delete(),
            _ => (),
        }
        None
    }
    fn edit_key(&mut self, c: char) {
        match c {
            'a' => self.pos = 0,
            'e' => self.pos = self.input.len(),
            'r' => self.search_for("", 0),
            's' => self.stash(),
            // Legacy terminals send 0x1f, decoded by crossterm as Ctrl+7.
            '_' | '7' | '-' => self.undo(),
            'u' => self.kill(0, self.pos),
            'k' => self.kill(self.pos, self.input.len()),
            'w' => self.kill(self.word_left(), self.pos),
            'y' => self.insert(&self.kill.clone()),
            'j' => self.insert("\n"),
            _ => (),
        }
    }
    fn paste_image(&mut self, info: &Info) {
        let used = self.input.len()
            + referenced(&self.input, &self.images)
                .map(|s| s.len())
                .sum::<usize>();
        match super::images::clipboard(info.room.saturating_sub(used)) {
            Ok(url) => self.attach(url),
            Err(e) => self.notice = Some(e.to_string()),
        }
    }
    fn delete(&mut self) {
        if self.pos < self.input.len() {
            self.checkpoint();
            self.input.drain(self.pos..self.next());
            self.selected = 0;
        }
    }
    fn backspace(&mut self) {
        if self.pos == 0 {
            return;
        }
        self.checkpoint();
        // Treat a just-inserted image marker as one editing unit.
        let p = if let Some(last) = self.images.len().checked_sub(1)
            && let marker = format!("[Image #{}] ", last + 1)
            && self.input[..self.pos].ends_with(&marker)
        {
            self.images.pop();
            self.pos - marker.len()
        } else {
            self.prev()
        };
        self.input.drain(p..self.pos);
        self.pos = p;
        self.selected = 0;
        self.dismissed = false;
    }
    /// Accept the selected completion; Enter on a complete command submits it.
    fn complete(&mut self, cmd: &str, enter: bool) -> Option<Action> {
        self.checkpoint();
        if let Some((start, _)) = self.mention() {
            self.input
                .replace_range(start..self.pos, &format!("{cmd} "));
            self.pos = start + cmd.len() + 1;
            self.selected = 0;
        } else if matches!(
            cmd,
            "/btw"
                | "/login"
                | "/model"
                | "/model default"
                | "/effort"
                | "/theme"
                | "/resume"
                | "/image"
        ) || (!cmd.contains(' ')
            && (!enter || !COMMANDS.iter().any(|(name, _)| *name == cmd)))
        {
            self.replace(format!("{cmd} "));
        } else {
            self.replace(cmd.to_string());
            if enter {
                return Some(self.submit());
            }
        }
        None
    }
    /// Byte offset of the grapheme before / after the cursor.
    fn prev(&self) -> usize {
        self.input[..self.pos]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }
    fn next(&self) -> usize {
        self.pos
            + self.input[self.pos..]
                .graphemes(true)
                .next()
                .map_or(0, str::len)
    }
    fn replace(&mut self, s: String) {
        self.input = s;
        self.pos = self.input.len();
        self.selected = 0;
        self.dismissed = false;
    }
    fn insert(&mut self, s: &str) {
        if !s.is_empty() {
            self.checkpoint();
            self.insert_raw(s);
        }
    }
    fn insert_raw(&mut self, s: &str) {
        self.input.insert_str(self.pos, s);
        self.pos += s.len();
        self.selected = 0;
        self.dismissed = false;
    }
    fn ctrl_c(&mut self) -> Action {
        if self.input.is_empty() {
            return Action::Quit;
        }
        self.reset();
        Action::Redraw
    }
    fn reset(&mut self) {
        self.images.clear();
        self.replace(String::new());
        self.history_pos = self.history.len();
        self.draft = edit::Draft::default();
        self.undo.clear();
    }
    fn steer(&mut self) -> Action {
        match self.submit() {
            Action::Submit(s) if !s.text.starts_with('/') => Action::Steer(s),
            other => other,
        }
    }
    fn submit(&mut self) -> Action {
        let mut s = self.input.trim().to_owned();
        self.remember(&s);
        self.undo.clear();
        let mut images = Vec::new();
        // A queued message may be retrieved for editing. Keep markers aligned
        // with the filtered image list even when an earlier marker was deleted.
        for (i, image) in self.images.drain(..).enumerate() {
            let marker = format!("[Image #{}]", i + 1);
            if s.contains(&marker) {
                images.push(Rc::unwrap_or_clone(image));
                if images.len() != i + 1 {
                    s = s.replace(&marker, &format!("[Image #{}]", images.len()));
                }
            }
        }
        self.reset();
        Action::Submit(Submission { text: s, images })
    }
    pub fn read(&mut self, info: &Info, busy: bool, waiting: bool) -> io::Result<Action> {
        let interval = Duration::from_millis(if busy { 25 } else { 500 });
        if (busy || waiting || self.shells.running()) && !event::poll(interval)? {
            return Ok(Action::Idle);
        }
        let event = event::read()?;
        if self.capture.is_some() {
            if let Event::Mouse(mouse) = event {
                self.click_link(mouse)?;
                return Ok(Action::Redraw);
            }
            self.capture = None;
            if matches!(event, Event::Key(k) if matches!(k.code, Key::Esc | Key::F(2))) {
                self.notice = None;
                return Ok(Action::Redraw);
            }
        }
        self.notice = None;
        match event {
            Event::Key(k)
                if k.code == Key::F(2)
                    && k.kind == KeyEventKind::Press
                    && self.picker.is_none()
                    && self.search.is_none() =>
            {
                self.capture = Some(links::Capture::start()?);
                self.notice = Some("Click a web link · Esc cancels".into());
            }
            Event::Resize(_, _) => return Ok(Action::Resize),
            Event::Key(k) if k.kind != KeyEventKind::Release && self.picker.is_some() => {
                return Ok(self.pick(k));
            }
            Event::Paste(s) if self.search.is_some() => self.search_for(&edit::plain(&s), 0),
            Event::Paste(s) => self.insert(&edit::plain(&s)),
            Event::Key(k) if k.kind != KeyEventKind::Release && self.search.is_some() => {
                self.search_key(k)
            }
            Event::Key(k)
                if k.kind != KeyEventKind::Release
                    && k.modifiers.difference(Mod::SHIFT).is_empty()
                    && (self.shells.key(k.code) || self.agents.key(k.code)) => {}
            Event::Key(k) if k.kind != KeyEventKind::Release => {
                if let Some(action) = self.key(k, info, busy) {
                    return Ok(action);
                }
            }
            _ => (),
        }
        Ok(Action::Redraw)
    }
}

pub(super) fn wrap(s: &str, pos: usize, width: usize) -> (Vec<&str>, usize, usize) {
    let mut lines = Vec::new();
    let (mut start, mut x) = (0, 0);
    let mut cursor = None;
    for (i, c) in s.grapheme_indices(true) {
        if x + c.width() > width {
            lines.push(&s[start..i]);
            start = i;
            x = 0;
        }
        if i >= pos && cursor.is_none() {
            cursor = Some((lines.len(), x));
        }
        if c == "\n" {
            lines.push(&s[start..i]);
            start = i + 1;
            x = 0;
        } else {
            x += c.width();
        }
    }
    let (row, col) = cursor.unwrap_or((lines.len(), x));
    lines.push(&s[start..]);
    (lines, row, col)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_counts_rewrapped_lines_without_escapes() {
        assert_eq!(rows("", 10), 1);
        assert_eq!(rows(&"─".repeat(10), 10), 1);
        assert_eq!(rows(&format!("\x1b[1;36m{}\x1b[0m", "─".repeat(25)), 10), 3);
    }
    #[test]
    fn mention_starts_after_unicode_whitespace() {
        let mut editor = Editor::default();
        editor.replace("see\u{3000}@lib".into());
        assert_eq!(editor.mention(), Some((6, "lib")));
    }
    #[test]
    fn ctrl_c_clears_the_draft_then_quits() {
        let mut editor = Editor::default();
        editor.insert("first\nsecond");
        editor.attach("red".into());
        editor.pos = 0;
        assert!(matches!(editor.ctrl_c(), Action::Redraw));
        assert!(editor.input.is_empty() && editor.images.is_empty());
        assert!(matches!(editor.ctrl_c(), Action::Quit));
    }
    #[test]
    fn deleted_marker_drops_only_its_image() {
        let mut editor = Editor::default();
        editor.attach("red".into());
        editor.attach("blue".into());
        editor.replace("[Image #2] only".into());
        let Action::Submit(line) = editor.submit() else {
            panic!()
        };
        assert_eq!(line.images, ["blue"]);
        assert!(editor.images.is_empty());
    }
    #[test]
    fn wrap_wide_characters_and_newlines() {
        let s = "hi界👋\nabc";
        let (lines, row, column) = wrap(s, "hi界".len(), 4);
        assert_eq!(lines, ["hi界", "👋", "abc"]);
        assert_eq!((row, column), (1, 0));
        assert_eq!(wrap(s, s.len(), 4).2, 3);
    }
}
