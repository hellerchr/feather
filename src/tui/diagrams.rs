//! Mermaid fences drawn as selectable Unicode text. Only Feather may supply
//! terminal controls.
use super::{editor::paint, markdown, theme};
use mermaid_text::detect::{DiagramKind, detect};
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
use std::{
    env,
    io::{Read, Seek, Write},
    ops::Range,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    time::Duration,
};
use unicode_width::UnicodeWidthStr;
use wait_timeout::ChildExt;

mod flow;
mod lanes;
mod states;

const MAX_FENCES: usize = 10;
const MAX_SOURCE: usize = 16 * 1024;
const MAX_OUTPUT: usize = 1024 * 1024;

// Run layout in a separate process: model-generated graphs can be expensive
// even with a small source. The parent bounds runtime; the worker limits its resources.
pub(crate) fn render_diagram(width: std::num::NonZeroU16) -> anyhow::Result<()> {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    for (resource, cap) in [(Resource::Core, 0), (Resource::As, 512 * 1024 * 1024)] {
        let cap = Some(getrlimit(resource).current.unwrap_or(cap).min(cap));
        setrlimit(
            resource,
            Rlimit {
                current: cap,
                maximum: cap,
            },
        )?;
    }
    let source = std::io::read_to_string(std::io::stdin().take(MAX_SOURCE as u64 + 1))?;
    anyhow::ensure!(source.len() <= MAX_SOURCE);
    let drawing = draw(&source, width.get().into())?;
    anyhow::ensure!(drawing.len() <= MAX_OUTPUT);
    print!("{drawing}");
    Ok(())
}

fn draw(source: &str, width: usize) -> anyhow::Result<String> {
    let kind = detect(source)?;
    // Sideways branches put labels on corners and beside the decision.
    // Labelled flowcharts read better top-down, where each branch has its own line.
    if kind == DiagramKind::Flowchart
        && mermaid_text::parser::parse(source)
            .is_ok_and(|g| g.edges.iter().any(|e| e.label.is_some()))
        && let Some(vertical) = vertical_source(source, kind)
    {
        return draw(&vertical, width);
    }
    if kind == DiagramKind::State
        && let Some(drawing) = states::draw(source, width)
    {
        return Ok(drawing);
    }
    if kind == DiagramKind::Flowchart
        && let Some(drawing) = lanes::draw(source, width)
    {
        return Ok(drawing);
    }
    let mut drawing = mermaid_text::render_with_width(source, Some(width))?;
    anyhow::ensure!(drawing.len() <= MAX_OUTPUT);
    let fits = |s: &str| s.lines().all(|l| l.trim_end().width() <= width);
    if kind == DiagramKind::Sequence {
        // The block shading also fills the spaces inside message labels.
        if !source.contains('░') {
            drawing = drawing.replace('░', " ");
        }
        if !fits(&drawing)
            && let Some(compact) = flow::compact(&drawing, true)
        {
            return Ok(compact);
        }
    }
    if matches!(kind, DiagramKind::Flowchart | DiagramKind::State) {
        if !fits(&drawing)
            && let Some(vertical) = vertical_source(source, kind)
        {
            let alternative = mermaid_text::render_with_width(&vertical, Some(width))?;
            anyhow::ensure!(alternative.len() <= MAX_OUTPUT);
            drawing = alternative;
        }
        drawing = flow::finish(&drawing);
        if kind == DiagramKind::State {
            flow::align_start(&mut drawing);
        }
        if !fits(&drawing)
            && let Some(compact) = flow::compact(&drawing, false)
        {
            return Ok(compact);
        }
    }
    Ok(drawing)
}

