use std::process::Command;

#[test]
#[ignore = "requires Python 3 and tmux"]
fn interactive_terminal() {
    let status = Command::new("python3")
        .args(["scripts/test_terminal.py", env!("CARGO_BIN_EXE_feather")])
        .status()
        .expect("run terminal tests with python3");
    assert!(status.success(), "terminal tests failed: {status}");
}
