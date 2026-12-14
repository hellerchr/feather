//! Finish the routed flowchart in terminal cells. mermaid-text places vertical
//! arrowheads in the box outline and leaves outgoing lines detached from it.
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

// A wide label occupies multiple columns, but must be emitted only once.
fn cells(line: &str) -> Vec<&str> {
    let mut row = Vec::new();
    for glyph in line.graphemes(true) {
        row.push(glyph);
        row.extend(std::iter::repeat_n("", glyph.width().saturating_sub(1)));
    }
    row
}

// Delete only columns that repeat padding or horizontal strokes on every row.
// Sequence participant boxes move as units with their lifeline centres.
pub(super) fn compact(drawing: &str, sequence: bool) -> Option<String> {
    let rows: Vec<_> = drawing.lines().map(cells).collect();
    let margin = if sequence { 3 } else { 0 };
    let body = rows.get(margin..rows.len().checked_sub(margin)?)?;
    let width = body.iter().map(Vec::len).max()?;
    let mut remove = vec![true; width];
    for row in body {
        for (x, &cell) in row.iter().enumerate() {
            if !matches!(cell, " " | "─" | "┄" | "═")
                || x == 0
                || row[x - 1] != cell
                || row.get(x + 1) != Some(&cell)
            {
                remove[x] = false;
            }
        }
    }
    let mut result = Vec::new();
    for (y, row) in rows.iter().enumerate() {
        let mut line = String::new();
        if y < margin || y >= rows.len() - margin {
            let mut x = 0;
            while let Some(start) = row[x..].iter().position(|&s| s != " ").map(|i| x + i) {
                let top = if y < margin {
                    &rows[0]
                } else {
                    &rows[rows.len() - margin]
                };
                if top.get(start) != Some(&"┌") {
                    return None;
                }
                x = start + top[start..].iter().position(|&s| s == "┐")? + 1;
                let shift = remove
                    .get(..(start + x) / 2)?
                    .iter()
                    .filter(|&&b| b)
                    .count();
                let gap = start.checked_sub(shift + line.width())?;
                line.extend(std::iter::repeat_n(' ', gap));
                line.push_str(&row.get(start..x)?.concat());
            }
        } else {
            for (cell, skip) in row.iter().zip(&remove) {
                if !skip {
                    line.push_str(cell);
                }
            }
        }
        result.push(line);
    }
    Some(result.join("\n"))
}

fn points_down(glyph: &str) -> bool {
    matches!(
        glyph,
        "│" | "┌" | "┐" | "┬" | "┆" | "┃" | "├" | "┤" | "┼" | "╭" | "╮"
    )
}

fn points_up(glyph: &str) -> bool {
    matches!(
        glyph,
        "│" | "└" | "┘" | "┴" | "┆" | "┃" | "├" | "┤" | "┼" | "╰" | "╯"
    )
}

// Give arrowheads their own row, even when the last segment is a bend.
// Carry any other paths across the inserted row, including return loops.
fn tips(row: &[&str], down: bool) -> String {
    row.iter()
        .map(|glyph| match *glyph {
            "▾" if down => '▼',
            "▴" if !down => '▲',
            "┆" => '┆',
            "┃" => '┃',
            g if down && points_up(g) || !down && points_down(g) => '│',
            _ => ' ',
        })
        .collect::<String>()
        .trim_end()
        .to_owned()
}

// A lone initial state needs only a dot. Align it with the first arrow
// when the intervening rows contain nothing but its unlabelled connector.
pub(super) fn align_start(drawing: &mut String) {
    let mut lines = drawing.lines();
    let mut offset = 0;
    for expected in ["╭─────╮", "│  ●  │", "╰──┬──╯"] {
        let Some(line) = lines.next() else { return };
        offset += line.len() + 1;
        if line.trim() != expected {
            return;
        }
    }
    for line in lines {
        if line.trim() == "▼" {
            let indent = line.len() - line.trim_start().len();
            let pad = " ".repeat(indent);
            drawing.replace_range(..offset, &format!("{pad}●\n{pad}│\n"));
            return;
        }
        offset += line.len() + 1;
        if !line
            .chars()
            .all(|c| matches!(c, ' ' | '│' | '─' | '└' | '┐' | '┘' | '┌'))
        {
            return;
        }
    }
}

fn join_rounded_sides(rows: &mut [Vec<&str>]) {
    // Circle and stadium sides are literal parentheses in mermaid-text.
    // Only join the outline, never parentheses inside a label.
    for y in 1..rows.len().saturating_sub(1) {
        for x in 0..rows[y].len() {
            let above = rows[y - 1].get(x).copied();
            let below = rows[y + 1].get(x).copied();
            if matches!(
                (rows[y][x], above, below),
                ("(", Some("╭" | "│"), Some("╰" | "│")) | (")", Some("╮" | "│"), Some("╯" | "│"))
            ) {
                rows[y][x] = "│";
            }
        }
    }
}

