//! Render GFM tables inside the reply gutter without counting SGR bytes as text.
use super::{
    super::editor::{RULE, strong},
    paint, styled_lines, theme,
};
use pulldown_cmark::Alignment;
use unicode_width::UnicodeWidthStr;

pub(super) struct Table {
    pub before: String,
    pub rows: Vec<Vec<String>>,
    align: Vec<Alignment>,
}

fn cells(s: &str) -> usize {
    let mut chunks = s.split('\x1b');
    chunks.next().unwrap_or_default().width()
        + chunks
            .filter_map(|part| part.split_once('m'))
            .map(|(_, text)| text.width())
            .sum::<usize>()
}

impl Table {
    pub fn new(align: Vec<Alignment>, before: String) -> Self {
        Self {
            align,
            before,
            rows: vec![],
        }
    }
    pub fn draw(&self, width: usize) -> String {
        let count = self.align.len();
        let Some(header) = self.rows.first() else {
            return String::new();
        };
        if count == 0 {
            return String::new();
        }
        let border = |s: &str| paint(RULE, s);
        let mut lines = vec![];
        let room = width.saturating_sub(3 * count + 1);
        if room < 4 * count {
            // A vertical record reads better than a table with one-letter columns.
            for row in self.rows.iter().skip(1) {
                if !lines.is_empty() {
                    lines.push(String::new());
                }
                for (name, value) in header.iter().zip(row) {
                    lines.push(format!("{}: {}", paint(theme::accent(), name), value));
                }
            }
            if lines.is_empty() {
                return header.join(" · ");
            }
            return lines.join("\n");
        }
        let mut widths = vec![2; count];
        for row in &self.rows {
            for (w, cell) in widths.iter_mut().zip(row) {
                *w = (*w).max(cells(cell));
            }
        }
        // Fit the widest columns first, leaving short columns at their natural width.
        let mut remaining = room;
        let mut indices: Vec<_> = (0..count).collect();
        indices.sort_unstable_by_key(|&i| widths[i]);
        for (n, i) in indices.into_iter().enumerate() {
            widths[i] = widths[i].min(remaining / (count - n));
            remaining -= widths[i];
        }
        let rule = |left: char, middle: char, right: char| {
            let mut s = left.to_string();
            for (i, w) in widths.iter().enumerate() {
                if i > 0 {
                    s.push(middle);
                }
                s.push_str(&"─".repeat(w + 2));
            }
            s.push(right);
            border(&s)
        };
        let edge = border("│");
        lines.push(rule('╭', '┬', '╮'));
        for (n, row) in self.rows.iter().enumerate() {
            if n == 1 {
                lines.push(rule('├', '┼', '┤'));
            }
            let columns: Vec<_> = widths
                .iter()
                .enumerate()
                .map(|(i, &w)| styled_lines(row.get(i).map_or("", String::as_str), w))
                .collect();
            let height = columns.iter().map(Vec::len).max().unwrap_or(1).max(1);
            for y in 0..height {
                let mut line = edge.clone();
                for (i, col) in columns.iter().enumerate() {
                    let value = col.get(y).map_or("", String::as_str);
                    let pad = widths[i].saturating_sub(cells(value));
                    let left = match self.align[i] {
                        Alignment::Right => pad,
                        Alignment::Center => pad / 2,
                        _ => 0,
                    };
                    line.push_str(&" ".repeat(left + 1));
                    if n == 0 {
                        line.push_str(&paint(&strong(), value));
                    } else {
                        line.push_str(value);
                    }
                    line.push_str(&" ".repeat(pad - left + 1));
                    line.push_str(&edge);
                }
                lines.push(line);
            }
        }
        lines.push(rule('╰', '┴', '╯'));
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::markdown::{Stream, render, styled_lines};
    const SAMPLE: &str = "| Item | Count | Owner |\n| :--- | ----: | :---: |\n| **pear** | 7 | 界 |\n| `a\\|b` | 125 | Sam |";
    #[test]
    fn formatted_gfm_preserves_alignment_and_unicode() {
        let t = render(SAMPLE, 60);
        assert!(t.contains("│ pear │     7 │  界   │"), "{t}");
        assert!(
            t.contains("a|b") && t.contains("┼") && t.contains("╰"),
            "{t}"
        );
        let w = cells(t.lines().next().unwrap());
        assert!(t.lines().all(|l| cells(l) == w));
    }
    #[test]
    fn wraps_or_stacks_without_losing_content_and_reflows_during_streaming() {
        let input = "| A | B |\n|---|---|\n| one | long description |";
        let mut s = Stream::default();
        s.push(input);
        for width in [22, 10, 80] {
            let lines = s.preview(width, 100);
            assert!(lines.iter().all(|l| cells(l) <= width));
            assert_eq!(lines, styled_lines(&render(input, width), width));
            if width == 10 {
                assert!(lines.join("").contains("B: longdescription"), "{lines:?}");
            }
        }
        s.push("\n| two | second |");
        assert!(render(&s.take(), 80).contains("second"));
    }
}
