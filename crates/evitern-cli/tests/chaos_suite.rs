//! Relocated OS crash-durability (`SIGKILL`), process-tree deadline teardown,
//! window-freeze prefix replay, and live KV/throughput probe suites (`A6`).

use evitern_core::*;
use evitern_runtime::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SigkillChaosReport {
    iterations: usize,
    duplicate_non_idempotent_effects: usize,
    sqlite_integrity_failures: usize,
    prefix_sha256_mismatches: usize,
    uncertain_settled: usize,
    elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DeadlineChaosReport {
    teardown_ms: u64,
    orphan_pids: usize,
    solve_json_valid: bool,
    passed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WindowFreezeReport {
    turns_tested: usize,
    byte_identical_prefix_pct: f64,
    trailing_notices_emitted: usize,
    prompt_cache_key_stable: bool,
    gcd_locked_page: Option<u64>,
    simulated_kv_efficiency_pct: f64,
    passed: bool,
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_sigkill_child_worker(db: &Path, log: &Path, cid: &str, cp: &str) -> Result<()> {
    let mut l = DurableStepLedger::open(db)?;
    let _ = l.admit_session("chaos-session", "chaos-req", "prefix_sha_v1_canonical")?;
    let eff = l.begin_tool_effect(
        "chaos-session",
        cid,
        "non_idempotent_charge",
        r#"{"amount":1}"#,
        ReplayPolicy::Unsafe,
    )?;
    if eff.state == ToolEffectState::Running {
        let pause = |tag: &str| {
            if cp == tag {
                println!("EVITERN_CHAOS_READY");
                let _ = std::io::stdout().flush();
                std::thread::sleep(Duration::from_secs(30));
            }
        };
        pause("after_begin");
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)?;
        writeln!(f, "{cid}")?;
        f.sync_all()?;
        pause("after_effect_before_settle");
        let _ = l.settle_tool_effect(
            cid,
            ToolEffectState::Succeeded,
            Some(r#"{"ok":true}"#),
            None,
            Some(("chaos-session", TranscriptKind::ToolResult, "ok")),
        )?;
    }
    Ok(())
}

fn run_sigkill_chaos(iterations: usize) -> Result<SigkillChaosReport> {
    let exe = std::env::current_exe()?;
    let tmp = std::env::temp_dir().join(format!("ev_sk_{}", unique_id()));
    std::fs::create_dir_all(&tmp)?;
    let _g = TempDirGuard(tmp.clone());
    let db = tmp.join("ledger.sqlite");
    let log = tmp.join("effects.log");
    let exp = "prefix_sha_v1_canonical";
    DurableStepLedger::open(&db)?.admit_session("chaos-session", "chaos-req", exp)?;
    let (t0, mut dups, mut int_f, mut pre_m, mut unc_n) = (Instant::now(), 0, 0, 0, 0);
    let dbs = db.to_string_lossy().into_owned();
    let logs = log.to_string_lossy().into_owned();
    for i in 0..iterations {
        let cid = format!("call-{i}");
        let cp = if i.is_multiple_of(2) {
            "after_effect_before_settle"
        } else {
            "after_begin"
        };
        let mut ch = Command::new(&exe)
            .args(["--exact", "sigkill_chaos_worker_entrypoint", "--nocapture"])
            .env("EVITERN_CHAOS_DB", &dbs)
            .env("EVITERN_CHAOS_LOG", &logs)
            .env("EVITERN_CHAOS_CID", &cid)
            .env("EVITERN_CHAOS_CP", cp)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(out) = ch.stdout.take() {
            let mut br = BufReader::new(out);
            let mut line = String::new();
            while br.read_line(&mut line).unwrap_or(0) > 0 {
                if line.contains("EVITERN_CHAOS_READY") {
                    break;
                }
                line.clear();
            }
        }
        let _ = ch.kill();
        let _ = ch.wait();
        let mut l = DurableStepLedger::open(&db)?;
        int_f += usize::from(!l.verify_integrity()?);
        pre_m += usize::from(l.session_prefix_sha256("chaos-session")? != exp);
        let (rep, unc) =
            l.recover_interrupted_effects("chaos-session", |_| ReplayPolicy::Unsafe)?;
        dups += rep.len();
        unc_n += unc.len();
        let r = l.begin_tool_effect(
            "chaos-session",
            &cid,
            "non_idempotent_charge",
            r#"{"amount":1}"#,
            ReplayPolicy::Unsafe,
        );
        dups += usize::from(!matches!(
            r,
            Err(EviternError::UncertainEffectNoReplay { .. })
        ));
    }
    if log.exists() {
        let mut cnt: BTreeMap<String, usize> = BTreeMap::new();
        for line in std::fs::read_to_string(&log)?.lines() {
            *cnt.entry(line.trim().into()).or_insert(0) += 1;
        }
        dups += cnt.values().filter(|&&c| c > 1).count();
    }
    Ok(SigkillChaosReport {
        iterations,
        duplicate_non_idempotent_effects: dups,
        sqlite_integrity_failures: int_f,
        prefix_sha256_mismatches: pre_m,
        uncertain_settled: unc_n,
        elapsed_ms: t0.elapsed().as_millis() as u64,
    })
}

fn is_pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "stat="])
            .output()
            .is_ok_and(|o| {
                let s = String::from_utf8_lossy(&o.stdout);
                o.status.success() && !s.trim().is_empty() && !s.trim().starts_with('Z')
            })
    }
    #[cfg(windows)]
    {
        Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output()
            .is_ok_and(|o| {
                o.status.success()
                    && String::from_utf8_lossy(&o.stdout).contains(&format!("\"{pid}\""))
            })
    }
}