fn vertical_source(source: &str, kind: DiagramKind) -> Option<String> {
    let mut lines = source.lines();
    let header = lines
        .find(|l| !l.trim().is_empty() && !l.trim_start().starts_with("%%"))?
        .trim();
    let vertical = match kind {
        DiagramKind::State => format!("{header}\ndirection TB"),
        DiagramKind::Flowchart => {
            let direction = header.split_whitespace().nth(1)?.trim_end_matches(';');
            match direction {
                "LR" => header.replacen("LR", "TD", 1),
                "RL" => header.replacen("RL", "BT", 1),
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(
        std::iter::once(vertical.as_str())
            .chain(lines)
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

// A seekable input avoids deadlocking on full pipes. Bound each layout.
fn filter(args: &[&str], input: &[u8]) -> Option<Vec<u8>> {
    let mut file = tempfile::tempfile().ok()?;
    file.write_all(input).ok()?;
    file.rewind().ok()?;
    let mut output = tempfile::tempfile().ok()?;
    let mut child = Command::new(args[0])
        .args(&args[1..])
        .process_group(0)
        .stdin(file)
        .stdout(output.try_clone().ok()?)
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    match child.wait_timeout(Duration::from_secs(3)) {
        Ok(Some(status)) if status.success() => (),
        Ok(Some(_)) => return None,
        _ => {
            let _ = crate::cancel::kill_group(&mut child);
            return None;
        }
    }
    output.rewind().ok()?;
    let mut bytes = Vec::new();
    output.read_to_end(&mut bytes).ok()?;
    (!bytes.is_empty()).then_some(bytes)
}

// Save the executable path before a rebuild can replace the running binary.
pub(super) static WORKER: std::sync::LazyLock<Option<std::path::PathBuf>> =
    std::sync::LazyLock::new(|| env::current_exe().ok());

fn layout_text(graph: &str, width: usize) -> Option<String> {
    let exe = WORKER.as_ref()?;
    let output = filter(
        &[exe.to_str()?, "--render-diagram", &width.to_string()],
        graph.as_bytes(),
    )?;
    String::from_utf8(output).ok()
}

// Keep labels in the terminal foreground; only the geometry takes the accent.
fn style_line(line: &str) -> String {
    if !super::color_enabled() {
        return line.to_owned();
    }
    let mut out = String::new();
    let mut start = 0;
    let mut accent = false;
    for (i, c) in line.char_indices().chain([(line.len(), ' ')]) {
        let stroke = matches!(
            c,
            '─'..='╿' | '▲' | '▼' | '►' | '◄' | '▸' | '◂' | '▾' | '▴' | '●' | '◉'
        );
        if stroke != accent {
            let run = &line[start..i];
            if accent {
                out.push_str(&paint(theme::accent(), run));
            } else {
                out.push_str(run);
            }
            start = i;
            accent = stroke;
        }
    }
    out.push_str(&line[start..]);
    out
}

fn text_rows(drawing: &str, width: usize) -> Option<Vec<String>> {
    if drawing.trim().is_empty() {
        return None;
    }
    drawing
        .lines()
        .map(|line| {
            let line = line.trim_end();
            (!line.chars().any(char::is_control) && line.width() <= width).then(|| style_line(line))
        })
        .collect()
}

// Keep only width-independent data in history. A failed render at one width
// can still succeed after a resize.
#[derive(Default)]
pub(super) struct Diagrams(Vec<(Range<usize>, String)>);

fn enabled() -> bool {
    matches!(env::var("FEATHER_DIAGRAMS").as_deref(), Err(_) | Ok("text"))
}

impl Diagrams {
    pub fn prepare(source: &str) -> Self {
        if !source.contains("mermaid") || !enabled() {
            return Self::default();
        }
        Self::collect(source)
    }

    fn collect(source: &str) -> Self {
        let mut diagrams = Vec::new();
        let mut depth = 0;
        let mut events = Parser::new(source).into_offset_iter();
        let mut attempts = 0;
        while let Some((event, range)) = events.next() {
            match event {
                Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(ref info)))
                    if depth == 0 && info.split_whitespace().next() == Some("mermaid") =>
                {
                    let mut code = String::new();
                    // Markdown also emits End at EOF for an open fence. Only
                    // a real closer extends the block past its last text event.
                    let mut content_end = range.start;
                    for (event, span) in events.by_ref() {
                        match event {
                            Event::Text(text) => {
                                content_end = span.end;
                                code.push_str(&text);
                            }
                            Event::End(TagEnd::CodeBlock) => break,
                            _ => (),
                        }
                    }
                    if content_end < range.end
                        && code.len() <= MAX_SOURCE
                        && !code.trim().is_empty()
                    {
                        diagrams.push((range, code));
                    }
                    attempts += 1;
                    if attempts == MAX_FENCES {
                        break;
                    }
                }
                Event::Start(_) => depth += 1,
                Event::End(_) => depth -= 1,
                _ => (),
            }
        }
        Self(diagrams)
    }

    pub fn bytes(&self) -> usize {
        self.0.iter().map(|(_, graph)| graph.len()).sum()
    }

    pub fn rows(&self, source: &str, width: usize) -> Vec<String> {
        self.rows_with(
            source,
            |graph| text_rows(&layout_text(graph, width)?, width),
            width,
        )
    }

    fn rows_with(
        &self,
        source: &str,
        mut render: impl FnMut(&str) -> Option<Vec<String>>,
        width: usize,
    ) -> Vec<String> {
        let text = |s: &str| markdown::styled_lines(&markdown::render(s, width), width);
        let mut rows = vec![];
        let mut start = 0;
        for (range, graph) in &self.0 {
            if let Some(rendered) = render(graph) {
                rows.extend(text(&source[start..range.start]));
                rows.extend(rendered);
                start = range.end;
            }
        }
        rows.extend(text(&source[start..]));
        rows
    }
}

// Keep successful and failed layouts across deltas, not across resizes.
#[derive(Default)]
pub(super) struct Preview {
    width: usize,
    layouts: std::collections::HashMap<String, Option<String>>,
}

impl Preview {
    pub fn rows(&mut self, source: &str, width: usize) -> Vec<String> {
        if self.width != width {
            self.layouts.clear();
            self.width = width;
        }
        let diagrams = Diagrams::prepare(source);
        self.layouts
            .retain(|graph, _| diagrams.0.iter().any(|(_, g)| g == graph));
        diagrams.rows_with(
            source,
            |graph| {
                let drawing = self
                    .layouts
                    .entry(graph.to_owned())
                    .or_insert_with(|| layout_text(graph, width));
                text_rows(drawing.as_deref()?, width)
            },
            width,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_the_actual_closing_fence() {
        for fence in ["```", "~~~~"] {
            let mut source = format!("{fence}mermaid\nflowchart TD\nA --> B");
            for delta in ["", "\n", &fence[1..]] {
                source.push_str(delta);
                assert!(Diagrams::collect(&source).0.is_empty());
            }
            source.push_str(&fence[..1]);
            assert_eq!(Diagrams::collect(&source).0.len(), 1);
        }
    }

    #[test]
    fn mixed_reply_keeps_later_state_diagrams() {
        let source = format!(
            "{} ```mermaid\nstateDiagram-v2\nIdle --> Working\n```",
            "```mermaid\nflowchart TD\nA --> B\n```\n".repeat(4)
        );
        let diagrams = Diagrams::collect(&source);
        assert_eq!(diagrams.0.len(), 5);
    }

    #[test]
    fn narrow_layouts_keep_labels_and_arrows() {
        for (source, width, labels) in [
            (
                "sequenceDiagram\nUser->>App: Sign in\nApp->>API: Submit credentials\nAPI->>Database: Verify user\nalt Valid credentials\nAPI-->>App: Session token\nApp-->>User: Welcome back!\nelse Invalid credentials\nApp-->>User: Try again\nend",
                75,
                ["Database", "Session token", "◂", "▸"],
            ),
            (
                "flowchart LR\nA[Receive] --> B[Process] --> C[Validate] --> D[Publish]",
                24,
                ["Receive", "Process", "Publish", "▼"],
            ),
            (
                "stateDiagram-v2\n[*] --> Idle\nIdle --> Walking: Move\nWalking --> Running: Sprint\nRunning --> Jumping: Jump",
                30,
                ["Idle", "Walking", "Sprint", "Jumping"],
            ),
        ] {
            let drawing = draw(source, width).unwrap();
            assert!(text_rows(&drawing, width).is_some(), "{drawing}");
            for label in labels {
                assert!(drawing.contains(label), "{drawing}");
            }
        }
    }

    #[test]
    fn isolates_top_level_diagrams_and_keeps_failed_fences() {
        let source = "before\n```mermaid\nflowchart TD\nA --> B\n```\n\n> ```mermaid\n> nested\n> ```\n\n~~~mermaid\nbad\n~~~\n\n```rust\nlet a = 1;\n```";
        let diagrams = Diagrams::collect(source);
        let graphs: Vec<_> = diagrams.0.iter().map(|(_, g)| g.as_str()).collect();
        assert_eq!(graphs, ["flowchart TD\nA --> B\n", "bad\n"]);
        assert_eq!(
            &source[diagrams.0[0].0.clone()],
            "```mermaid\nflowchart TD\nA --> B\n```"
        );
        assert_eq!(
            diagrams.rows_with(source, |_| None, 80),
            markdown::styled_lines(&markdown::render(source, 80), 80)
        );
    }

    #[test]
    fn limits_attempts_even_when_diagrams_fail() {
        let source = format!(
            "```mermaid\n{}\n```\n{}",
            "x".repeat(MAX_SOURCE),
            "```mermaid\nbad\n```\n".repeat(MAX_FENCES)
        );
        assert_eq!(Diagrams::collect(&source).0.len(), MAX_FENCES - 1);
    }

    #[test]
    fn text_rejects_controls_and_overflow_without_wrapping() {
        assert!(text_rows("│界│", 3).is_none());
        assert!(text_rows("│界│", 4).is_some());
        assert!(text_rows("bad\x1b[2J", 80).is_none());
        assert!(text_rows("bad\x07", 80).is_none());
    }
}
