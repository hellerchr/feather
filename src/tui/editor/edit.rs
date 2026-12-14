//! Operations on an unsent prompt. Undo snapshots share the image bytes.
use super::{Editor, Submission, clean, fit, wrap};
use std::rc::Rc;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Default)]
pub(super) struct Draft {
    text: String,
    pos: usize,
    images: Vec<Rc<String>>,
}

pub(super) fn plain(s: &str) -> String {
    clean(&s.replace("\r\n", "\n").replace('\r', "\n")).replace('\t', "    ")
}

impl Editor {
    fn snapshot(&self) -> Draft {
        Draft {
            text: self.input.clone(),
            pos: self.pos,
            images: self.images.clone(),
        }
    }
    fn restore(&mut self, draft: Draft) {
        self.replace(draft.text);
        self.pos = draft.pos;
        self.images = draft.images;
    }
    pub(super) fn checkpoint(&mut self) {
        // Bound memory even for pasted files. Always allow one undo.
        while self.undo.len() >= 32
            || !self.undo.is_empty()
                && self.undo.iter().map(|d| d.text.len()).sum::<usize>() + self.input.len()
                    > 2_000_000
        {
            self.undo.pop_front();
        }
        self.undo.push_back(self.snapshot());
    }
    pub(super) fn undo(&mut self) {
        if let Some(draft) = self.undo.pop_back() {
            self.restore(draft);
        }
    }
    pub(super) fn stash(&mut self) {
        if self.input.is_empty() && self.stash.text.is_empty() {
            self.notice = Some("No stashed draft".into());
            return;
        }
        let saved = std::mem::replace(
            &mut self.stash,
            Draft {
                text: std::mem::take(&mut self.input),
                pos: self.pos,
                images: std::mem::take(&mut self.images),
            },
        );
        self.reset();
        self.restore(saved);
        self.notice = Some(
            if self.stash.text.is_empty() {
                "Draft restored"
            } else {
                "Draft stashed · Ctrl+S to restore"
            }
            .into(),
        );
    }
    pub(super) fn kill(&mut self, start: usize, end: usize) {
        if start < end {
            self.checkpoint();
            self.kill = self.input.drain(start..end).collect();
            self.pos = start;
            self.selected = 0;
        }
    }
    pub(super) fn word_left(&self) -> usize {
        let before = self.input[..self.pos].trim_end();
        before.trim_end_matches(|c: char| !c.is_whitespace()).len()
    }
    pub(super) fn word_right(&self) -> usize {
        let after = self.input[self.pos..].trim_start();
        self.input.len() - after.trim_start_matches(|c: char| !c.is_whitespace()).len()
    }
    /// Move within wrapped rows first, then through history at the edges.
    pub(super) fn vertical(&mut self, up: bool) {
        let width = if self.width == 0 { 76 } else { self.width - 3 };
        let (lines, row, col) = wrap(&self.input, self.pos, width);
        let target = if up { row.wrapping_sub(1) } else { row + 1 };
        let Some(&line) = lines.get(target) else {
            self.recall(up);
            return;
        };
        let start = line.as_ptr() as usize - self.input.as_ptr() as usize;
        let mut offset = fit(line, col).len();
        // A soft wrap belongs to the next row, not the end of this one.
        if offset == line.len()
            && target + 1 < lines.len()
            && !self.input[start + offset..].starts_with('\n')
        {
            offset = line
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(i, _)| i);
        }
        self.pos = start + offset;
    }
    pub fn retrieve(&mut self, queued: Option<Submission>) {
        let Some(s) = queued else {
            self.recall(true);
            return;
        };
        self.reset();
        self.replace(plain(&s.text));
        self.images = s.images.into_iter().map(Rc::new).collect();
    }
    pub(super) fn recall(&mut self, up: bool) {
        let next = if up {
            self.history_pos.saturating_sub(1)
        } else {
            (self.history_pos + 1).min(self.history.len())
        };
        if next == self.history_pos {
            return;
        }
        if self.history_pos == self.history.len() {
            self.draft = self.snapshot();
        }
        self.history_pos = next;
        self.undo.clear();
        if let Some(text) = self.history.get(next) {
            self.images.clear();
            self.replace(text.clone());
        } else {
            let draft = std::mem::take(&mut self.draft);
            self.restore(draft);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Action;
    use super::*;

    #[test]
    fn stash_and_queue_round_trip_text_and_images() {
        let mut e = Editor::default();
        e.attach("first".into());
        e.attach("second".into());
        e.replace("[Image #2] only".into());
        e.pos = 0;
        e.stash();
        assert!(e.input.is_empty() && e.images.is_empty());
        e.insert("different");
        e.stash();
        assert_eq!(e.pos, 0);
        let Action::Submit(queued) = e.submit() else {
            panic!()
        };
        e.retrieve(Some(queued));
        e.insert(" edited");
        let Action::Submit(edited) = e.submit() else {
            panic!()
        };
        assert_eq!(edited.text, "[Image #1] only edited");
        assert_eq!(edited.images, ["second"]);
        e.stash();
        assert_eq!(e.input, "different");
    }

    #[test]
    fn vertical_moves_by_display_columns_then_recalls_history() {
        let mut e = Editor::default();
        e.insert("older");
        e.submit();
        e.insert("界界\nabc");
        e.vertical(true);
        assert_eq!(e.pos, "界".len());
        e.vertical(true);
        assert_eq!(e.input, "older");
        e.vertical(false);
        assert_eq!(e.pos, "界".len());
        e.vertical(false);
        assert_eq!(&e.input[e.pos..], "c");
        e.width = 7;
        e.replace("abcde".into());
        e.vertical(true);
        assert_eq!(e.pos, 1);
    }

    #[test]
    fn word_movement_kill_yank_and_undo_respect_unicode() {
        let mut e = Editor::default();
        e.insert("first\u{3000}第二");
        e.pos = e.word_left();
        assert_eq!(&e.input[e.pos..], "第二");
        e.pos = e.word_right();
        e.edit_key('w');
        assert_eq!(e.input, "first\u{3000}");
        e.edit_key('y');
        assert_eq!(e.input, "first\u{3000}第二");
        e.edit_key('7');
        assert_eq!(e.input, "first\u{3000}");
        e.edit_key('_');
        assert_eq!(e.input, "first\u{3000}第二");
        e.attach("red".into());
        e.backspace();
        e.undo();
        assert_eq!(e.images[0].as_str(), "red");
    }
}
