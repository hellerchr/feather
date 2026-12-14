use super::*;

#[test]
fn compact_output_requires_opt_in_success_and_room_for_the_whole_summary() {
    use std::os::unix::fs::PermissionsExt;
    for (config, exit, compact) in [
        ("", 0, false),
        ("compactOutput=false", 0, false),
        ("compactOutput=true", 0, true),
        ("compactOutput=true", 1, false),
        ("compactOutput=true\noutputBytes=256", 0, false),
    ] {
        let f = Fixture::new(&format!("[limits]\n{config}"));
        let raw = format!(
            "{}{}summary\n",
            "test sample ... ok\n".repeat(80),
            "warning: important\n".repeat(16)
        );
        f.write("raw", &raw);
        f.write("cargo", &format!("#!/bin/sh\ncat raw\nexit {exit}\n"));
        fs::set_permissions(
            f.dir.path().join("cargo"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let child = f
            .command()
            .env(
                "PATH",
                std::env::join_paths(
                    std::iter::once(f.dir.path().to_owned())
                        .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
                )
                .unwrap(),
            )
            .args(["--json", "-p", "check"])
            .spawn()
            .unwrap();
        let (req, _) = f.request();
        tools(req, &[bash("run", "cargo test")]);
        let (req, body) = f.request();
        let out = body["messages"][3]["content"].as_str().unwrap();
        assert!(out.contains(&format!("[exit {exit},")), "{out}");
        assert_eq!(out.contains("progress lines omitted"), compact, "{out}");
        if compact {
            assert!(!out.contains("test sample"));
            assert_eq!(out.matches("warning: important").count(), 16);
            let path = out
                .split_once("full output: ")
                .unwrap()
                .1
                .split_once("]…")
                .unwrap()
                .0;
            assert_eq!(fs::read_to_string(path).unwrap(), raw);
        } else if config.contains("outputBytes") {
            assert!(out.starts_with("test sample") && out.contains("chars truncated"));
        } else {
            assert!(out.starts_with(&raw));
        }
        answer(req, "done");
        events(child, true);
    }
}
