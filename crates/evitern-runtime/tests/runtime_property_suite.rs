#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::PathBuf;

use evitern_core::{
    AuthMode, DurableStepLedger, McpRegistry, ProtocolFormat, ProviderConfig,
    ProviderProtocolGuard, ReasoningBlock, ReasoningEffort, RoleBinding, unique_id,
};
use evitern_runtime::{
    ChatMessage, CheckpointStatus, CodemodeConfig, CodemodeEngine, LlmRequest, LlmTransport,
    SolveCheckpoint, SseCursorFramer, assemble_stage_b_context, atomic_write_solve_checkpoint,
    compute_non_inferiority, isolate_tests_and_persist_patch, rescale_frame_tokens,
    run_isolated_command, run_stage_a_gate, verifier::run_two_stage_verifier,
};

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + (self.next_u64() % (hi - lo + 1))
    }
}

#[test]
fn prop_inv07_bresenham_rescale_exact_conservation_10k() {
    let mut rng = Rng::new(0x0717);
    for _ in 0..10_000 {
        let n = rng.range(1, 64) as usize;
        let mut frames: Vec<(f64, u64)> = (0..n)
            .map(|i| (i as f64 * 0.05, rng.range(1, 200)))
            .collect();
        let reported = rng.range(0, 50_000);
        rescale_frame_tokens(&mut frames, reported);
        let sum: u64 = frames.iter().map(|&(_, t)| t).sum();
        assert_eq!(
            sum, reported,
            "token conservation violated: sum={sum} != reported={reported}"
        );
    }
}

#[test]
fn prop_inv15_sse_framer_arbitrary_chunk_splits_and_eof_flush_10k() {
    let mut rng = Rng::new(0x1515);
    for case in 0..10_000u64 {
        let k = rng.range(1, 8);
        let mut expected = Vec::new();
        let mut wire = String::new();
        for i in 0..k {
            let payload = format!("{{\"case\":{case},\"i\":{i}}}");
            expected.push(payload.clone());
            wire.push_str("data: ");
            wire.push_str(&payload);
            // Half the time omit final newline to exercise EOF flush (INV-15)
            if i + 1 < k || case.is_multiple_of(2) {
                wire.push_str("\n\n");
            }
        }
        let mut framer = SseCursorFramer::default();
        let mut got = Vec::new();
        let bytes = wire.as_bytes();
        let mut pos = 0;
        while pos < bytes.len() {
            let step = (rng.range(1, 23) as usize).min(bytes.len() - pos);
            framer.push_chunk(&bytes[pos..pos + step], |s| got.push(s.to_owned()));
            pos += step;
        }
        framer.finish(|s| got.push(s.to_owned()));
        assert_eq!(got, expected);
    }
}

#[test]
fn prop_inv15_anthropic_reasoning_single_turn_and_budget_clamp_10k() {
    let mut rng = Rng::new(0x1516);
    let tr = LlmTransport::new().unwrap();
    let prov = ProviderConfig {
        protocol: ProtocolFormat::AnthropicCompatible,
        base_url: "https://api.example.com/v1".into(),
        auth_mode: AuthMode::ApiKey,
        ..ProviderConfig::default()
    };
    let efforts = [
        ReasoningEffort::Low,
        ReasoningEffort::Medium,
        ReasoningEffort::High,
        ReasoningEffort::XHigh,
        ReasoningEffort::Max,
    ];

    for _ in 0..10_000 {
        let eff = efforts[(rng.next_u64() as usize) % efforts.len()];
        let role = RoleBinding::new("anth".into(), "model-x".into(), Some(eff));
        let max_tok = rng.range(64, 40_000) as usize;
        let turns = rng.range(2, 6) as usize;
        let mut msgs = vec![ChatMessage {
            role: "system".into(),
            content: "sys".into(),
        }];
        for t in 0..turns {
            msgs.push(ChatMessage {
                role: "user".into(),
                content: format!("u{t}"),
            });
            msgs.push(ChatMessage {
                role: "assistant".into(),
                content: format!("a{t}"),
            });
        }
        let mut req = LlmRequest::simple(msgs, max_tok, false);
        req.prior_reasoning = vec![
            ReasoningBlock {
                provider: "anth".into(),
                model: "model-x".into(),
                plaintext: Some("thought".into()),
                opaque_signature: Some("sig1".into()),
                redacted: false,
            },
            ReasoningBlock {
                provider: "other".into(),
                model: "model-y".into(),
                plaintext: Some("foreign".into()),
                opaque_signature: Some("sig2".into()),
                redacted: false,
            },
        ];
        let g = ProviderProtocolGuard::build(&role, None, None, max_tok, false).unwrap();
        let (_, payload) = tr.build_anthropic_payload(&prov, &role, &g, &req).unwrap();

        // 1. budget_tokens < max_tokens STRICTLY whenever thinking is enabled
        if let Some(bud) = payload
            .get("thinking")
            .and_then(|t| t.get("budget_tokens"))
            .and_then(serde_json::Value::as_u64)
        {
            assert!(
                (bud as usize) < g.max_completion_tokens,
                "budget {bud} >= max {}",
                g.max_completion_tokens
            );
        }
        // 2. Prior reasoning injected into AT MOST ONE (last) assistant turn, and NEVER foreign provider (H-3)
        let arr = payload["messages"].as_array().unwrap();
        let thinking_turns = arr.iter().filter(|m| m["content"].is_array()).count();
        assert_eq!(
            thinking_turns, 1,
            "reasoning duplicated across {thinking_turns} turns"
        );
        assert!(!payload.to_string().contains("foreign"));
    }
}

