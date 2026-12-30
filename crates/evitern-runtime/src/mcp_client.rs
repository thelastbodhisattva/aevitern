use evitern_core::{EviternError, McpRegistry, McpServerConfig, McpToolDef, Result};
use serde_json::{Value, json};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RPC_LINE_BYTES: usize = 4 * 1024 * 1024;
const MAX_SKIPPED_MESSAGES: usize = 256;
const MAX_STDERR_RING_BYTES: usize = 4 * 1024;

pub struct StdioMcpClient {
    srv: String,
    cfg: McpServerConfig,
    allow: Vec<String>,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr_ring: Arc<Mutex<Vec<u8>>>,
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

fn append_stderr_ring(ring: &Arc<Mutex<Vec<u8>>>, chunk: &[u8]) {
    if let Ok(mut buf) = ring.lock() {
        if chunk.len() >= MAX_STDERR_RING_BYTES {
            buf.clear();
            buf.extend_from_slice(&chunk[chunk.len() - MAX_STDERR_RING_BYTES..]);
        } else {
            let overflow = buf
                .len()
                .saturating_add(chunk.len())
                .saturating_sub(MAX_STDERR_RING_BYTES);
            if overflow > 0 {
                buf.drain(..overflow);
            }
            buf.extend_from_slice(chunk);
        }
    }
}

fn read_stderr_tail(ring: &Arc<Mutex<Vec<u8>>>) -> String {
    let bytes = ring.lock().map(|b| b.clone()).unwrap_or_default();
    String::from_utf8_lossy(&bytes).trim().to_owned()
}

type SpawnedMcp = (
    Child,
    ChildStdin,
    BufReader<ChildStdout>,
    Arc<Mutex<Vec<u8>>>,
);

fn spawn_mcp_process(cfg: &McpServerConfig) -> Result<SpawnedMcp> {
    let mut cmd = Command::new(&cfg.command);
    crate::process::scrub_child_env(&mut cmd);
    crate::process::cfg_pg(&mut cmd);
    let mut child = cmd
        .args(&cfg.args)
        .envs(&cfg.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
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
    let ring = Arc::new(Mutex::new(Vec::new()));
    if let Some(mut err) = child.stderr.take() {
        let r = Arc::clone(&ring);
        tokio::spawn(async move {
            let mut buf = [0u8; 1024];
            while let Ok(n) = err.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                append_stderr_ring(&r, &buf[..n]);
            }
        });
    }
    Ok((child, stdin, BufReader::new(out), ring))
}

impl StdioMcpClient {
    pub async fn connect(srv: String, cfg: &McpServerConfig) -> Result<Self> {
        let (child, stdin, stdout, stderr_ring) = spawn_mcp_process(cfg)?;
        let mut c = Self {
            srv,
            cfg: cfg.clone(),
            allow: cfg.allowed_tools.clone(),
            child,
            stdin,
            stdout,
            stderr_ring,
            next_id: AtomicU64::new(1),
        };
        c.handshake().await?;
        Ok(c)
    }

