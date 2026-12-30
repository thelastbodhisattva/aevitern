use evitern_core::*;
use evitern_runtime::{
    ChatMessage, CodemodeConfig, CodemodeEngine, DeadlineWatch, LlmTransport, SessionConfig,
    SessionEngine, SessionEvent, fill_csprng_bytes,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, watch};

const MAX_DAEMON_TURNS: usize = 30;

fn append_jsonl_line(path: &Path, val: &Value) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{val}");
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct DaemonInfo {
    pub(crate) pid: u32,
    pub(crate) addr: String,
    pub(crate) token: String,
    pub(crate) started_at: String,
}

struct Sess(String, String, Vec<Value>, watch::Sender<u64>);
type Sessions = Arc<Mutex<BTreeMap<String, Sess>>>;
type AttachSnap = (Vec<Value>, bool, watch::Receiver<u64>);
type BgDaemon = (DaemonInfo, tokio::task::JoinHandle<Result<()>>);
type RunEnv = (Arc<Config>, PathBuf, PathBuf);
type Ctx = (Sessions, RunEnv, String, watch::Sender<bool>);
type EvCb<'a> = &'a mut dyn FnMut(&Value);

pub(crate) fn task_jsonl_path(repo: &Path, sid: &str) -> PathBuf {
    let safe: String = sid
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    let stem = if safe.is_empty() { "task" } else { &safe };
    repo.join(".evitern/tasks").join(format!("{stem}.jsonl"))
}

async fn send_val<W: tokio::io::AsyncWrite + Unpin>(w: &mut W, v: &Value) -> Result<()> {
    Ok(w.write_all(format!("{v}\n").as_bytes()).await?)
}

async fn state_list(st: &Sessions) -> Vec<Value> {
    let f = |(id, s): (&String, &Sess)| json!({"session_id": id, "prompt": s.0, "status": s.1, "events": s.2.len()});
    st.lock().await.iter().map(f).collect()
}

async fn state_push(
    st: &Sessions,
    repo: &Path,
    sid: &str,
    k: &str,
    body: String,
    extra: Option<Value>,
    done: Option<&str>,
) {
    let clean_body = SecretScrubber::new()
        .map(|sc| sc.scrub(&body))
        .unwrap_or(body);
    let ev = {
        let mut g = st.lock().await;
        let mk = || {
            Sess(
                clean_body.clone(),
                "running".into(),
                vec![],
                watch::channel(0).0,
            )
        };
        let s = g.entry(sid.into()).or_insert_with(mk);
        let seq = s.2.len() as u64 + 1;
        let mut ev = json!({"seq": seq, "ts": now_rfc3339(), "kind": k, "body": clean_body});
        if let (Some(obj), Some(ex)) = (
            ev.as_object_mut(),
            extra.and_then(|v| v.as_object().cloned()),
        ) {
            obj.extend(ex);
        }
        s.2.push(ev.clone());
        if let Some(d) = done {
            s.1 = d.into();
        }
        let _ = s.3.send(seq);
        ev
    };
    let jp = task_jsonl_path(repo, sid);
    append_jsonl_line(&jp, &ev);
    let _ = set_owner_only_perms(&repo.join(".evitern/tasks"), true);
    let _ = set_owner_only_perms(&jp, false);
}

async fn state_since(st: &Sessions, sid: &str, at: u64) -> Option<AttachSnap> {
    let g = st.lock().await;
    let s = g.get(sid)?;
    let evs = s.2.get(at as usize..).unwrap_or_default().to_vec();
    Some((evs, s.1 != "running", s.3.subscribe()))
}

