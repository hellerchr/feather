//! Ordered trees with an optional shared sink. Reserve a column for each
//! leaf (including direct shortcuts to the sink) so paths never cross.
use super::{Graph, Plan, draw_node, emit};
use unicode_width::UnicodeWidthStr;

// A second parent is only allowed at a single terminal node. The plan
// already guarantees that all nodes are reachable from its first node.
fn tree(plan: &Plan<'_>) -> Option<(usize, Option<usize>)> {
    let exits = &plan.exits;
    if !exits.iter().any(|e| e.len() > 1) {
        return None;
    }
    let incoming = &plan.incoming;
    let root = plan.order[0];
    let mut joins = (0..exits.len()).filter(|&i| incoming[i] > 1);
    let sink = joins.next();
    if incoming[root] != 0 || joins.next().is_some() || sink.is_some_and(|i| !exits[i].is_empty()) {
        return None;
    }

    Some((root, sink))
}

pub(super) fn draw(
    graph: &Graph,
    plan: &Plan<'_>,
    radii: &[usize],
    width: usize,
) -> Option<String> {
    let (root, sink) = tree(plan)?;
    let mut radius = radii.to_vec();
    let exits = &plan.exits;

    // Children of a node occupy adjacent spans. A shortcut uses a virtual
    // child with no box, kept clear all the way down to the final join.
    let mut span = vec![0; exits.len()];
    let mut child_width = vec![0; exits.len()];
    for &i in plan.order.iter().rev() {
        radius[i] = radius[i].max(exits[i].len()).max(plan.incoming[i]);
        let mut total = 0usize;
        for &(j, edge) in &exits[i] {
            let label = edge.label.as_deref().unwrap_or("");
            if label.contains('\n') {
                return None;
            }
            total += branch_width(span[j], label) + 2;
        }
        child_width[i] = total.saturating_sub(2);
        // Each incoming edge to the join needs only a lane, not another box.
        if Some(i) != sink {
            span[i] = (2 * radius[i] + 1).max(child_width[i]);
        }
    }
    let cols = span[root];
    if cols > width || sink.is_some_and(|i| 2 * radius[i] + 1 > cols) {
        return None;
    }

    let mut row = vec![1; exits.len()];
    let mut tip = vec![0; exits.len()];
    let height = place_rows(plan, sink, &mut row, &mut tip);
    if cols * height > super::super::MAX_OUTPUT {
        return None;
    }
    let mut grid = vec![vec![" "; cols]; height];
    let mut center = vec![cols / 2; exits.len()];
    let mut ends = vec![];
    for &i in &plan.order {
        let n = exits[i].len();
        let mut left = center[i] - child_width[i] / 2;
        for (k, &(j, edge)) in exits[i].iter().enumerate() {
            let label = edge.label.as_deref().unwrap_or("");
            let size = branch_width(span[j], label);
            let x = left + size / 2;
            left += size + 2;
            let port = center[i] + 2 * k + 1 - n;
            let bend = row[i] + 2 + k.min(n - 1 - k);
            grid[row[i] + 1][port] = "┬";
            route(&mut grid, port, row[i] + 1, bend, x, tip[i])?;
            if Some(j) == sink {
                ends.push((x, tip[i]));
                grid[tip[i]][x] = "│";
            } else {
                center[j] = x;
                grid[tip[i]][x] = "▼";
            }
            if !label.is_empty() {
                let start = if x < center[root] {
                    x - label.width() - 1
                } else {
                    x + 2
                };
                grid[tip[i] - 1][start] = label;
            }
        }
    }
    if let Some(i) = sink {
        // Center the join on its incoming lanes, not on unrelated leaves.
        ends.sort_unstable();
        let n = ends.len();
        center[i] =
            ((ends[n / 2].0 + ends[(n - 1) / 2].0) / 2).clamp(radius[i], cols - radius[i] - 1);
        for (k, (x, y)) in ends.into_iter().enumerate() {
            let port = center[i] + 2 * k + 1 - n;
            let bend = row[i] - 3 - k.min(n - 1 - k);
            route(&mut grid, x, y, bend, port, row[i] - 2)?;
            grid[row[i] - 2][port] = "▼";
        }
    }
    for (i, node) in graph.nodes.iter().enumerate() {
        draw_node(&mut grid, node, center[i], row[i], radius[i]);
    }
    emit(grid, width)
}

