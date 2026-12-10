use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use evitern_core::{
    DurableStepLedger, EviternError, GcdDetector, McpRegistry, McpToolDef, OutputStyle,
    OutputStyleEpochState, PrefixBlock, PromptEnvelope, ReplayPolicy, Result, SkillEntry,
    StickyKeyPool, ToolEffectState, TranscriptKind, TurnUsage, compute_kv_metrics, now_rfc3339,
    unique_id,
};
use evitern_runtime::{
    CheckpointStatus, DeadlineWatch, SolveCheckpoint, atomic_write_solve_checkpoint,
    run_isolated_command,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SigkillChaosReport {
    pub(crate) iterations: usize,
    pub(crate) duplicate_non_idempotent_effects: usize,
    pub(crate) sqlite_integrity_failures: usize,
    pub(crate) prefix_sha256_mismatches: usize,
    pub(crate) uncertain_settled: usize,
    pub(crate) elapsed_ms: u64,
}

pub(crate) fn run_sigkill_child_worker(
    db: &Path,
    log: &Path,
    call_id: &str,
    crash_point: &str,
) -> Result<()> {
    let mut l = DurableStepLedger::open(db)?;
    let _ = l.admit_session("chaos-session", "chaos-req", "prefix_sha_v1_canonical")?;
    let eff = l.begin_tool_effect(
        "chaos-session",
        call_id,
        "non_idempotent_charge",
        r#"{"amount":1}"#,
        ReplayPolicy::Unsafe,
    )?;
    if eff.state == ToolEffectState::Running {
        if crash_point == "after_begin" {
            println!("READY");
            std::thread::sleep(Duration::from_secs(30));
        }
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)?;
        use std::io::Write as _;
        writeln!(f, "{call_id}")?;
        f.sync_all()?;
        if crash_point == "after_effect_before_settle" {
            println!("READY");
            std::thread::sleep(Duration::from_secs(30));
        }
        let _ = l.settle_tool_effect(
            call_id,
            ToolEffectState::Succeeded,
            Some(r#"{"ok":true}"#),
            None,
            Some(("chaos-session", TranscriptKind::ToolResult, "ok")),
        )?;
    }
    Ok(())
}

pub(crate) fn run_sigkill_chaos(iterations: usize) -> Result<SigkillChaosReport> {
    let exe = std::env::current_exe()?;
    let tmp = std::env::temp_dir().join(format!("ev_sk_{}", unique_id()));
    std::fs::create_dir_all(&tmp)?;
    let (db, log, exp) = (
        tmp.join("ledger.sqlite"),
        tmp.join("effects.log"),
        "prefix_sha_v1_canonical",
    );
    DurableStepLedger::open(&db)?.admit_session("chaos-session", "chaos-req", exp)?;
    let t0 = Instant::now();
    let (mut dups, mut int_fail, mut pre_mis, mut unc_cnt) = (0, 0, 0, 0);
    for i in 0..iterations {
        let cid = format!("call-{i}");
        let cp = if i.is_multiple_of(2) {
            "after_effect_before_settle"
        } else {
            "after_begin"
        };
        let mut ch = Command::new(&exe)
            .args([
                "chaos",
                "sigkill-worker",
                "--db",
                &db.to_string_lossy(),
                "--log",
                &log.to_string_lossy(),
                "--call-id",
                &cid,
                "--crash-point",
                cp,
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        if let Some(out) = ch.stdout.take() {
            use std::io::BufRead as _;
            let mut s = String::new();
            let _ = std::io::BufReader::new(out).read_line(&mut s);
        }
        let _ = ch.kill();
        let _ = ch.wait();
        let mut l = DurableStepLedger::open(&db)?;
        if !l.verify_integrity()? {
            int_fail += 1;
        }
        if l.session_prefix_sha256("chaos-session")? != exp {
            pre_mis += 1;
        }
        let (rep, unc) =
            l.recover_interrupted_effects("chaos-session", |_| ReplayPolicy::Unsafe)?;
        dups += rep.len();
        unc_cnt += unc.len();
        if !matches!(
            l.begin_tool_effect(
                "chaos-session",
                &cid,
                "non_idempotent_charge",
                r#"{"amount":1}"#,
                ReplayPolicy::Unsafe
            ),
            Err(EviternError::UncertainEffectNoReplay { .. })
        ) {
            dups += 1;
        }
    }
    if log.exists() {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for line in std::fs::read_to_string(&log)?.lines() {
            *counts.entry(line.trim().into()).or_insert(0) += 1;
        }
        dups += counts.values().filter(|&&c| c > 1).count();
    }
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(SigkillChaosReport {
        iterations,
        duplicate_non_idempotent_effects: dups,
        sqlite_integrity_failures: int_fail,
        prefix_sha256_mismatches: pre_mis,
        uncertain_settled: unc_cnt,
        elapsed_ms: t0.elapsed().as_millis() as u64,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DeadlineChaosReport {
    pub(crate) teardown_ms: u64,
    pub(crate) orphan_pids: usize,
    pub(crate) solve_json_valid: bool,
    pub(crate) passed: bool,
}

pub(crate) async fn run_deadline_chaos() -> Result<DeadlineChaosReport> {
    let tmp = std::env::temp_dir().join(format!("ev_dl_{}", unique_id()));
    std::fs::create_dir_all(&tmp)?;
    let (pf, sp) = (tmp.join("pids.txt"), tmp.join("solve.json"));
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
    atomic_write_solve_checkpoint(&sp, &ck)?;
    let cmd = format!(
        "(sleep 120 & p1=$!; (sleep 120 & echo $! >> '{}'; wait) & p2=$!; echo $p1 >> '{}'; echo $p2 >> '{}'; wait)",
        pf.display(),
        pf.display(),
        pf.display()
    );
    let dl = DeadlineWatch::with_timeout(Duration::from_millis(500));
    let t0 = Instant::now();
    let out = run_isolated_command(&cmd, &tmp, 120, 120, Some(&dl)).await?;
    let teardown_ms = t0.elapsed().as_millis().saturating_sub(500) as u64;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let orphans = std::fs::read_to_string(&pf)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse::<i32>().ok())
        .filter(|p| PathBuf::from(format!("/proc/{p}")).exists())
        .count();
    atomic_write_solve_checkpoint(
        &sp,
        &SolveCheckpoint {
            status: CheckpointStatus::DeadlineCancelled,
            updated_at: now_rfc3339(),
            ..ck
        },
    )?;
    let ok_json = std::fs::read_to_string(&sp)
        .ok()
        .and_then(|s| serde_json::from_str::<SolveCheckpoint>(&s).ok())
        .is_some();
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(DeadlineChaosReport {
        teardown_ms,
        orphan_pids: orphans,
        solve_json_valid: ok_json,
        passed: (out.cancelled || out.timed_out) && teardown_ms < 3_000 && orphans == 0 && ok_json,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WindowFreezeReport {
    pub(crate) turns_tested: usize,
    pub(crate) byte_identical_prefix_pct: f64,
    pub(crate) trailing_notices_emitted: usize,
    pub(crate) prompt_cache_key_stable: bool,
    pub(crate) gcd_locked_page: Option<u64>,
    pub(crate) simulated_kv_efficiency_pct: f64,
    pub(crate) passed: bool,
}

pub(crate) fn run_window_freeze_chaos() -> Result<WindowFreezeReport> {
    let (mut reg, mut st) = (
        McpRegistry::new(200_000)?,
        OutputStyleEpochState::new(1, OutputStyle::Default),
    );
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
    let (mut gcd, mut matching, mut notices_n, mut usages) =
        (GcdDetector::new(1), 0usize, 0usize, Vec::new());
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
        reg.upsert_skill_mid_window(SkillEntry {
            name: format!("sk_{t}"),
            description: "sk".into(),
            uses_last_30d: 5.0,
            age_days: 1.0,
        });
        reg.record_role_change_mid_window(&format!("tier-{t}"));
        let (ns, sns) = (reg.drain_trailing_notices(), st.drain_trailing_notices());
        notices_n += ns.len() + sns.len();
        let mut fu: Vec<PrefixBlock> = ns
            .into_iter()
            .map(|n| PrefixBlock {
                label: "n".into(),
                content: n.message,
            })
            .collect();
        fu.extend(sns.into_iter().map(|c| PrefixBlock {
            label: "s".into(),
            content: c,
        }));
        let env_t = PromptEnvelope {
            tools_json: reg.frozen_tools_json().into(),
            system_prompt: st.frozen_system_prompt(),
            raw_followup: fu,
            ..env0.clone()
        };
        if env_t.prefix_sha256() == h0 {
            matching += 1;
        }
        if t == 1 {
            pool.record_miss();
        }
        let cached = if t == 0 {
            0
        } else {
            10_240 + (t as u64 - 1) * 128
        };
        gcd.observe(cached);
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
        gcd_locked_page: gcd.detected_page_size(),
        simulated_kv_efficiency_pct: kv.kv_efficiency_ratio * 100.0,
        passed: (pct - 100.0).abs() < f64::EPSILON && key_ok && gcd.detected_page_size().is_some(),
    })
}