async fn run_detached_agent(
    st: &Sessions,
    cfg: &Config,
    repo: &Path,
    db: &Path,
    sid: &str,
    prompt: String,
) -> Result<(String, Vec<String>)> {
    let role = cfg.coordinator_binding()?.clone();
    let prov = cfg
        .providers
        .get(&role.provider)
        .ok_or_else(|| EviternError::UnknownProvider(role.provider.clone()))?
        .clone();
    let api_key = cfg.resolve_api_key(&role.provider)?;
    let mut ledger = DurableStepLedger::open(db)?;
    let _ = ledger.admit_session(sid, &format!("d-{}", unique_id()), "daemon");
    let (_, raw_mem) = ledger.materialize_memory_snapshot()?;
    let mem_view = render_frozen_memory_with_docs(&raw_mem, repo, crate::tui::FROZEN_DOC_MAX_BYTES);
    let _ = ledger.append_transcript(sid, TranscriptKind::User, &prompt);

    let mut cm_cfg = CodemodeConfig::for_workspace(repo.to_path_buf());
    cm_cfg.host_cmd_timeout_cap_s = cfg.orchestration.host_cmd_timeout_cap_s;
    let mcp = McpRegistry::new(DEFAULT_CONTEXT_WINDOW_TOKENS)?;
    let dl = DeadlineWatch::with_timeout(Duration::from_secs(600));
    let tr = LlmTransport::new()?;
    let swarm_parent = evitern_runtime::SwarmParentContext {
        repo: repo.to_path_buf(),
        session_id: sid.to_string(),
        epoch_id: 1,
        epoch_header_sha256: String::new(),
        system_prompt: BUILTIN_SYSTEM_PROMPT.into(),
        mcp: mcp.clone(),
        mcp_invoker: None,
        transport: tr.clone(),
        provider: prov.clone(),
        role: role.clone(),
        api_key: api_key.clone(),
        scout_binding: crate::tui::resolve_scout_binding(cfg),
        ledger_path: Some(db.to_path_buf()),
        no_sandbox: false,
        host_cmd_timeout_cap_s: cfg.orchestration.host_cmd_timeout_cap_s,
        max_concurrent_workers: cfg.orchestration.max_concurrent_workers,
        current_depth: 0,
    };
    let codemode = Arc::new(
        CodemodeEngine::new(cm_cfg, mcp)?
            .with_session_id(sid.to_string())
            .with_ledger_path(db.to_path_buf())
            .set_swarm_invoker(Some(crate::tui::build_swarm_invoker(
                swarm_parent,
                tokio::runtime::Handle::current(),
                Some(dl.clone()),
                false,
            ))),
    );

    let s_cfg = SessionConfig {
        session_id: sid.to_string(),
        max_turns: MAX_DAEMON_TURNS,
        prompt_cache_key: Some(format!("daemon:{sid}")),
        ..SessionConfig::default()
    };
    let mut engine = SessionEngine::new(tr, prov, role, api_key, codemode, s_cfg);
    let sys_prompt = format!("{BUILTIN_SYSTEM_PROMPT}\n\n{mem_view}");
    let manifest =
        evitern_runtime::build_turn0_workspace_manifest_with_query(repo, &ledger, &prompt);
    engine.push_message(ChatMessage::new("system", sys_prompt));
    engine.push_message(ChatMessage::new("user", format!("{manifest}\n\n{prompt}")));

    let mut collected_events: Vec<(String, String, Option<Value>)> = Vec::new();
    let outcome = engine
        .run_until_done(Some(&dl), |ev| {
            if let SessionEvent::ToolCallFinished {
                name, ok, wall_ms, ..
            } = ev
            {
                collected_events.push((
                    "tool".into(),
                    format!("{name}: {}", if ok { "ok" } else { "err" }),
                    Some(json!({"tool": name, "ok": ok, "wall_ms": wall_ms})),
                ));
            }
        })
        .await?;

    let cas_commits: Vec<String> = ledger
        .list_cas_commits(Some(sid), 64)
        .unwrap_or_default()
        .into_iter()
        .map(|c| c.commit_id)
        .collect();
    for (kind, body, extra) in collected_events {
        let mut ex = extra.unwrap_or_else(|| json!({}));
        if let Some(obj) = ex.as_object_mut() {
            obj.insert("cas_commits".into(), json!(cas_commits));
        }
        state_push(st, repo, sid, &kind, body, Some(ex), None).await;
    }
    let _ = ledger.append_transcript(sid, TranscriptKind::Assistant, &outcome.final_text);
    let _ = ledger.update_session_phase(sid, TaskPhase::Completed);
    let _ = ledger.checkpoint_passive();
    Ok((outcome.final_text, cas_commits))
}

