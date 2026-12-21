use crate::tui::{
    FROZEN_DOC_MAX_BYTES, LiveSession, emit_rejected_tool_results, ensure_live_codemode,
    is_file_mutating_tool, is_readonly_tool, repair_tail_tool_calls, unanswered_tail_tool_calls,
};
use evitern_core::*;
use evitern_runtime::*;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::Arc;
use std::{collections::BTreeMap, path::PathBuf, time::Duration};

const MAX_ACP_FRAME_BYTES: usize = 1_048_576;
const MAX_ACP_HEADERS: usize = 32;
const MAX_ACP_RO_AUTO_STEPS: usize = 8;
type RpcRes = std::result::Result<(Value, bool), (i64, String)>;
type FrameRes = Result<Option<(WireFraming, std::result::Result<Value, String>)>>;
type Wf = WireFraming;
type Env = (Config, PathBuf, PathBuf, bool);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WireFraming {
    ContentLength,
    Jsonl,
}

fn guard(ok: bool, msg: &str) -> Result<()> {
    let err = || EviternError::ProtocolGuard(msg.into());
    ok.then_some(()).ok_or_else(err)
}
fn rpc_err(e: impl std::fmt::Display) -> (i64, String) {
    (-32000, e.to_string())
}
fn de_arg<T: serde::de::DeserializeOwned>(v: &Value) -> std::result::Result<T, (i64, String)> {
    serde_json::from_value(v.clone()).map_err(|e| (-32602, e.to_string()))
}
fn jstr<'a>(v: &'a Value, a: &str, b: &str) -> Option<&'a str> {
    v.get(a).or_else(|| v.get(b)).and_then(Value::as_str)
}
fn err_frame(id: Value, code: i64, msg: impl Into<String>) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg.into()}})
}

fn read_line_cap<R: BufRead>(r: &mut R, buf: &mut String) -> Result<bool> {
    buf.clear();
    let n = r.take((MAX_ACP_FRAME_BYTES + 1) as u64).read_line(buf)?;
    guard(buf.len() <= MAX_ACP_FRAME_BYTES, "acp frame > 1 MiB")?;
    Ok(n > 0)
}

fn read_rpc_frame<R: BufRead>(r: &mut R) -> FrameRes {
    let mut cur = String::new();
    while cur.trim().is_empty() && read_line_cap(r, &mut cur)? {}
    let t = cur.trim();
    if t.is_empty() {
        return Ok(None);
    }
    if t.starts_with('{') || t.starts_with('[') {
        let p = serde_json::from_str(t).map_err(|e| e.to_string());
        return Ok(Some((Wf::Jsonl, p)));
    }
    let (cl, mut clen) = (Wf::ContentLength, None::<usize>);
    for _ in 0..MAX_ACP_HEADERS {
        if cur.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = cur.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            clen = v.trim().parse().ok();
        }
        if !read_line_cap(r, &mut cur)? {
            return Ok(None);
        }
    }
    guard(cur.trim().is_empty(), "too many acp headers")?;
    let Some(len) = clen else {
        return Ok(Some((cl, Err("missing Content-Length".into()))));
    };
    guard(len <= MAX_ACP_FRAME_BYTES, "acp Content-Length > 1 MiB")?;
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    let p = serde_json::from_slice(&body).map_err(|e| e.to_string());
    Ok(Some((cl, p)))
}

fn write_rpc_frame<W: Write>(w: &mut W, framing: Wf, val: &Value) -> Result<()> {
    let b = serde_json::to_vec(val)?;
    let cl = framing == Wf::ContentLength;
    let hdr = cl.then(|| format!("Content-Length: {}\r\n\r\n", b.len()));
    w.write_all(hdr.as_deref().unwrap_or("").as_bytes())?;
    w.write_all(&b)?;
    w.write_all(if cl { b"" } else { b"\n" })?;
    w.flush().map_err(Into::into)
}

fn acp_engine<'a>(
    (cfg, repo, db, no_sb): &Env,
    live: &'a mut Option<LiveSession>,
    eng: &'a mut Option<CodemodeEngine>,
) -> Result<&'a CodemodeEngine> {
    if let Some(lv) = live.as_mut() {
        return ensure_live_codemode(cfg, lv, repo);
    }
    if eng.is_none() {
        let mut cc = CodemodeConfig::for_workspace(repo.clone());
        cc.host_cmd_timeout_cap_s = cfg.orchestration.host_cmd_timeout_cap_s;
        let mcp = McpRegistry::new(DEFAULT_CONTEXT_WINDOW_TOKENS)?;
        let e = CodemodeEngine::new(cc, mcp)?.with_ledger_path(db.clone());
        *eng = Some(e.with_sandbox(!*no_sb));
    }
    let err = || EviternError::Runtime("engine missing".into());
    eng.as_ref().ok_or_else(err)
}