    async fn handshake(&mut self) -> Result<()> {
        let init = json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "evitern", "version": env!("CARGO_PKG_VERSION")}
        });
        let _ = self.rpc_once("initialize", init).await?;
        let notif = json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}});
        tokio::time::timeout(RPC_TIMEOUT, self.write_msg(&notif))
            .await
            .map_err(|_| {
                EviternError::DeadlineExceeded("MCP 'notifications/initialized' timeout".into())
            })??;
        Ok(())
    }

    async fn kill_child_pg(&mut self) {
        if let Some(pid) = self.child.id() {
            crate::process::kill_pgid(pid);
        }
        let _ = self.child.kill().await;
    }

    async fn respawn(&mut self) -> Result<()> {
        self.kill_child_pg().await;
        let (child, stdin, stdout, stderr_ring) = spawn_mcp_process(&self.cfg)?;
        self.child = child;
        self.stdin = stdin;
        self.stdout = stdout;
        self.stderr_ring = stderr_ring;
        self.handshake().await
    }

    fn fmt_with_stderr(&self, base: String) -> EviternError {
        let tail = read_stderr_tail(&self.stderr_ring);
        if tail.is_empty() {
            rt(base)
        } else {
            rt(format!("{base} (stderr: {tail})"))
        }
    }

    async fn write_msg(&mut self, msg: &Value) -> Result<()> {
        let mut buf = serde_json::to_vec(msg)?;
        buf.push(b'\n');
        self.stdin.write_all(&buf).await?;
        self.stdin.flush().await?;
        Ok(())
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
                .unwrap_or_else(|| json!({"type": "object"}));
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
        let def = reg.validate_invoke(&format!("{}:{name}", self.srv), &args)?;
        self.rpc("tools/call", json!({"name": def.name, "arguments": args}))
            .await
    }

    async fn read_line_bounded(&mut self, raw: &mut Vec<u8>) -> Result<bool> {
        raw.clear();
        loop {
            let avail = self.stdout.fill_buf().await?;
            if avail.is_empty() {
                return Ok(raw.is_empty());
            }
            let nl = avail.iter().position(|&b| b == b'\n');
            let take = nl.map_or(avail.len(), |p| p + 1);
            if raw.len().saturating_add(take) > MAX_RPC_LINE_BYTES {
                self.stdout.consume(take);
                if nl.is_none() {
                    let mut drained = 0usize;
                    while drained < 16 * 1024 * 1024 {
                        let rem = self.stdout.fill_buf().await?;
                        if rem.is_empty() {
                            break;
                        }
                        let n = rem
                            .iter()
                            .position(|&b| b == b'\n')
                            .map_or(rem.len(), |p| p + 1);
                        let done = n <= rem.len() && rem[n - 1] == b'\n';
                        drained = drained.saturating_add(n);
                        self.stdout.consume(n);
                        if done {
                            break;
                        }
                    }
                }
                return Err(rt("MCP response line exceeded 4 MiB"));
            }
            raw.extend_from_slice(&avail[..take]);
            self.stdout.consume(take);
            if nl.is_some() {
                return Ok(false);
            }
        }
    }

    async fn rpc(&mut self, m: &str, params: Value) -> Result<Value> {
        match self.rpc_once(m, params.clone()).await {
            Ok(v) => Ok(v),
            Err(e) if is_pipe_or_eof_err(&e) => {
                if m == "tools/call" {
                    let _ = self.respawn().await;
                    return Err(e);
                }
                self.respawn().await?;
                self.rpc_once(m, params).await
            }
            Err(e) => Err(e),
        }
    }

    async fn rpc_once(&mut self, m: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let fut = async {
            let msg = json!({"jsonrpc": "2.0", "id": id, "method": m, "params": params});
            self.write_msg(&msg).await.map_err(|e| {
                self.fmt_with_stderr(format!("MCP '{}' write error during '{m}': {e}", self.srv))
            })?;
            let (mut raw, mut skipped) = (Vec::new(), 0usize);
            loop {
                if self.read_line_bounded(&mut raw).await? {
                    return Err(
                        self.fmt_with_stderr(format!("MCP '{}' EOF during '{m}'", self.srv))
                    );
                }
                let p: Value = serde_json::from_slice(&raw)?;
                if p.get("method").is_some() || p.get("id").and_then(Value::as_u64) != Some(id) {
                    skipped += 1;
                    if skipped > MAX_SKIPPED_MESSAGES {
                        return Err(rt(format!(
                            "MCP '{}' exceeded {MAX_SKIPPED_MESSAGES} skipped messages",
                            self.srv
                        )));
                    }
                    continue;
                }
                if let Some(e) = p.get("error") {
                    return Err(rt(format!("MCP '{}' error: {e}", self.srv)));
                }
                return Ok(p.get("result").cloned().unwrap_or(Value::Null));
            }
        };
        tokio::time::timeout(RPC_TIMEOUT, fut)
            .await
            .map_err(|_| EviternError::DeadlineExceeded(format!("MCP '{m}' timeout")))?
    }

    pub async fn close(mut self) {
        self.kill_child_pg().await;
    }
}

fn is_pipe_or_eof_err(e: &EviternError) -> bool {
    match e {
        EviternError::Io(io) => matches!(
            io.kind(),
            std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::UnexpectedEof
                | std::io::ErrorKind::ConnectionReset
        ),
        EviternError::Runtime(msg) => {
            msg.contains("EOF during")
                || msg.contains("write error during")
                || msg.contains("Broken pipe")
        }
        EviternError::DeadlineExceeded(_) | EviternError::Json(_) => true,
        _ => false,
    }
}

/// Refreshes a `McpRegistry`'s deferred `tool_search` index in-place with zero prefix cache wipe.
pub fn reload_mcp_deferred_index(reg: &mut McpRegistry, tools: Vec<McpToolDef>) -> usize {
    reg.refresh_deferred_index_in_place(tools)
}

