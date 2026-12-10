use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use evitern_core::{EviternError, McpRegistry, McpServerConfig, McpToolDef, Result};

/// Minimal JSON-RPC 2.0 stdio MCP client (zero legacy argument-coercion shims).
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
        let mut cmd = Command::new(&cfg.command);
        cmd.args(&cfg.args)
            .envs(&cfg.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = cmd.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| EviternError::Runtime("mcp stdin pipe unavailable".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| EviternError::Runtime("mcp stdout pipe unavailable".to_owned()))?;
        let mut client = Self {
            server_name,
            allowed_tools: cfg.allowed_tools.clone(),
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: AtomicU64::new(1),
        };
        let _ = client
            .rpc(
                "initialize",
                serde_json::json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {"name": "evitern", "version": "0.1.0"}
                }),
            )
            .await?;
        Ok(client)
    }

    pub async fn discover_into_registry(&mut self, registry: &mut McpRegistry) -> Result<usize> {
        let res = self.rpc("tools/list", serde_json::json!({})).await?;
        let tools = res
            .get("tools")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut added = 0usize;
        for t in tools {
            let Some(name) = t.get("name").and_then(serde_json::Value::as_str) else {
                continue;
            };
            if !self.allowed_tools.is_empty()
                && !self.allowed_tools.iter().any(|a| a == name || a == "*")
            {
                continue;
            }
            let desc = t
                .get("description")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_owned();
            let schema = t
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({"type": "object"}));
            let schema_str = serde_json::to_string(&schema)?;
            let ts_sig = format!("{name}(args: object): Res<unknown>");
            registry.register_tool_mid_window(McpToolDef {
                server: self.server_name.clone(),
                name: name.to_owned(),
                description: desc,
                input_schema: schema,
                ts_signature: ts_sig,
                est_schema_tokens: schema_str.len().div_ceil(4),
            });
            added += 1;
        }
        Ok(added)
    }

    pub async fn invoke(
        &mut self,
        registry: &McpRegistry,
        tool_name: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let _ = registry.validate_invoke(tool_name, &args)?;
        self.rpc(
            "tools/call",
            serde_json::json!({
                "name": tool_name,
                "arguments": args
            }),
        )
        .await
    }

    async fn rpc(&mut self, method: &str, params: serde_json::Value) -> Result<serde_json::Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let msg = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        let mut line = serde_json::to_string(&msg)?;
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await?;

        let mut resp_line = String::new();
        let n = self.stdout.read_line(&mut resp_line).await?;
        if n == 0 {
            return Err(EviternError::Runtime(format!(
                "MCP server '{}' closed stdout during '{method}'",
                self.server_name
            )));
        }
        let parsed: serde_json::Value = serde_json::from_str(&resp_line)?;
        if let Some(err) = parsed.get("error") {
            return Err(EviternError::Runtime(format!(
                "MCP server '{}' error on '{method}': {err}",
                self.server_name
            )));
        }
        Ok(parsed
            .get("result")
            .cloned()
            .unwrap_or(serde_json::Value::Null))
    }

    pub async fn close(mut self) {
        let _ = self.child.kill().await;
    }
}
