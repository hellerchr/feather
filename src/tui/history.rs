//! Committed terminal scrollback: record, repaint on resize or theme changes, and replay sessions.
use super::{
    Chat, clean, diagrams, display,
    editor::{MUTED, paint},
    markdown, theme,
};
use crate::message::Role;
use anyhow::Result;
use std::{
    collections::VecDeque,
    io::{self, Write},
};

fn wipe(out: &mut impl Write) -> io::Result<()> {
    use crossterm::{
        cursor::MoveTo,
        terminal::{Clear, ClearType},
    };
    crossterm::execute!(
        out,
        Clear(ClearType::All),
        Clear(ClearType::Purge),
        MoveTo(0, 0)
    )
}

// Everything committed above the composer, so /theme and resizes can repaint it.
// Width-dependent entries keep their source and re-render at the current width.
const SHOWN_LIMIT: usize = 4 * 1024 * 1024;
type Render = Box<dyn Fn(usize) -> String>;
enum Shown {
    Text(String),
    Render(Render, usize),
}
thread_local! {
    static SHOWN: std::cell::RefCell<(VecDeque<Shown>, usize)> =
        const { std::cell::RefCell::new((VecDeque::new(), 0)) };
}
fn record(entry: Shown) {
    let size = |e: &Shown| match e {
        Shown::Text(t) => t.len(),
        Shown::Render(_, n) => *n,
    };
    SHOWN.with_borrow_mut(|(shown, bytes)| {
        *bytes += size(&entry);
        shown.push_back(entry);
        while *bytes > SHOWN_LIMIT && shown.len() > 1 {
            *bytes -= size(&shown.pop_front().unwrap());
        }
    });
}

/// Find the clicked cell in committed output, counting back from the composer.
pub(super) fn link_above(mut distance: usize, col: usize, width: usize) -> Option<String> {
    SHOWN.with_borrow(|(shown, _)| {
        for entry in shown.iter().rev() {
            let rendered;
            let text = match entry {
                Shown::Text(text) => text,
                Shown::Render(render, _) => {
                    rendered = render(width);
                    &rendered
                }
            };
            for line in text.split('\n').rev() {
                let rows = markdown::cells(line).div_ceil(width + 1).max(1);
                if distance <= rows {
                    return markdown::link_at(line, (rows - distance) * (width + 1) + col);
                }
                distance -= rows;
            }
        }
        None
    })
}

pub(super) fn screen_width() -> usize {
    usize::from(crossterm::terminal::size().map_or(80, |s| s.0)).max(8) - 1
}

pub(super) fn status(text: &str) {
    show(&paint(MUTED, &clean(text)));
}
/// Commit a muted note in the reply gutter.
pub(super) fn note(text: &str) {
    let text = paint(MUTED, text);
    show_with(text.len(), true, move |w| display::block(&text, w));
}

pub(super) fn raw_mode() -> bool {
    crossterm::terminal::is_raw_mode_enabled().unwrap_or(false)
}
pub(super) fn show(text: &str) {
    line(text, raw_mode());
}
/// Commit output that depends on the terminal width; `size` approximates its source bytes.
pub(super) fn show_with(size: usize, raw: bool, render: impl Fn(usize) -> String + 'static) {
    let text = render(screen_width());
    record(Shown::Render(Box::new(render), size));
    emit(&text, raw);
}

impl Chat {
    pub(super) fn clear_screen(&mut self) -> Result<()> {
        self.editor.details = Default::default();
        self.editor.agents = Default::default();
        SHOWN.with_borrow_mut(|(s, n)| {
            s.clear();
            *n = 0;
        });
        if self.tty {
            wipe(&mut io::stdout())?;
        }
        Ok(())
    }
    pub(super) fn resize(&mut self) -> Result<()> {
        repaint(theme::accent())?;
        self.editor.forget();
        Ok(())
    }
}

/// Reprint the committed history with the old accent swapped for the current one.
pub(super) fn repaint(old: &str) -> Result<()> {
    let width = screen_width();
    let shown = SHOWN.with_borrow_mut(|(s, _)| {
        let mut out = String::new();
        for entry in s.iter_mut() {
            match entry {
                Shown::Text(t) => {
                    *t = theme::recolor(t, old, theme::accent());
                    out.push_str(t);
                }
                Shown::Render(f, _) => out.push_str(&f(width)),
            }
            out.push('\n');
        }
        out
    });
    let mut out = io::stdout().lock();
    wipe(&mut out)?;
    // Raw mode does not return the carriage on a bare newline.
    out.write_all(shown.replace('\n', "\r\n").as_bytes())?;
    out.flush()?;
    Ok(())
}

pub(super) fn line(text: &str, raw: bool) {
    record(Shown::Text(text.to_owned()));
    emit(text, raw);
}
fn emit(text: &str, raw: bool) {
    if raw {
        print!("{}\r\n", text.replace('\n', "\r\n"));
    } else {
        println!("{text}");
    }
}
/// Commit a streamed reply, if any; it is re-rendered from Markdown at the current width.
pub(super) fn commit_reply(stream: &mut markdown::Stream, raw: bool) {
    if stream.is_empty() {
        return;
    }
    show_reply(stream.take(), raw);
}
fn show_reply(source: String, raw: bool) {
    let diagrams = diagrams::Diagrams::prepare(&source);
    show_with(source.len() + diagrams.bytes(), raw, move |w| {
        let width = w.saturating_sub(display::GUTTER).max(3);
        display::reply(diagrams.rows(&source, width))
    });
}
/// Commit the person's message as it appears in the transcript.
pub(super) fn show_input(text: &str, raw: bool) {
    let text = text.to_owned();
    show_with(text.len(), raw, move |w| display::user(&text, w));
}

/// One muted line for a past tool call: its name and description when it had one.
fn replay_call(call: &crate::message::Call) -> String {
    let args: serde_json::Value =
        serde_json::from_str(&call.function.arguments).unwrap_or_default();
    match args["description"].as_str().filter(|d| !d.is_empty()) {
        Some(d) => format!("· {} · {d}", call.function.name),
        None => format!("· {}", call.function.name),
    }
}
/// Print a resumed session's conversation so it reads like the original chat.
/// Harness notes are skipped and tool calls shrink to one muted line each.
pub(super) fn replay(session: &crate::session::Session) {
    for msg in session.items() {
        let text = msg.body().unwrap_or_default().trim();
        match msg.role {
            Role::User if !text.is_empty() && !text.starts_with("[harness]") => {
                // The first message carries the skills and environment block the model saw.
                let text = match text.split_once("</context>") {
                    Some((head, rest)) if head.starts_with("<context>") => rest.trim(),
                    _ => text,
                };
                show_input(text, raw_mode());
            }
            Role::Assistant => {
                if !text.is_empty() {
                    show_reply(text.to_owned(), raw_mode());
                }
                for call in &msg.tool_calls {
                    note(&replay_call(call));
                }
            }
            _ => (),
        }
    }
}
