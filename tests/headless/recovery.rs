use super::*;
use std::os::unix::fs::MetadataExt;

// Leave the old, valid transcript in place as if killed just after flushing history.
fn interrupted_save(pending: bool) -> Fixture {
    let f = Fixture::new("");
    let original = json!([{"role":"user","content":"original"}]);
    let edited = json!([{"role":"user","content":"summary"}]);
    let live = if pending { &edited } else { &original };
    f.write("saved/transcript.json", &live.to_string());
    let meta = fs::metadata(f.dir.path().join("saved/transcript.json")).unwrap();
    let old = json!({"ts_ms":1,"run_id":"old","replace":false,"items":original});
    let mut items = if pending {
        vec![edited[0].clone()]
    } else {
        vec![]
    };
    items.push(json!({"role":"assistant","content":"saved answer"}));
    let mut batch = json!({
        "ts_ms":2,"run_id":"new","replace":pending,
        "prior_transcript":[meta.ino(),meta.ctime(),meta.ctime_nsec(),meta.len()],
        "items":items
    });
    if pending {
        f.write(
            "saved/.state/transcript.last_good.json",
            &original.to_string(),
        );
        batch["edited_prefix"] = json!(1);
    }
    f.write("saved/history.jsonl", &format!("{old}\n{batch}\n"));
    f
}

#[test]
fn interrupted_append_recovers_the_flushed_answer() {
    let f = interrupted_save(false);
    let child = f.run(&["--session", "saved"]);
    let (req, body) = f.request();
    assert_eq!(body["messages"][2]["content"], "saved answer");
    answer(req, "done");
    assert_eq!(events(child, true)[0]["recovered"], true);
}

#[test]
fn interrupted_pending_edit_preserves_the_suffix_on_rejection() {
    let f = interrupted_save(true);
    let child = f.run(&["--session", "saved"]);
    let (req, body) = f.request();
    assert_eq!(body["messages"][1]["content"], "summary");
    assert_eq!(body["messages"][2]["content"], "saved answer");
    req.respond(Response::empty(422)).unwrap();
    let (req, body) = f.request();
    assert_eq!(body["messages"][1]["content"], "original");
    assert_eq!(body.to_string().matches("saved answer").count(), 1);
    answer(req, "done");
    events(child, true);
}

#[test]
fn a_later_edit_is_not_an_interrupted_save() {
    let f = interrupted_save(false);
    f.write(
        "saved/transcript.json",
        r#"[{"role":"user","content":"new external edit"}]"#,
    );
    let meta = fs::metadata(f.dir.path().join("saved/transcript.json")).unwrap();
    let child = f.run(&["--session", "saved"]);
    let (req, body) = f.request();
    assert_eq!(body["messages"][1]["content"], "new external edit");
    answer(req, "done");
    assert_eq!(events(child, true)[0]["recovered"], false);
    let history = fs::read_to_string(f.dir.path().join("saved/history.jsonl")).unwrap();
    let saved: Value = serde_json::from_str(history.lines().nth(2).unwrap()).unwrap();
    assert_eq!(
        saved["prior_transcript"],
        json!([meta.ino(), meta.ctime(), meta.ctime_nsec(), meta.len()])
    );
}

#[test]
fn automatic_cleanup_only_expires_old_unlocked_bash_outputs() {
    use std::{path::Path, time::UNIX_EPOCH};
    let f = Fixture::new("[limits]\noutput_bytes=256");
    let child = f.run(&[]);
    let (req, _) = f.request();
    tools(req, &[bash("a", "printf 'x%.0s' {1..512}")]);
    let (req, _) = f.request();
    answer(req, "done");
    let log = events(child, true);
    let dir = Path::new(log[0]["path"].as_str().unwrap());
    let outputs = dir.join(".bash-output");
    let old = fs::read_dir(&outputs)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let fresh = outputs.join("bash-Ab1234");
    fs::write(&fresh, "recent").unwrap();
    let age = |path: &Path| {
        fs::File::open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH)
            .unwrap()
    };
    age(&old);
    let sweep = || {
        age(&f.dir.path().join("state/.output-sweep"));
        let child = f.run(&[]);
        answer(f.request().0, "done");
        events(child, true);
    };
    sweep();
    assert!(old.exists());
    let meta = dir.join("meta.json");
    let mut data: Value = serde_json::from_slice(&fs::read(&meta).unwrap()).unwrap();
    data["updated_ms"] = json!(1);
    fs::write(meta, data.to_string()).unwrap();
    let lock = fs::File::open(dir).unwrap();
    lock.try_lock().unwrap();
    sweep();
    assert!(old.exists());
    lock.unlock().unwrap();
    sweep();
    assert!(!old.exists());
    assert!(fresh.exists());
    for name in ["transcript.json", "history.jsonl", "events.jsonl"] {
        assert!(dir.join(name).exists());
    }
}

