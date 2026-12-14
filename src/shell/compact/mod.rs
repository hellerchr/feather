//! Optional Bash output compaction. Delete this directory and rebuild to remove it.
//! The setting stays valid for existing configs; ordinary truncation lives in shell.rs.

pub(super) fn apply(
    command: &str,
    output: &mut String,
    exit_code: Option<i32>,
    size: u64,
    limit: Option<usize>,
    log: &std::path::Path,
) -> bool {
    if exit_code != Some(0) || size > super::EXCERPT_BYTES as u64 {
        return false;
    }
    let Some((short, notice)) = summarize(command, output) else {
        return false;
    };
    if super::cut(&short, limit).is_some() {
        return false;
    }
    *output = format!("{short}…[{notice}; full output: {}]…", log.display());
    true
}

/// Match direct invocations only. Unknown flags may request a different format,
/// verbose diagnostics, or uncaptured program output.
fn summarize(command: &str, output: &str) -> Option<(String, String)> {
    if output.len() < 1024
        || !output.ends_with('\n')
        || output.contains(['\r', '\0', '\x1b', '\u{fffd}'])
    {
        return None;
    }
    let args: Vec<_> = command.split(' ').filter(|s| !s.is_empty()).collect();
    let (short, notice) = match args.as_slice() {
        ["git", "status"] => (status(output), "Git status labels grouped".into()),
        ["cargo", "test" | "build" | "check" | "clippy", flags @ ..]
            if flags.iter().all(|arg| {
                matches!(
                    *arg,
                    "--locked"
                        | "--release"
                        | "--workspace"
                        | "--all-features"
                        | "--all-targets"
                        | "--offline"
                )
            }) =>
        {
            omit(output, cargo_progress, "progress lines")?
        }
        ["go", "test"] | ["go", "test", "." | "./..."] => {
            let (kept, count) = filter_lines(output, go_pass);
            (kept, format!("{count} passing Go package results omitted"))
        }
        ["pytest", flags @ ..] | ["python" | "python3", "-m", "pytest", flags @ ..]
            if matches!(*flags, [] | ["-v" | "--verbose"]) =>
        {
            omit(output, pytest_pass, "passing pytest results")?
        }
        ["python" | "python3", "-m", "unittest", "-v" | "--verbose"]
            if output.ends_with("\nOK\n") =>
        {
            omit(output, unittest_pass, "passing unittest results")?
        }
        ["node", "--test"] | ["node", "--test", "--test-reporter=spec"] => node_spec(output)?,
        _ => return None,
    };
    // Leave room for the notice and log path.
    (short.len() + 512 <= output.len()).then_some((short, notice))
}

fn omit(output: &str, progress: fn(&str) -> bool, kind: &str) -> Option<(String, String)> {
    let (kept, count) = filter_lines(output, progress);
    (!kept.trim().is_empty()).then(|| (kept, format!("{count} {kind} omitted")))
}

fn filter_lines(output: &str, progress: fn(&str) -> bool) -> (String, usize) {
    let mut kept = String::new();
    let mut omitted = 0;
    for line in output.split_inclusive('\n') {
        if progress(line.trim_end_matches('\n')) {
            omitted += 1;
        } else {
            kept.push_str(line);
        }
    }
    (kept, omitted)
}

fn unittest_pass(line: &str) -> bool {
    let Some((name, path)) = line
        .strip_suffix(") ... ok")
        .and_then(|s| s.split_once(" ("))
    else {
        return false;
    };
    name.starts_with("test")
        && !name.contains(char::is_whitespace)
        && !path.contains(char::is_whitespace)
        && path
            .rsplit_once('.')
            .is_some_and(|(_, method)| method == name)
}

fn go_pass(line: &str) -> bool {
    let Some((package, time)) = line.strip_prefix("ok  \t").and_then(|s| s.split_once('\t')) else {
        return false;
    };
    !package.is_empty()
        && !package.contains(char::is_whitespace)
        && (time == "(cached)" || time.strip_suffix('s').is_some_and(decimal))
}

fn decimal(s: &str) -> bool {
    let digits = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    match s.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(s),
    }
}

// Only the built-in spec reporter. TAP and npm scripts can carry arbitrary data.
fn node_spec(output: &str) -> Option<(String, String)> {
    let (_, footer) = output.rsplit_once("\nℹ tests ")?;
    let mut lines = footer.lines();
    let tests = lines.next()?.parse::<usize>().ok()?;
    if lines.next()? != "ℹ suites 0" {
        return None;
    }
    let passed = lines
        .next()?
        .strip_prefix("ℹ pass ")?
        .parse::<usize>()
        .ok()?;
    if lines.next()? != "ℹ fail 0" || lines.next()? != "ℹ cancelled 0" || passed > tests {
        return None;
    }
    let pass = |line: &str| {
        line.strip_prefix("✔ ")
            .and_then(|s| s.strip_suffix("ms)"))
            .and_then(|s| s.rsplit_once(" ("))
            .is_some_and(|(name, time)| !name.is_empty() && decimal(time))
    };
    let (kept, count) = filter_lines(output, pass);
    (count == passed).then(|| (kept, format!("{count} passing Node.js tests omitted")))
}

fn cargo_progress(line: &str) -> bool {
    if let Some(name) = line
        .strip_prefix("test ")
        .and_then(|s| s.strip_suffix(" ... ok"))
    {
        return !name.is_empty() && !name.contains(char::is_whitespace);
    }
    let Some(dep) = line
        .strip_prefix("   Compiling ")
        .or_else(|| line.strip_prefix("    Checking "))
    else {
        return false;
    };
    let Some((name, version)) = dep.split_once(" v") else {
        return false;
    };
    !name.is_empty()
        && !name.contains(char::is_whitespace)
        && version.starts_with(|c: char| c.is_ascii_digit())
        && !version.contains(char::is_whitespace)
}

fn pytest_pass(line: &str) -> bool {
    let Some((name, suffix)) = line.split_once(" PASSED") else {
        return false;
    };
    name.contains(".py::")
        && !name.contains(char::is_whitespace)
        && (suffix.is_empty()
            || suffix
                .trim_start()
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix("%]"))
                .is_some_and(|s| s.trim().parse::<u8>().is_ok_and(|n| n <= 100)))
}

// Only group consecutive identical labels inside a tracked section. An untracked
// filename may itself start with "modified:   ". Keep every path in input order.
fn status(output: &str) -> String {
    let mut kept = String::new();
    let mut tracked = false;
    let mut previous = None;
    for line in output.split_inclusive('\n') {
        if !line.starts_with([' ', '\t']) {
            tracked = matches!(
                line,
                "Changes to be committed:\n" | "Changes not staged for commit:\n"
            );
        }
        if tracked
            && let Some(label) = ["\tmodified:   ", "\tnew file:   ", "\tdeleted:    "]
                .into_iter()
                .find(|label| line.starts_with(label))
        {
            if previous != Some(label) {
                kept.push_str(label.trim_end());
                kept.push('\n');
            }
            kept.push_str("\t\t");
            kept.push_str(&line[label.len()..]);
            previous = Some(label);
        } else {
            previous = None;
            kept.push_str(line);
        }
    }
    kept
}

#[cfg(test)]
mod tests;
