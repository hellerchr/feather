//! Cyclic workflows with a shared recovery state. Route all transitions to
//! the same destination along one rail, with a label at each departure.
use super::{
    flow,
    lanes::{draw_node, emit},
};
use mermaid_text::{Node, NodeShape, parser::state};
use unicode_width::UnicodeWidthStr;

struct Step<'a> {
    node: &'a Node,
    radius: usize,
    label: &'a str,
    returning: bool,
    branch: Option<&'a str>,
}

pub(super) fn draw(source: &str, width: usize) -> Option<String> {
    let graph = state::parse(source).ok()?;
    if !graph.subgraphs.is_empty()
        || graph.nodes.len() > 64
        || source
            .lines()
            .any(|l| l.trim_start().starts_with("direction ") && !l.trim().ends_with("TB"))
        || graph.nodes.iter().any(|n| n.label.contains('\n'))
        || graph
            .edges
            .iter()
            .any(|e| e.label.as_deref().is_some_and(|s| s.contains('\n')))
    {
        return None;
    }
    let exits = |id: &str| {
        graph
            .edges
            .iter()
            .filter(|e| e.from == id)
            .collect::<Vec<_>>()
    };
    let [start] = exits("__start__")[..] else {
        return None;
    };
    if start.label.is_some() || !exits("__end__").is_empty() {
        return None;
    }
    let hub = &start.to;
    let mut current = hub;
    let mut steps = vec![];
    // A shared recovery node feeds directly back into the hub. Identify
    // it by its incoming edges, not by the order of the declarations.
    let recovery = &graph
        .nodes
        .iter()
        .find(|n| {
            &n.id != hub
                && graph.edges.iter().filter(|e| e.to == n.id).count() > 1
                && matches!(exits(&n.id).as_slice(), [e] if &e.to == hub)
        })?
        .id;
    let mut end = None;
    let mut left = 0;
    let mut right = 0;
    loop {
        let node = graph.node(current)?;
        if node.shape != NodeShape::Rounded || steps.iter().any(|s: &Step| s.node.id == node.id) {
            return None;
        }
        let radius = node.label.width() / 2 + 2;
        let mut forward = None;
        let mut branch = None;
        for edge in exits(current) {
            let label = edge.label.as_deref().unwrap_or("");
            if edge.to == "__end__" && current == hub && end.is_none() {
                end = Some(label);
            } else if &edge.to == recovery {
                if current == hub || branch.replace(label).is_some() {
                    return None;
                }
            } else if forward.is_none() {
                forward = Some(edge);
            } else {
                return None;
            }
        }
        let edge = forward?;
        let label = edge.label.as_deref().unwrap_or("");
        let returning = edge.to == *hub;
        if returning && current == hub {
            return None;
        }
        left = left.max(radius + 4 + if returning { label.width() } else { 0 });
        right = right.max(radius + 4 + branch.unwrap_or("").width());
        if !returning {
            right = right.max(label.width() + 3);
        }
        steps.push(Step {
            node,
            radius,
            label,
            returning,
            branch,
        });
        if returning {
            if current == recovery {
                break;
            }
            current = recovery;
        } else {
            current = &edge.to;
        }
    }
    // Account for every node, including both pseudo-states, before drawing.
    let end = end?;
    if steps.len() + 2 != graph.nodes.len() || steps.len() < 3 {
        return None;
    }
    render(steps, end, left, right, width)
}