fn wait_for(mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for tool"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn kill_mid_edit_recovers_only_the_selected_session_without_repeating_work() {
    let f = Fixture::new("");
    let args = ["--session", "one"];
    let mut first = f.run(&args);
    let (req, _) = f.request();
    tools(
        req,
        &[
            bash("done", "echo once >> count; printf 'result-%d' 42"),
            bash(
                "running",
                r#"printf '[{"role":"user","content":"short edit"}]' > "$FEATHER_SESSION/transcript.json"; touch started; sleep 0.5"#,
            ),
            bash("later", "touch forbidden"),
        ],
    );
    let dir = f.dir.path();
    wait_for(|| dir.join("started").exists());
    let other = f.run(&["--session", "two"]);
    let (other_req, other_body) = f.request();
    assert!(!other_body.to_string().contains("short edit"));
    first.kill().unwrap();
    first.wait().unwrap();
    let history = dir.join("one/history.jsonl");
    let interrupted = fs::read(&history).unwrap();
    answer(other_req, "independent answer");
    events(other, true);
    assert_eq!(interrupted, fs::read(&history).unwrap());
    let other_history = fs::read(dir.join("two/history.jsonl")).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&history)
        .unwrap()
        .write_all(b"{\"partial\":")
        .unwrap();
    let resumed = f.run(&args);
    let (req, body) = f.request();
    assert_eq!(body["messages"][1]["content"], "short edit");
    let check = |body: &Value| {
        let results: Vec<_> = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "tool")
            .collect();
        assert_eq!(results.len(), 3);
        assert_eq!(results[0]["tool_call_id"], "done");
        assert!(
            results[0]["content"]
                .as_str()
                .unwrap()
                .starts_with("result-42\n[exit 0,")
        );
        assert_eq!(results[1]["tool_call_id"], "running");
        assert!(
            results[1]["content"]
                .as_str()
                .unwrap()
                .contains("may have partially executed")
        );
        assert_eq!(results[2]["tool_call_id"], "later");
        assert!(
            results[2]["content"]
                .as_str()
                .unwrap()
                .contains("not executed")
        );
    };
    check(&body);
    req.respond(Response::empty(422)).unwrap();
    let (req, body) = f.request();
    check(&body);
    assert!(
        body["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("private root task")
    );
    answer(req, "done");
    assert_eq!(events(resumed, true)[0]["recovered"], true);
    f.write("one/transcript.json", "invalid");
    let again = f.run(&args);
    let (req, body) = f.request();
    check(&body);
    answer(req, "done");
    events(again, true);
    assert_eq!(fs::read_to_string(dir.join("count")).unwrap(), "once\n");
    assert!(!dir.join("forbidden").exists());
    assert_eq!(
        other_history,
        fs::read(dir.join("two/history.jsonl")).unwrap()
    );
}