#[allow(clippy::too_many_arguments)]
async fn execute_acp_tool_batch<W: Write>(
    (cfg, repo, ..): &Env,
    lv: &mut LiveSession,
    l: &mut DurableStepLedger,
    w: &mut W,
    f: Wf,
    tcs: &[WireToolCall],
) -> std::result::Result<Vec<Value>, (i64, String)> {
    let role = lv.effective_role(cfg).map_err(rpc_err)?;
    let prov = cfg
        .providers
        .get(&role.provider)
        .cloned()
        .ok_or_else(|| (-32000, format!("unknown provider '{}'", role.provider)))?;
    let key = cfg.resolve_api_key(&role.provider).map_err(rpc_err)?;
    let mut cm_cfg = CodemodeConfig::for_workspace(repo.clone());
    cm_cfg.host_cmd_timeout_cap_s = cfg.orchestration.host_cmd_timeout_cap_s;
    let mut cm_eng = CodemodeEngine::new(cm_cfg, lv.mcp.clone())
        .map_err(rpc_err)?
        .with_session_id(lv.sid.clone())
        .with_sandbox(!lv.no_sandbox);
    if let Some(lp) = lv.ledger_path.clone() {
        cm_eng = cm_eng.with_ledger_path(lp);
    }
    if let Some(inv) = lv.mcp_invoker.clone() {
        cm_eng = cm_eng.with_mcp_invoker(inv);
    }
    if let Some(sw) = lv.build_swarm_invoker(cfg, repo.clone(), Some(&role), None) {
        cm_eng = cm_eng.set_swarm_invoker(Some(sw));
    }
    let se = SessionEngine::new(
        lv.transport.clone(),
        prov,
        role,
        key,
        Arc::new(cm_eng),
        SessionConfig {
            session_id: lv.sid.clone(),
            prompt_cache_key: Some(lv.pool.prompt_cache_key().into()),
            ..SessionConfig::default()
        },
    );
    let mut out = Vec::new();
    for r in se.execute_tool_batch(tcs).await {
        let cas = serde_json::from_str::<Value>(&r.content)
            .ok()
            .and_then(|v| v.get("cas_commit_id").cloned())
            .unwrap_or(Value::Null);
        let _ = l.append_transcript(&lv.sid, TranscriptKind::ToolResult, &r.content);
        lv.push_message(ChatMessage::tool_result(&r.id, r.content.clone()));
        let _ = write_rpc_frame(
            w,
            f,
            &json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": lv.sid,
                    "kind": "tool_call_update",
                    "toolCallId": r.id,
                    "name": r.name,
                    "status": if r.ok { "completed" } else { "failed" },
                    "casCommit": cas,
                    "compiles": Value::Null,
                }
            }),
        );
        out.push(json!({"id": r.id, "name": r.name, "ok": r.ok, "content": r.content}));
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
async fn run_acp_prompt_turn<W: Write>(
    e: &Env,
    lv: &mut LiveSession,
    l: &mut DurableStepLedger,
    cx: &mut Option<tokio::sync::watch::Sender<bool>>,
    w: &mut W,
    f: Wf,
    txt: String,
) -> std::result::Result<Value, (i64, String)> {
    let (cfg, repo, ..) = e;
    let role = lv.effective_role(cfg).map_err(rpc_err)?;
    let prov = cfg
        .providers
        .get(&role.provider)
        .cloned()
        .ok_or_else(|| (-32000, format!("unknown provider '{}'", role.provider)))?;
    let key = cfg.resolve_api_key(&role.provider).map_err(rpc_err)?;
    repair_tail_tool_calls(lv, l, r#"{"ok":false,"error":"skipped by acp client"}"#);
    let ut = lv.prepare_user_turn(repo, l, txt);
    let _ = l.append_transcript(&lv.sid, TranscriptKind::User, &ut);
    lv.push_message(ChatMessage::new("user", ut));
    for step in 0..MAX_ACP_RO_AUTO_STEPS {
        let n0 = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"sessionId": lv.sid, "kind": "turn_start", "turn": lv.usages.len() + 1}
        });
        let _ = write_rpc_frame(w, f, &n0);
        let (tx, rx) = tokio::sync::watch::channel(false);
        *cx = Some(tx);
        let dl = DeadlineWatch::with_timeout_and_cancel(Duration::from_secs(180), Some(rx.clone()));
        let mut req = LlmRequest::auto(lv.messages.clone(), true);
        req.tools = lv.wire_tools_value();
        req.prompt_cache_key = Some(lv.pool.prompt_cache_key().into());
        req.session_sticky_floor = lv.sticky_max_output_tokens;
        req.prior_reasoning = lv.last_reasoning.clone();
        req.epoch_id = Some(lv.env.epoch_id);
        let (ntx, mut nrx) = tokio::sync::mpsc::unbounded_channel::<Value>();
        let (sid_d, sid_r, ntx_d, ntx_r) = (lv.sid.clone(), lv.sid.clone(), ntx.clone(), ntx);
        let hooks = StreamHooks {
            on_delta: Some(Arc::new(move |d: &str| {
                let _ = ntx_d.send(json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {"sessionId": sid_d, "kind": "agent_message_chunk", "text": d}
                }));
            })),
            on_reasoning: Some(Arc::new(move |r: &str| {
                let _ = ntx_r.send(json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {"sessionId": sid_r, "kind": "agent_thought_chunk", "text": r}
                }));
            })),
            cancel_rx: Some(rx),
        };
        let res = {
            let fut =
                lv.transport
                    .send_steerable(&prov, &role, key.as_deref(), &req, Some(&dl), hooks);
            tokio::pin!(fut);
            loop {
                tokio::select! {
                    r = &mut fut => break r,
                    maybe = nrx.recv() => {
                        if let Some(notif) = maybe {
                            let _ = write_rpc_frame(w, f, &notif);
                        }
                    }
                }
            }
        };
        while let Ok(notif) = nrx.try_recv() {
            let _ = write_rpc_frame(w, f, &notif);
        }
        *cx = None;
        let resp = res.map_err(rpc_err)?;
        lv.record_assistant_turn(l, &resp, Some((&role.provider, &role.model)))
            .map_err(rpc_err)?;
        for tc in &resp.tool_calls {
            let ro = is_readonly_tool(&tc.name);
            let _ = write_rpc_frame(
                w,
                f,
                &json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": lv.sid,
                        "kind": "tool_call",
                        "toolCallId": tc.id,
                        "name": tc.name,
                        "readOnly": ro,
                        "requiresPermission": !ro,
                    }
                }),
            );
        }
        let all_ro = !resp.tool_calls.is_empty()
            && resp.tool_calls.iter().all(|tc| is_readonly_tool(&tc.name));
        if all_ro && step + 1 < MAX_ACP_RO_AUTO_STEPS {
            let _ = execute_acp_tool_batch(e, lv, l, w, f, &resp.tool_calls).await?;
            continue;
        }
        let stop = resp.finish_reason.as_deref().unwrap_or("stop");
        let (pt, ct) = (resp.usage.prompt_tokens, resp.usage.cached_tokens as f64);
        let kv = if pt > 0 { ct / pt as f64 * 100.0 } else { 0.0 };
        let has_mut = resp.tool_calls.iter().any(|tc| !is_readonly_tool(&tc.name));
        let n1 = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"sessionId": lv.sid, "kind": "message", "text": resp.text, "usage": resp.usage}
        });
        let _ = write_rpc_frame(w, f, &n1);
        return Ok(json!({
            "stopReason": stop,
            "text": resp.text,
            "toolCalls": resp.tool_calls,
            "permissionRequired": has_mut,
            "usage": resp.usage,
            "kvHitPct": kv,
            "prefixSha256": lv.env.prefix_sha256(),
        }));
    }
    Err((-32000, "acp read-only tool loop cap reached".into()))
}