fn render(steps: Vec<Step>, end: &str, left: usize, right: usize, width: usize) -> Option<String> {
    let last = 4 + (steps.len() - 2) * 6 + 4;
    let rail = left + right;
    let cols = (rail + 1).max(left + steps[0].radius + end.width() + 5);
    if cols * (last + 2) > super::MAX_OUTPUT {
        return None;
    }
    let mut grid = vec![vec![" "; cols]; last + 2];
    grid[0][left] = "●";
    grid[1][left] = "│";
    grid[2][left] = "▼";
    let first_branch = steps.iter().position(|s| s.branch.is_some())? * 6 + 4;
    for row in &mut grid[5..last] {
        row[0] = "│";
    }
    for row in &mut grid[first_branch + 1..last] {
        row[rail] = "│";
    }
    for (
        i,
        Step {
            node,
            radius: r,
            label,
            returning,
            branch,
        },
    ) in steps.into_iter().enumerate()
    {
        let y = (4 + 6 * i).min(last);
        draw_node(&mut grid, node, left, y, r);
        let (lo, hi) = (left - r, left + r);
        if i == 0 {
            grid[y][0] = "┌";
            grid[y][1..lo - 1].fill("─");
            grid[y][lo - 1] = "►";
            grid[y][hi] = "├";
            grid[y][hi + 1] = "─";
            grid[y][hi + 2] = end;
            grid[y][hi + 2 + end.width()] = "─";
            grid[y][hi + 3 + end.width()] = "►";
            grid[y][hi + 4 + end.width()] = "◉";
        }
        if returning {
            grid[y][0] = if y == last { "└" } else { "├" };
            grid[y][1..lo].fill("─");
            grid[y][lo] = "┤";
            if !label.is_empty() {
                grid[y][lo - label.width() - 1..lo - 1].fill(" ");
                grid[y][lo - label.width() - 1] = label;
            }
        } else {
            grid[y + 1][left] = "┬";
            grid[y + 2][left] = "│";
            grid[y + 3][left] = "│";
            grid[y + 3][left + 2] = label;
            grid[y + 4][left] = "▼";
        }
        if let Some(text) = branch {
            grid[y][hi] = "├";
            grid[y][hi + 1..rail].fill("─");
            grid[y][rail] = if y == first_branch { "┐" } else { "┤" };
            if !text.is_empty() {
                grid[y][hi + 2..hi + 2 + text.width()].fill(" ");
                grid[y][hi + 2] = text;
            }
        }
        if y == last {
            grid[y][rail] = "┘";
            grid[y][hi + 2..rail].fill("─");
            grid[y][hi + 1] = "◄";
        }
    }
    let drawing = emit(grid, cols)?;
    if cols <= width {
        return Some(drawing);
    }
    // Never fall back to a lossy routed graph for a known layout. The
    // caller will show the source if even the compact version is too wide.
    flow::compact(&drawing, false).or(Some(drawing))
}

#[cfg(test)]
mod tests {
    use super::*;

    const COFFEE: &str = "stateDiagram-v2
[*] --> Idle
Idle --> Heating : Insert coin
Heating --> Ready : Temperature reached
Ready --> Brewing : Select coffee
Brewing --> Dispensing : Coffee brewed
Dispensing --> Idle : Cup collected
Heating --> Error : Overheating
Brewing --> Error : Out of water
Error --> Idle : Reset
Idle --> [*] : Power off";

    #[test]
    fn keeps_both_rails_clear_of_transition_labels() {
        let graph = state::parse(COFFEE).unwrap();
        for width in [47, 54, 80, 120] {
            let drawing = super::super::draw(COFFEE, width).unwrap();
            assert!(drawing.lines().all(|l| l.width() <= width));
            for label in graph.edges.iter().filter_map(|e| e.label.as_deref()) {
                assert_eq!(drawing.matches(label).count(), 1, "{drawing}");
            }
            assert!(drawing.contains("►│ Idle  ├─Power off─►◉"));
            assert!(drawing.contains("│ Temperature reached │"));
            assert!(drawing.contains("Cup collected─┤ Dispensing"));
            assert!(drawing.contains("Reset─┤ Error │◄"));
            let rows: Vec<_> = drawing.lines().collect();
            assert!(rows[5..32].iter().all(|l| l.starts_with(['│', '├'])));
            assert!(
                rows[11..32]
                    .iter()
                    .all(|l| l.width() == 47 && l.ends_with(['│', '┤']))
            );
        }
        let narrow = super::super::draw(COFFEE, 42).unwrap();
        assert!(super::super::text_rows(&narrow, 42).is_none());
    }

    #[test]
    fn rejects_extra_branches_instead_of_dropping_them() {
        assert!(draw(&format!("{COFFEE}\nReady --> Idle : Cancel"), 80).is_none());
        assert!(draw(&COFFEE.replace("v2", "v2\ndirection LR"), 80).is_none());
    }
}
