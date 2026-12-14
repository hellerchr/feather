//! Compact top-down workflows. Keep the longest path straight and route
//! shortcuts and retries outside it. Leave other graph shapes to mermaid-text.
use mermaid_text::{Direction, Edge, EdgeEndpoint, EdgeStyle, Graph, Node, NodeShape, parser};
use unicode_width::UnicodeWidthStr;

mod branches;

pub(super) fn draw(source: &str, width: usize) -> Option<String> {
    let graph = parser::parse(source).ok()?;
    if graph.nodes.is_empty()
        || graph.direction != Direction::TopToBottom
        || !graph.subgraphs.is_empty()
        || graph.nodes.len() > 64
        || graph.edges.len() + 1 < graph.nodes.len()
    {
        return None;
    }
    let nodes = &graph.nodes;
    let plan = plan(&graph)?;
    let mut radius = vec![];
    for n in nodes {
        if !matches!(
            n.shape,
            NodeShape::Rectangle | NodeShape::Rounded | NodeShape::Diamond | NodeShape::Stadium
        ) || n.label.contains('\n')
        {
            return None;
        }
        radius.push((n.label.width() / 2 + 2).max(3));
    }
    if !plan.retry.iter().any(Option::is_some)
        && let Some(drawing) = branches::draw(&graph, &plan, &radius, width)
    {
        return Some(drawing);
    }
    if graph.edges.len() < nodes.len() {
        return None;
    }
    let mut y = vec![0; nodes.len()];
    let mut row = 1;
    for &i in &plan.order {
        y[i] = row;
        row += 5 + usize::from(plan.exits[i].iter().any(|(_, e)| e.label.is_some()));
    }
    let r = *radius.iter().max()?;
    let gap = graph
        .edges
        .iter()
        .filter_map(|e| e.label.as_deref())
        .map(str::width)
        .max()
        .unwrap_or(0)
        + 3;
    // A retry shares its row with the next step. Leave two cells for
    // its return path and at least one clear cell between the boxes.
    let mut center = 2 * r + gap + 2;
    for pair in plan.order.windows(2) {
        for &(j, _) in &plan.exits[pair[0]] {
            if plan.retry[j].is_some() {
                center = center.max(2 * radius[j] + radius[pair[1]] + 4);
            }
        }
    }
    if center > width || row * center * 2 > super::MAX_OUTPUT {
        return None;
    }
    let mut grid = vec![vec![" "; 2 * center + 1]; row];
    let mut x = vec![center; nodes.len()];
    route(&plan, &mut grid, &mut x, &mut y, &radius, center, r + gap)?;
    for (i, node) in nodes.iter().enumerate() {
        if y[i] == 0 {
            return None;
        }
        draw_node(&mut grid, node, x[i], y[i], radius[i]);
    }
    emit(grid, width)
}

fn route<'a>(
    plan: &Plan<'a>,
    grid: &mut [Vec<&'a str>],
    x: &mut [usize],
    y: &mut [usize],
    radius: &[usize],
    center: usize,
    inner: usize,
) -> Option<()> {
    let Plan {
        order,
        exits,
        retry,
        ..
    } = plan;
    let row = grid.len();
    // Reserve one clear lane on each side. Never overwrite another route.
    let mut busy = [vec![false; row], vec![false; row]];
    for (k, &i) in order.iter().enumerate() {
        let a = y[i];
        let next = order.get(k + 1).copied();
        let mut straight = false;
        for &(j, e) in &exits[i] {
            let text = e.label.as_deref().unwrap_or("");
            if text.contains('\n') {
                return None;
            }
            if Some(j) == next && !straight {
                straight = true;
                grid[a + 1][center] = "┬";
                grid[a + 2][center] = "│";
                if !text.is_empty() {
                    grid[a + 3][center + 2] = text;
                }
                grid[y[j] - 2][center] = "▼";
                if y[j] - a == 6 {
                    grid[a + 3][center] = "│";
                }
                continue;
            }
            let detour = retry[j].is_some();
            let start = retry[j].map_or(a, |id| y[id]);
            let b = if detour { y[next?] } else { y[j] };
            if a == b || b == 0 || start == 0 || start == b {
                return None;
            }
            let range = start.min(b)..=start.max(b);
            let preferred = usize::from(detour && start != a);
            let side = [preferred, 1 - preferred]
                .into_iter()
                .find(|&side| !busy[side][range.clone()].contains(&true))?;
            busy[side][range].fill(true);
            let lane = if detour { center } else { inner };
            let origin = radius[retry[j].unwrap_or(i)];
            // On the right both labels share the space between arrows.
            if detour && side == 1 {
                let labels: usize = exits[i]
                    .iter()
                    .filter_map(|(_, e)| e.label.as_deref())
                    .map(str::width)
                    .sum();
                if lane - radius[j] - 2 < labels + 5 {
                    return None;
                }
            }
            let path = Path {
                a,
                b,
                start,
                origin,
                target: radius[j],
                side,
                center,
                lane,
            };
            if let Some(branch) = path.draw(grid, text, detour) {
                x[j] = branch;
                y[j] = b;
            }
        }
        if straight != next.is_some() {
            return None;
        }
    }
    Some(())
}

