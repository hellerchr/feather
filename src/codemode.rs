//! One small model-facing tool regardless of how many MCP tools exist.
use crate::{
    cancel::Cancel,
    config::Config,
    events::Events,
    mcp::{Budget, Hub},
};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use rquickjs::{CatchResultExt, Context, Ctx, Function, Object, Promise, Runtime, qjs};
use serde_json::{Value, json};
use std::{
    fmt::Write,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

/// Keep the stable prefix independent of the number of tools and connection state.
/// Only operator-provided server labels go here, never server instructions or schemas.
pub fn prompt(config: &Config) -> String {
    if config.mcp.is_empty() {
        return String::new();
    }
    let mut hint = String::from(
        "\nUse codemode for MCP. Chain related calls and filter results in one script.\nServers: ",
    );
    for (i, (name, server)) in config.mcp.iter().enumerate() {
        if i > 0 {
            hint.push_str(", ");
        }
        let summary = server
            .description
            .as_deref()
            .and_then(|s| s.trim().lines().next())
            .unwrap_or_default()
            .trim();
        let summary = &summary[..summary.floor_char_boundary(120)];
        if hint.len() + name.len() + summary.len() + 3 > 992 {
            let _ = write!(hint, "+{} more", config.mcp.len() - i);
            break;
        }
        hint.push_str(name);
        if !summary.is_empty() {
            hint.push_str(" (");
            hint.push_str(summary);
            hint.push(')');
        }
    }
    hint
}

pub fn tool(acp: bool) -> Value {
    let mut description = String::from(
        "Async JS: searchTools(query), describeTool(name), ALL_TOOLS. \
         Call await tools[name](args) → {content, structuredContent, isError}. Only return values and explicit logs reach you.",
    );
    if acp {
        description.push_str(" Calls require client approval.");
    }
    json!({"type":"function","function":{
        "name":"codemode", "description":description,
        "parameters":{"type":"object","properties":{"code":{"type":"string"}},"required":["code"],"additionalProperties":false}
    }})
}

pub struct Engine<'a> {
    pub config: &'a Config,
    pub cwd: &'a Path,
    pub cancel: &'a Cancel,
    pub events: &'a Events,
    pub agent: usize,
    pub call_id: &'a str,
}

impl Engine<'_> {
    pub fn run(&self, pool: &Mutex<Option<Hub>>, code: &str) -> Result<String> {
        ensure!(
            !code.trim().is_empty() && code.len() <= 128 * 1024,
            "expected 1..131072 bytes of JavaScript"
        );
        let budget = Budget {
            cancel: self.cancel,
            deadline: Instant::now() + Duration::from_secs(self.config.limits.code_timeout_s),
        };
        let mut pool = pool.lock().unwrap();
        budget.check()?;
        if pool.is_none() {
            *pool = Some(Hub::open(&self.config.mcp, self.cwd, &budget)?);
        }
        let hub = pool.as_mut().unwrap();
        let mut calls = 0;
        let limit = self.config.limits.output_bytes();
        let catalog = hub.catalog()?;
        let result = execute(code, &catalog, limit, &budget, |key, args| {
            calls += 1;
            ensure!(calls <= 32, "maximum 32 MCP calls per script");
            let id = format!("{}:mcp:{calls}", self.call_id);
            self.events.emit(json!({
                "type":"tool_start", "name":key, "id":self.agent, "call_id":id,
                "parent_call_id":self.call_id, "description":key
            }))?;
            let started = Instant::now();
            let result = self
                .events
                .approve_mcp(self.agent, &id, key, &args, budget.deadline)
                .and_then(|()| hub.call(key, args, &budget));
            let ok = result.as_ref().is_ok_and(|v| v["isError"] != true);
            self.events.emit(json!({
                "type":"tool_end", "name":key, "id":self.agent, "call_id":id,
                "parent_call_id":self.call_id, "ok":ok, "duration_ms":started.elapsed().as_millis()
            }))?;
            result
        });
        if let Err(e) = budget.check() {
            *pool = None;
            return Err(e);
        }
        result
    }
}

fn js<'js, T>(ctx: &Ctx<'js>, result: rquickjs::Result<T>) -> Result<T> {
    result.catch(ctx).map_err(|e| anyhow!("{e}"))
}

fn execute(
    code: &str,
    catalog: &[u8],
    limit: usize,
    budget: &Budget,
    mut call: impl FnMut(&str, Value) -> Result<Value>,
) -> Result<String> {
    let rt = Runtime::new()?;
    rt.set_memory_limit(16 * 1024 * 1024);
    rt.set_max_stack_size(384 * 1024);
    let deadline = budget.deadline;
    let cancel = budget.cancel.clone();
    rt.set_interrupt_handler(Some(Box::new(move || {
        Instant::now() >= deadline || cancel.requested()
    })));
    Context::full(&rt)?.with(|ctx| {
        let boot: Function = js(&ctx, ctx.eval(include_str!("codemode.js")))?;
        let api: Object = js(&ctx, boot.call((ctx.json_parse(catalog)?, limit + 1)))?;
        let next: Function = api.get("next")?;
        let promise: Promise = js(&ctx, ctx.eval(format!("(async () => {{\n{code}\n}})()")))?;
        loop {
            budget.check()?;
            if let Some(result) = promise.result::<rquickjs::Value>() {
                let value = js(&ctx, result)?;
                let finish: Function = api.get("finish")?;
                let output: String = js(&ctx, finish.call((value,)))?;
                ensure!(
                    output.len() <= limit,
                    "output exceeds {limit} bytes; filter or summarize before returning"
                );
                return Ok(output);
            }
            let raw: Option<String> = next.call(())?;
            if let Some(raw) = raw {
                ensure!(raw.len() <= 262_144, "MCP arguments too large");
                let mut request: Value = serde_json::from_str(&raw)?;
                let args = request["args"].take();
                let key = request["name"].as_str().context("missing tool name")?;
                match call(key, args) {
                    Ok(result) => api
                        .get::<_, Function>("resolve")?
                        .call::<_, ()>((ctx.json_parse(serde_json::to_vec(&result)?)?,))?,
                    Err(e) => api
                        .get::<_, Function>("reject")?
                        .call::<_, ()>((e.to_string(),))?,
                }
            } else if !step(&ctx)? {
                bail!("unresolved promise: no pending jobs");
            }
        }
    })
}

// Step one job, never drain an unbounded async loop without checking the deadline.
fn step(ctx: &Ctx<'_>) -> Result<bool> {
    // SAFETY: Context::with holds the runtime lock; this VM has exactly one
    // context and no Rust callbacks. The returned job context is borrowed.
    let state = unsafe {
        let rt = qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
        let mut job = std::ptr::null_mut();
        qjs::JS_ExecutePendingJob(rt, &mut job)
    };
    ensure!(state >= 0, "JavaScript promise execution failed");
    Ok(state != 0)
}