// mermaid-text insets a cylinder's lid one cell from each wall. Extend it to the
// walls so it reads as a lid; finish() then draws the joints as ├ and ┤.
fn join_cylinder_lids(rows: &mut [Vec<&str>]) {
    for y in 1..rows.len().saturating_sub(1) {
        let mut lids = Vec::new();
        let row = &rows[y];
        for x in 0..row.len() {
            fn at<'a>(r: &[&'a str], i: usize) -> Option<&'a str> {
                r.get(i).copied()
            }
            if at(row, x) != Some("│") || at(&rows[y - 1], x) != Some("╭") {
                continue;
            }
            if at(row, x + 1) != Some(" ") || at(row, x + 2) != Some("─") {
                continue;
            }
            let mut r = x + 2;
            while at(row, r) == Some("─") {
                r += 1;
            }
            if at(row, r) == Some(" ")
                && at(row, r + 1) == Some("│")
                && at(&rows[y - 1], r + 1) == Some("╮")
                && at(&rows[y + 1], x) == Some("│")
                && at(&rows[y + 1], r + 1) == Some("│")
            {
                lids.push((x + 1, r));
            }
        }
        for (a, b) in lids {
            rows[y][a] = "─";
            rows[y][b] = "─";
        }
    }
}

// mermaid-text centres each arrow under its own box, so boxes of different
// widths get a one-column jog (└┐ or ┌┘). Run the line straight down the
// source column instead, moving the arrowhead along the target's top edge.
fn straighten(rows: &mut [Vec<&str>]) {
    for y in 0..rows.len() {
        for x in 0..rows[y].len().saturating_sub(1) {
            let (s, t) = match (rows[y][x], rows[y][x + 1]) {
                ("└", "┐") => (x, x + 1),
                ("┌", "┘") => (x + 1, x),
                _ => continue,
            };
            let before = x.checked_sub(1).and_then(|i| rows[y].get(i)).copied();
            if before.is_some_and(|c| c != " ") || rows[y].get(x + 2).is_some_and(|&c| c != " ") {
                continue;
            }
            let mut e = y + 1;
            while rows.get(e).and_then(|r| r.get(t)) == Some(&"│") {
                e += 1;
            }
            if rows.get(e).and_then(|r| r.get(t)) != Some(&"▾")
                || rows[e].get(s) != Some(&"─")
                || (y + 1..e).any(|k| rows[k].get(s).is_some_and(|&c| c != " "))
            {
                continue;
            }
            for row in &mut rows[y..e] {
                if row.len() <= s {
                    row.resize(s + 1, " ");
                }
                row[s] = "│";
                row[t] = " ";
            }
            rows[e][s] = "▾";
            rows[e][t] = "─";
        }
    }
}

// mermaid-text writes some edge labels flush against their line (│No).
// Leave one blank cell between a line and its label.
fn pad_labels(rows: &mut [Vec<&str>]) {
    let word = |c: &str| c.chars().next().is_some_and(char::is_alphanumeric);
    for row in rows.iter_mut() {
        let mut x = 0;
        while x + 1 < row.len() {
            if row[x] == "│" && word(row[x + 1]) {
                let end = match (x + 1..row.len()).find(|&i| !word(row[i])) {
                    Some(end) => end,
                    None => {
                        row.push(" ");
                        row.len() - 1
                    }
                };
                if row[end] == " " && row.get(end + 1).is_none_or(|&c| c == " ") {
                    row[x + 1..=end].rotate_right(1);
                    x = end;
                }
            }
            x += 1;
        }
    }
}

