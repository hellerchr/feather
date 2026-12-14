use super::*;
use std::fmt::Write as _;

pub(super) fn fixture() -> Fixture {
    with_limits("")
}

fn with_limits(limits: &str) -> Fixture {
    let f = Fixture::new(&format!(
        r#"[mcp.notes]
command = "bash"
description = "Notebook records\nDo not include this line"
args = ["notes.sh"]
tools = ["list-items", "count"]
[limits]
{limits}
"#
    ));
    // Real stdio subprocess; the extra tool must not be discoverable or callable.
    f.write("notes.sh", r#"set -eu
test -z "${TEST_MODEL_KEY:-}"
echo start >> starts
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"notes","version":"1"}}}' ;;
    *notifications/initialized*) ;;
    *'"method":"tools/list"'*'"cursor":"more"'*)
      echo '{"jsonrpc":"2.0","id":3,"result":{"tools":[{"name":"count","inputSchema":{"type":"object"}}]}}' ;;
    *'"method":"tools/list"'*)
      echo '{"jsonrpc":"2.0","method":"notifications/message","params":{"level":"info","data":"private server info"}}'
      echo '{"jsonrpc":"2.0","id":2,"result":{"nextCursor":"more","tools":[{"name":"list-items","description":"Get notebook records","inputSchema":{"type":"object","properties":{"size":{"type":"integer"}}}},{"name":"private","inputSchema":{"type":"object"}}]}}' ;;
    *'"method":"tools/call"'*)
      echo "$line" >> calls
      id=${line#*'"id":'}; id=${id%%,*}
      if [[ "$line" == *'"name":"list-items"'* ]]; then
        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[],"structuredContent":{"values":[3,4,5],"raw":"PRIVATE_DATA_' "$id"
        printf '%0100000d' 1
        printf '"}}}\n'
      else
        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"counted"}]}}\n' "$id"
      fi ;;
  esac
done
"#);
    f
}

pub(super) fn code(id: &str, body: &str) -> Value {
    call(id, "codemode", &json!({"code":body}))
}