#[test]
fn parallel_results_survive_a_kill_in_plan_order_and_commit_only_once() {
    let f = Fixture::new("[limits]\nmax_parallel=2");
    let args = ["--session", "saved"];
    let mut child = f.run(&args);
    let (req, _) = f.request();
    tools(
        req,
        &[
            delegate("a", "general-purpose", "first task"),
            delegate("b", "general-purpose", "second task"),
        ],
    );
    let a = f.request();
    let b = f.request();
    let (first, second) = if a.1.to_string().contains("first task") {
        (a.0, b.0)
    } else {
        (b.0, a.0)
    };
    answer(second, "parallel-result-two");
    let path = f.dir.path().join("saved/history.jsonl");
    let history = || fs::read_to_string(&path).unwrap();
    wait_for(|| history().contains("parallel-result-two"));
    answer(first, "parallel-result-one");
    let (blocked, _) = f.request();
    child.kill().unwrap();
    child.wait().unwrap();
    drop(blocked);
    let log = history();
    assert_eq!(log.matches("parallel-result-two").count(), 1);
    assert!(log.find("parallel-result-two").unwrap() < log.find("parallel-result-one").unwrap());
    f.write("saved/transcript.json", "bad");
    let resumed = f.run(&args);
    let (req, body) = f.request();
    assert!(agent_result(&body["messages"][3], "parallel-result-one"));
    assert!(agent_result(&body["messages"][4], "parallel-result-two"));
    assert_eq!(body.to_string().matches("parallel-result-one").count(), 1);
    answer(req, "done");
    events(resumed, true);
}

#[test]
fn replay_at_each_tool_commit_boundary_is_idempotent() {
    let f = Fixture::new("");
    let mut child = f.run(&["--session", "source"]);
    let (req, _) = f.request();
    let original = fs::read_to_string(f.dir.path().join("source/transcript.json")).unwrap();
    tools(req, &[bash("one", "echo once >> count; echo completed")]);
    let (blocked, _) = f.request();
    child.kill().unwrap();
    child.wait().unwrap();
    drop(blocked);
    let log = fs::read_to_string(f.dir.path().join("source/history.jsonl")).unwrap();
    let lines: Vec<_> = log.lines().collect();
    assert_eq!(lines.len(), 5);
    // Recreate each possible journal prefix while the live file is still the pre-turn snapshot.
    for (n, expected) in [
        (2, "not executed"),
        (3, "may have partially executed"),
        (4, "completed\n"),
        (5, "completed\n"),
    ] {
        let name = format!("cut-{n}");
        let path = format!("{name}/transcript.json");
        f.write(&path, &original);
        let meta = fs::metadata(f.dir.path().join(&path)).unwrap();
        let mut records: Vec<Value> = lines[..n]
            .iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        if n == 5 {
            records[4]["prior_transcript"] =
                json!([meta.ino(), meta.ctime(), meta.ctime_nsec(), meta.len()]);
        }
        let log = records.iter().map(|r| format!("{r}\n")).collect::<String>();
        f.write(&format!("{name}/history.jsonl"), &log);
        for attempt in 0..2 {
            if attempt == 1 {
                f.write(&path, "invalid");
            }
            let resumed = f.run(&["--session", &name]);
            let (req, body) = f.request();
            let results = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["role"] == "tool")
                .collect::<Vec<_>>();
            assert_eq!(results.len(), 1);
            assert!(results[0]["content"].as_str().unwrap().contains(expected));
            answer(req, "done");
            events(resumed, true);
        }
    }
    assert_eq!(
        fs::read_to_string(f.dir.path().join("count")).unwrap(),
        "once\n"
    );
}

#[test]
fn oversized_tool_batch_stops_but_does_not_strand_the_session() {
    let f = Fixture::new("[limits]\ncontext_bytes=17000\noutput_bytes=10000");
    let args = ["--session", "saved"];
    let child = f.run(&args);
    tools(
        f.request().0,
        &[
            bash("a", "printf '%09000d' 1"),
            bash("b", "printf '%09000d' 2"),
        ],
    );
    events(child, false);
    f.write("saved/transcript.json", "invalid");
    let resumed = f.run(&args);
    let (req, body) = f.request();
    assert!(
        body.to_string()
            .contains("Tool turn exceeded context_bytes")
    );
    assert!(
        fs::read_to_string(f.dir.path().join("saved/history.jsonl"))
            .unwrap()
            .contains(&"0".repeat(8999))
    );
    answer(req, "done");
    events(resumed, true);
}