/// Streamable-HTTP / SSE MCP client for remote or local HTTP JSON-RPC MCP servers.
#[derive(Debug, Clone)]
pub struct McpHttpClient {
    server: String,
    endpoint: String,
    auth_token: Option<String>,
    next_id: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl McpHttpClient {
    pub fn new(server: String, endpoint: String, auth_token: Option<String>) -> Self {
        Self {
            server,
            endpoint,
            auth_token,
            next_id: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1)),
        }
    }

    pub async fn call_rpc(&self, method: &str, params: Value) -> Result<Value> {
        use bytes::Bytes;
        use http::{Method, Request, header};
        use http_body_util::{BodyExt as _, Full, Limited};
        use hyper_util::client::legacy::Client;
        use hyper_util::rt::TokioExecutor;

        let auth = if self.auth_token.as_deref().is_some_and(|s| !s.is_empty()) {
            evitern_core::AuthMode::ApiKey
        } else {
            evitern_core::AuthMode::None
        };
        evitern_core::validate_provider_url(&self.endpoint, auth)?;
        let id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let body = serde_json::to_vec(
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        )?;
        let mut rb = Request::builder()
            .method(Method::POST)
            .uri(&self.endpoint)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream");
        if let Some(tok) = self.auth_token.as_deref().filter(|s| !s.is_empty()) {
            rb = rb.header(header::AUTHORIZATION, format!("Bearer {tok}"));
        }
        let req = rb
            .body(Full::new(Bytes::from(body)))
            .map_err(|e| EviternError::Config(e.to_string()))?;
        let conn = hyper_rustls::HttpsConnectorBuilder::new()
            .with_native_roots()
            .map_err(|e| rt(format!("MCP HTTP TLS roots: {e}")))?
            .https_or_http()
            .enable_http1()
            .build();
        let client = Client::builder(TokioExecutor::new()).build(conn);
        let resp = tokio::time::timeout(RPC_TIMEOUT, client.request(req))
            .await
            .map_err(|_| EviternError::DeadlineExceeded(format!("MCP HTTP '{method}' timeout")))?
            .map_err(|e| rt(format!("MCP HTTP '{}': {e}", self.server)))?;
        if !resp.status().is_success() {
            return Err(rt(format!(
                "MCP HTTP '{}' status {}",
                self.server,
                resp.status()
            )));
        }
        let raw = tokio::time::timeout(
            RPC_TIMEOUT,
            Limited::new(resp.into_body(), MAX_RPC_LINE_BYTES).collect(),
        )
        .await
        .map_err(|_| EviternError::DeadlineExceeded(format!("MCP HTTP '{method}' body timeout")))?
        .map_err(|e| rt(format!("MCP HTTP body: {e}")))?
        .to_bytes();
        let text = String::from_utf8_lossy(&raw);
        let json_str = text
            .lines()
            .filter_map(|l| l.strip_prefix("data:").map(str::trim))
            .rfind(|l| l.starts_with('{'))
            .unwrap_or_else(|| text.trim());
        let p: Value = serde_json::from_str(json_str)?;
        if p.get("id").and_then(Value::as_u64) != Some(id) {
            return Err(rt(format!("MCP HTTP '{}' id mismatch", self.server)));
        }
        if let Some(e) = p.get("error") {
            return Err(rt(format!("MCP HTTP '{}' error: {e}", self.server)));
        }
        Ok(p.get("result").cloned().unwrap_or(Value::Null))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn wave3_streamable_http_mcp_and_zero_cache_wipe_reload() -> Result<()> {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let srv = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"tools\":[{\"name\":\"ping\"}]}}\n\n";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        let cli = McpHttpClient::new("demo".into(), format!("http://{addr}/mcp"), None);
        let res = cli.call_rpc("tools/list", json!({})).await?;
        srv.await.ok();
        assert_eq!(res["tools"][0]["name"], "ping");

        let mut reg = McpRegistry::new(128_000)?;
        let before = reg.frozen_tools_sha256().to_owned();
        let count = reload_mcp_deferred_index(
            &mut reg,
            vec![McpToolDef {
                server: "demo".into(),
                name: "ping".into(),
                description: "ping server".into(),
                input_schema: json!({"type": "object"}),
                ts_signature: "ping(): void".into(),
                est_schema_tokens: 16,
            }],
        );
        assert_eq!(count, 1);
        assert_eq!(reg.frozen_tools_sha256(), before);
        Ok(())
    }
}