struct Path {
    a: usize,
    b: usize,
    start: usize,
    origin: usize,
    target: usize,
    side: usize,
    center: usize,
    lane: usize,
}

impl Path {
    // Return the column of a folded retry, if this path has one.
    fn draw<'a>(self, grid: &mut [Vec<&'a str>], text: &'a str, detour: bool) -> Option<usize> {
        let Self {
            a,
            b,
            start,
            origin,
            target,
            side,
            center,
            lane,
        } = self;
        let col = |offset| {
            if side == 0 {
                center - offset
            } else {
                center + offset
            }
        };
        let (tee, back, top, bottom) = if side == 0 {
            ("┤", "►", "┌", "└")
        } else {
            ("├", "◄", "┐", "┘")
        };

        for line in &mut grid[start.min(b) + 1..start.max(b)] {
            line[col(lane)] = "│";
        }
        grid[start][col(lane)] = if a < b { top } else { bottom };
        grid[b][col(lane)] = if a < b { bottom } else { top };

        for d in origin + 1..lane {
            grid[start][col(d)] = "─";
        }
        if detour {
            grid[start][col(origin + 1)] = back;
            grid[b][col(lane - 1)] = "─";
            grid[b][col(lane - 2)] = tee;
            let branch = lane - target - 2;
            grid[a + 1][col(2)] = "┬";
            grid[a + 2][col(2)] = if side == 0 { "┘" } else { "└" };
            for d in 3..branch {
                grid[a + 2][col(d)] = "─";
            }
            grid[a + 2][col(branch)] = top;
            grid[b - 2][col(branch)] = "▼";
            if b - a == 6 {
                grid[a + 3][col(branch)] = "│";
            }
            if !text.is_empty() {
                grid[a + 3][col(if side == 0 {
                    branch - 2
                } else {
                    branch - 2 - text.width()
                })] = text;
            }
            return Some(col(branch));
        } else {
            grid[a][col(origin)] = tee;
            for d in target + 2..lane {
                grid[b][col(d)] = "─";
            }
            grid[b][col(target + 1)] = back;
            if !text.is_empty() {
                let left = if side == 0 {
                    col(origin + text.width() + 1)
                } else {
                    col(origin + 2)
                };
                grid[a][left..left + text.width()].fill(" ");
                grid[a][left] = text;
            }
        }
        None
    }
}

struct Plan<'a> {
    incoming: Vec<usize>,
    exits: Vec<Vec<(usize, &'a Edge)>>,
    order: Vec<usize>,
    retry: Vec<Option<usize>>,
}

fn plan(graph: &Graph) -> Option<Plan<'_>> {
    let nodes = &graph.nodes;
    let mut exits = vec![vec![]; nodes.len()];
    let mut incoming = vec![0; nodes.len()];
    for e in &graph.edges {
        if e.style != EdgeStyle::Solid
            || e.start != EdgeEndpoint::None
            || e.end != EdgeEndpoint::Arrow
        {
            return None;
        }
        let from = nodes.iter().position(|n| n.id == e.from)?;
        let to = nodes.iter().position(|n| n.id == e.to)?;
        exits[from].push((to, e));
        incoming[to] += 1;
    }
    // Reverse postorder keeps joins below their predecessors.
    let mut order = vec![];
    let mut seen = vec![false; nodes.len()];
    let mut stack = vec![(incoming.iter().position(|&n| n == 0).unwrap_or(0), false)];
    while let Some((i, done)) = stack.pop() {
        if done {
            order.push(i);
        } else if !seen[i] {
            seen[i] = true;
            stack.push((i, true));
            stack.extend(exits[i].iter().map(|&(j, _)| (j, false)));
        }
    }
    if order.len() != nodes.len() {
        return None;
    }
    order.reverse();
    // Fold leaf retries beside the next step, not into the main column.
    let mut retry = vec![None; nodes.len()];
    for (k, &i) in order.iter().enumerate() {
        if exits[i].len() != 2 {
            continue;
        }
        for &(j, _) in &exits[i] {
            if let [(target, edge)] = exits[j].as_slice()
                && incoming[j] == 1
                && edge.label.is_none()
                && order[k + 1..].contains(&j)
                && order[..=k].contains(target)
            {
                retry[j] = Some(*target);
            }
        }
    }
    order.retain(|&i| retry[i].is_none());
    Some(Plan {
        incoming,
        exits,
        order,
        retry,
    })
}

