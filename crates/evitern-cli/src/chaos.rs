use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use evitern_core::{
    DurableStepLedger, EviternError, GcdDetector, McpRegistry, McpToolDef, PrefixBlock,
    PromptEnvelope, ReplayPolicy, Result, SkillEntry, StickyKeyPool, ToolEffectState,
    TranscriptKind, TurnUsage, compute_kv_metrics,
};
use evitern_runtime::{
    CheckpointStatus, DeadlineWatch, SolveCheckpoint, atomic_write_solve_checkpoint,
    run_isolated_command,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SigkillChaosReport {
    pub iterations: usize,
    pub duplicate_non_idempotent_effects: usize,
    pub sqlite_integrity_failures: usize,
    pub prefix_sha256_mismatches: usize,
    pub uncertain_settled: usize,
    pub elapsed_ms: u64,
}

/// Real OS `SIGKILL` worker mode invoked by the chaos harness to execute one pre-commit + killable step.
pub fn run_sigkill_child_worker(
    db_path: &Path,
    side_effect_log: &Path,
    call_id: &str,
    crash_point: &str,
) -> Result<()> {
    let mut ledger = DurableStepLedger::open(db_path)?;
    let _ = ledger.admit_session("chaos-session", "chaos-req", "prefix_sha_v1_canonical")?;
    let eff = ledger.begin_tool_effect(
        "chaos-session",
        call_id,
        "non_idempotent_charge",
        r#"{"amount":1}"#,
        ReplayPolicy::Unsafe,
    )?;
    if eff.state == ToolEffectState::Running {
        if crash_point == "after_begin" {
            // Wait to be SIGKILLed by parent after intent is committed in WAL
            println!("READY");
            std::thread::sleep(Duration::from_secs(30));
        }
        // Perform non-idempotent side effect (append unique marker line)
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(side_effect_log)?;
        use std::io::Write as _;
        writeln!(f, "{call_id}")?;
        f.sync_all()?;
        if crash_point == "after_effect_before_settle" {
            println!("READY");
            std::thread::sleep(Duration::from_secs(30));
        }
        let _ = ledger.settle_tool_effect(
            call_id,
            ToolEffectState::Succeeded,
            Some(r#"{"ok":true}"#),
            None,
            Some(("chaos-session", TranscriptKind::ToolResult, "ok")),
        )?;
    }
    Ok(())
}

/// Runs `iterations` real OS `SIGKILL` crash cycles against a real SQLite WAL ledger,
/// verifying `0` duplicate non-idempotent side effects, `sqlite_integrity_ok == true`,
/// and identical reopened `prefix_sha256`.
pub fn run_sigkill_chaos(iterations: usize) -> Result<SigkillChaosReport> {
    let exe = std::env::current_exe()?;
    let tmp = std::env::temp_dir().join(format!("evitern_sigkill_{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&tmp)?;
    let db_path = tmp.join("ledger.sqlite");
    let effect_log = tmp.join("effects.log");

    let mut ledger = DurableStepLedger::open(&db_path)?;
    let expected_prefix = "prefix_sha_v1_canonical";
    let _ = ledger.admit_session("chaos-session", "chaos-req", expected_prefix)?;
    drop(ledger);

    let started = Instant::now();
    let mut dup_count = 0usize;
    let mut integrity_failures = 0usize;
    let mut prefix_mismatches = 0usize;
    let mut uncertain_settled = 0usize;

    for i in 0..iterations {
        let call_id = format!("call-{i}");
        let crash_point = if i.is_multiple_of(2) {
            "after_effect_before_settle"
        } else {
            "after_begin"
        };
        let mut child = Command::new(&exe)
            .args([
                "chaos",
                "sigkill-worker",
                "--db",
                &db_path.to_string_lossy(),
                "--log",
                &effect_log.to_string_lossy(),
                "--call-id",
                &call_id,
                "--crash-point",
                crash_point,
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()?;

        if let Some(stdout) = child.stdout.take() {
            use std::io::BufRead as _;
            let mut reader = std::io::BufReader::new(stdout);
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
        }
        // Deliver real OS SIGKILL (cannot be caught or masked)
        let _ = child.kill();
        let _ = child.wait();

        // Reopen WAL database fresh, verify integrity, prefix_sha256, and run recovery sweep
        let mut reopened = DurableStepLedger::open(&db_path)?;
        if !reopened.verify_integrity()? {
            integrity_failures += 1;
        }
        if reopened.session_prefix_sha256("chaos-session")? != expected_prefix {
            prefix_mismatches += 1;
        }
        let (replayable, uncertain) =
            reopened.recover_interrupted_effects("chaos-session", |_| ReplayPolicy::Unsafe)?;
        if !replayable.is_empty() {
            dup_count += replayable.len();
        }
        uncertain_settled += uncertain.len();

        // Attempt to re-submit the exact same call_id after recovery: MUST return UncertainEffectNoReplay
        match reopened.begin_tool_effect(
            "chaos-session",
            &call_id,
            "non_idempotent_charge",
            r#"{"amount":1}"#,
            ReplayPolicy::Unsafe,
        ) {
            Err(EviternError::UncertainEffectNoReplay { .. }) => {}
            Ok(_) | Err(_) => {
                dup_count += 1;
            }
        }
    }

    // Verify no call_id ever appeared more than once in the external side-effect log
    if effect_log.exists() {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for line in std::fs::read_to_string(&effect_log)?.lines() {
            *counts.entry(line.trim().to_owned()).or_insert(0) += 1;
        }
        dup_count += counts.values().filter(|&&c| c > 1).count();
    }

    let _ = std::fs::remove_dir_all(&tmp);
    Ok(SigkillChaosReport {
        iterations,
        duplicate_non_idempotent_effects: dup_count,
        sqlite_integrity_failures: integrity_failures,
        prefix_sha256_mismatches: prefix_mismatches,
        uncertain_settled,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeadlineChaosReport {
    pub teardown_ms: u64,
    pub orphan_pids: usize,
    pub solve_json_valid: bool,
    pub passed: bool,
}

/// Real grandchild process-tree deadline test verifying `< 3 s` teardown, `0` orphaned PIDs,
/// and intact atomic `solve.json` checkpoint.
pub async fn run_deadline_chaos() -> Result<DeadlineChaosReport> {
    let tmp = std::env::temp_dir().join(format!("evitern_dl_chaos_{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&tmp)?;
    let pid_file = tmp.join("pids.txt");
    let solve_path = tmp.join("solve.json");

    let ckpt = SolveCheckpoint {
        session_id: "dl-chaos".to_owned(),
        turn: 1,
        epoch_id: 1,
        prefix_sha256: "abc".to_owned(),
        status: CheckpointStatus::Running,
        cumulative_cost_usd: 0.0,
        warm_kv_hit_pct: 99.0,
        kv_efficiency_pct: 99.2,
        detected_gcd_page: Some(128),
        updated_at: chrono::Utc::now().to_rfc3339(),
    };
    atomic_write_solve_checkpoint(&solve_path, &ckpt)?;

    // Spawn 2 levels of grandchildren (subshell + 2 background sleepers)
    let cmd = format!(
        "(sleep 120 & p1=$!; (sleep 120 & echo $! >> '{}'; wait) & p2=$!; echo $p1 >> '{}'; echo $p2 >> '{}'; wait)",
        pid_file.display(),
        pid_file.display(),
        pid_file.display()
    );
    let dl = DeadlineWatch::with_timeout(Duration::from_millis(500));
    let started = Instant::now();
    let out = run_isolated_command(&cmd, &tmp, 120, 120, Some(&dl)).await?;
    let teardown_ms = started.elapsed().as_millis().saturating_sub(500) as u64;

    tokio::time::sleep(Duration::from_millis(150)).await;
    let mut orphans = 0usize;
    if let Ok(raw) = std::fs::read_to_string(&pid_file) {
        for line in raw.lines() {
            if let Ok(pid) = line.trim().parse::<i32>()
                && PathBuf::from(format!("/proc/{pid}")).exists()
            {
                orphans += 1;
            }
        }
    }

    // Write final atomic checkpoint on cancellation and verify valid JSON
    let final_ckpt = SolveCheckpoint {
        status: CheckpointStatus::DeadlineCancelled,
        updated_at: chrono::Utc::now().to_rfc3339(),
        ..ckpt
    };
    atomic_write_solve_checkpoint(&solve_path, &final_ckpt)?;
    let parsed: Result<SolveCheckpoint> = std::fs::read_to_string(&solve_path)
        .map_err(EviternError::from)
        .and_then(|s| serde_json::from_str(&s).map_err(EviternError::from));
    let solve_json_valid = parsed.is_ok() && !solve_path.with_extension("json.tmp").exists();

    let _ = std::fs::remove_dir_all(&tmp);
    let passed =
        (out.cancelled || out.timed_out) && teardown_ms < 3_000 && orphans == 0 && solve_json_valid;
    Ok(DeadlineChaosReport {
        teardown_ms,
        orphan_pids: orphans,
        solve_json_valid,
        passed,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowFreezeReport {
    pub turns_tested: usize,
    pub byte_identical_prefix_pct: f64,
    pub trailing_notices_emitted: usize,
    pub prompt_cache_key_stable: bool,
    pub gcd_locked_page: Option<u64>,
    pub simulated_kv_efficiency_pct: f64,
    pub passed: bool,
}

/// Window-freeze replay test proving `100%` byte-identical prefix across mid-window MCP/skill/role mutations.
pub fn run_window_freeze_chaos() -> Result<WindowFreezeReport> {
    let mut reg = McpRegistry::new(200_000)?;
    let mut style_state =
        evitern_core::OutputStyleEpochState::new(1, evitern_core::OutputStyle::Default);
    let env0 = PromptEnvelope {
        session_id: "wf-1".to_owned(),
        epoch_id: 1,
        tools_json: reg.frozen_tools_json().to_owned(),
        system_prompt: style_state.frozen_system_prompt(),
        frozen_memory_view: "<memory>baseline</memory>".to_owned(),
        sealed_optchat_blocks: vec![PrefixBlock {
            label: "b0".to_owned(),
            content: "0+1|user: start".to_owned(),
        }],
        raw_followup: vec![],
    };
    let expected_hash = env0.prefix_sha256();
    let mut pool = StickyKeyPool::new("wf-1".to_owned(), 1, env0.epoch_header_sha256(), 4)?;
    let initial_key = pool.prompt_cache_key().to_owned();
    let mut gcd = GcdDetector::new(1);

    let mut matching = 0usize;
    let turns = 12usize;
    let mut total_notices = 0usize;
    let mut usages = Vec::new();

    for t in 0..turns {
        // Mutate MCP tools, skills, roles, and /ste output style mid-window!
        let (_new_style, _style_notice) = style_state.toggle_mid_window();
        reg.register_tool_mid_window(McpToolDef {
            server: format!("mcp_{}", t % 3),
            name: format!("dyn_tool_{t}"),
            description: "Dynamic mid-window tool".to_owned(),
            input_schema: serde_json::json!({"type": "object"}),
            ts_signature: format!("dyn_tool_{t}(): Res<void>"),
            est_schema_tokens: 300,
        });
        reg.upsert_skill_mid_window(SkillEntry {
            name: format!("skill_{t}"),
            description: "Mid-window skill update".to_owned(),
            uses_last_30d: 5.0,
            age_days: 1.0,
        });
        reg.record_role_change_mid_window(&format!("worker-tier-{t}"));
        let notices = reg.drain_trailing_notices();
        let style_notices = style_state.drain_trailing_notices();
        total_notices += notices.len() + style_notices.len();

        let mut followup: Vec<PrefixBlock> = notices
            .into_iter()
            .map(|n| PrefixBlock {
                label: "notice".to_owned(),
                content: n.message,
            })
            .collect();
        followup.extend(style_notices.into_iter().map(|content| PrefixBlock {
            label: "style_notice".to_owned(),
            content,
        }));

        let env_t = PromptEnvelope {
            tools_json: reg.frozen_tools_json().to_owned(),
            system_prompt: style_state.frozen_system_prompt(),
            raw_followup: followup,
            ..env0.clone()
        };
        if env_t.prefix_sha256() == expected_hash {
            matching += 1;
        }
        if t == 1 {
            pool.record_miss();
        }
        let cached = if t == 0 {
            0
        } else {
            10_240 + (t as u64 - 1) * 256
        };
        gcd.observe(cached);
        usages.push(TurnUsage {
            prompt_tokens: 10_240 + (t as u64) * 256,
            cached_tokens: cached,
            output_tokens: 128,
        });
    }

    let pct = (matching as f64 / turns as f64) * 100.0;
    let key_stable = pool.prompt_cache_key() == initial_key;
    let kv = compute_kv_metrics(&usages);
    let passed =
        (pct - 100.0).abs() < f64::EPSILON && key_stable && gcd.detected_page_size().is_some();
    Ok(WindowFreezeReport {
        turns_tested: turns,
        byte_identical_prefix_pct: pct,
        trailing_notices_emitted: total_notices,
        prompt_cache_key_stable: key_stable,
        gcd_locked_page: gcd.detected_page_size(),
        simulated_kv_efficiency_pct: kv.kv_efficiency_ratio * 100.0,
        passed,
    })
}