async fn run_deadline_chaos() -> Result<DeadlineChaosReport> {
    let tmp = std::env::temp_dir().join(format!("ev_dl_{}", unique_id()));
    std::fs::create_dir_all(&tmp)?;
    let _g = TempDirGuard(tmp.clone());
    let pf = tmp.join("pids.txt");
    let sp = tmp.join("solve.json");
    let ck = SolveCheckpoint {
        session_id: "dl-chaos".into(),
        turn: 1,
        epoch_id: 1,
        prefix_sha256: "abc".into(),
        status: CheckpointStatus::Running,
        cumulative_cost_usd: 0.0,
        warm_kv_hit_pct: 99.0,
        kv_efficiency_pct: 99.2,
        detected_gcd_page: Some(128),
        updated_at: now_rfc3339(),
    };
    atomic_write_bytes(&sp, &serde_json::to_vec(&ck)?, false)?;
    #[cfg(unix)]
    let cmd = format!(
        "(sleep 120 & p1=$!; (sleep 120 & echo $! >> '{p}'; wait) & p2=$!; echo $p1 >> '{p}'; echo $p2 >> '{p}'; wait)",
        p = pf.to_string_lossy().replace('\'', "'\\''")
    );
    #[cfg(windows)]
    let cmd = {
        let esc = |p: &Path| p.to_string_lossy().replace('\'', "''");
        let ps_exe =
            PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()))
                .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let ps_s = if ps_exe.exists() {
            ps_exe.to_string_lossy().into_owned()
        } else {
            "powershell.exe".into()
        };
        let pfe = esc(&pf);
        let pse = ps_s.replace('\'', "''");
        let on = esc(&tmp.join("c.out"));
        let en = esc(&tmp.join("c.err"));
        let s = format!(
            "$pf='{pfe}';$ps='{pse}';$a='/C','ping -n 121 127.0.0.1 >nul'\n\
             $c1=Start-Process cmd.exe -ArgumentList $a -WindowStyle Hidden -RedirectStandardOutput '{on}' -RedirectStandardError '{en}' -PassThru\n\
             $c2=Start-Process $ps -ArgumentList '-NoProfile','-Command',\"`$g=Start-Process cmd.exe -ArgumentList '/C','ping -n 121 127.0.0.1 >nul' -WindowStyle Hidden -RedirectStandardOutput '{on}' -RedirectStandardError '{en}' -PassThru;Add-Content '{pfe}' `$g.Id;Start-Sleep 120\" -WindowStyle Hidden -RedirectStandardOutput '{on}' -RedirectStandardError '{en}' -PassThru\n\
             Add-Content $pf $c1.Id;Add-Content $pf $c2.Id;Start-Sleep 120\n"
        );
        std::fs::write(tmp.join("spawn_tree.ps1"), s)?;
        format!("{ps_s} -NoProfile -ExecutionPolicy Bypass -File spawn_tree.ps1")
    };
    let (ctx, crx) = tokio::sync::watch::channel(false);
    let (ttx, trx) = tokio::sync::oneshot::channel();
    let pf_w = pf.clone();
    tokio::spawn(async move {
        let wait_start = Instant::now();
        while wait_start.elapsed() < Duration::from_secs(10) {
            let n = std::fs::read_to_string(&pf_w)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| l.trim().parse::<u32>().ok())
                .count();
            if n >= 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _ = ttx.send(Instant::now());
        let _ = ctx.send(true);
    });
    let dl = DeadlineWatch::with_timeout_and_cancel(Duration::from_secs(30), Some(crx));
    let out = run_isolated_command(&cmd, &tmp, 120, 120, Some(&dl)).await?;
    let teardown_ms = trx
        .await
        .map(|t| t.elapsed().as_millis() as u64)
        .unwrap_or(0);
    tokio::time::sleep(Duration::from_millis(150)).await;
    let pids: Vec<u32> = std::fs::read_to_string(&pf)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse::<u32>().ok())
        .collect();
    let orphans = pids.iter().filter(|&&p| is_pid_alive(p)).count();
    atomic_write_bytes(
        &sp,
        &serde_json::to_vec(&SolveCheckpoint {
            status: CheckpointStatus::DeadlineCancelled,
            updated_at: now_rfc3339(),
            ..ck
        })?,
        false,
    )?;
    let ok_json = std::fs::read_to_string(&sp)
        .ok()
        .and_then(|s| serde_json::from_str::<SolveCheckpoint>(&s).ok())
        .is_some();
    Ok(DeadlineChaosReport {
        teardown_ms,
        orphan_pids: orphans,
        solve_json_valid: ok_json,
        passed: (out.cancelled || out.timed_out)
            && pids.len() >= 3
            && teardown_ms < 3_000
            && orphans == 0
            && ok_json,
    })
}