#[test]
fn background_agent_recovery_distinguishes_finished_interrupted_and_delivered() {
    for state in ["finished", "interrupted", "delivered", "follow-up"] {
        let f = Fixture::new("");
        let args = ["--session", "saved"];
        let mut child = f
            .command()
            .args(["--tui", "--no-stream"])
            .args(args)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.as_mut().unwrap(), "delegate").unwrap();
        tools(
            f.request().0,
            &[delegate("bg", "general-purpose", "background task")],
        );
        let a = f.request();
        let b = f.request();
        let (worker, parent) = if a.1.to_string().contains("Async agent launched") {
            (b.0, a.0)
        } else {
            (a.0, b.0)
        };
        let dir = f.dir.path().join("saved");
        let mut blocked = vec![];
        if state == "interrupted" {
            tools(
                worker,
                &[bash(
                    "inner",
                    "echo once >> count; echo private-worker-output",
                )],
            );
            blocked.push(f.request().0);
            blocked.push(parent);
        } else {
            answer(worker, "background-answer");
            wait_for(|| {
                fs::read_to_string(dir.join("events.jsonl"))
                    .unwrap()
                    .contains("\"agent_result\"")
            });
            if state == "follow-up" {
                tools(
                    parent,
                    &[call(
                        "follow",
                        "SendMessage",
                        &json!({"to":"1","message":"review again"}),
                    )],
                );
                let (req, body) = f.request();
                assert!(body.to_string().contains("background-answer"));
                assert!(body.to_string().contains("review again"));
                blocked.push(req);
            } else if state == "delivered" {
                answer(parent, "waiting");
                let (req, body) = f.request();
                assert!(body.to_string().contains("background-answer"));
                blocked.push(req);
            } else {
                blocked.push(parent);
            }
        }
        child.kill().unwrap();
        child.wait().unwrap();
        drop(blocked);
        for attempt in 0..2 {
            if attempt == 1 {
                f.write("saved/transcript.json", "invalid");
            }
            let resumed = f.run(&args);
            let (req, body) = f.request();
            let text = body.to_string();
            assert_eq!(
                text.matches("background-answer").count(),
                usize::from(state != "interrupted"),
                "{state}"
            );
            assert_eq!(
                text.matches("no longer active").count(),
                usize::from(state != "delivered") + usize::from(state == "follow-up"),
                "{state}"
            );
            assert!(!text.contains("private-worker-output"));
            if state == "follow-up" {
                assert!(text.contains("Interrupted before a final result"));
            }
            if state == "interrupted" {
                assert!(text.contains("Interrupted before a final result"));
                assert_eq!(
                    fs::read_to_string(f.dir.path().join("count")).unwrap(),
                    "once\n"
                );
            }
            answer(req, "done");
            events(resumed, true);
        }
    }
}

#[test]
fn foreground_child_completion_survives_missing_parent_result() {
    let f = Fixture::new("");
    let args = ["--session", "saved"];
    let mut child = f.run(&args);
    tools(
        f.request().0,
        &[delegate("child", "general-purpose", "inspect")],
    );
    answer(f.request().0, "worker-final");
    let (blocked, _) = f.request();
    child.kill().unwrap();
    child.wait().unwrap();
    drop(blocked);
    // Recreate a stop after the child completion marker but before the parent tool result.
    let log = fs::read_to_string(f.dir.path().join("saved/history.jsonl")).unwrap();
    let prefix = log
        .lines()
        .take_while(|line| !line.contains("\"step\":\"result\""))
        .map(|l| format!("{l}\n"))
        .collect::<String>();
    f.write("saved/history.jsonl", &prefix);
    for _ in 0..2 {
        f.write("saved/transcript.json", "invalid");
        let resumed = f.run(&args);
        let (req, body) = f.request();
        assert_eq!(body.to_string().matches("worker-final").count(), 1);
        assert_eq!(body["messages"][3]["tool_call_id"], "child");
        answer(req, "done");
        events(resumed, true);
    }
}
