use super::*;

#[test]
fn only_drops_recognized_progress() {
    for (command, progress, diagnostic) in [
        (
            "cargo test --locked",
            "test sample ... ok",
            "test other ... ignored",
        ),
        (
            "cargo check",
            "    Checking dep v1.2.3",
            "    Checking dep v1.2.3 (/local)",
        ),
        (
            "go test ./...",
            "ok  \texample.org/pkg\t0.1s",
            "ok  \texample.org/pkg\twarning",
        ),
        (
            "pytest -v",
            "test_a.py::test_a PASSED  [ 50%]",
            "test_a.py::test_b PASSED with warnings",
        ),
    ] {
        let noise = format!("{progress}\n").repeat(64);
        let rest = format!("{diagnostic}\nwarning: important\nsummary\n");
        let raw = format!("{noise}{rest}");
        let (short, notice) = summarize(command, &raw).unwrap();
        assert_eq!(short, rest);
        assert!(notice.starts_with("64 "));
        if command.starts_with("go ") {
            assert_eq!(
                summarize(command, &noise).unwrap().1,
                "64 passing Go package results omitted"
            );
        } else {
            assert!(summarize(command, &noise).is_none());
        }
        assert!(summarize(command, &format!("{raw}\x1b[0m\n")).is_none());
    }
}

#[test]
fn python_module_invocations_preserve_summary_and_skips() {
    let noise = "test_ok (test_a.TestA.test_ok) ... ok\n".repeat(50);
    let rest =
        "test_skip (test_a.TestA.test_skip) ... skipped 'offline'\nRan 51 tests in 0.005s\n\nOK\n";
    let raw = format!("{noise}{rest}");
    assert_eq!(summarize("python3 -m unittest -v", &raw).unwrap().0, rest);
    let raw = format!(
        "{}1 skipped\n",
        "test_a.py::TestA::test_ok PASSED [100%]\n".repeat(50)
    );
    assert_eq!(
        summarize("python -m pytest -v", &raw).unwrap().0,
        "1 skipped\n"
    );
    assert!(summarize("pytest -s", &raw).is_none());
}

#[test]
fn node_requires_matching_spec_totals_and_retains_non_passes() {
    let noise = "✔ successful example (1.047618ms)\n".repeat(50);
    let rest = "warning: slow\n﹣ skip (0.0268ms) # SKIP\nℹ tests 51\nℹ suites 0\nℹ pass 50\nℹ fail 0\nℹ cancelled 0\nℹ skipped 1\nℹ todo 0\nℹ duration_ms 63.549534\n";
    let raw = format!("{noise}{rest}");
    assert_eq!(summarize("node --test", &raw).unwrap().0, rest);
    for command in [
        "npm test",
        "node --test --test-reporter=tap",
        "node --test | cat",
    ] {
        assert!(summarize(command, &raw).is_none());
    }
    assert!(summarize("node --test", &noise).is_none());
    assert!(summarize("node --test", &raw.replace("pass 50", "pass 49")).is_none());
}

#[test]
fn leaves_ambiguous_invocations_alone() {
    let raw = format!("{}summary\n", "test sample ... ok\n".repeat(100));
    for command in [
        "cat log",
        "cargo test | cat",
        "cargo test\ncat log",
        "cargo test -- --nocapture",
        "cargo test --message-format=json",
        "cargo test -v",
    ] {
        assert!(summarize(command, &raw).is_none());
    }
}

#[test]
fn status_keeps_paths_sections_and_untracked_label_lookalikes() {
    let mut raw = String::new();
    let mut expected = String::new();
    for section in [
        "Changes to be committed:\n",
        "Changes not staged for commit:\n",
    ] {
        raw.push_str(section);
        expected.push_str(section);
        expected.push_str("\tmodified:\n");
        for i in 0..50 {
            raw.push_str(&format!("\tmodified:   file {i}\n"));
            expected.push_str(&format!("\t\tfile {i}\n"));
        }
        raw.push_str("\tdeleted:    old\n");
        expected.push_str("\tdeleted:\n\t\told\n");
    }
    let tail = "\trenamed:    a -> b\n\nUnmerged paths:\n\tboth modified:   conflict\n\nUntracked files:\n\tmodified:   literal\n";
    raw.push_str(tail);
    expected.push_str(tail);
    assert_eq!(summarize("git status", &raw).unwrap().0, expected);
    for command in [
        "git status -z",
        "git status --porcelain",
        "git diff",
        "git log",
    ] {
        assert!(summarize(command, &raw).is_none());
    }
}