// Reserve room between layers for the bends, labels and arrowheads.
// row[i] is the center of box i; tip[i] is the row of its outgoing arrows.
fn place_rows(plan: &Plan<'_>, sink: Option<usize>, row: &mut [usize], tip: &mut [usize]) -> usize {
    let exits = &plan.exits;
    let mut height = 0;
    for &i in &plan.order {
        if Some(i) == sink {
            continue;
        }
        height = height.max(row[i] + 2);
        let labelled = exits[i].iter().any(|(_, e)| e.label.is_some());
        tip[i] = row[i] + 3 + exits[i].len() / 2 + usize::from(labelled);
        for &(j, _) in &exits[i] {
            if Some(j) == sink {
                height = height.max(tip[i]);
            } else {
                row[j] = tip[i] + 2;
            }
        }
    }
    if let Some(i) = sink {
        row[i] = height + plan.incoming[i].div_ceil(2) + 3;
        height = row[i] + 2;
    }
    height
}

// Leave a blank cell between the line and a label on either side.
fn branch_width(span: usize, label: &str) -> usize {
    span.max(2 * label.width() + 3)
}

fn route(
    grid: &mut [Vec<&str>],
    x: usize,
    y: usize,
    bend: usize,
    target: usize,
    end: usize,
) -> Option<()> {
    if y >= bend || bend >= end {
        return None;
    }
    let put = |grid: &mut [Vec<&str>], r: usize, c: usize, s: &'static str| {
        let cell = &mut grid[r][c];
        if *cell != " " {
            return None;
        }
        *cell = s;
        Some(())
    };
    for r in y + 1..bend {
        put(grid, r, x, "│")?;
    }
    if x == target {
        put(grid, bend, x, "│")?;
    } else {
        put(grid, bend, x, if x < target { "└" } else { "┘" })?;
        for c in x.min(target) + 1..x.max(target) {
            put(grid, bend, c, "─")?;
        }
        put(grid, bend, target, if x < target { "┐" } else { "┌" })?;
    }
    for r in bend + 1..end {
        put(grid, r, target, "│")?;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::super::draw;
    use unicode_width::UnicodeWidthStr;

    const DEPS: &str = "flowchart TD
interface --> agent
agent --> tools
agent --> model
agent --> catalog
agent --> conversation
tools --> core
model --> account
model --> core
account --> core
conversation --> core";

    #[test]
    fn shortcuts_join_without_crossings_or_missing_tips() {
        let output = draw(DEPS, 60).unwrap();
        assert_eq!(output.matches('▼').count(), 10, "{output}");
        assert!(!output.contains('┼'));
        assert_eq!(output.lines().rev().nth(3).unwrap().trim(), "▼ ▼ ▼ ▼");
        assert!(output.lines().all(|l| l.width() <= 60 && !l.ends_with(' ')));
        assert!(draw(DEPS, 30).is_none());
        assert!(draw(&DEPS.replace("tools -->", "tools -.->"), 80).is_none());
    }

    #[test]
    fn labels_stay_next_to_their_own_branch() {
        let source = "flowchart TD\nA[Wake up] --> B{Weekday?}\nB -->|Yes| C[Espresso]\nB -->|No| D[Pour-over]\nC --> E[Enjoy]\nD --> E";
        let output = draw(source, 40).unwrap();
        assert!(
            output.contains("Yes │") && output.contains("│ No"),
            "{output}"
        );
        assert_eq!(output.matches('▼').count(), 5);
        let tree = source.split("\nC -->").next().unwrap();
        assert_eq!(draw(tree, 40).unwrap().matches('▼').count(), 3);
    }
}