pub(crate) async fn serve_acp_io<R: BufRead, W: Write>(e: Env, mut r: R, mut w: W) -> Result<()> {
    let mut l = DurableStepLedger::open(&e.2)?;
    let (mut live, mut eng, mut overlay, mut cx) =
        (None, None, None, None::<tokio::sync::watch::Sender<bool>>);
    let (cfg, repo, db, no_sb) = &e;
    let (mut exit, ok) = (false, |v| Ok((v, false)));
    let init_v = json!({"protocolVersion":"2026-01","serverInfo":{"name":"aevitern","version":env!("CARGO_PKG_VERSION")},"capabilities":{"prompt":true,"session":true,"shadowDiff":true,"lspTools":true,"streaming":true,"autoReadOnlyTools":true,"approveTools":true}});
    while !exit && let Some((f, parsed)) = read_rpc_frame(&mut r)? {
        let Ok(req) = parsed else {
            let m = parsed.err().unwrap_or_default();
            write_rpc_frame(&mut w, f, &err_frame(Value::Null, -32700, m))?;
            continue;
        };
        let id = req.get("id").cloned();
        let m = req.get("method").and_then(Value::as_str).unwrap_or("");
        let p = req.get("params").unwrap_or(&Value::Null);
        let res: RpcRes = match m {
            "" => Err((-32600, "missing method".into())),
            "initialize" => ok(init_v.clone()),
            "session/new" => async {
                let sid = jstr(p, "sessionId", "session_id").filter(|s| !s.trim().is_empty());
                let sid = sid.map_or_else(|| format!("acp-{}", unique_id()), str::to_owned);
                let resume = p.get("resume").and_then(Value::as_bool).unwrap_or(false);
                let (_, raw) = l.materialize_memory_snapshot().map_err(rpc_err)?;
                let mv = render_frozen_memory_with_docs(&raw, repo, FROZEN_DOC_MAX_BYTES);
                let r = cfg.coordinator_binding().ok();
                let dctx = DEFAULT_CONTEXT_WINDOW_TOKENS;
                let c = r.and_then(|x| x.context_window).unwrap_or(dctx);
                let (mut lv, ..) = LiveSession::init(cfg, &mut l, sid, resume, c, mv).await.map_err(rpc_err)?;
                (lv.ledger_path, lv.no_sandbox) = (Some(db.clone()), *no_sb);
                let out = json!({"sessionId":lv.sid,"epochId":lv.env.epoch_id,"prefixSha256":lv.env.prefix_sha256()});
                (live, eng, overlay) = (Some(lv), None, None);
                ok(out)
            }.await,
            "session/preview_patch" => (|| {
                let tool = jstr(p, "tool", "name").ok_or((-32602, "missing 'tool'".into()))?;
                let raw = p.get("arguments").or_else(|| p.get("args"));
                let raw = raw.ok_or((-32602, "missing 'arguments'".into()))?;
                let args = raw.as_str().map_or_else(|| raw.to_string(), str::to_owned);
                let en = acp_engine(&e, &mut live, &mut eng).map_err(rpc_err)?;
                let ov = en.preview_shadow_tool_call(tool, &args).map_err(rpc_err)?;
                let val = serde_json::to_value(&ov).map_err(rpc_err)?;
                overlay = Some(ov);
                ok(val)
            })(),
            "session/apply_patch" => (|| {
                let miss = || (-32602, "no preview staged".into());
                let ov: ShadowOverlay = match p.get("overlay") {
                    Some(v) => de_arg(v)?,
                    None => overlay.clone().ok_or_else(miss)?,
                };
                let sv = p.get("selected_hunks").or_else(|| p.get("selectedHunks"));
                let sel: Option<BTreeMap<String, Vec<usize>>> =
                    sv.filter(|v| !v.is_null()).map(de_arg).transpose()?;
                let en = acp_engine(&e, &mut live, &mut eng).map_err(rpc_err)?;
                let rcpt = en.commit_shadow_overlay(&ov, sel.as_ref()).map_err(rpc_err)?;
                overlay = None;
                if let Some(lv) = live.as_mut() {
                    let mut tcs = unanswered_tail_tool_calls(&lv.messages);
                    tcs.retain(|tc| is_file_mutating_tool(&tc.name));
                    let first_id = tcs.first().map(|tc| tc.id.clone());
                    let first_name = tcs.first().map(|tc| tc.name.clone());
                    emit_rejected_tool_results(lv, &mut l, &tcs, &rcpt.to_string());
                    let _ = write_rpc_frame(
                        &mut w,
                        f,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": lv.sid,
                                "kind": "tool_call_update",
                                "toolCallId": first_id,
                                "name": first_name,
                                "status": if rcpt["ok"] == true { "completed" } else { "failed" },
                                "casCommit": rcpt.get("cas_commit_id").cloned().unwrap_or(Value::Null),
                                "compiles": rcpt["ok"],
                            }
                        }),
                    );
                }
                ok(rcpt)
            })(),
            "session/prompt" => async {
                let txt = jstr(p, "prompt", "text").filter(|s| !s.trim().is_empty());
                let txt = txt.ok_or((-32602, "missing 'prompt'".into()))?.to_owned();
                let lv = live.as_mut().ok_or((-32002, "no active session".into()))?;
                ok(run_acp_prompt_turn(&e, lv, &mut l, &mut cx, &mut w, f, txt).await?)
            }
            .await,
            "session/approve_tools" => async {
                let lv = live.as_mut().ok_or((-32002, "no active session".into()))?;
                let tcs = unanswered_tail_tool_calls(&lv.messages);
                let res = execute_acp_tool_batch(&e, lv, &mut l, &mut w, f, &tcs).await?;
                ok(json!({"approved": true, "results": res}))
            }
            .await,
            "session/reject_tools" => (|| {
                let lv = live.as_mut().ok_or((-32002, "no active session".into()))?;
                let tcs = unanswered_tail_tool_calls(&lv.messages);
                let reason = jstr(p, "reason", "message")
                    .unwrap_or(r#"{"ok":false,"error":"rejected by acp client"}"#);
                emit_rejected_tool_results(lv, &mut l, &tcs, reason);
                ok(json!({"rejected": true, "count": tcs.len()}))
            })(),
            "session/cancel" => ok(json!({"cancelled": cx.take().is_some_and(|t| t.send(true).is_ok())})),
            "shutdown" | "exit" => {
                let _ = cx.take().map(|tx| tx.send(true));
                if let Some(lv) = &live {
                    let _ = l.update_session_phase(&lv.sid, TaskPhase::Completed);
                }
                Ok((json!({"ok": true}), true))
            }
            other => Err((-32601, format!("method not found: {other}"))),
        };
        let resp = match res {
            Ok((v, done)) => {
                exit = done;
                id.map(|i| json!({"jsonrpc":"2.0","id":i,"result":v}))
            }
            Err((c, msg)) => id.map(|i| err_frame(i, c, msg)),
        };
        if let Some(v) = resp {
            write_rpc_frame(&mut w, f, &v)?;
        }
    }
    Ok(())
}