fn spawn_detached(ctx: &Ctx, sid: String, p: String) {
    let (st, (cfg, repo, db)) = (ctx.0.clone(), ctx.1.clone());
    tokio::spawn(async move {
        state_push(
            &st,
            &repo,
            &sid,
            "started",
            "detached running".into(),
            None,
            None,
        )
        .await;
        if cfg.coordinator_binding().is_err() {
            if let Ok(mut l) = DurableStepLedger::open(&db) {
                let _ = l.admit_session(&sid, &format!("d-{}", unique_id()), "daemon");
                let _ = l.append_transcript(&sid, TranscriptKind::User, &p);
            }
            state_push(
                &st,
                &repo,
                &sid,
                "status",
                "detached idle".into(),
                None,
                Some("completed"),
            )
            .await;
            return;
        }
        match run_detached_agent(&st, &cfg, &repo, &db, &sid, p).await {
            Ok((text, cas)) => {
                state_push(
                    &st,
                    &repo,
                    &sid,
                    "assistant",
                    text,
                    Some(json!({"cas_commits": cas})),
                    Some("completed"),
                )
                .await;
            }
            Err(e) => {
                state_push(
                    &st,
                    &repo,
                    &sid,
                    "error",
                    e.to_string(),
                    None,
                    Some("failed"),
                )
                .await;
            }
        }
    });
}

async fn handle_conn(stream: TcpStream, ctx: Arc<Ctx>) {
    let (r, mut w) = stream.into_split();
    let mut line = String::new();
    let mut br = BufReader::new(r.take(1_048_577));
    if br.read_line(&mut line).await.unwrap_or(0) == 0 || line.len() > 1_048_576 {
        return;
    }
    let err = |m: &str| json!({"ok": false, "error": m});
    let Ok(req) = serde_json::from_str::<Value>(&line) else {
        let _ = send_val(&mut w, &err("invalid json")).await;
        return;
    };
    let t = req["token"].as_str().unwrap_or("").as_bytes();
    let x = std::iter::zip(t, ctx.2.as_bytes()).fold(0, |a, (&l, &r)| a | (l ^ r));
    if t.len() != ctx.2.len() || x != 0 {
        let _ = send_val(&mut w, &err("unauthorized")).await;
        return;
    }
    let reply = match req["op"].as_str().unwrap_or("") {
        "attach" => {
            let sid = req["session_id"].as_str().unwrap_or("");
            let (mut cur, mut shut) = (req["since_seq"].as_u64().unwrap_or(0), ctx.3.subscribe());
            loop {
                let Some((evs, done, mut rx)) = state_since(&ctx.0, sid, cur).await else {
                    break err("not found");
                };
                for ev in evs {
                    cur = cur.saturating_add(1);
                    let msg = json!({"ok": true, "event": ev});
                    if send_val(&mut w, &msg).await.is_err() {
                        return;
                    }
                }
                if done {
                    break json!({"ok": true, "done": true, "session_id": sid});
                }
                tokio::select! {
                    r = rx.changed() => if r.is_err() { return; },
                    _ = shut.changed() => return,
                }
            }
        }
        "ping" => {
            let n = state_list(&ctx.0).await.len();
            json!({"ok": true, "pid": std::process::id(), "active_sessions": n})
        }
        "list" => json!({"ok": true, "sessions": state_list(&ctx.0).await}),
        "submit" => match req["prompt"].as_str().unwrap_or("").trim() {
            "" => err("empty prompt"),
            p => {
                let sid = match req["session_id"].as_str().map(str::trim) {
                    Some(s) if !s.is_empty() => s.into(),
                    _ => format!("d-{}", unique_id()),
                };
                state_push(&ctx.0, &(ctx.1).1, &sid, "submitted", p.into(), None, None).await;
                spawn_detached(&ctx, sid.clone(), p.into());
                json!({"ok": true, "session_id": sid, "seq": 1})
            }
        },
        "shutdown" => {
            let _ = ctx.3.send(true);
            json!({"ok": true, "shutdown": true})
        }
        o => err(&format!("unknown op '{o}'")),
    };
    let _ = send_val(&mut w, &reply).await;
}