fn run_window_freeze_chaos() -> Result<WindowFreezeReport> {
    let mut reg = McpRegistry::new(DEFAULT_CONTEXT_WINDOW_TOKENS)?;
    let mut st = OutputStyleEpochState::new(1, OutputStyle::Default);
    let env0 = PromptEnvelope {
        session_id: "wf-1".into(),
        epoch_id: 1,
        tools_json: reg.frozen_tools_json().into(),
        system_prompt: st.frozen_system_prompt(),
        frozen_memory_view: "<memory>baseline</memory>".into(),
        sealed_optchat_blocks: vec![PrefixBlock {
            label: "b0".into(),
            content: "0+1|user: start".into(),
        }],
        raw_followup: vec![],
    };
    let h0 = env0.prefix_sha256();
    let mut pool = StickyKeyPool::new("wf-1".into(), 1, env0.epoch_header_sha256(), 4)?;
    let k0 = pool.prompt_cache_key().to_owned();
    let (mut matching, mut notices_n, mut usages) = (0usize, 0usize, Vec::new());
    for t in 0..12usize {
        let _ = st.toggle_mid_window();
        reg.register_tool_mid_window(McpToolDef {
            server: format!("mcp_{}", t % 3),
            name: format!("dyn_{t}"),
            description: "dyn".into(),
            input_schema: serde_json::json!({"type": "object"}),
            ts_signature: format!("dyn_{t}(): void"),
            est_schema_tokens: 300,
        });
        let ns = reg.drain_trailing_notices();
        let sns = st.drain_trailing_notices();
        notices_n += ns.len() + sns.len();
        let fu: Vec<_> = ns
            .into_iter()
            .map(|n| PrefixBlock {
                label: "n".into(),
                content: n.message,
            })
            .chain(sns.into_iter().map(|c| PrefixBlock {
                label: "s".into(),
                content: c,
            }))
            .collect();
        let env = PromptEnvelope {
            tools_json: reg.frozen_tools_json().into(),
            system_prompt: st.frozen_system_prompt(),
            raw_followup: fu,
            ..env0.clone()
        };
        matching += usize::from(env.prefix_sha256() == h0);
        if t == 1 {
            pool.record_miss();
        }
        let cached = if t == 0 {
            0
        } else {
            10_240 + (t as u64 - 1) * 128
        };
        usages.push(TurnUsage {
            prompt_tokens: 10_240 + (t as u64) * 128,
            cached_tokens: cached,
            output_tokens: 128,
        });
    }
    let pct = (matching as f64 / 12.0) * 100.0;
    let key_ok = pool.prompt_cache_key() == k0;
    let kv = compute_kv_metrics(&usages);
    Ok(WindowFreezeReport {
        turns_tested: 12,
        byte_identical_prefix_pct: pct,
        trailing_notices_emitted: notices_n,
        prompt_cache_key_stable: key_ok,
        gcd_locked_page: None,
        simulated_kv_efficiency_pct: kv.kv_efficiency_ratio * 100.0,
        passed: (pct - 100.0).abs() < f64::EPSILON && key_ok,
    })
}