pub(crate) async fn run_acp_stdio(c: Config, r: PathBuf, d: PathBuf, sb: bool) -> Result<()> {
    let (ri, wo) = (BufReader::new(std::io::stdin()), std::io::stdout());
    serve_acp_io((c, r, d, sb), ri, wo).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::Arc;

    fn start_mock_acp_llm() -> Result<(
        std::net::SocketAddr,
        Arc<std::sync::atomic::AtomicBool>,
        std::thread::JoinHandle<()>,
    )> {
        use std::sync::atomic::{AtomicBool, Ordering};
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = Arc::clone(&stop);
        let h = std::thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                let Ok((mut s, _)) = listener.accept() else {
                    break;
                };
                if stop_c.load(Ordering::Relaxed) {
                    break;
                }
                let _ = s.set_read_timeout(Some(Duration::from_secs(15)));
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut clen = None::<usize>;
                let mut hdr_end = None::<usize>;
                while let Ok(n) = s.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if hdr_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        hdr_end = Some(pos + 4);
                        let h = String::from_utf8_lossy(&raw[..pos]);
                        for line in h.lines() {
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
                let body =
                    hdr_end.map_or("", |he| std::str::from_utf8(&raw[he..]).unwrap_or_default());
                let sse = if body.contains("Confirm follow-up") {
                    let parsed = serde_json::from_str::<Value>(body).ok();
                    let msgs = parsed
                        .as_ref()
                        .and_then(|v| v.get("messages"))
                        .and_then(Value::as_array);
                    let valid = msgs.is_some_and(|ms| {
                        ms.windows(3).any(|w| {
                            w[0]["role"] == "assistant"
                                && w[0]["reasoning_content"] == "acp thinking"
                                && w[0]["tool_calls"][0]["id"] == "tc-acp-1"
                                && w[1]["role"] == "tool"
                                && w[1]["tool_call_id"] == "tc-acp-1"
                                && w[1]["content"]
                                    .as_str()
                                    .is_some_and(|c| c.contains("\"ok\":true"))
                                && w[2]["role"] == "user"
                                && w[2]["content"]
                                    .as_str()
                                    .is_some_and(|c| c.contains("Confirm follow-up"))
                        })
                    });
                    if valid {
                        "data: {\"choices\":[{\"delta\":{\"content\":\"ACP_FOLLOWUP_OK\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1000,\"prompt_tokens_details\":{\"cached_tokens\":900},\"completion_tokens\":4}}\n\ndata: [DONE]\n\n"
                    } else {
                        "data: {\"choices\":[{\"delta\":{\"content\":\"ACP_BAD_WIRE\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1000,\"prompt_tokens_details\":{\"cached_tokens\":0},\"completion_tokens\":4}}\n\ndata: [DONE]\n\n"
                    }
                } else if body.contains("Edit b now") {
                    "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"acp thinking\",\"tool_calls\":[{\"index\":0,\"id\":\"tc-acp-1\",\"type\":\"function\",\"function\":{\"name\":\"edit_block\",\"arguments\":\"{\\\"path\\\":\\\"src/lib.rs\\\",\\\"search\\\":\\\"fn b() -> i32 { 2 }\\\",\\\"replace\\\":\\\"fn b() -> i32 { 20 }\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":1000,\"prompt_tokens_details\":{\"cached_tokens\":850},\"completion_tokens\":12}}\n\ndata: [DONE]\n\n"
                } else if body.contains("Inspect and explain") {
                    if body.contains("fn a() -> i32 { 1 }") && body.contains("\"role\":\"tool\"") {
                        concat!(
                            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"saw fn a\"}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{\"content\":\"Read \"}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{\"content\":\"fn a().\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1000,\"prompt_tokens_details\":{\"cached_tokens\":900},\"completion_tokens\":6}}\n\n",
                            "data: [DONE]\n\n"
                        )
                    } else {
                        concat!(
                            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"checking lib\"}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"tc-ro-1\",\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"src/lib.rs\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":1000,\"prompt_tokens_details\":{\"cached_tokens\":800},\"completion_tokens\":8}}\n\n",
                            "data: [DONE]\n\n"
                        )
                    }
                } else {
                    "data: {\"choices\":[{\"delta\":{\"content\":\"ACP_OK\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1000,\"prompt_tokens_details\":{\"cached_tokens\":800},\"completion_tokens\":4}}\n\ndata: [DONE]\n\n"
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                );
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
            }
        });
        Ok((addr, stop, h))
    }

    #[tokio::test]
    async fn acp_stdio_supports_dual_framing_shadow_preview_apply_prompt_and_shutdown() -> Result<()>
    {
        let dir = std::env::temp_dir().join(format!("evitern_acp_test_{}", unique_id()));
        std::fs::create_dir_all(dir.join("src"))?;
        let orig = "fn a() -> i32 { 1 }\n// 1\n// 2\n// 3\n// 4\n// 5\n// 6\n// 7\n// 8\nfn b() -> i32 { 2 }\n";
        std::fs::write(dir.join("src/lib.rs"), orig)?;
        std::fs::write(
            dir.join("AGENTS.md"),
            "Always preserve prefix invariance.\n",
        )?;
        let db = dir.join(".evitern/ledger.sqlite");

        let (addr, stop, srv_th) = start_mock_acp_llm()?;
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
        cfg.roles.coordinator = Some(RoleBinding::new("local".into(), "test-model".into(), None));

        // Phase A: initialize (Content-Length) + session/new (JSONL) + session/preview_patch (Content-Length)
        let mut in_a = Vec::new();
        write_rpc_frame(
            &mut in_a,
            WireFraming::ContentLength,
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        )?;
        write_rpc_frame(
            &mut in_a,
            WireFraming::Jsonl,
            &json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"sessionId":"acp-s1"}}),
        )?;
        write_rpc_frame(
            &mut in_a,
            WireFraming::ContentLength,
            &json!({
                "jsonrpc":"2.0","id":3,"method":"session/preview_patch",
                "params":{
                    "tool":"tx_patch",
                    "arguments":{
                        "edits":[
                            {"path":"src/lib.rs","search":"fn a() -> i32 { 1 }","replace":"fn a() -> i32 { 10 }"},
                            {"path":"src/lib.rs","search":"fn b() -> i32 { 2 }","replace":"fn b() -> i32 { 20 }"}
                        ]
                    }
                }
            }),
        )?;
        let mut out_a = Vec::new();
        serve_acp_io(
            (cfg.clone(), dir.clone(), db.clone(), true),
            Cursor::new(in_a),
            &mut out_a,
        )
        .await?;
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs"))?,
            orig,
            "preview_patch must write 0 bytes to disk"
        );
        let mut cr_a = Cursor::new(out_a);
        let Some((f1, Ok(r1))) = read_rpc_frame(&mut cr_a)? else {
            return Err(EviternError::Runtime("missing initialize response".into()));
        };
        assert_eq!(f1, WireFraming::ContentLength);
        assert_eq!(r1["result"]["protocolVersion"], "2026-01");
        assert_eq!(r1["result"]["capabilities"]["shadowDiff"], true);
        let Some((f2, Ok(r2))) = read_rpc_frame(&mut cr_a)? else {
            return Err(EviternError::Runtime("missing session/new response".into()));
        };
        assert_eq!(f2, WireFraming::Jsonl);
        assert_eq!(r2["result"]["sessionId"], "acp-s1");
        assert_eq!(r2["result"]["epochId"], 1);
        assert!(
            r2["result"]["prefixSha256"]
                .as_str()
                .is_some_and(|s| s.len() == 64)
        );
        let Some((f3, Ok(r3))) = read_rpc_frame(&mut cr_a)? else {
            return Err(EviternError::Runtime("missing preview response".into()));
        };
        assert_eq!(f3, WireFraming::ContentLength);
        assert_eq!(
            r3["result"]["files"][0]["hunks"].as_array().map(Vec::len),
            Some(2)
        );
        let staged_overlay = r3["result"].clone();

        // Phase B: session/new (resume) + session/apply_patch (JSONL, hunk 0 only) + session/prompt (Content-Length) + session/cancel + shutdown (JSONL)
        let mut in_b = Vec::new();
        write_rpc_frame(
            &mut in_b,
            WireFraming::Jsonl,
            &json!({"jsonrpc":"2.0","id":4,"method":"session/new","params":{"sessionId":"acp-s1","resume":true}}),
        )?;
        write_rpc_frame(
            &mut in_b,
            WireFraming::Jsonl,
            &json!({
                "jsonrpc":"2.0","id":5,"method":"session/apply_patch",
                "params":{"overlay": staged_overlay, "selected_hunks":{"src/lib.rs":[0]}}
            }),
        )?;
        write_rpc_frame(
            &mut in_b,
            WireFraming::ContentLength,
            &json!({"jsonrpc":"2.0","id":6,"method":"session/prompt","params":{"prompt":"Summarize"}}),
        )?;
        // Tool-calling prompt -> preview_patch -> apply_patch (settles tool_result) -> follow-up prompt.
        write_rpc_frame(
            &mut in_b,
            WireFraming::Jsonl,
            &json!({"jsonrpc":"2.0","id":7,"method":"session/prompt","params":{"prompt":"Edit b now"}}),
        )?;
        write_rpc_frame(
            &mut in_b,
            WireFraming::Jsonl,
            &json!({
                "jsonrpc":"2.0","id":8,"method":"session/preview_patch",
                "params":{"tool":"edit_block","arguments":{"path":"src/lib.rs","search":"fn b() -> i32 { 2 }","replace":"fn b() -> i32 { 20 }"}}
            }),
        )?;
        write_rpc_frame(
            &mut in_b,
            WireFraming::Jsonl,
            &json!({"jsonrpc":"2.0","id":9,"method":"session/apply_patch","params":{}}),
        )?;
        write_rpc_frame(
            &mut in_b,
            WireFraming::ContentLength,
            &json!({"jsonrpc":"2.0","id":10,"method":"session/prompt","params":{"prompt":"Confirm follow-up"}}),
        )?;
        write_rpc_frame(
            &mut in_b,
            WireFraming::Jsonl,
            &json!({"jsonrpc":"2.0","id":11,"method":"session/cancel","params":{}}),
        )?;
        write_rpc_frame(
            &mut in_b,
            WireFraming::Jsonl,
            &json!({"jsonrpc":"2.0","id":12,"method":"shutdown","params":{}}),
        )?;
        let mut out_b = Vec::new();
        serve_acp_io((cfg, dir.clone(), db, true), Cursor::new(in_b), &mut out_b).await?;
        let after = std::fs::read_to_string(dir.join("src/lib.rs"))?;
        assert!(after.contains("fn a() -> i32 { 10 }") && after.contains("fn b() -> i32 { 20 }"));

        let mut cr_b = Cursor::new(out_b);
        let read_next_resp = |cr: &mut Cursor<Vec<u8>>| -> Result<(WireFraming, Value, usize)> {
            let mut notifs = 0usize;
            loop {
                let Some((f, Ok(msg))) = read_rpc_frame(cr)? else {
                    return Err(EviternError::Runtime("unexpected eof".into()));
                };
                if msg.get("method").and_then(Value::as_str) == Some("session/update") {
                    notifs += 1;
                    continue;
                }
                return Ok((f, msg, notifs));
            }
        };
        let _ = read_next_resp(&mut cr_b)?;
        let (f5, r5, _) = read_next_resp(&mut cr_b)?;
        assert_eq!(f5, WireFraming::Jsonl);
        assert_eq!(r5["result"]["ok"], true);
        let (_, prompt_res, saw_notif) = read_next_resp(&mut cr_b)?;
        assert!(saw_notif >= 2);
        assert_eq!(prompt_res["result"]["text"], "ACP_OK");
        assert_eq!(prompt_res["result"]["stopReason"], "stop");
        assert_eq!(prompt_res["result"]["kvHitPct"], 80.0);
        let (_, tc_prompt, _) = read_next_resp(&mut cr_b)?;
        assert_eq!(tc_prompt["result"]["stopReason"], "tool_calls");
        assert_eq!(tc_prompt["result"]["toolCalls"][0]["id"], "tc-acp-1");
        assert_eq!(tc_prompt["result"]["toolCalls"][0]["name"], "edit_block");
        let (_, prev_b, _) = read_next_resp(&mut cr_b)?;
        assert_eq!(prev_b["result"]["files"][0]["path"], "src/lib.rs");
        let (_, apply_b, _) = read_next_resp(&mut cr_b)?;
        assert_eq!(apply_b["result"]["ok"], true);
        let (_, followup_res, _) = read_next_resp(&mut cr_b)?;
        assert_eq!(followup_res["result"]["text"], "ACP_FOLLOWUP_OK");
        let (_, r11, _) = read_next_resp(&mut cr_b)?;
        assert_eq!(r11["result"]["cancelled"], false);
        let (_, r12, _) = read_next_resp(&mut cr_b)?;
        assert_eq!(r12["result"]["ok"], true);

        // Oversized > 1 MiB Content-Length frame is rejected.
        let oversized = format!("Content-Length: {}\r\n\r\n", MAX_ACP_FRAME_BYTES + 1);
        assert!(read_rpc_frame(&mut Cursor::new(oversized.as_bytes())).is_err());

        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(addr);
        let _ = srv_th.join();
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn wave4_acp_streams_thought_and_message_deltas_auto_runs_readonly_and_gates_writes()
    -> Result<()> {
        let dir = std::env::temp_dir().join(format!("evitern_w4_acp_{}", unique_id()));
        std::fs::create_dir_all(dir.join("src"))?;
        std::fs::write(
            dir.join("src/lib.rs"),
            "fn a() -> i32 { 1 }\nfn b() -> i32 { 2 }\n",
        )?;
        let db = dir.join(".evitern/ledger.sqlite");
        let (addr, stop, srv_th) = start_mock_acp_llm()?;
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
        cfg.roles.coordinator = Some(RoleBinding::new("local".into(), "test-model".into(), None));

        let mut inp = Vec::new();
        write_rpc_frame(
            &mut inp,
            WireFraming::Jsonl,
            &json!({"jsonrpc":"2.0","id":1,"method":"session/new","params":{"sessionId":"acp-w4"}}),
        )?;
        write_rpc_frame(
            &mut inp,
            WireFraming::Jsonl,
            &json!({"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{"prompt":"Inspect and explain"}}),
        )?;
        write_rpc_frame(
            &mut inp,
            WireFraming::Jsonl,
            &json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"prompt":"Edit b now"}}),
        )?;
        write_rpc_frame(
            &mut inp,
            WireFraming::Jsonl,
            &json!({"jsonrpc":"2.0","id":4,"method":"session/preview_patch","params":{"tool":"edit_block","arguments":{"path":"src/lib.rs","search":"fn b() -> i32 { 2 }","replace":"fn b() -> i32 { 20 }"}}}),
        )?;
        write_rpc_frame(
            &mut inp,
            WireFraming::Jsonl,
            &json!({"jsonrpc":"2.0","id":5,"method":"session/apply_patch","params":{}}),
        )?;
        write_rpc_frame(
            &mut inp,
            WireFraming::Jsonl,
            &json!({"jsonrpc":"2.0","id":6,"method":"shutdown","params":{}}),
        )?;

        let mut out = Vec::new();
        serve_acp_io((cfg, dir.clone(), db, true), Cursor::new(inp), &mut out).await?;

        let mut cr = Cursor::new(out);
        let mut notifs = Vec::new();
        let mut resps = Vec::new();
        while let Some((_, Ok(msg))) = read_rpc_frame(&mut cr)? {
            if msg.get("method").and_then(Value::as_str) == Some("session/update") {
                notifs.push(msg["params"].clone());
            } else {
                resps.push(msg);
            }
        }
        // Verify streaming deltas: agent_thought_chunk + agent_message_chunk.
        assert!(
            notifs
                .iter()
                .any(|p| p["kind"] == "agent_thought_chunk" && p["text"] == "checking lib"),
            "missing streamed thought chunk: {notifs:?}"
        );
        let msg_chunks: String = notifs
            .iter()
            .filter(|p| p["kind"] == "agent_message_chunk")
            .filter_map(|p| p["text"].as_str())
            .collect();
        assert_eq!(msg_chunks, "Read fn a().");
        // Verify read-only read_file auto-executed without blocking IDE.
        assert!(notifs.iter().any(|p| {
            p["kind"] == "tool_call"
                && p["name"] == "read_file"
                && p["readOnly"] == true
                && p["requiresPermission"] == false
        }));
        assert!(notifs.iter().any(|p| {
            p["kind"] == "tool_call_update"
                && p["name"] == "read_file"
                && p["status"] == "completed"
        }));
        let p2 = resps
            .iter()
            .find(|r| r["id"] == 2)
            .ok_or_else(|| EviternError::Runtime("missing prompt 2 resp".into()))?;
        assert_eq!(p2["result"]["text"], "Read fn a().");
        assert_eq!(p2["result"]["stopReason"], "stop");
        assert_eq!(p2["result"]["permissionRequired"], false);
        // Verify mutating edit_block gated for permission and apply_patch emitted tool_call_update with CAS commit.
        let p3 = resps
            .iter()
            .find(|r| r["id"] == 3)
            .ok_or_else(|| EviternError::Runtime("missing prompt 3 resp".into()))?;
        assert_eq!(p3["result"]["stopReason"], "tool_calls");
        assert_eq!(p3["result"]["permissionRequired"], true);
        assert!(notifs.iter().any(|p| {
            p["kind"] == "tool_call" && p["name"] == "edit_block" && p["requiresPermission"] == true
        }));
        assert!(notifs.iter().any(|p| {
            p["kind"] == "tool_call_update"
                && p["status"] == "completed"
                && p["compiles"] == true
                && p["casCommit"].as_str().is_some_and(|s| !s.is_empty())
        }));

        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(addr);
        let _ = srv_th.join();
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn wave3_acp_full_duplex_approve_and_reject_tools() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("ev_acp_w3_{}", unique_id()));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("hello.txt"), "hello world\n")?;
        let db = dir.join("ledger.db");
        let (addr, stop, srv_th) = start_mock_acp_llm()?;
        let mut cfg = Config::default();
        cfg.providers.insert(
            "mock".into(),
            ProviderConfig {
                protocol: ProtocolFormat::OpenAiCompatible,
                base_url: format!("http://{addr}"),
                auth_mode: AuthMode::None,
                ..ProviderConfig::default()
            },
        );
        cfg.roles.coordinator = Some(RoleBinding::new("mock".into(), "mock-coord".into(), None));
        let reqs = [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
            json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"sessionId":"w3-acp"}}),
            json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"prompt":"Edit b now"}}),
            json!({"jsonrpc":"2.0","id":4,"method":"session/approve_tools","params":{}}),
            json!({"jsonrpc":"2.0","id":5,"method":"session/prompt","params":{"prompt":"Edit b now"}}),
            json!({"jsonrpc":"2.0","id":6,"method":"session/reject_tools","params":{"reason":"denied"}}),
            json!({"jsonrpc":"2.0","id":7,"method":"shutdown","params":{}}),
        ];
        let mut wire = Vec::new();
        for r in &reqs {
            wire.extend_from_slice(serde_json::to_string(r)?.as_bytes());
            wire.push(b'\n');
        }
        let mut out = Vec::new();
        serve_acp_io((cfg, dir.clone(), db, true), Cursor::new(wire), &mut out).await?;
        let frames: Vec<Value> = String::from_utf8_lossy(&out)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        let find_id = |id: i64| frames.iter().find(|f| f.get("id") == Some(&json!(id)));
        assert_eq!(
            find_id(1).and_then(|f| f["result"]["capabilities"]["approveTools"].as_bool()),
            Some(true)
        );
        assert_eq!(
            find_id(4).and_then(|f| f["result"]["approved"].as_bool()),
            Some(true)
        );
        assert_eq!(
            find_id(4).and_then(|f| f["result"]["results"].as_array().map(Vec::len)),
            Some(1)
        );
        assert_eq!(
            find_id(6).and_then(|f| f["result"]["rejected"].as_bool()),
            Some(true)
        );
        assert_eq!(
            find_id(6).and_then(|f| f["result"]["count"].as_u64()),
            Some(1)
        );
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(addr);
        let _ = srv_th.join();
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