#[tokio::test]
async fn prop_inv16_verifier_toctou_drift_and_truncation() {
    let tmp = std::env::temp_dir().join(format!("ev_inv16_{}", unique_id()));
    std::fs::create_dir_all(&tmp).unwrap();
    run_isolated_command(
        "git init -q && git config user.email a@a && git config user.name a",
        &tmp,
        15,
        15,
        None,
    )
    .await
    .unwrap();
    std::fs::write(tmp.join("f.txt"), "base\n").unwrap();
    run_isolated_command("git add . && git commit -q -m init", &tmp, 15, 15, None)
        .await
        .unwrap();

    let mut ledger = DurableStepLedger::open_in_memory().unwrap();
    ledger.admit_session("s", "r", "h").unwrap();
    std::fs::write(tmp.join("f.txt"), "a".repeat(15_000)).unwrap();
    let stage_a = run_stage_a_gate(
        &tmp,
        if cfg!(windows) {
            "cmd /C exit 0"
        } else {
            "true"
        },
        15,
        None,
    )
    .await
    .unwrap();
    let ctx = assemble_stage_b_context(&tmp, &ledger, "s", "p", &stage_a, None)
        .await
        .unwrap();
    assert!(
        ctx.diff_truncated,
        "diff > 12,000 chars must flag diff_truncated"
    );

    // Mutate file after Stage A -> TOCTOU MUST reject!
    std::fs::write(tmp.join("f.txt"), "tampered after stage a\n").unwrap();
    assert!(
        assemble_stage_b_context(&tmp, &ledger, "s", "p", &stage_a, None)
            .await
            .is_err()
    );

    // Revert tracked file + create untracked junk -> offline Stage B MUST reject empty git diff
    run_isolated_command("git checkout -- f.txt", &tmp, 15, 15, None)
        .await
        .unwrap();
    std::fs::write(tmp.join("stray.tmp"), "junk").unwrap();
    let out = run_two_stage_verifier(
        &tmp,
        &ledger,
        "s",
        "p",
        if cfg!(windows) {
            "cmd /C exit 0"
        } else {
            "true"
        },
        15,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(!out.approved);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn prop_inv17_codemode_symlink_escapes_and_run_cmd_sandbox() {
    use std::os::unix::fs::symlink;
    let base = std::env::temp_dir().join(format!("ev_inv17_{}", unique_id()));
    let ws = base.join("ws");
    let secret = base.join("outside_secret.txt");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(&secret, "TOP_SECRET_OUTSIDE").unwrap();
    symlink(&secret, ws.join("src/link_out.txt")).unwrap();

    let mut cfg = CodemodeConfig::for_workspace(ws.clone());
    cfg.write_paths = vec!["src".into()];
    let engine = CodemodeEngine::new(cfg, McpRegistry::new(128_000).unwrap(), None).unwrap();

    let r = engine
        .eval_script(
            r#"
        const r_sym = tools.read_file({ path: "src/link_out.txt" });
        const w_sym = tools.write_file({ path: "src/link_out.txt", content: "pwn" });
        const c_esc = tools.run_cmd({ command: "echo hi > escape.txt" });
        return { r_ok: r_sym.ok, w_ok: w_sym.ok, c_ok: c_esc.ok };
        "#,
        )
        .unwrap();
    assert!(r.ok);
    assert_eq!(r.value["r_ok"], false, "symlink read escape not blocked");
    assert_eq!(r.value["w_ok"], false, "symlink write escape not blocked");
    assert_eq!(
        r.value["c_ok"], false,
        "run_cmd write_paths escape not blocked"
    );
    assert!(
        !ws.join("escape.txt").exists(),
        "disallowed file created by run_cmd must be cleaned up"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn prop_inv18_atomic_checkpoint_concurrent_unique_tmp() {
    let dir = std::env::temp_dir().join(format!("ev_inv18_{}", unique_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("solve.json");
    std::thread::scope(|s| {
        for t in 0..16u64 {
            let p = path.clone();
            s.spawn(move || {
                for k in 0..10u64 {
                    let ck = SolveCheckpoint {
                        session_id: format!("s-{t}"),
                        turn: k,
                        epoch_id: 1,
                        prefix_sha256: "h".into(),
                        status: CheckpointStatus::Running,
                        cumulative_cost_usd: 0.0,
                        warm_kv_hit_pct: 99.0,
                        kv_efficiency_pct: 99.0,
                        detected_gcd_page: Some(128),
                        updated_at: "2026-01-01T00:00:00Z".into(),
                    };
                    atomic_write_solve_checkpoint(&p, &ck).unwrap();
                }
            });
        }
    });
    let parsed: SolveCheckpoint =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(parsed.session_id.starts_with("s-"));
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn prop_inv19_eval_bootstrap_bounds_and_untracked_patch_10k() {
    let mut rng = Rng::new(0x1919);
    for _ in 0..10_000 {
        let n = rng.range(1, 12) as usize;
        let solo: Vec<f64> = (0..n)
            .map(|_| {
                if rng.next_u64().is_multiple_of(2) {
                    1.0
                } else {
                    0.0
                }
            })
            .collect();
        let asym: Vec<f64> = (0..n)
            .map(|_| {
                if rng.next_u64().is_multiple_of(2) {
                    1.0
                } else {
                    0.0
                }
            })
            .collect();
        let eps = (rng.range(0, 50) as f64) / 100.0;
        let r = compute_non_inferiority(&solo, &asym, eps, 64).unwrap();
        assert!(r.ci95_low.is_finite() && r.ci95_high.is_finite() && r.ci95_low <= r.ci95_high);
        assert_eq!(r.non_inferior, r.ci95_low >= -eps);
    }
    assert!(compute_non_inferiority(&[1.0], &[1.0], -0.05, 10).is_err());
    assert!(compute_non_inferiority(&[f64::INFINITY], &[1.0], 0.05, 10).is_err());

    // Untracked new production file MUST be included in patch; test file reverted
    let tmp = std::env::temp_dir().join(format!("ev_inv19_{}", unique_id()));
    std::fs::create_dir_all(&tmp).unwrap();
    run_isolated_command(
        "git init -q && git config user.email a@a && git config user.name a",
        &tmp,
        15,
        15,
        None,
    )
    .await
    .unwrap();
    std::fs::write(tmp.join("test_suite.py"), "assert True\n").unwrap();
    run_isolated_command("git add . && git commit -q -m init", &tmp, 15, 15, None)
        .await
        .unwrap();
    std::fs::write(tmp.join("test_suite.py"), "tampered\n").unwrap();
    std::fs::write(tmp.join("new_module.py"), "def ok(): return 42\n").unwrap();
    let patch_path = tmp.join("out.patch");
    isolate_tests_and_persist_patch(&tmp, &["test_suite.py".into()], &patch_path)
        .await
        .unwrap();
    let patch = std::fs::read_to_string(&patch_path).unwrap();
    assert!(patch.contains("new_module.py") && !patch.contains("tampered"));
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn prop_installer_sed_placeholder_never_self_collides() {
    // Regression test for commit f887e97: substituting placeholders MUST NOT alter the `case` guard
    let script_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/install.sh");
    let raw = std::fs::read_to_string(&script_path).unwrap();
    let stamped = raw
        .replace("__EVITERN_DEFAULT_REPO__", "owner/repo")
        .replace("__EVITERN_DEFAULT_VERSION__", "v0.1.0");
    assert!(stamped.contains("DEFAULT_REPO=\"owner/repo\""));
    assert!(stamped.contains("DEFAULT_VERSION=\"v0.1.0\""));
    assert!(stamped.contains("*\"DEFAULT_REPO__\"*"));
    assert!(
        !stamped.contains("*owner/repo*"),
        "sed substitution corrupted case placeholder guard!"
    );
}
