//! Operator-configured stdio MCP clients, scoped to one agent run.
use crate::cancel::Cancel;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env,
    io::{self, BufRead, BufReader, Write},
    os::{
        fd::OwnedFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    pub command: String,
    pub description: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<String>,
    pub tools: Option<Vec<String>>,
}

pub struct Budget<'a> {
    pub cancel: &'a Cancel,
    pub deadline: Instant,
}
impl Budget<'_> {
    pub fn check(&self) -> Result<()> {
        self.cancel.check()?;
        ensure!(Instant::now() < self.deadline, "codemode timed out");
        Ok(())
    }
}

// The child sees ordinary newline-delimited stdin/stdout. Unix streams let us
// bound reads AND writes without a reader thread per server.
struct Client {
    child: Child,
    wire: BufReader<UnixStream>,
    seq: u64,
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = crate::cancel::kill_group(&mut self.child);
    }
}

fn timeout(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
    )
}

impl Client {
    fn open(server: &Server, cwd: &Path, budget: &Budget) -> Result<Self> {
        let (host, peer) = UnixStream::pair()?;
        host.set_read_timeout(Some(Duration::from_millis(40)))?;
        host.set_write_timeout(Some(Duration::from_millis(40)))?;
        let mut cmd = Command::new(&server.command);
        cmd.env_clear()
            .args(&server.args)
            .current_dir(cwd)
            .process_group(0)
            .stdin(OwnedFd::from(peer.try_clone()?))
            .stdout(OwnedFd::from(peer))
            .stderr(Stdio::null());
        for name in ["PATH", "HOME", "LANG", "TMPDIR"] {
            if let Some(value) = env::var_os(name) {
                cmd.env(name, value);
            }
        }
        for name in &server.env {
            cmd.env(
                name,
                env::var_os(name)
                    .with_context(|| format!("missing MCP environment variable {name}"))?,
            );
        }
        budget.check()?;
        let mut client = Self {
            child: cmd.spawn()?,
            wire: BufReader::new(host),
            seq: 0,
        };
        let init = client.request(
            "initialize",
            &json!({"protocolVersion":"2025-11-25","capabilities":{},
            "clientInfo":{"name":"feather","version":env!("CARGO_PKG_VERSION")}}),
            budget,
        )?;
        ensure!(
            matches!(
                init["protocolVersion"].as_str(),
                Some("2025-11-25" | "2025-06-18" | "2025-03-26" | "2024-11-05")
            ),
            "unsupported MCP version"
        );
        client.write(
            &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            budget,
        )?;
        Ok(client)
    }

    fn write(&mut self, msg: &Value, budget: &Budget) -> Result<()> {
        let mut raw = serde_json::to_vec(msg)?;
        raw.push(b'\n');
        let mut bytes = raw.as_slice();
        while !bytes.is_empty() {
            budget.check()?;
            match self.wire.get_mut().write(bytes) {
                Ok(0) => bail!("MCP server disconnected"),
                Ok(n) => bytes = &bytes[n..],
                Err(e) if timeout(&e) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    fn read(&mut self, budget: &Budget) -> Result<Value> {
        let mut line = Vec::new();
        loop {
            budget.check()?;
            let buf = match self.wire.fill_buf() {
                Ok([]) => bail!("MCP server disconnected"),
                Ok(b) => b,
                Err(e) if timeout(&e) => continue,
                Err(e) => return Err(e.into()),
            };
            let n = buf
                .iter()
                .position(|&b| b == b'\n')
                .map_or(buf.len(), |i| i + 1);
            ensure!(line.len() + n <= 2_000_000, "MCP response exceeds 2 MB");
            line.extend_from_slice(&buf[..n]);
            self.wire.consume(n);
            if line.ends_with(b"\n") {
                return Ok(serde_json::from_slice(&line)?);
            }
        }
    }

    fn request(&mut self, method: &str, params: &Value, budget: &Budget) -> Result<Value> {
        self.seq += 1;
        self.write(
            &json!({"jsonrpc":"2.0","id":self.seq,"method":method,"params":params}),
            budget,
        )?;
        loop {
            let mut msg = self.read(budget)?;
            ensure!(msg["jsonrpc"] == "2.0", "invalid MCP response");
            if let Some(method) = msg["method"].as_str() {
                if let Some(id) = msg.get("id") {
                    let reply = if method == "ping" {
                        json!({"jsonrpc":"2.0","id":id,"result":{}})
                    } else {
                        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"method not supported"}})
                    };
                    self.write(&reply, budget)?;
                }
                continue;
            }
            ensure!(msg["id"] == self.seq, "unexpected MCP response ID");
            if let Some(e) = msg.get("error") {
                bail!(
                    "MCP {method}: {}",
                    e["message"].as_str().unwrap_or("unknown error")
                );
            }
            ensure!(msg["result"].is_object(), "invalid MCP result");
            return Ok(msg["result"].take());
        }
    }
}

pub struct Hub {
    clients: BTreeMap<String, Client>,
    names: BTreeMap<String, (String, String)>,
    catalog: Arc<[u8]>,
}

fn identifier(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

impl Hub {
    pub fn open(servers: &BTreeMap<String, Server>, cwd: &Path, budget: &Budget) -> Result<Self> {
        let (mut clients, mut names) = (BTreeMap::new(), BTreeMap::new());
        // Keep only the encoded catalog. Each fresh VM can consume it directly.
        let mut catalog = vec![b'['];
        for (alias, server) in servers {
            let mut client = Client::open(server, cwd, budget)
                .with_context(|| format!("starting MCP server {alias}"))?;
            let mut params = json!({});
            loop {
                let mut page = client.request("tools/list", &params, budget)?;
                for mut spec in page["tools"]
                    .as_array_mut()
                    .context("missing MCP tool list")?
                    .drain(..)
                {
                    let name = spec["name"]
                        .as_str()
                        .context("missing MCP tool name")?
                        .to_owned();
                    if server
                        .tools
                        .as_ref()
                        .is_some_and(|tools| !tools.contains(&name))
                    {
                        continue;
                    }
                    let key = format!("mcp__{}__{}", identifier(alias), identifier(&name));
                    ensure!(
                        names.insert(key.clone(), (alias.clone(), name)).is_none(),
                        "duplicate MCP tool: {key}"
                    );
                    spec["name"] = key.into();
                    if catalog.len() > 1 {
                        catalog.push(b',');
                    }
                    serde_json::to_writer(&mut catalog, &spec)?;
                    ensure!(
                        catalog.len() < 2_000_000 && names.len() <= 4096,
                        "MCP catalog too large; restrict server tools"
                    );
                }
                let Some(cursor) = page["nextCursor"].as_str() else {
                    break;
                };
                params = json!({"cursor":cursor});
            }
            clients.insert(alias.clone(), client);
        }
        catalog.push(b']');
        Ok(Self {
            clients,
            names,
            catalog: catalog.into(),
        })
    }

    pub fn catalog(&self) -> Result<Arc<[u8]>> {
        ensure!(!self.names.is_empty(), "no allowed MCP tools found");
        Ok(self.catalog.clone())
    }

    pub fn call(&mut self, key: &str, args: Value, budget: &Budget) -> Result<Value> {
        let (server, name) = self
            .names
            .get(key)
            .with_context(|| format!("unknown MCP tool {key}"))?;
        ensure!(args.is_object(), "MCP arguments must be an object");
        self.clients.get_mut(server).unwrap().request(
            "tools/call",
            &json!({"name":name,"arguments":args}),
            budget,
        )
    }
}
