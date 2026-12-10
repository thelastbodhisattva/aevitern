use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use evitern_core::{EviternError, McpRegistry, McpServerConfig, McpToolDef, Result};

const RPC_TIMEOUT: Duration = Duration::from_secs(30);

pub struct StdioMcpClient {
    server_name: String,
    allowed_tools: Vec<String>,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: AtomicU64,
}

impl std::fmt::Debug for StdioMcpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StdioMcpClient")
            .field("server_name", &self.server_name)
            .finish()
    }
}

impl StdioMcpClient {
    pub async fn connect(server_name: String, cfg: &McpServerConfig) -> Result<Self> {
        let mut child = Command::new(&cfg.command)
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
            .ok_or_else(|| EviternError::Runtime("mcp stdin unavailable".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| EviternError::Runtime("mcp stdout unavailable".into()))?;
        let mut c = Self {
            server_name,
            allowed_tools: cfg.allowed_tools.clone(),
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: AtomicU64::new(1),
        };
        let _ = c.rpc("initialize", serde_json::json!({"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "evitern", "version": "0.1.0"}})).await?;
        Ok(c)
    }

    pub async fn discover_into_registry(&mut self, reg: &mut McpRegistry) -> Result<usize> {
        let res = self.rpc("tools/list", serde_json::json!({})).await?;
        let mut added = 0usize;
        for t in res
            .get("tools")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(name) = t.get("name").and_then(serde_json::Value::as_str) else {
                continue;
            };
            if !self.allowed_tools.is_empty()
                && !self.allowed_tools.iter().any(|a| a == name || a == "*")
            {
                continue;
            }
            let schema = t
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({"type": "object"}));
            let est = serde_json::to_string(&schema)?.len().div_ceil(4);
            reg.register_tool_mid_window(McpToolDef {
                server: self.server_name.clone(),
                name: name.into(),
                description: t
                    .get("description")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .into(),
                input_schema: schema,
                ts_signature: format!("{name}(args: object): Res<unknown>"),
                est_schema_tokens: est,
            });
            added += 1;
        }
        Ok(added)
    }

    pub async fn invoke(
        &mut self,
        reg: &McpRegistry,
        tool_name: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let _ = reg.validate_invoke(tool_name, &args)?;
        self.rpc(
            "tools/call",
            serde_json::json!({"name": tool_name, "arguments": args}),
        )
        .await
    }

    async fn rpc(&mut self, method: &str, params: serde_json::Value) -> Result<serde_json::Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut line = serde_json::to_string(
            &serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        )?;
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await?;
        tokio::time::timeout(RPC_TIMEOUT, async {
            let mut buf = String::new();
            loop {
                buf.clear();
                if self.stdout.read_line(&mut buf).await? == 0 {
                    return Err(EviternError::Runtime(format!(
                        "MCP '{}' EOF during '{method}'",
                        self.server_name
                    )));
                }
                let p: serde_json::Value = serde_json::from_str(&buf)?;
                if p.get("id").and_then(serde_json::Value::as_u64) != Some(id) {
                    continue;
                }
                if let Some(e) = p.get("error") {
                    return Err(EviternError::Runtime(format!(
                        "MCP '{}' error: {e}",
                        self.server_name
                    )));
                }
                return Ok(p.get("result").cloned().unwrap_or(serde_json::Value::Null));
            }
        })
        .await
        .map_err(|_| EviternError::DeadlineExceeded(format!("MCP '{method}' timeout")))?
    }

    pub async fn close(mut self) {
        let _ = self.child.kill().await;
    }
}