pub(crate) async fn start_daemon(cfg: Config, repo: PathBuf, db: PathBuf) -> Result<BgDaemon> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut tb = [0u8; 32];
    fill_csprng_bytes(&mut tb)?;
    let (addr, tok) = (listener.local_addr()?.to_string(), hex_lower(&tb));
    let info = DaemonInfo {
        pid: std::process::id(),
        addr,
        token: tok.clone(),
        started_at: now_rfc3339(),
    };
    let ip = repo.join(".evitern/daemon.json");
    atomic_write_bytes(&ip, serde_json::to_string_pretty(&info)?.as_bytes(), true)?;
    let _ = set_owner_only_perms(&repo.join(".evitern"), true);
    let (shut, mut shut_rx) = watch::channel(false);
    let env = (Arc::new(cfg), repo, db);
    let ctx = Arc::new((Sessions::default(), env, tok, shut));
    let handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shut_rx.changed() => if *shut_rx.borrow() { break; },
                res = listener.accept() => if let Ok((s, _)) = res { tokio::spawn(handle_conn(s, Arc::clone(&ctx))); },
            }
        }
        let _ = std::fs::remove_file(&ip);
        Ok(())
    });
    Ok((info, handle))
}

pub(crate) fn load_daemon_info(repo: &Path) -> Result<DaemonInfo> {
    let raw = std::fs::read_to_string(repo.join(".evitern/daemon.json"))
        .map_err(|e| EviternError::Config(format!("daemon: {e}")))?;
    let info: DaemonInfo = serde_json::from_str(&raw)?;
    let sa: std::net::SocketAddr = info
        .addr
        .parse()
        .map_err(|e| EviternError::Config(format!("daemon addr: {e}")))?;
    if !sa.ip().is_loopback() {
        return Err(EviternError::Config("daemon addr must be loopback".into()));
    }
    Ok(info)
}

pub(crate) async fn daemon_rpc_once(info: &DaemonInfo, req: &Value) -> Result<Value> {
    use tokio::io::AsyncReadExt as _;
    let t = Duration::from_secs(15);
    let (r, mut w) = tokio::time::timeout(t, TcpStream::connect(&info.addr))
        .await
        .map_err(|_| EviternError::Runtime("daemon timeout".into()))??
        .into_split();
    send_val(&mut w, req).await?;
    let mut line = String::new();
    tokio::time::timeout(t, BufReader::new(r.take(1_048_577)).read_line(&mut line))
        .await
        .map_err(|_| EviternError::Runtime("daemon timeout".into()))??;
    Ok(serde_json::from_str(&line)?)
}

pub(crate) async fn daemon_ping(repo: &Path) -> Result<Value> {
    let info = load_daemon_info(repo)?;
    daemon_rpc_once(&info, &json!({"op": "ping", "token": info.token})).await
}

pub(crate) async fn daemon_stop(repo: &Path) -> Result<Value> {
    let info = load_daemon_info(repo)?;
    daemon_rpc_once(&info, &json!({"op": "shutdown", "token": info.token})).await
}

