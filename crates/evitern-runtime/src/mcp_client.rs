use evitern_core::{EviternError, McpRegistry, McpServerConfig, McpToolDef, Result};
use serde_json::{Value, json};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RPC_LINE_BYTES: usize = 4 * 1024 * 1024;
const MAX_SKIPPED_MESSAGES: usize = 256;

pub struct StdioMcpClient {
    srv: String,
    allow: Vec<String>,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: AtomicU64,
}
impl std::fmt::Debug for StdioMcpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StdioMcpClient")
            .field("server_name", &self.srv)
            .finish()
    }
}
fn rt(m: impl Into<String>) -> EviternError {
    EviternError::Runtime(m.into())
}
impl StdioMcpClient {
    pub async fn connect(srv: String, cfg: &McpServerConfig) -> Result<Self> {
        let mut cmd = Command::new(&cfg.command);
        crate::process::scrub_child_env(&mut cmd);
        let mut child = cmd
            .args(&cfg.args)
            .envs(&cfg.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| rt("mcp stdin unavailable"))?;
        let out = child
            .stdout
            .take()
            .ok_or_else(|| rt("mcp stdout unavailable"))?;
        let mut c = Self {
            srv,
            allow: cfg.allowed_tools.clone(),
            child,
            stdin,
            stdout: BufReader::new(out),
            next_id: AtomicU64::new(1),
        };
        let _ = c.rpc("initialize", json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"evitern","version":"0.1.0"}})).await?;
        Ok(c)
    }
    pub async fn discover_into_registry(&mut self, reg: &mut McpRegistry) -> Result<usize> {
        let (res, mut n) = (self.rpc("tools/list", json!({})).await?, 0);
        for t in res
            .get("tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(name) = t.get("name").and_then(Value::as_str) else {
                continue;
            };
            if !self.allow.is_empty() && !self.allow.iter().any(|a| a == name || a == "*") {
                continue;
            }
            let sc = t
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| json!({"type":"object"}));
            let est = serde_json::to_string(&sc)?.len().div_ceil(4);
            let desc = t
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .into();
            reg.register_tool_mid_window(McpToolDef {
                server: self.srv.clone(),
                name: name.into(),
                description: desc,
                input_schema: sc,
                ts_signature: format!("{name}(args: object): Res<unknown>"),
                est_schema_tokens: est,
            });
            n += 1;
        }
        Ok(n)
    }
    pub async fn invoke(&mut self, reg: &McpRegistry, name: &str, args: Value) -> Result<Value> {
        let _ = reg.validate_invoke(name, &args)?;
        self.rpc("tools/call", json!({"name": name, "arguments": args}))
            .await
    }
    async fn rpc(&mut self, m: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let line = format!(
            "{}\n",
            json!({"jsonrpc":"2.0","id":id,"method":m,"params":params})
        );
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await?;
        let srv = &self.srv;
        let fut = async {
            let mut raw = Vec::new();
            let mut skipped = 0usize;
            loop {
                raw.clear();
                let mut eof = false;
                loop {
                    let avail = self.stdout.fill_buf().await?;
                    if avail.is_empty() {
                        eof = true;
                        break;
                    }
                    if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
                        let take = pos + 1;
                        if raw.len().saturating_add(take) > MAX_RPC_LINE_BYTES {
                            self.stdout.consume(take);
                            return Err(rt("MCP response line exceeded 4 MiB"));
                        }
                        raw.extend_from_slice(&avail[..take]);
                        self.stdout.consume(take);
                        break;
                    }
                    let take = avail.len();
                    if raw.len().saturating_add(take) > MAX_RPC_LINE_BYTES {
                        self.stdout.consume(take);
                        const MAX_DRAIN_BYTES: usize = 16 * 1024 * 1024;
                        let mut drained = 0usize;
                        while drained < MAX_DRAIN_BYTES {
                            let rem = self.stdout.fill_buf().await?;
                            if rem.is_empty() {
                                break;
                            }
                            if let Some(nl) = rem.iter().position(|&b| b == b'\n') {
                                self.stdout.consume(nl + 1);
                                break;
                            }
                            let n = rem.len();
                            drained = drained.saturating_add(n);
                            self.stdout.consume(n);
                        }
                        return Err(rt("MCP response line exceeded 4 MiB"));
                    }
                    raw.extend_from_slice(avail);
                    self.stdout.consume(take);
                }
                if eof && raw.is_empty() {
                    return Err(rt(format!("MCP '{srv}' EOF during '{m}'")));
                }
                let p: Value = serde_json::from_slice(&raw)?;
                if p.get("id").and_then(Value::as_u64) != Some(id) {
                    skipped += 1;
                    if skipped > MAX_SKIPPED_MESSAGES {
                        return Err(rt(format!(
                            "MCP '{srv}' exceeded {MAX_SKIPPED_MESSAGES} skipped messages"
                        )));
                    }
                    continue;
                }
                if let Some(e) = p.get("error") {
                    return Err(rt(format!("MCP '{srv}' error: {e}")));
                }
                return Ok(p.get("result").cloned().unwrap_or(Value::Null));
            }
        };
        tokio::time::timeout(RPC_TIMEOUT, fut)
            .await
            .map_err(|_| EviternError::DeadlineExceeded(format!("MCP '{m}' timeout")))?
    }
    pub async fn close(mut self) {
        let _ = self.child.kill().await;
    }
}
