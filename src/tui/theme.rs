//! The terminal thread owns the accent. Keep UI preferences out of provider settings.
use crate::config;
use anyhow::{Context, Result};
use std::{cell::Cell, fs, io::Write};

pub(super) const COLORS: &[(&str, &str)] = &[
    ("purple", "38;5;141"),
    ("mint", "38;5;121"),
    ("teal", "38;5;80"),
    ("rose", "38;5;211"),
    ("amber", "38;5;215"),
    ("blue", "38;5;111"),
    ("gray", "38;5;250"),
];
thread_local! { static CURRENT: Cell<usize> = const { Cell::new(0) }; }

pub(super) fn accent() -> &'static str {
    COLORS[CURRENT.get()].1
}
pub(super) fn name() -> &'static str {
    COLORS[CURRENT.get()].0
}

fn find(name: &str) -> Option<usize> {
    COLORS
        .iter()
        .position(|(id, _)| name.eq_ignore_ascii_case(id))
}

pub(super) fn load() {
    let index = config::home()
        .and_then(|dir| fs::read_to_string(dir.join("theme")).ok())
        .and_then(|s| find(s.trim()))
        .unwrap_or(0);
    CURRENT.set(index);
}

pub(super) fn select(name: &str) -> Result<()> {
    let index = find(name).context("unknown color; see /theme")?;
    CURRENT.set(index);
    if let Some(dir) = config::home() {
        fs::create_dir_all(&dir)?;
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        writeln!(file, "{}", COLORS[index].0)?;
        file.persist(dir.join("theme"))?;
    }
    Ok(())
}

/// Swap one accent SGR parameter for another; other colors share no accent code.
pub(super) fn recolor(text: &str, from: &str, to: &str) -> String {
    if from == to {
        return text.to_owned();
    }
    let mut text = text.to_owned();
    for open in ['[', ';'] {
        for close in ['m', ';'] {
            text = text.replace(
                &format!("{open}{from}{close}"),
                &format!("{open}{to}{close}"),
            );
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recolor_swaps_only_the_accent() {
        let s = "\x1b[38;5;141m●\x1b[0m \x1b[1;38;5;141;48;5;235m › \x1b[38;5;246mx\x1b[0m";
        assert_eq!(
            recolor(s, "38;5;141", "38;5;121"),
            "\x1b[38;5;121m●\x1b[0m \x1b[1;38;5;121;48;5;235m › \x1b[38;5;246mx\x1b[0m"
        );
        assert_eq!(
            recolor("\x1b[38;5;2500m", "38;5;250", "38;5;80"),
            "\x1b[38;5;2500m"
        );
    }
}
