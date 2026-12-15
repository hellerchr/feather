//! One-shot mouse capture for terminals (notably foot) without native OSC 8 clicks.
use super::Editor;
use crate::tui::{history, markdown};
use crossterm::{
    cursor,
    event::{MouseButton, MouseEvent, MouseEventKind},
};
use std::{
    io::{self, Write},
    process::{Command, Stdio},
};

pub(super) struct Capture;
impl Capture {
    pub fn start() -> io::Result<Self> {
        // Button events only, using SGR coordinates. Don't request mouse movement.
        let mut out = io::stdout().lock();
        out.write_all(b"\x1b[?1006h\x1b[?1000h")?;
        out.flush()?;
        Ok(Self)
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        let mut out = io::stdout().lock();
        let _ = out.write_all(b"\x1b[?1000l\x1b[?1006l");
        let _ = out.flush();
    }
}

impl Editor {
    pub(super) fn click_link(&mut self, mouse: MouseEvent) -> io::Result<()> {
        if mouse.kind != MouseEventKind::Up(MouseButton::Left) {
            return Ok(());
        }
        self.capture = None;
        // Anchor to the actual prompt, not the bottom of the terminal: short sessions
        // and a shrinking live panel can both leave unused rows below the composer.
        let Ok((_, cursor)) = cursor::position() else {
            self.notice = Some("Terminal did not report the cursor position".into());
            return Ok(());
        };
        let top = cursor.saturating_sub(self.above);
        let col = usize::from(mouse.column);
        let url = if mouse.row < top {
            history::link_above(usize::from(top - mouse.row), col, self.width)
        } else {
            self.previous
                .get(usize::from(mouse.row - top))
                .and_then(|line| markdown::link_at(line, col))
        };
        self.notice = Some(match url {
            Some(url) => match Command::new("xdg-open")
                .arg(&url)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(mut child) => {
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                    format!("Opening {url}")
                }
                Err(e) => format!("Cannot open link: {e}"),
            },
            None => "No web link here".into(),
        });
        Ok(())
    }
}