pub(crate) async fn daemon_attach(r: &Path, id: &str, at: u64, f: EvCb<'_>) -> Result<Vec<Value>> {
    let info = load_daemon_info(r)?;
    let (rd, mut w) = TcpStream::connect(&info.addr).await?.into_split();
    let req = json!({"op": "attach", "token": info.token, "session_id": id, "since_seq": at});
    send_val(&mut w, &req).await?;
    let (mut br, mut line, mut out) = (BufReader::new(rd), String::new(), Vec::new());
    while br.read_line(&mut line).await? > 0 {
        let v: Value = serde_json::from_str(&line)?;
        line.clear();
        if v["ok"] != true {
            return Err(EviternError::Runtime(v["error"].to_string()));
        }
        if let Some(ev) = v.get("event") {
            f(ev);
            out.push(ev.clone());
        } else if v["done"] == true {
            break;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn daemon_auth_submit_disconnect_attach_and_shutdown_cleanup() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("evitern_daemon_test_{}", unique_id()));
        std::fs::create_dir_all(&dir)?;
        let db = dir.join(".evitern/ledger.sqlite");
        let info_path = dir.join(".evitern/daemon.json");
        let (info, handle) = start_daemon(Config::default(), dir.clone(), db).await?;
        assert!(info_path.is_file());
        assert_eq!(info.token.len(), 64);

        let unauth = daemon_rpc_once(&info, &json!({"op": "ping", "token": "wrong-token"})).await?;
        assert_eq!(unauth["ok"], false);
        assert_eq!(unauth["error"], "unauthorized");

        let ping = daemon_ping(&dir).await?;
        assert_eq!(ping["ok"], true);
        assert_eq!(ping["active_sessions"], 0);

        let sub = daemon_rpc_once(
            &info,
            &json!({"op": "submit", "token": info.token, "session_id": "sess-detached-1", "prompt": "verify persistence"}),
        )
        .await?;
        assert_eq!(sub["ok"], true);
        assert_eq!(sub["session_id"], "sess-detached-1");

        let list = daemon_rpc_once(&info, &json!({"op": "list", "token": info.token})).await?;
        assert_eq!(list["ok"], true);
        assert_eq!(list["sessions"].as_array().map(Vec::len), Some(1));

        let mut seen = Vec::new();
        let events = daemon_attach(&dir, "sess-detached-1", 0, &mut |e| {
            seen.push(e["kind"].as_str().unwrap_or("").to_owned());
        })
        .await?;
        assert!(events.len() >= 2);
        assert_eq!(events[0]["kind"], "submitted");
        assert_eq!(events[0]["body"], "verify persistence");
        assert_eq!(seen.len(), events.len());
        assert!(seen.iter().any(|k| k == "started"));

        let tail = daemon_attach(&dir, "sess-detached-1", 1, &mut |_| {}).await?;
        assert!(!tail.is_empty() && tail.iter().all(|e| e["seq"].as_u64() > Some(1)));

        let stopped = daemon_stop(&dir).await?;
        assert_eq!(stopped["ok"], true);
        handle
            .await
            .map_err(|e| EviternError::Runtime(format!("join: {e}")))??;
        assert!(!info_path.exists());

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn wave4_daemon_csprng_tokens_and_autonomous_tool_cas_jsonl_run() -> Result<()> {
        use std::io::{Read as _, Write as _};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let dir = std::env::temp_dir().join(format!("evitern_w4_daemon_{}", unique_id()));
        std::fs::create_dir_all(dir.join("src"))?;
        std::fs::write(dir.join("src/app.py"), "def val():\n    return 1\n")?;
        let db = dir.join(".evitern/ledger.sqlite");

        // Verify path-traversal sanitization on task_jsonl_path.
        let safe_p = task_jsonl_path(&dir, "../../evil/task");
        assert!(safe_p.starts_with(dir.join(".evitern/tasks")));
        assert!(!safe_p.to_string_lossy().contains(".."));

        // Verify CSPRNG tokens are 64 lowercase hex chars and distinct across starts.
        let (i1, h1) = start_daemon(Config::default(), dir.clone(), db.clone()).await?;
        let _ = daemon_stop(&dir).await?;
        let _ = h1.await;
        assert_eq!(i1.token.len(), 64);
        assert!(
            i1.token
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        );

        // Mock OpenAI SSE LLM: Turn 1 calls edit_block, Turn 2 confirms completion.
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = Arc::clone(&stop);
        let turns = Arc::new(AtomicUsize::new(0));
        let turns_c = Arc::clone(&turns);
        let fake_secret = format!(
            "{}{}",
            "sk-ant-api03-", "ABCDEF1234567890abcdef1234567890abcdef12"
        );
        let fake_secret_srv = fake_secret.clone();
        let srv = std::thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                let Ok((mut s, _)) = listener.accept() else {
                    break;
                };
                if stop_c.load(Ordering::Relaxed) {
                    break;
                }
                let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let (mut hdr_end, mut clen) = (None::<usize>, None::<usize>);
                while let Ok(n) = s.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if hdr_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        hdr_end = Some(pos + 4);
                        for line in String::from_utf8_lossy(&raw[..pos]).lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                clen = v.trim().parse().ok();
                            }
                        }
                    }
                    if let (Some(he), Some(cl)) = (hdr_end, clen)
                        && raw.len() >= he + cl
                    {
                        break;
                    }
                    if hdr_end.is_some() && clen.is_none() {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&raw);
                if !head.starts_with("POST ") {
                    let _ = s.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    continue;
                }
                let n = turns_c.fetch_add(1, Ordering::SeqCst);
                let body = if n == 0 {
                    serde_json::json!({
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": "",
                                "tool_calls": [{
                                    "id": "tc-d-1",
                                    "type": "function",
                                    "function": {
                                        "name": "edit_block",
                                        "arguments": "{\"path\":\"src/app.py\",\"search\":\"return 1\",\"replace\":\"return 42\"}"
                                    }
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }],
                        "usage": {"prompt_tokens": 300, "completion_tokens": 10}
                    })
                    .to_string()
                } else {
                    serde_json::json!({
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": format!("Autonomous edit applied (leak {fake_secret_srv}).")
                            },
                            "finish_reason": "stop"
                        }],
                        "usage": {"prompt_tokens": 340, "prompt_tokens_details": {"cached_tokens": 280}, "completion_tokens": 5}
                    })
                    .to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
            }
        });

        let mut cfg = Config::default();
        cfg.providers.insert(
            "local".into(),
            ProviderConfig {
                protocol: ProtocolFormat::OpenAiCompatible,
                base_url: format!("http://{addr}/v1"),
                auth_mode: AuthMode::None,
                ..ProviderConfig::default()
            },
        );
        cfg.roles.coordinator = Some(RoleBinding::new("local".into(), "m-daemon".into(), None));

        let (info, handle) = start_daemon(cfg, dir.clone(), db.clone()).await?;
        assert_ne!(
            info.token, i1.token,
            "CSPRNG daemon tokens must be distinct"
        );

        let prompt_with_secret = format!("Change return 1 to return 42 using {fake_secret}");
        let sub = daemon_rpc_once(
            &info,
            &json!({"op": "submit", "token": info.token, "session_id": "w4-auto-1", "prompt": prompt_with_secret}),
        )
        .await?;
        assert_eq!(sub["ok"], true);
        let events = daemon_attach(&dir, "w4-auto-1", 0, &mut |_| {}).await?;
        assert!(
            events
                .iter()
                .any(|e| e["kind"] == "tool"
                    && !e["cas_commits"].as_array().is_none_or(Vec::is_empty)),
            "daemon must stream tool + CAS progress events: {events:?}"
        );
        assert!(
            events.iter().any(|e| {
                e["kind"] == "assistant"
                    && e["body"].as_str().is_some_and(|s| {
                        s.contains("Autonomous edit applied") && s.contains("[REDACTED_SECRET]")
                    })
            }),
            "daemon must scrub assistant secrets before streaming attach events: {events:?}"
        );
        assert!(
            events.iter().all(|e| !e.to_string().contains(&fake_secret)),
            "attach events must never contain raw secret: {events:?}"
        );
        assert!(std::fs::read_to_string(dir.join("src/app.py"))?.contains("return 42"));

        // Verify .evitern/tasks/w4-auto-1.jsonl has scrubbed streaming JSONL progress events and owner-only perms.
        let jp = task_jsonl_path(&dir, "w4-auto-1");
        let raw_jsonl = std::fs::read_to_string(&jp)?;
        assert!(
            !raw_jsonl.contains(&fake_secret) && raw_jsonl.contains("[REDACTED_SECRET]"),
            "task jsonl must scrub secrets to [REDACTED_SECRET]: {raw_jsonl}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let dir_mode = std::fs::metadata(dir.join(".evitern/tasks"))?
                .permissions()
                .mode()
                & 0o777;
            let file_mode = std::fs::metadata(&jp)?.permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700, ".evitern/tasks dir must be 0700");
            assert_eq!(file_mode, 0o600, "task jsonl file must be 0600");
        }
        let parsed: Vec<Value> = raw_jsonl
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(serde_json::from_str)
            .collect::<std::result::Result<_, _>>()?;
        assert!(
            parsed
                .iter()
                .any(|v| v["kind"] == "tool"
                    && !v["cas_commits"].as_array().is_none_or(Vec::is_empty))
                && parsed.iter().any(|v| v["kind"] == "assistant"),
            "task jsonl must record tool+CAS and assistant events: {parsed:?}"
        );

        let l = DurableStepLedger::open(&db)?;
        assert!(!l.list_cas_commits(Some("w4-auto-1"), 10)?.is_empty());

        let _ = daemon_stop(&dir).await?;
        handle
            .await
            .map_err(|e| EviternError::Runtime(format!("join: {e}")))??;
        stop.store(true, Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(addr);
        let _ = srv.join();
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