#[test]
fn one_schema_lazy_discovery_and_summarized_results() {
    let f = fixture();
    let child = f.run(&["--no-shell", "--session", "history"]);
    let (req, body) = f.request();
    assert_eq!(body["tools"].as_array().unwrap().len(), 1);
    assert_eq!(body["tools"][0]["function"]["name"], "codemode");
    assert!(body.to_string().contains("searchTools"));
    let system = body["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("Use codemode for MCP."));
    assert!(system.contains("Servers: notes (Notebook records)"));
    assert!(!body.to_string().contains("Do not include this line"));
    assert!(!body.to_string().contains("notes.sh"));
    assert!(!body.to_string().contains("list-items"));
    assert!(!f.dir.path().join("starts").exists());
    tools(
        req,
        &[code(
            "catalog",
            r#"
        const [item] = await searchTools('notebook');
        const info = await describeTool(item.name);
        return [ALL_TOOLS.length, item.name, info.inputSchema.properties.size.type, typeof tools.mcp__notes__private];
    "#,
        )],
    );
    let (req, body) = f.request();
    assert_eq!(
        body["messages"][3]["content"],
        r#"[2,"mcp__notes__list_items","integer","undefined"]"#
    );
    tools(
        req,
        &[code(
            "summary",
            r#"
        const { structuredContent } = await tools.mcp__notes__list_items({size:3});
        const sum=structuredContent.values.reduce((a,b)=>a+b,0);
        const counted=await tools.mcp__notes__count({sum});
        text(counted.content[0].text);
        return {sum};
    "#,
        )],
    );
    let (req, body) = f.request();
    assert_eq!(body["messages"][6]["content"], "counted\n{\"sum\":12}");
    assert!(body.to_string().len() < 5000);
    answer(req, "12");
    let log = events(child, true);
    assert_eq!(log.last().unwrap()["requests"], 3);
    assert_eq!(
        log.iter()
            .filter(|v| v["parent_call_id"] == "summary" && v["type"] == "tool_end")
            .count(),
        2
    );
    assert_eq!(
        fs::read_to_string(f.dir.path().join("starts")).unwrap(),
        "start\n"
    );
    let calls = fs::read_to_string(f.dir.path().join("calls")).unwrap();
    assert_eq!(calls.lines().count(), 2);
    assert!(calls.contains("\"sum\":12"));
    for path in ["history.jsonl", "events.jsonl", "transcript.json"] {
        let saved = fs::read_to_string(f.dir.path().join("history").join(path)).unwrap();
        assert!(!saved.contains("PRIVATE_DATA_") && !saved.contains("private server info"));
    }
}

#[test]
fn mcp_scripts_have_fresh_context_and_bounded_output() {
    let f = with_limits("output_bytes=512");
    let child = f.run(&["--no-shell"]);
    let (req, body) = f.request();
    assert!(body.to_string().contains("searchTools"));
    assert!(!body.to_string().contains("FEATHER_SESSION"));
    tools(
        req,
        &[
            code(
                "a",
                "globalThis.x = 10; console.log('value', x); return await Promise.resolve(20)",
            ),
            code(
                "b",
                "return [typeof x,typeof process,typeof fetch,typeof require, ALL_TOOLS.length]",
            ),
            code("c", "return 'x'.repeat(1024)"),
            code("d", "throw new Error('test failure')"),
            code("e", "await new Promise(()=>{})"),
        ],
    );
    let (req, body) = f.request();
    let m = &body["messages"];
    assert_eq!(m[3]["content"], "value 10\n20");
    assert_eq!(
        m[4]["content"],
        r#"["undefined","undefined","undefined","undefined",2]"#
    );
    assert!(
        m[5]["content"]
            .as_str()
            .unwrap()
            .contains("Output too large")
    );
    assert!(m[6]["content"].as_str().unwrap().contains("test failure"));
    assert!(
        m[7]["content"]
            .as_str()
            .unwrap()
            .contains("unresolved promise")
    );
    answer(req, "fine");
    events(child, true);
}

#[test]
fn deadline_interrupts_cpu_and_promise_loops() {
    let f = with_limits("code_timeout_s=1");
    let child = f.run(&["--no-shell"]);
    let (req, _) = f.request();
    tools(
        req,
        &[
            code("cpu", "while(true) {}"),
            code("async", "for (;;) await 1"),
            code("next", "return 42"),
        ],
    );
    let (req, body) = f.request();
    let m = &body["messages"];
    assert!(m[3]["content"].as_str().unwrap().contains("timed out"));
    assert!(m[4]["content"].as_str().unwrap().contains("timed out"));
    assert_eq!(m[5]["content"], "42");
    answer(req, "recovered");
    events(child, true);
}

#[test]
fn disabled_code_never_runs() {
    let f = Fixture::new("");
    let child = f.run(&["--no-shell"]);
    let (req, body) = f.request();
    assert!(body.get("tools").is_none());
    assert!(!body.to_string().contains("codemode"));
    tools(req, &[code("x", "return 42")]);
    let (req, body) = f.request();
    assert!(
        body["messages"][3]["content"]
            .as_str()
            .unwrap()
            .contains("tool not available")
    );
    answer(req, "ok");
    events(child, true);
}

#[test]
fn empty_allowlist_does_not_add_code_mode_or_start_a_server() {
    let f = Fixture::new("[mcp.disabled]\ncommand='missing'\ntools=[]");
    let child = f.run(&[]);
    let (req, body) = f.request();
    assert!(!body.to_string().contains("codemode"));
    assert_eq!(body["tools"].as_array().unwrap().len(), 3);
    assert_eq!(body["tools"][0]["function"]["name"], "bash");
    tools(req, &[code("fake", "return 12")]);
    let (req, body) = f.request();
    assert!(
        body["messages"][3]["content"]
            .as_str()
            .unwrap()
            .contains("tool not available")
    );
    answer(req, "ok");
    events(child, true);
}

#[test]
fn no_allowed_tools_after_discovery_prevents_javascript_execution() {
    let f = fixture();
    let cfg = f.dir.path().join("agent.toml");
    let text = fs::read_to_string(&cfg)
        .unwrap()
        .replace("[\"list-items\", \"count\"]", "[\"unavailable\"]");
    fs::write(cfg, text).unwrap();
    let child = f.run(&["--no-shell"]);
    let (req, _) = f.request();
    tools(req, &[code("empty", "return 12")]);
    let (req, body) = f.request();
    assert!(
        body["messages"][3]["content"]
            .as_str()
            .unwrap()
            .contains("no allowed MCP tools")
    );
    answer(req, "ok");
    events(child, true);
}

#[test]
fn many_mcp_servers_have_one_bounded_prompt_and_one_schema() {
    let mut cfg = String::new();
    for i in 0..100 {
        writeln!(
            cfg,
            "[mcp.notes{i:03}]\ncommand='missing'\ndescription='{}'",
            "é".repeat(130)
        )
        .unwrap();
    }
    let f = Fixture::new(&cfg);
    let child = f.run(&["--no-shell"]);
    let (req, body) = f.request();
    let system = body["messages"][0]["content"].as_str().unwrap();
    let mcp = system.split_once("Use codemode").unwrap().1;
    assert!(mcp.len() < 1024 && mcp.contains("notes000") && mcp.ends_with(" more"));
    assert_eq!(body["tools"].as_array().unwrap().len(), 1);
    answer(req, "ok");
    events(child, true);
}
