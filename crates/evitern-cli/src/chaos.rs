use evitern_core::*;
use evitern_runtime::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

macro_rules! rep {
    ($name:ident { $($f:ident: $t:ty),* $(,)? }) => {
        #[derive(Debug, Clone, Serialize, Deserialize)]
        pub(crate) struct $name { $(pub(crate) $f: $t),* }
    };
}
rep!(SigkillChaosReport {
    iterations: usize,
    duplicate_non_idempotent_effects: usize,
    sqlite_integrity_failures: usize,
    prefix_sha256_mismatches: usize,
    uncertain_settled: usize,
    elapsed_ms: u64
});
rep!(DeadlineChaosReport {
    teardown_ms: u64,
    orphan_pids: usize,
    solve_json_valid: bool,
    passed: bool
});
rep!(WindowFreezeReport { turns_tested: usize, byte_identical_prefix_pct: f64, trailing_notices_emitted: usize, prompt_cache_key_stable: bool, gcd_locked_page: Option<u64>, simulated_kv_efficiency_pct: f64, passed: bool });

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn run_sigkill_child_worker(db: &Path, log: &Path, cid: &str, cp: &str) -> Result<()> {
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
        if cp == "after_begin" {
            println!("READY");
            std::thread::sleep(Duration::from_secs(30));
        }
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)?;
        use std::io::Write as _;
        writeln!(f, "{cid}")?;
        f.sync_all()?;
        if cp == "after_effect_before_settle" {
            println!("READY");
            std::thread::sleep(Duration::from_secs(30));
        }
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
pub(crate) fn run_sigkill_chaos(iterations: usize) -> Result<SigkillChaosReport> {
    let (exe, tmp) = (
        std::env::current_exe()?,
        std::env::temp_dir().join(format!("ev_sk_{}", unique_id())),
    );
    std::fs::create_dir_all(&tmp)?;
    let _tmp_guard = TempDirGuard(tmp.clone());
    let (db, log, exp) = (
        tmp.join("ledger.sqlite"),
        tmp.join("effects.log"),
        "prefix_sha_v1_canonical",
    );
    DurableStepLedger::open(&db)?.admit_session("chaos-session", "chaos-req", exp)?;
    let (t0, mut dups, mut int_fail, mut pre_mis, mut unc_cnt) = (Instant::now(), 0, 0, 0, 0);
    for i in 0..iterations {
        let (cid, cp) = (
            format!("call-{i}"),
            if i.is_multiple_of(2) {
                "after_effect_before_settle"
            } else {
                "after_begin"
            },
        );
        let args = [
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
        ];
        let mut ch = Command::new(&exe)
            .args(args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        if let Some(out) = ch.stdout.take() {
            use std::io::BufRead as _;
            let _ = std::io::BufReader::new(out).read_line(&mut String::new());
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
        (dups, unc_cnt) = (dups + rep.len(), unc_cnt + unc.len());
        let retry = l.begin_tool_effect(
            "chaos-session",
            &cid,
            "non_idempotent_charge",
            r#"{"amount":1}"#,
            ReplayPolicy::Unsafe,
        );
        if !matches!(retry, Err(EviternError::UncertainEffectNoReplay { .. })) {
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
#[cfg(unix)]
fn is_pid_alive(pid: u32) -> bool {
    Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "stat="])
        .output()
        .is_ok_and(|out| {
            if !out.status.success() {
                return false;
            }
            let s = String::from_utf8_lossy(&out.stdout);
            let trimmed = s.trim();
            !trimmed.is_empty() && !trimmed.starts_with('Z')
        })
}

#[cfg(windows)]
fn is_pid_alive(pid: u32) -> bool {
    Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .output()
        .is_ok_and(|out| {
            out.status.success()
                && String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
        })
}

pub(crate) async fn run_deadline_chaos() -> Result<DeadlineChaosReport> {
    let tmp = std::env::temp_dir().join(format!("ev_dl_{}", unique_id()));
    std::fs::create_dir_all(&tmp)?;
    let _tmp_guard = TempDirGuard(tmp.clone());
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
    #[cfg(unix)]
    let cmd = {
        let p = pf.display();
        format!(
            "(sleep 120 & p1=$!; (sleep 120 & echo $! >> '{p}'; wait) & p2=$!; echo $p1 >> '{p}'; echo $p2 >> '{p}'; wait)"
        )
    };
    #[cfg(windows)]
    let cmd = {
        let script_path = tmp.join("spawn_tree.ps1");
        let pf_escaped = pf.to_string_lossy().replace('\'', "''");
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let ps_exe = PathBuf::from(&sys_root)
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        let ps_str = if ps_exe.exists() {
            ps_exe.to_string_lossy().into_owned()
        } else {
            "powershell.exe".into()
        };
        let ps_escaped = ps_str.replace('\'', "''");
        let out_null = tmp.join("child.out").to_string_lossy().replace('\'', "''");
        let err_null = tmp.join("child.err").to_string_lossy().replace('\'', "''");
        let script = format!(
            "$pf = '{pf_escaped}'\n\
             $ps = '{ps_escaped}'\n\
             $c1 = Start-Process -FilePath 'cmd.exe' -ArgumentList '/C','ping -n 121 127.0.0.1 >nul' -WindowStyle Hidden -RedirectStandardOutput '{out_null}' -RedirectStandardError '{err_null}' -PassThru\n\
             $c2 = Start-Process -FilePath $ps -ArgumentList '-NoProfile','-Command',\"`$g = Start-Process -FilePath 'cmd.exe' -ArgumentList '/C','ping -n 121 127.0.0.1 >nul' -WindowStyle Hidden -RedirectStandardOutput '{out_null}' -RedirectStandardError '{err_null}' -PassThru; Add-Content -Path '{pf_escaped}' -Value `$g.Id; Start-Sleep -Seconds 120\" -WindowStyle Hidden -RedirectStandardOutput '{out_null}' -RedirectStandardError '{err_null}' -PassThru\n\
             Add-Content -Path $pf -Value $c1.Id\n\
             Add-Content -Path $pf -Value $c2.Id\n\
             Start-Sleep -Seconds 120\n"
        );
        std::fs::write(&script_path, script)?;
        format!("{ps_str} -NoProfile -ExecutionPolicy Bypass -File spawn_tree.ps1")
    };
    let (dl, t0) = (
        DeadlineWatch::with_timeout(Duration::from_millis(500)),
        Instant::now(),
    );
    let out = run_isolated_command(&cmd, &tmp, 120, 120, Some(&dl)).await?;
    let teardown_ms = t0.elapsed().as_millis().saturating_sub(500) as u64;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let orphans = std::fs::read_to_string(&pf)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse::<u32>().ok())
        .filter(|&pid| is_pid_alive(pid))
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
    Ok(DeadlineChaosReport {
        teardown_ms,
        orphan_pids: orphans,
        solve_json_valid: ok_json,
        passed: (out.cancelled || out.timed_out) && teardown_ms < 3_000 && orphans == 0 && ok_json,
    })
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
    let (h0, mut pool) = (
        env0.prefix_sha256(),
        StickyKeyPool::new("wf-1".into(), 1, env0.epoch_header_sha256(), 4)?,
    );
    let (k0, mut gcd, mut matching, mut notices_n, mut usages) = (
        pool.prompt_cache_key().to_owned(),
        GcdDetector::new(1),
        0usize,
        0usize,
        Vec::new(),
    );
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
        let mut fu: Vec<_> = ns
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
        let env = PromptEnvelope {
            tools_json: reg.frozen_tools_json().into(),
            system_prompt: st.frozen_system_prompt(),
            raw_followup: fu,
            ..env0.clone()
        };
        if env.prefix_sha256() == h0 {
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
    let (pct, key_ok, kv) = (
        (matching as f64 / 12.0) * 100.0,
        pool.prompt_cache_key() == k0,
        compute_kv_metrics(&usages),
    );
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