pub(super) fn draw_node<'a>(
    grid: &mut [Vec<&'a str>],
    node: &'a Node,
    cx: usize,
    cy: usize,
    radius: usize,
) {
    let (l, h) = (cx - radius, cx + radius);
    let corners = if node.shape == NodeShape::Rectangle {
        ["┌", "┐", "└", "┘"]
    } else {
        ["╭", "╮", "╰", "╯"]
    };
    for (dy, c) in [(cy - 1, 0), (cy + 1, 2)] {
        grid[dy][l] = corners[c];
        grid[dy][h] = corners[c + 1];
        for cell in &mut grid[dy][l + 1..h] {
            if *cell == " " {
                *cell = "─";
            }
        }
    }
    for col in [l, h] {
        if grid[cy][col] == " " {
            grid[cy][col] = "│";
        }
    }
    grid[cy][cx - node.label.width() / 2] = &node.label;
}

// A label occupies one slot; advance by its display width and reject overlaps.
pub(super) fn emit(grid: Vec<Vec<&str>>, width: usize) -> Option<String> {
    let margin = grid
        .iter()
        .filter_map(|line| line.iter().position(|&s| s != " "))
        .min()?;
    let mut rows = vec![];
    for line in grid {
        let mut out = String::new();
        let mut pos = margin;
        for (i, &s) in line.iter().enumerate().skip(margin) {
            if s == " " {
                continue;
            }
            out.push_str(&" ".repeat(i.checked_sub(pos)?));
            out.push_str(s);
            pos = i + s.width();
        }
        if pos - margin > width {
            return None;
        }
        rows.push(out);
    }
    let drawing = rows.join("\n");
    (drawing.len() <= super::MAX_OUTPUT).then(|| drawing.trim_end().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORKFLOW: &str = "flowchart TD
A[☕ Wake up] --> B{Enough coffee?}
B -->|No| C[Brew coffee]
C --> B
B -->|Yes| D[Open laptop]
D --> E{Code works?}
E -->|Yes| F[🚀 Ship it]
E -->|No| G[Blame the cache]
G --> H[Clear cache]
H --> I{Fixed?}
I -->|Yes| F
I -->|No| J[Ask AI]
J --> B";

    #[test]
    fn retry_lanes_flank_the_workflow_and_preserve_every_edge() {
        let output = draw(WORKFLOW, 64).unwrap();
        assert!(output.contains("►│ Enough coffee?  │◄"), "{output}");
        assert!(output.contains("└─┤ Brew coffee │"));
        assert!(output.contains("│ Ask AI  ├─┘"));
        assert!(output.contains("►│ 🚀 Ship it  │"));
        assert_eq!(output.matches('▼').count(), 9);
        assert_eq!(output.matches("Yes").count(), 3);
        assert_eq!(output.matches("No").count(), 3);
        assert!(output.lines().all(|l| l.width() <= 64 && !l.ends_with(' ')));
        assert!(output.lines().count() <= 41);
    }

    #[test]
    fn pill_workflow_leaves_space_for_a_wide_retry() {
        let source = "flowchart TD
A([Customer orders pizza]) --> B{Payment successful?}
B -->|Yes| C[Send order to kitchen]
B -->|No| D[Request payment again]
D --> B";
        let output = draw(source, 64).unwrap();
        assert!(output.contains("│ Customer orders pizza │"));
        assert!(output.contains("Request payment again │ │ Send order to kitchen"));
    }

    #[test]
    fn leave_unroutable_graphs_to_the_general_renderer() {
        assert!(draw(WORKFLOW, 40).is_none());
        assert!(draw("flowchart LR\nA --> B\nB --> A", 80).is_none());
        assert!(draw("flowchart TD\nA --> B\nB -.-> A", 80).is_none());
        assert!(
            draw(
                "flowchart TD\nA --> B\nA --> C\nB --> D\nC --> D\nD --> A",
                80
            )
            .is_none()
        );
    }
}