fn spawn_probe_mock_server() -> Result<(
    std::net::SocketAddr,
    Arc<AtomicBool>,
    std::thread::JoinHandle<()>,
)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = Arc::clone(&stop);
    let h = std::thread::spawn(move || {
        let mut seq = 0u64;
        while !stop_c.load(Ordering::Relaxed) {
            let Ok((mut s, _)) = listener.accept() else {
                break;
            };
            if stop_c.load(Ordering::Relaxed) {
                break;
            }
            let _ = s.set_read_timeout(Some(Duration::from_secs(15)));
            let mut buf = [0u8; 8192];
            let mut raw = Vec::new();
            let mut clen = None::<usize>;
            let mut hend = None::<usize>;
            while let Ok(n) = s.read(&mut buf) {
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if hend.is_none()
                    && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    hend = Some(pos + 4);
                    let hdr = String::from_utf8_lossy(&raw[..pos]);
                    for line in hdr.lines() {
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case("content-length")
                        {
                            clen = v.trim().parse().ok();
                        }
                    }
                }
                if let (Some(he), Some(cl)) = (hend, clen)
                    && raw.len() >= he + cl
                {
                    break;
                }
                if hend.is_some() && clen.is_none() {
                    break;
                }
            }
            let body = hend.map_or("", |he| std::str::from_utf8(&raw[he..]).unwrap_or(""));
            let is_stream = body.contains("\"stream\":true");
            seq += 1;
            let cached = if seq == 1 {
                0
            } else {
                10_240 + (seq - 2) * 128
            };
            let prompt = 10_368 + (seq - 1) * 128;
            if is_stream {
                let sse = format!(
                    "data: {{\"choices\":[{{\"delta\":{{\"content\":\"ACK-{seq}\"}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":{prompt},\"prompt_tokens_details\":{{\"cached_tokens\":{cached}}},\"completion_tokens\":8}}}}\n\ndata: [DONE]\n\n"
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                );
                let _ = s.write_all(resp.as_bytes());
            } else {
                let json_body = serde_json::json!({
                    "choices": [{"message": {"role": "assistant", "content": "WARM"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": prompt, "prompt_tokens_details": {"cached_tokens": cached}, "completion_tokens": 4}
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json_body}",
                    json_body.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
            let _ = s.flush();
        }
    });
    Ok((addr, stop, h))
}

#[test]
fn sigkill_chaos_worker_entrypoint() -> Result<()> {
    let Ok(db) = std::env::var("EVITERN_CHAOS_DB") else {
        return Ok(());
    };
    let log = std::env::var("EVITERN_CHAOS_LOG").unwrap_or_default();
    let cid = std::env::var("EVITERN_CHAOS_CID").unwrap_or_default();
    let cp = std::env::var("EVITERN_CHAOS_CP").unwrap_or_default();
    run_sigkill_child_worker(Path::new(&db), Path::new(&log), &cid, &cp)
}

#[test]
fn sigkill_chaos_suite() -> Result<()> {
    if std::env::var("EVITERN_CHAOS_DB").is_ok() {
        return Ok(());
    }
    let iters = std::env::var("EVITERN_CHAOS_ITERATIONS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(6);
    let rep = run_sigkill_chaos(iters)?;
    assert_eq!(rep.duplicate_non_idempotent_effects, 0);
    assert_eq!(rep.sqlite_integrity_failures, 0);
    assert_eq!(rep.prefix_sha256_mismatches, 0);
    assert_eq!(rep.uncertain_settled, iters);
    Ok(())
}

#[tokio::test]
async fn deadline_chaos_suite() -> Result<()> {
    let rep = run_deadline_chaos().await?;
    assert!(rep.passed, "deadline chaos failed: {rep:?}");
    assert_eq!(rep.orphan_pids, 0);
    assert!(rep.solve_json_valid);
    Ok(())
}

#[test]
fn window_freeze_chaos_suite() -> Result<()> {
    let rep = run_window_freeze_chaos()?;
    assert!(rep.passed, "window-freeze chaos failed: {rep:?}");
    assert_eq!(rep.gcd_locked_page, None);
    assert!(rep.trailing_notices_emitted >= 24);
    Ok(())
}

#[tokio::test]
async fn relocated_kv_and_swarm_fanout_probe_suite() -> Result<()> {
    let (addr, stop, th) = spawn_probe_mock_server()?;
    let prov = ProviderConfig {
        protocol: ProtocolFormat::OpenAiCompatible,
        base_url: format!("http://{addr}/v1"),
        auth_mode: AuthMode::None,
        ..ProviderConfig::default()
    };
    let role = RoleBinding::new("probe".into(), "mock-probe-model".into(), None);
    let tr = LlmTransport::new()?;
    let sid = format!("probe-{}", unique_id());
    let env = PromptEnvelope {
        session_id: sid.clone(),
        epoch_id: 1,
        tools_json: "[]".into(),
        system_prompt: format!("{BUILTIN_SYSTEM_PROMPT}\n\nSeed corpus."),
        frozen_memory_view: String::new(),
        sealed_optchat_blocks: vec![PrefixBlock {
            label: "seed".into(),
            content: "seed_ready".into(),
        }],
        raw_followup: vec![],
    };
    let ck = StickyKeyPool::new(sid, 1, env.epoch_header_sha256(), 4)?
        .prompt_cache_key()
        .to_owned();

    // Seeded-KV multi-turn probe
    let mut msgs = vec![ChatMessage::new("system", env.system_prompt.clone())];
    let mut usages = Vec::new();
    for t in 0..4usize {
        msgs.push(ChatMessage::new("user", format!("Turn {t}: ACK-{t}")));
        let mut req = LlmRequest::simple(msgs.clone(), 32, true);
        req.prompt_cache_key = Some(ck.clone());
        let r = tr.send(&prov, &role, None, &req, None).await?;
        usages.push(r.usage);
        msgs.push(ChatMessage::new("assistant", r.text));
    }
    let metrics = compute_kv_metrics(&usages);
    assert!(metrics.raw_warm_kv_hit_ratio > 0.9);

    // Swarm-fanout warmup probe
    let w0 = WarmupState::Cold.start_single_flight("warmup-0".into())?;
    let mut wr = LlmRequest::simple(
        vec![
            ChatMessage::new("system", env.system_prompt.clone()),
            ChatMessage::new("user", "WARM"),
        ],
        16,
        false,
    );
    wr.prompt_cache_key = Some(ck.clone());
    let wu = tr.send(&prov, &role, None, &wr, None).await?.usage;
    let ws = w0.complete_warmup(env.prefix_sha256())?;
    assert!(wu.prompt_tokens > 0);
    assert!(matches!(ws, WarmupState::Warm { .. }));

    stop.store(true, Ordering::Relaxed);
    let _ = std::net::TcpStream::connect(addr);
    let _ = th.join();
    Ok(())
}