pub(super) fn finish(drawing: &str) -> String {
    let mut rows: Vec<_> = drawing.lines().map(cells).collect();
    join_rounded_sides(&mut rows);
    join_cylinder_lids(&mut rows);
    straighten(&mut rows);
    pad_labels(&mut rows);
    let mut result = Vec::new();
    for (y, row) in rows.iter().enumerate() {
        let mut line = String::new();
        let mut above = false;
        let mut below = false;
        for (x, glyph) in row.iter().enumerate() {
            let left = x.checked_sub(1).and_then(|i| row.get(i)).copied();
            let right = row.get(x + 1).copied();
            let up = y.checked_sub(1).and_then(|i| rows[i].get(x)).copied();
            let down = rows.get(y + 1).and_then(|r| r.get(x)).copied();
            let on_border = left == Some("─") || right == Some("─");
            line.push_str(match *glyph {
                // Rounded decision corners; a branch at a corner needs a tee.
                "╱" | "╲" if left == Some("─") && right == Some("─") => {
                    if down == Some("│") { "┬" } else { "┴" }
                }
                "╱" if right == Some("─") => "╭",
                "╲" if right == Some("─") => "╰",
                "╲" if left == Some("─") => "╮",
                "╱" if left == Some("─") => "╯",
                "▾" if on_border && up.is_some_and(points_down) => {
                    above = true;
                    "─"
                }
                "▴" if on_border && down.is_some_and(points_up) => {
                    below = true;
                    "─"
                }
                "▸" if right == Some("│") => "►",
                "◂" if left == Some("│") => "◄",
                "─" if matches!(down, Some("│" | "└" | "┘")) => "┬",
                "─" if matches!(up, Some("│" | "┌" | "┐")) => "┴",
                "│" if right == Some("─") => "├",
                "│" if left == Some("─") => "┤",
                other => other,
            });
        }
        // Long straight runs add scrollback without conveying more information.
        if line.chars().all(|c| matches!(c, ' ' | '│')) && result.last() == Some(&line) {
            continue;
        }
        if above {
            result.push(tips(row, true));
        }
        result.push(line.trim_end().to_owned());
        if below {
            result.push(tips(row, false));
        }
    }
    result.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connects_decision_branches_and_keeps_loop_outside_arrows() {
        let source = "flowchart TD\nA[Start] --> B{Does it work?}\nB -->|Yes| C[Done]\nB -->|No| D[Fix it]\nD --> B";
        let drawing = finish(&mermaid_text::render(source).unwrap());
        assert!(drawing.contains("└───┬───┘"), "{drawing}");
        assert!(drawing.contains("╭───────────────╮"), "{drawing}");
        assert!(drawing.contains("╰──────┬─┬──────╯"), "{drawing}");
        assert!(
            drawing
                .lines()
                .any(|line| line.matches('▼').count() == 2 && line.ends_with('│')),
            "{drawing}"
        );
        assert!(!drawing.contains("─▼"));
    }

    #[test]
    fn joins_pill_borders_without_touching_label_parentheses() {
        let source = "flowchart LR\nA([Start]) --> B([Buy (one)])";
        let drawing = finish(&mermaid_text::render(source).unwrap());
        assert!(
            drawing.contains("│  Start  ├────►│  Buy (one)  │"),
            "{drawing}"
        );
    }

    #[test]
    fn aligns_only_an_isolated_start() {
        let mut drawing =
            super::super::draw("stateDiagram-v2\ndirection TB\n[*] --> Idle", 60).unwrap();
        let mut lines = drawing.lines();
        let dot = lines.next().unwrap();
        assert_eq!(dot.trim(), "●");
        assert_eq!(dot.find('●'), lines.nth(1).unwrap().find('▼'));
        drawing = "╭─────╮\n│  ●  │\n╰──┬──╯\n   │ Begin\n   ▼".into();
        align_start(&mut drawing);
        assert!(drawing.contains("Begin"));
    }

    #[test]
    fn joins_cylinder_lids_to_walls() {
        let source = "flowchart TD\nA[In] --> B[(Alert store)] --> C[(DB)]";
        let drawing = finish(&mermaid_text::render(source).unwrap());
        let lids = drawing
            .lines()
            .filter(|l| l.trim().starts_with('├') && l.trim().ends_with('┤'))
            .count();
        assert_eq!(lids, 2, "{drawing}");
        assert_eq!(drawing.matches('▼').count(), 2, "{drawing}");
        assert!(!drawing.contains("│ ─"), "{drawing}");
        let pill = "╭────╮\n│ ── │\n╰────╯";
        assert_eq!(finish(pill), pill);
        println!("{drawing}");
    }

    #[test]
    fn straightens_one_column_jogs_and_pads_labels() {
        let source = "flowchart TD\nA[Wake up] --> B{Weekday?}\nB -->|Yes| C[Espresso]\nB -->|No| D[Pour-over]\nC --> E[Enjoy]\nD --> E";
        let drawing = finish(&mermaid_text::render(source).unwrap());
        assert!(
            !drawing.contains("└┐") && !drawing.contains("┌┘"),
            "{drawing}"
        );
        assert!(drawing.contains("│ No"), "{drawing}");
        assert_eq!(drawing.matches('▼').count(), 5, "{drawing}");
        assert_eq!(pad_test("│No  "), "│ No ");
        assert_eq!(pad_test("│No│"), "│No│");
    }

    fn pad_test(line: &str) -> String {
        let mut rows = vec![cells(line)];
        pad_labels(&mut rows);
        rows[0].concat()
    }

    #[test]
    fn preserves_labels_and_aligns_wide_cells() {
        assert_eq!(finish("│ Show ▾ menu │"), "│ Show ▾ menu │");
        assert_eq!(finish("界 │\n ┌─▾─┐"), "界 │\n   ▼\n ┌───┐");
        assert_eq!(
            finish("└─▴─┘\n  │\n  │\n  │\n┌───┐"),
            "└───┘\n  ▲\n  │\n┌─┴─┐"
        );
    }
}
