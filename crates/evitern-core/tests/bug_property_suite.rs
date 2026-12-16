#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};

use evitern_core::{
    Config, ConflictPolicy, DurableStepLedger, EviternError, GcdDetector, LayerFsPatch,
    McpRegistry, McpToolDef, MemoryAction, MemoryEpochState, OptChatEngine, OutputStyle,
    OutputStyleEpochState, PrefixBlock, PromptEnvelope, ProviderConfig, ProviderProtocolGuard,
    ReplayPolicy, RoleBinding, SKILL_CATALOG_BYTE_CAP, SecretScrubber, SkillEntry, StickyKeyPool,
    SubagentRequest, SubagentRole, TranscriptEntry, TranscriptKind, TreeNode, TurnUsage,
    WORKING_LEDGER_TOKEN_CAP, WorkingLedgerKind, canonical_rel_path, compute_kv_metrics,
    compute_throughput, is_path_allowed, sanitize_terminal_text, validate_subagent_batch,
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
    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[(self.next_u64() as usize) % xs.len()]
    }
    fn ascii_token(&mut self, alphabet: &[u8], len: usize) -> String {
        (0..len).map(|_| *self.pick(alphabet) as char).collect()
    }
}

#[test]
fn prop_inv01_path_confinement_and_layerfs_aliasing_10k() {
    let mut rng = Rng::new(0x0101);
    let dirs = ["src", "lib", "pkg", "crates", "tests"];
    let files = [
        "main.rs",
        "foo..bar.rs",
        "a.b..c.txt",
        "mod_1.rs",
        "UPPER.rs",
    ];
    let seps = ["/", "\\", "//", "/./", "\\.\\", "///./"];

    for _ in 0..10_000 {
        let d = *rng.pick(&dirs);
        let f = *rng.pick(&files);
        let sep = *rng.pick(&seps);
        let raw = format!("{d}{sep}{f}");
        let norm = canonical_rel_path(&raw).unwrap_or_else(|e| panic!("valid '{raw}' failed: {e}"));
        assert_eq!(norm, format!("{d}/{f}"));

        // Adversarial escapes MUST be rejected
        for bad in [
            format!("/{d}/{f}"),
            format!("\\{d}\\{f}"),
            format!("{d}/../{f}"),
            format!("{d}\\..\\{f}"),
            format!("C:\\{d}\\{f}"),
            format!("{d}/\0/{f}"),
            "..".to_owned(),
            String::new(),
        ] {
            assert!(
                canonical_rel_path(&bad).is_err(),
                "accepted escape: {bad:?}"
            );
        }

        // Empty allowlist MUST fail closed (H-1) and prefix-spoofing (`src2`) MUST be denied
        assert!(!is_path_allowed(&norm, &[]));
        assert!(is_path_allowed(&norm, &[d.to_uppercase()]));
        assert!(!is_path_allowed(&format!("{d}2/{f}"), &[d.to_owned()]));
    }

    // LayerFS SQLite alias rejection
    let mut ledger = DurableStepLedger::open_in_memory().unwrap();
    let mut w = BTreeMap::new();
    w.insert("src/a.rs".into(), b"v1".to_vec());
    let base_patch = LayerFsPatch {
        session_id: "s".into(),
        worker_id: "w".into(),
        write_paths: vec!["src".into()],
        read_set: BTreeSet::new(),
        writes: w,
        conflict_policy: ConflictPolicy::Refuse,
    };
    ledger
        .commit_layerfs_patch(&base_patch, &BTreeMap::new())
        .unwrap();
    for alias in ["src//a.rs", "./src/a.rs", "src\\a.rs", "src/./a.rs"] {
        let mut wa = BTreeMap::new();
        wa.insert(alias.into(), b"v2".to_vec());
        let p = LayerFsPatch {
            writes: wa,
            ..base_patch.clone()
        };
        assert!(
            ledger.commit_layerfs_patch(&p, &BTreeMap::new()).is_err(),
            "alias bypassed RBW: {alias}"
        );
    }
}

#[test]
fn prop_inv02_duplicate_unsafe_and_uncertain_never_replay_10k() {
    let mut rng = Rng::new(0x0202);
    let mut ledger = DurableStepLedger::open_in_memory().unwrap();
    ledger.admit_session("s", "r", "h").unwrap();
    for i in 0..500u64 {
        let cid = format!("call-{i}");
        let is_unsafe = rng.next_u64().is_multiple_of(2);
        let pol = if is_unsafe {
            ReplayPolicy::Unsafe
        } else {
            ReplayPolicy::Safe
        };
        ledger
            .begin_tool_effect("s", &cid, "op", "{}", pol)
            .unwrap();
        let dup = ledger.begin_tool_effect("s", &cid, "op", "{}", pol);
        if is_unsafe {
            assert!(matches!(
                dup,
                Err(EviternError::EffectAlreadyInFlight { .. })
            ));
        } else {
            assert!(dup.is_ok());
        }
    }
    let (rep, unc) = ledger
        .recover_interrupted_effects("s", |_| ReplayPolicy::Safe)
        .unwrap();
    assert_eq!(rep.len() + unc.len(), 500);
    for u in &unc {
        assert!(matches!(
            ledger.begin_tool_effect("s", &u.call_id, "op", "{}", ReplayPolicy::Unsafe),
            Err(EviternError::UncertainEffectNoReplay { .. })
        ));
    }
}

#[test]
fn prop_inv03_working_ledger_and_memory_referential_integrity() {
    let mut rng = Rng::new(0x0303);
    let mut ledger = DurableStepLedger::open_in_memory().unwrap();
    let e1 = ledger
        .append_working_ledger("s1", WorkingLedgerKind::Goal, "goal one", None, None, None)
        .unwrap();
    let m1 = ledger
        .record_memory("user", MemoryAction::Promote, "fact one", None, "src", 1)
        .unwrap();

    for i in 0..500u64 {
        let bogus = rng.range(100, 999_999) as i64;
        assert!(
            ledger
                .append_working_ledger("s1", WorkingLedgerKind::Goal, "x", None, Some(bogus), None)
                .is_err()
        );
        assert!(
            ledger
                .append_working_ledger("s2", WorkingLedgerKind::Goal, "x", None, Some(e1.id), None)
                .is_err()
        );
        assert!(
            ledger
                .record_memory("user", MemoryAction::Tombstone, "", Some(bogus), "src", 1)
                .is_err()
        );
        assert!(
            ledger
                .record_memory("user", MemoryAction::Tombstone, "", None, "src", 1)
                .is_err()
        );
        if i == 0 {
            ledger
                .record_memory("user", MemoryAction::Tombstone, "", Some(m1.id), "src", 1)
                .unwrap();
        }
    }
    let open = ledger.open_working_ledger("s1").unwrap();
    let tot_tok: usize = open.iter().map(|e| e.est_tokens).sum();
    assert!(tot_tok <= WORKING_LEDGER_TOKEN_CAP);
}

#[test]
fn prop_inv04_memory_epoch_cooldown_and_lockstep_10k() {
    let mut rng = Rng::new(0x0404);
    for _ in 0..10_000 {
        let t1 = rng.range(1_000, 100_000);
        let cd = rng.range(10, 600);
        let delta = rng.range(0, cd * 2);
        let t2 = t1 + delta;
        let s = MemoryEpochState::frozen(1, "h1".into(), "v1".into())
            .start_dream(t1, cd)
            .unwrap()
            .stage_next_snapshot("h2".into(), "v2".into())
            .unwrap()
            .commit_epoch_swap(2)
            .unwrap();
        let r2 = s.clone().start_dream(t2, cd);
        if delta < cd {
            assert!(matches!(r2, Err(EviternError::CooldownActive { .. })));
        } else {
            assert!(r2.is_ok());
        }
        assert!(s.clone().advance_epoch_lockstep(2).is_err());
        assert!(s.clone().advance_epoch_lockstep(1).is_err());
        let s3 = s.advance_epoch_lockstep(3).unwrap();
        assert_eq!(s3.active_epoch(), 3);
    }
}

#[test]
fn prop_inv05_sticky_key_collision_and_immutability_10k() {
    let mut rng = Rng::new(0x0505);
    let alpha = b"abcde:01234";
    for _ in 0..10_000 {
        let la = rng.range(1, 8) as usize;
        let lb = rng.range(1, 8) as usize;
        let a = rng.ascii_token(alpha, la);
        let b = rng.ascii_token(alpha, lb);
        let s1 = format!("{a}:{b}");
        let h1 = "c".to_owned();
        let s2 = a;
        let h2 = format!("{b}:c");
        let mut p1 = StickyKeyPool::new(s1, 1, h1, 4).unwrap();
        let p2 = StickyKeyPool::new(s2, 1, h2, 4).unwrap();
        assert_ne!(p1.prompt_cache_key(), p2.prompt_cache_key());
        let k0 = p1.prompt_cache_key().to_owned();
        for _ in 0..5 {
            p1.record_miss();
        }
        assert_eq!(p1.prompt_cache_key(), k0);
        assert!(p1.advance_epoch(1, "x".into()).is_err());
        p1.advance_epoch(2, "x".into()).unwrap();
        assert_ne!(p1.prompt_cache_key(), k0);
    }
}

#[test]
fn prop_inv06_gcd_detector_anti_harmonic_and_monotonic_10k() {
    let mut rng = Rng::new(0x0606);
    for _ in 0..10_000 {
        // 1. Identical samples NEVER lock (H-4)
        let x = rng.range(1, 16) * 256;
        let mut d_same = GcdDetector::new(1);
        for _ in 0..10 {
            d_same.observe(x);
        }
        assert_eq!(d_same.detected_page_size(), None);

        // 2. Sparse harmonic multiples >= 512 NEVER false-lock (INV-06)
        let step = *rng.pick(&[512u64, 1024, 2048]);
        let mut d_harm = GcdDetector::new(1);
        for k in 1..=6u64 {
            d_harm.observe(k * step);
        }
        assert_eq!(d_harm.detected_page_size(), None);

        // 3. True 64/128/256 page-size stream locks accurately and never regresses epoch
        let page = *rng.pick(&[64u64, 128, 256]);
        let base = rng.range(4, 20) * page;
        let mut d_true = GcdDetector::new(1);
        for k in 0..8u64 {
            d_true.observe(base + k * page);
        }
        assert_eq!(d_true.detected_page_size(), Some(page));
        assert!(d_true.reset_for_new_epoch(1).is_err());
        d_true.reset_for_new_epoch(2).unwrap();
        assert_eq!(d_true.detected_page_size(), None);
    }
}

#[test]
fn prop_inv07_kv_efficiency_and_throughput_bounds_10k() {
    let mut rng = Rng::new(0x0707);
    for _ in 0..10_000 {
        let n = rng.range(1, 8) as usize;
        let turns: Vec<TurnUsage> = (0..n)
            .map(|_| TurnUsage {
                prompt_tokens: rng.range(0, 1_000_000),
                cached_tokens: rng.range(0, 1_200_000), // intentionally allows > prompt_tokens
                output_tokens: rng.range(0, 50_000),
            })
            .collect();
        let m = compute_kv_metrics(&turns);
        assert!(
            m.raw_warm_kv_hit_ratio.is_finite() && (0.0..=1.0).contains(&m.raw_warm_kv_hit_ratio)
        );
        assert!(
            m.discrete_ceiling_ratio.is_finite() && (0.0..=1.0).contains(&m.discrete_ceiling_ratio)
        );
        assert!(m.kv_efficiency_ratio.is_finite() && (0.0..=1.0).contains(&m.kv_efficiency_ratio));

        let vis = rng.range(0, 2_000);
        let tp = compute_throughput(100.0, 5.0, vis, &[]);
        assert_eq!(tp.sustained_decode_tps.is_some(), vis >= 1_000);
    }
}

#[test]
fn prop_inv08_scrubber_six_secret_classes_and_no_identifier_corruption_10k() {
    let mut rng = Rng::new(0x0808);
    let sc = SecretScrubber::new().unwrap();
    let b64 = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-";
    let alpha = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let hex = b"0123456789abcdef";

    for _ in 0..10_000 {
        let kind = rng.range(0, 5);
        let secret = match kind {
            0 => format!(
                "eyJ{}.eyJ{}.{}",
                rng.ascii_token(b64, 20),
                rng.ascii_token(b64, 20),
                rng.ascii_token(b64, 24)
            ),
            1 => format!("Authorization: Basic {}", rng.ascii_token(b64, 28)),
            2 => format!(
                "https://u_{}:p_{}@db.internal/x",
                rng.ascii_token(alpha, 5),
                rng.ascii_token(b64, 14)
            ),
            3 => format!("hf_{}", rng.ascii_token(b64, 30)),
            4 => format!("sk-proj-{}", rng.ascii_token(b64, 24)),
            _ => format!(
                "-----BEGIN PGP PRIVATE KEY BLOCK-----\n{}\n-----END PGP PRIVATE KEY BLOCK-----",
                rng.ascii_token(b64, 32)
            ),
        };
        assert!(
            sc.contains_secret(&secret),
            "missed secret class {kind}: {secret}"
        );
        let scrubbed = sc.scrub(&secret);
        assert!(scrubbed.contains("[REDACTED_SECRET]"));

        // Benign identifiers and SHA-256 hashes MUST NOT be corrupted
        let clen = rng.range(32, 64) as usize;
        let camel = rng.ascii_token(alpha, clen);
        let sha = rng.ascii_token(hex, 64);
        let benign = format!("id={camel} sha={sha}");
        assert!(
            !sc.contains_secret(&benign),
            "false positive on benign: {benign}"
        );
    }
}

#[test]
fn prop_inv09_optchat_bounds_shift_safety_and_pruning_10k() {
    let mut rng = Rng::new(0x0909);
    for _ in 0..10_000 {
        let a = rng.range(10, 100_000) as usize;
        let b = rng.range(10, 100_000) as usize;
        let eng = OptChatEngine::new(200_000, 0.6).with_sawtooth_bounds(a, b);
        assert!(eng.low_water_bytes <= eng.high_water_bytes);

        let lvl = rng.range(0, 200) as u32;
        let idx = rng.range(0, 100);
        let node = TreeNode {
            level: lvl,
            index: idx,
            text: "x".into(),
            byte_len: 1,
        };
        let _ = (node.span_len(), node.span_start(), node.span_last());
    }

    // Boundary index 0 + multi-session SQLite offset pruning (H-2 & INV-09)
    let mut eng = OptChatEngine::new(10_000, 0.6);
    let mut tr = Vec::new();
    for i in 0..6u64 {
        let body = format!("msg-{i}");
        eng.push_message(i, "user", &body);
        tr.push(TranscriptEntry {
            id: 500 + i as i64,
            session_id: "s2".into(),
            kind: TranscriptKind::User,
            body,
            byte_len: 5,
            created_at: "t".into(),
        });
    }
    eng.start_async_compaction(0).unwrap();
    eng.finish_background_summary("s0".into()).unwrap();
    assert!(eng.swap_at_turn_boundary().unwrap());
    assert_eq!(eng.view.len(), 5, "index 0 must be pruned cleanly");
    assert!(
        matches!(eng.zoom(0, 1, &tr), evitern_core::ZoomResult::RawMessage { ref body, .. } if body == "msg-0")
    );
}

#[test]
fn prop_inv10_mcp_namespacing_schema_and_catalog_10k() {
    let mut rng = Rng::new(0x1010);
    let mut reg = McpRegistry::new(200_000).unwrap();
    reg.register_tool_mid_window(McpToolDef {
        server: "s1".into(), name: "search".into(), description: "search one".into(),
        input_schema: serde_json::json!({"type":"object","required":["q"],"properties":{"q":{"type":"string"},"n":{"type":"integer"}}}),
        ts_signature: "search(): void".into(), est_schema_tokens: 100,
    });
    reg.register_tool_mid_window(McpToolDef {
        server: "s2".into(), name: "search".into(), description: "search two".into(),
        input_schema: serde_json::json!({"type":"object","required":["q"],"properties":{"q":{"type":"string"}}}),
        ts_signature: "search(): void".into(), est_schema_tokens: 100,
    });

    for _ in 0..10_000 {
        // Ambiguous unqualified name MUST fail closed; qualified succeeds with valid args only
        assert!(
            reg.validate_invoke("search", &serde_json::json!({"q": "hi"}))
                .is_err()
        );
        assert!(
            reg.validate_invoke("s1:search", &serde_json::json!({}))
                .is_err()
        );
        assert!(
            reg.validate_invoke("s1:search", &serde_json::json!({"q": 123}))
                .is_err()
        );
        let n = rng.range(1, 100);
        assert!(
            reg.validate_invoke("s1:search", &serde_json::json!({"q": "ok", "n": n}))
                .is_ok()
        );
        assert!(reg.unfreeze_at_epoch(1).is_err());
    }

    for i in 0..120 {
        reg.upsert_skill_mid_window(SkillEntry {
            name: format!("skill_{i:03}"),
            description: "d".repeat(120),
            uses_last_30d: i as f64,
            age_days: 1.0,
        });
    }
    let cat = reg.render_skill_catalog();
    assert!(
        cat.len() <= SKILL_CATALOG_BYTE_CAP
            && cat.contains("skill_119")
            && cat.contains("additional skills truncated")
    );
}

#[test]
fn prop_inv11_ste80_mid_window_freeze_10k() {
    let mut rng = Rng::new(0x1111);
    let mut st = OutputStyleEpochState::new(1, OutputStyle::Default);
    let base = PromptEnvelope {
        session_id: "s".into(),
        epoch_id: 1,
        tools_json: "[]".into(),
        system_prompt: st.frozen_system_prompt(),
        frozen_memory_view: "<m/>".into(),
        sealed_optchat_blocks: vec![PrefixBlock {
            label: "b0".into(),
            content: "hi".into(),
        }],
        raw_followup: vec![],
    };
    let h0 = base.prefix_sha256();
    for _ in 0..10_000 {
        if rng.next_u64().is_multiple_of(2) {
            let _ = st.toggle_mid_window();
        } else {
            let _ = st.set_mid_window(if rng.next_u64().is_multiple_of(2) {
                OutputStyle::Ste80
            } else {
                OutputStyle::Default
            });
        }
        let env = PromptEnvelope {
            system_prompt: st.frozen_system_prompt(),
            raw_followup: st
                .drain_trailing_notices()
                .into_iter()
                .map(|c| PrefixBlock {
                    label: "n".into(),
                    content: c,
                })
                .collect(),
            ..base.clone()
        };
        assert_eq!(env.prefix_sha256(), h0);
    }
}

#[test]
fn prop_inv12_protocol_guard_retry_bump_and_c1_ansi_strip_10k() {
    let mut rng = Rng::new(0x1212);
    let mut role = RoleBinding::new("p".into(), "m".into(), None);
    role.forbids_sampling_params = true;
    role.always_on_adaptive_thinking = true;
    role.omits_effort_defaults_max = true;

    for _ in 0..10_000 {
        let req = rng.range(1, 100_000) as usize;
        role.max_output_tokens = Some(rng.range(1_000, 64_000) as usize);
        let g = ProviderProtocolGuard::build(&role, Some(0.7), Some(0.9), req, true).unwrap();
        assert!(g.temperature.is_none() && g.top_p.is_none() && g.reasoning_effort.is_some());
        assert!(
            g.max_completion_tokens >= req,
            "retry_bump shrunk max_tokens from {req} to {}",
            g.max_completion_tokens
        );

        let fuzz = format!(
            "ok\x1b[31mA\x1b[0m\x1bcB\u{9b}2JC\x1b]0;title\x07D\u{9d}0;t\u{9c}E{}",
            rng.range(0, 999)
        );
        let clean = sanitize_terminal_text(&fuzz);
        assert!(
            !clean.contains('\x1b') && !clean.chars().any(|c| ('\u{80}'..='\u{9f}').contains(&c))
        );
    }
}

#[test]
fn prop_inv13_tier4_disjointness_and_concurrency_cap_10k() {
    let mut rng = Rng::new(0x1313);
    let dirs = ["src", "crates/a", "crates/b", "lib/core"];
    let files = ["x.rs", "y.rs", "z.rs"];

    for _ in 0..10_000 {
        let d = *rng.pick(&dirs);
        let f = *rng.pick(&files);
        let mk = |id: &str, p: String| SubagentRequest {
            id: id.into(),
            role: SubagentRole::Builder,
            depth: 1,
            goal: "g".into(),
            write_paths: vec![p],
            budget_tokens: 1_000,
            budget_usd: 1,
        };
        // Aliased / case-variant / parent-child overlaps MUST be rejected
        let a = mk("w1", format!("{d}\\{}", f.to_uppercase()));
        let b = mk("w2", format!("{d}//{f}"));
        assert!(validate_subagent_batch(&[a, b], 1, 4).is_err());

        let parent = mk("w1", d.to_owned());
        let child = mk("w2", format!("{d}/{f}"));
        assert!(validate_subagent_batch(&[parent, child], 1, 4).is_err());

        // Concurrency cap MUST be enforced
        let d1 = mk("w1", "dir1/a.rs".into());
        let d2 = mk("w2", "dir2/b.rs".into());
        assert!(validate_subagent_batch(&[d1.clone(), d2.clone()], 1, 1).is_err());
        assert!(validate_subagent_batch(&[d1, d2], 1, 2).is_ok());
    }

    // INV-20 Config URL / token-limit validation
    let mut cfg = Config::default();
    cfg.providers.insert(
        "bad".into(),
        ProviderConfig {
            base_url: "ftp://evil".into(),
            ..ProviderConfig::default()
        },
    );
    assert!(cfg.validate_structure().is_err());
}

#[test]
fn prop_inv21_incremental_prefix_hasher_equivalence_and_guard_5k() {
    use evitern_core::PrefixInvarianceGuard;
    let mut rng = Rng::new(0x2121);
    let alpha = b"abcdefghijklmnopqrstuvwxyz0123456789_-:/{}[] ";
    for case in 0..5_000u64 {
        let t_len = rng.range(2, 48) as usize;
        let s_len = rng.range(4, 64) as usize;
        let m_len = rng.range(0, 48) as usize;
        let mut env = PromptEnvelope {
            session_id: format!("s-{case}"),
            epoch_id: 1,
            tools_json: rng.ascii_token(alpha, t_len),
            system_prompt: rng.ascii_token(alpha, s_len),
            frozen_memory_view: rng.ascii_token(alpha, m_len),
            sealed_optchat_blocks: Vec::new(),
            raw_followup: Vec::new(),
        };
        let mut inc = env.incremental_hasher();
        let mut guard = PrefixInvarianceGuard::new(env.epoch_id, env.epoch_header_sha256());
        assert_eq!(inc.digest_hex(), env.prefix_sha256());
        assert_eq!(inc.header_sha256(), env.epoch_header_sha256());
        assert!(guard.verify(&env).is_ok());

        let n_blocks = rng.range(1, 6);
        for b in 0..n_blocks {
            let c_len = rng.range(1, 64) as usize;
            let blk = PrefixBlock {
                label: format!("b{b}"),
                content: rng.ascii_token(alpha, c_len),
            };
            env.sealed_optchat_blocks.push(blk.clone());
            inc.push_sealed(&blk);
            assert_eq!(inc.digest_hex(), env.prefix_sha256());
            assert!(guard.verify(&env).is_ok());
        }

        // Mid-window raw_followup MUST NOT alter prefix_sha256 or break guard
        let h_before = env.prefix_sha256();
        env.raw_followup.push(PrefixBlock {
            label: "notice".into(),
            content: rng.ascii_token(alpha, 24),
        });
        assert_eq!(env.prefix_sha256(), h_before);
        assert_eq!(inc.digest_hex(), h_before);
        assert!(guard.verify(&env).is_ok());

        // Mid-epoch header mutation MUST be rejected by PrefixInvarianceGuard
        let mut mutated = env.clone();
        mutated.system_prompt.push('X');
        assert!(guard.verify(&mutated).is_err());

        // Mid-epoch sealed-block truncation MUST be rejected by PrefixInvarianceGuard
        let mut truncated = env.clone();
        truncated.sealed_optchat_blocks.pop();
        assert!(guard.verify(&truncated).is_err());
    }
}

#[test]
fn prop_inv22_compressed_cas_roundtrip_integrity_and_bomb_safety_5k() {
    use evitern_core::ledger::{compress_blob, decompress_blob};
    let mut rng = Rng::new(0x2222);
    for case in 0..5_000u64 {
        let len = rng.range(0, 1024) as usize;
        let data: Vec<u8> = if case % 3 == 0 {
            // Highly repetitive (RLE/LZ77 friendly)
            let pat = (rng.next_u64() & 0xff) as u8;
            vec![pat; len]
        } else if case % 3 == 1 {
            // Repeating 8-byte pattern
            let pat = rng.next_u64().to_le_bytes();
            (0..len).map(|i| pat[i % 8]).collect()
        } else {
            // High-entropy random bytes
            (0..len).map(|_| (rng.next_u64() & 0xff) as u8).collect()
        };
        let comp = compress_blob(&data);
        let decomp = decompress_blob(&comp).unwrap();
        assert_eq!(decomp, data, "lossless roundtrip failed on case {case}");
    }

    // Bomb safety: AZ1\0 header claiming 128 MiB (> 64 MiB cap) MUST be rejected
    let mut bomb = Vec::new();
    bomb.extend_from_slice(b"AZ1\0");
    bomb.extend_from_slice(&(128u32 * 1024 * 1024).to_le_bytes());
    bomb.extend_from_slice(&[0u8; 16]);
    assert!(
        decompress_blob(&bomb).is_err(),
        "decompression bomb accepted!"
    );

    // Truncated AZ1\0 header MUST be rejected
    assert!(decompress_blob(b"AZ1\0\x01").is_err());
}

#[test]
fn prop_inv23_swar_scrubber_utf8_and_64hex_safety_5k() {
    let mut rng = Rng::new(0x2323);
    let scrubber = SecretScrubber::new().unwrap();
    let hex_alpha = b"0123456789abcdef";
    let utf8_chunks = ["héllo ", "世界 ", "🦀rust ", "café ", "αβγδ "];

    for _ in 0..5_000 {
        let h64 = rng.ascii_token(hex_alpha, 64);
        let prefix = *rng.pick(&utf8_chunks);
        let suffix = *rng.pick(&utf8_chunks);
        let clean = format!("{prefix}sha256={h64} {suffix}normal_ident_123");
        // Clean UTF-8 + 64-hex hash MUST NOT allocate or corrupt
        let cow = scrubber.scrub_cow(&clean);
        assert!(
            matches!(cow, std::borrow::Cow::Borrowed(_)),
            "clean input with 64-hex hash falsely scrubbed: {clean}"
        );

        // Secret surrounded by multi-byte UTF-8 MUST be redacted cleanly without UTF-8 panic
        let secret_val = format!(
            "sk-{}",
            rng.ascii_token(b"abcdefghijklmnopqrstuvwxyz0123456789", 24)
        );
        let dirty = format!("{prefix}{secret_val}{suffix}");
        let scrubbed = scrubber.scrub(&dirty);
        assert!(
            !scrubbed.contains(&secret_val),
            "secret leaked in UTF-8 context"
        );
        assert!(scrubbed.contains("[REDACTED_SECRET]"));
    }
}

#[test]
fn prop_inv25_arena_optchat_utf8_and_span_bounds_5k() {
    let mut rng = Rng::new(0x2525);
    let utf8_words = ["hello", "世界", "🦀", "café", "line\nbreak", "αβγ"];
    for _ in 0..500 {
        let mut eng = OptChatEngine::new(128_000, 0.65).with_sawtooth_bounds(256, 512);
        let n = rng.range(1, 32);
        for i in 0..n {
            let mut body = String::new();
            for _ in 0..rng.range(1, 40) {
                body.push_str(rng.pick(&utf8_words));
                body.push(' ');
            }
            eng.push_message(i, "user", &body);
            // Every view entry must resolve to a valid UTF-8 &str in the arena
            for e in &eng.view {
                assert!(
                    eng.view_node_str(e.level, e.index).is_some(),
                    "dangling arena view entry ({}, {})",
                    e.level,
                    e.index
                );
            }
        }
        eng.maybe_sawtooth_merge();
        for e in &eng.view {
            assert!(eng.view_node_str(e.level, e.index).is_some());
        }
    }
}

#[test]
fn prop_inv27_break_even_compaction_monotonicity_10k() {
    use evitern_core::should_compact_for_cost;
    let mut rng = Rng::new(0x2727);
    for _ in 0..10_000 {
        let prompt = rng.range(1_000, 200_000);
        let cached = rng.range(0, prompt);
        let rem = rng.range(2, 20);
        let in_m = (rng.range(10, 500) as f64) / 100.0;
        let c_m = in_m * ((rng.range(5, 50) as f64) / 100.0);
        let ratio = (rng.range(10, 90) as f64) / 100.0;

        // Monotonicity in remaining turns: if compaction is profitable at `rem`, it MUST remain profitable at `rem + 1`
        if should_compact_for_cost(prompt, cached, rem, in_m, c_m, ratio) {
            assert!(
                should_compact_for_cost(prompt, cached, rem + 1, in_m, c_m, ratio),
                "break-even non-monotonic in remaining turns: prompt={prompt} cached={cached} rem={rem}"
            );
        }
        // Zero/1 remaining turns MUST never recommend compaction
        assert!(!should_compact_for_cost(
            prompt, cached, 0, in_m, c_m, ratio
        ));
        assert!(!should_compact_for_cost(
            prompt, cached, 1, in_m, c_m, ratio
        ));
    }
}

#[test]
fn prop_inv28_epoch_coordinator_lockstep() {
    use evitern_core::EpochCoordinator;
    let mut mcp = McpRegistry::new(128_000).unwrap();
    let mut style = OutputStyleEpochState::new(1, OutputStyle::Default);
    let mut pool = StickyKeyPool::new("s1".into(), 1, "h1".into(), 2).unwrap();
    let mut gcd = GcdDetector::new(1);
    let mem = MemoryEpochState::frozen(1, "h1".into(), "<m/>".into());

    let next_mem = EpochCoordinator::advance_all(
        2,
        &mut mcp,
        &mut style,
        &mut pool,
        &mut gcd,
        mem,
        "h2".into(),
    )
    .unwrap();
    assert_eq!(mcp.epoch_id(), 2);
    assert_eq!(style.epoch_id(), 2);
    assert_eq!(pool.epoch_id(), 2);
    assert_eq!(gcd.epoch_id(), 2);
    assert_eq!(
        next_mem.active_epoch(),
        2,
        "INV-04/INV-28 violated: EpochCoordinator left MemoryEpochState at epoch {} instead of 2",
        next_mem.active_epoch()
    );
}

#[test]
fn prop_inv31_known_blobs_dedup_and_lz77_512_roundtrip_10k() {
    use evitern_core::ledger::{compress_blob, decompress_blob};
    let mut rng = Rng::new(0x3131);
    let mut ledger = DurableStepLedger::open_in_memory().unwrap();

    // 10k seeded round-trip cases exercising the 512-slot LZ77 hash table + skip acceleration
    for case in 0..10_000u64 {
        let len = rng.range(0, 1536) as usize;
        let data: Vec<u8> = match case % 4 {
            0 => {
                let pat = (rng.next_u64() & 0xff) as u8;
                vec![pat; len]
            }
            1 => {
                let pat = rng.next_u64().to_le_bytes();
                (0..len).map(|i| pat[i % 8]).collect()
            }
            2 => {
                // Semi-repetitive code-like text
                let chunk = b"fn main() { let x = 42; println!(\"{}\", x); }\n";
                (0..len).map(|i| chunk[i % chunk.len()]).collect()
            }
            _ => (0..len).map(|_| (rng.next_u64() & 0xff) as u8).collect(),
        };
        let comp = compress_blob(&data);
        let decomp = decompress_blob(&comp).unwrap();
        assert_eq!(decomp, data, "INV-31 roundtrip failed on case {case}");

        // Exercise known_blobs dedup cache + BLAKE3 integrity on every 100th case
        if case % 100 == 0 {
            let mut w = BTreeMap::new();
            let path = format!("src/f_{case}.bin");
            w.insert(path.clone(), data.clone());
            let patch = LayerFsPatch {
                session_id: "s_inv31".into(),
                worker_id: "w1".into(),
                write_paths: vec!["src".into()],
                read_set: BTreeSet::new(),
                writes: w,
                conflict_policy: ConflictPolicy::Refuse,
            };
            let _head1 = ledger
                .commit_layerfs_patch(&patch, &BTreeMap::new())
                .unwrap();
            let (hash1, read1) = ledger.read_cas_file(&path).unwrap().unwrap();
            assert_eq!(read1, data, "INV-31 CAS read1 mismatch on case {case}");

            // Commit identical blob at a second path to hit `known_blobs` dedup fast-path
            let mut w2 = BTreeMap::new();
            let path2 = format!("src/f_{case}_dup.bin");
            w2.insert(path2.clone(), data.clone());
            let patch2 = LayerFsPatch {
                session_id: "s_inv31".into(),
                worker_id: "w1".into(),
                write_paths: vec!["src".into()],
                read_set: BTreeSet::new(),
                writes: w2,
                conflict_policy: ConflictPolicy::Refuse,
            };
            let _head2 = ledger
                .commit_layerfs_patch(&patch2, &BTreeMap::new())
                .unwrap();
            let (hash2, read2) = ledger.read_cas_file(&path2).unwrap().unwrap();
            assert_eq!(hash1, hash2, "INV-31 dedup BLAKE3 hash mismatch");
            assert_eq!(
                read2, data,
                "INV-31 dedup CAS read2 mismatch on case {case}"
            );
        }
    }

    // Bomb & corruption safety
    let mut bomb = Vec::new();
    bomb.extend_from_slice(b"AZ1\0");
    bomb.extend_from_slice(&(128u32 * 1024 * 1024).to_le_bytes());
    bomb.extend_from_slice(&[0u8; 16]);
    assert!(decompress_blob(&bomb).is_err());
    assert!(decompress_blob(b"AZ1\0\x05\x00\x00\x00\xff\xff").is_err());
}

#[test]
fn prop_inv33_tool_search_refs_exact_parity_2k() {
    let mut rng = Rng::new(0x3333);
    let mut reg = McpRegistry::new(128_000).unwrap();
    let words = [
        "git", "diff", "search", "grep", "file", "read", "write", "sql", "cache", "kv", "build",
        "test", "lint", "fmt", "net", "http",
    ];
    for i in 0..128usize {
        let w1 = *rng.pick(&words);
        let w2 = *rng.pick(&words);
        let w3 = *rng.pick(&words);
        reg.register_tool_mid_window(McpToolDef {
            name: format!("{w1}_{w2}_{i:03}"),
            server: format!("srv_{}", i % 5),
            description: format!("Run {w1} and {w2} with {w3} support"),
            input_schema: "{}".into(),
            ts_signature: "() => void".into(),
            est_schema_tokens: 16,
        });
    }

    for _ in 0..2_000 {
        let q = format!("{} {}", rng.pick(&words), rng.pick(&words));
        let limit = rng.range(1, 32) as usize;
        let owned = reg.tool_search(&q, limit);
        let refs = reg.tool_search_refs(&q, limit);
        assert_eq!(
            owned.len(),
            refs.len(),
            "INV-33 length mismatch for q={q:?}"
        );
        for (hit, (t_ref, s_ref)) in owned.iter().zip(refs.iter()) {
            assert_eq!(hit.name, t_ref.name, "INV-33 name order mismatch");
            assert_eq!(hit.server, t_ref.server, "INV-33 server order mismatch");
            assert_eq!(
                hit.score.to_bits(),
                s_ref.to_bits(),
                "INV-33 score bit mismatch"
            );
        }
    }
}

#[test]
fn prop_inv34_optchat_incremental_view_bytes_exact_parity_5k() {
    let mut rng = Rng::new(0x3434);
    let words = [
        "alpha",
        "beta",
        "gamma",
        "世界",
        "🦀",
        "line\nbreak",
        "delta",
    ];
    for _ in 0..500 {
        let low = rng.range(64, 512) as usize;
        let high = low + rng.range(64, 512) as usize;
        let mut eng = OptChatEngine::new(128_000, 0.65).with_sawtooth_bounds(low, high);
        let steps = rng.range(1, 40);
        for step in 0..steps {
            let mut body = String::new();
            for _ in 0..rng.range(1, 30) {
                body.push_str(rng.pick(&words));
                body.push(' ');
            }
            eng.push_message(step, "user", &body);
            let recomputed: usize = eng
                .view
                .iter()
                .filter_map(|e| eng.view_node_str(e.level, e.index).map(|s| s.len() + 16))
                .sum();
            assert_eq!(
                eng.view_bytes(),
                recomputed,
                "INV-34 view_bytes drift after push_message"
            );

            if step % 3 == 0 {
                eng.maybe_sawtooth_merge();
                let recomputed_m: usize = eng
                    .view
                    .iter()
                    .filter_map(|e| eng.view_node_str(e.level, e.index).map(|s| s.len() + 16))
                    .sum();
                assert_eq!(
                    eng.view_bytes(),
                    recomputed_m,
                    "INV-34 view_bytes drift after maybe_sawtooth_merge"
                );
            }
            if step % 7 == 0 {
                let _ = eng.swap_at_turn_boundary();
                let recomputed_s: usize = eng
                    .view
                    .iter()
                    .filter_map(|e| eng.view_node_str(e.level, e.index).map(|s| s.len() + 16))
                    .sum();
                assert_eq!(
                    eng.view_bytes(),
                    recomputed_s,
                    "INV-34 view_bytes drift after swap_at_turn_boundary"
                );
            }
        }
    }
}

#[test]
fn prop_inv30_differential_delta_gcd_constant_offset_and_anti_harmonic_5k() {
    use evitern_core::GcdState;

    // Concrete live provider constant-offset stream (+116 offset, page=128)
    let mut det = GcdDetector::new(1);
    for &tok in &[244u64, 372, 1140, 3828] {
        det.observe(tok);
    }
    assert_eq!(
        det.state(),
        GcdState::Locked {
            page_size: 128,
            epoch_id: 1
        },
        "INV-30 failed to lock 128 on [244, 372, 1140, 3828]"
    );

    // 5,000 randomized constant-offset streams (offset in 1..127, step multiples of 128)
    let mut rng = Rng::new(0x3030);
    for case in 0..5_000u64 {
        let offset = rng.range(1, 127);
        let mut d = GcdDetector::new(1);
        // Ensure at least two odd-multiple steps so true GCD of deltas is 128 (not 256)
        let mut cur = offset + 128;
        let steps = [1u64, 2, 3, 5, 7, 11];
        for s in steps {
            d.observe(cur);
            cur += s * 128;
        }
        assert_eq!(
            d.state(),
            GcdState::Locked {
                page_size: 128,
                epoch_id: 1
            },
            "INV-30 failed on case {case} offset={offset}"
        );

        // Harmonic anti-lock: 512/1024-step streams MUST NOT lock > 256
        let mut dh = GcdDetector::new(1);
        for k in 1..=6u64 {
            dh.observe(offset + k * 512);
        }
        if let GcdState::Locked { page_size, .. } = dh.state() {
            assert!(
                page_size <= 256,
                "INV-30 false-locked harmonic page_size={page_size} on case {case}"
            );
        }
    }
}

#[test]
fn prop_inv33_streaming_canonical_json_determinism_2k() {
    use evitern_core::kv_cache::canonical_json_string;
    let mut rng = Rng::new(0x3334);
    let keys = ["z_key", "a_key", "m_key", "b_key", "k_esc\"\\"];
    for _ in 0..2_000 {
        let mut m1 = serde_json::Map::new();
        let mut m2 = serde_json::Map::new();
        let mut idxs = [0usize, 1, 2, 3, 4];
        // Build m1 in forward order, m2 in shuffled order
        let vals: Vec<serde_json::Value> = (0..5)
            .map(|i| match i % 3 {
                0 => serde_json::Value::from(rng.range(0, 10_000)),
                1 => serde_json::Value::from(format!("v_{}_\"\\n", rng.next_u64() & 0xff)),
                _ => serde_json::json!({
                    "b": rng.range(0, 99),
                    "a": [true, false, null, rng.range(0, 99)]
                }),
            })
            .collect();
        for i in 0..5 {
            m1.insert(keys[i].to_owned(), vals[i].clone());
        }
        // Fisher-Yates shuffle idxs
        for i in (1..5).rev() {
            let j = (rng.next_u64() as usize) % (i + 1);
            idxs.swap(i, j);
        }
        for i in idxs {
            m2.insert(keys[i].to_owned(), vals[i].clone());
        }
        let s1 = canonical_json_string(&serde_json::Value::Object(m1)).unwrap();
        let s2 = canonical_json_string(&serde_json::Value::Object(m2)).unwrap();
        assert_eq!(
            s1, s2,
            "INV-33 streaming canonical_json_string non-deterministic"
        );
        // Verify output is valid JSON that round-trips identically
        let parsed: serde_json::Value = serde_json::from_str(&s1).unwrap();
        let s3 = canonical_json_string(&parsed).unwrap();
        assert_eq!(s1, s3, "INV-33 canonical_json_string not idempotent");
    }
}

#[test]
fn prop_inv35_fused_swar_scrubber_20k() {
    let scrubber = SecretScrubber::new().unwrap();
    let mut rng = Rng::new(0x3535);
    let hex_chars = b"0123456789abcdef";
    let b64_chars = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-";
    let utf8_prefixes = ["", "日本語:", "🚀 ", "café ", "αβγ=", "—"];
    let camel_ids = [
        "IncrementalPrefixHasher",
        "DurableStepLedgerCache",
        "OptChatSawtoothEngine",
        "ProviderProtocolGuard",
        "ReadBeforeWriteViolation",
    ];

    for case in 0..20_000u64 {
        let pfx = *rng.pick(&utf8_prefixes);
        let hex64 = rng.ascii_token(hex_chars, 64);
        let camel = *rng.pick(&camel_ids);

        match case % 7 {
            0 => {
                // 64-hex hash + CamelCase identifier + UTF-8: MUST NOT be falsely redacted
                let s = format!("{pfx}commit={hex64} type={camel} ok");
                let out = scrubber.scrub_cow(&s);
                assert_eq!(
                    out.as_ref(),
                    s,
                    "INV-35 false-positive on 64-hex/CamelCase case {case}: {s:?} -> {out:?}"
                );
            }
            1 => {
                // JWT MUST be redacted, while adjacent 64-hex hash is preserved
                let h = rng.ascii_token(b64_chars, 16);
                let p = rng.ascii_token(b64_chars, 24);
                let sig = rng.ascii_token(b64_chars, 24);
                let jwt = format!("eyJ{h}.eyJ{p}.{sig}");
                let s = format!("{pfx}jwt={jwt} hash={hex64}");
                let out = scrubber.scrub_cow(&s);
                assert!(!out.contains(&jwt), "INV-35 leaked JWT on case {case}");
                assert!(
                    out.contains(&hex64),
                    "INV-35 corrupted 64-hex hash next to JWT on case {case}"
                );
            }
            2 => {
                // Basic auth MUST be redacted
                let tok = rng.ascii_token(b64_chars, 28);
                let s = format!("{pfx}Authorization: Basic {tok} ref={camel}");
                let out = scrubber.scrub_cow(&s);
                assert!(
                    !out.contains(&tok),
                    "INV-35 leaked Basic auth on case {case}"
                );
                assert!(
                    out.contains(camel),
                    "INV-35 corrupted CamelCase next to Basic auth on case {case}"
                );
            }
            3 => {
                // URL credentials MUST be redacted
                let pass = rng.ascii_token(b64_chars, 18);
                let s = format!("{pfx}https://alice:{pass}@db.example.com/v1?h={hex64}");
                let out = scrubber.scrub_cow(&s);
                assert!(
                    !out.contains(&pass),
                    "INV-35 leaked URL creds on case {case}"
                );
            }
            4 => {
                // PGP private key block MUST be redacted
                let body = rng.ascii_token(b64_chars, 32);
                let s = format!(
                    "{pfx}-----BEGIN PGP PRIVATE KEY BLOCK-----\n{body}\n-----END PGP PRIVATE KEY BLOCK-----"
                );
                let out = scrubber.scrub_cow(&s);
                assert!(!out.contains(&body), "INV-35 leaked PGP key on case {case}");
            }
            5 => {
                // OpenAI / GitHub provider token MUST be redacted
                let tok = if case.is_multiple_of(2) {
                    format!("sk-{}", rng.ascii_token(b64_chars, 36))
                } else {
                    format!("ghp_{}", rng.ascii_token(b64_chars, 36))
                };
                let s = format!("{pfx}{camel} {tok} {hex64}");
                let out = scrubber.scrub_cow(&s);
                assert!(
                    !out.contains(&tok),
                    "INV-35 leaked provider token on case {case}"
                );
                assert!(
                    out.contains(&hex64),
                    "INV-35 corrupted 64-hex hash on case {case}"
                );
            }
            _ => {
                // Idempotence: scrub(scrub(s)) == scrub(s)
                let tok = format!("sk-{}", rng.ascii_token(b64_chars, 32));
                let s = format!("{pfx}Bearer {tok} {camel} {hex64}");
                let once = scrubber.scrub_cow(&s);
                let twice = scrubber.scrub_cow(&once);
                assert_eq!(
                    once.as_ref(),
                    twice.as_ref(),
                    "INV-35 scrubber not idempotent on case {case}"
                );
            }
        }
    }
}

#[test]
fn prop_inv36_cas_head_cache_rollback_and_idempotent_rewrite_2k() {
    let mut rng = Rng::new(0x3636);
    let mut ledger = DurableStepLedger::open_in_memory().unwrap();
    let files = ["src/a.rs", "src/b.rs", "src/c.rs", "src/d.rs"];
    let mut expected: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    // Seed initial files
    let mut init_writes = BTreeMap::new();
    for f in files {
        let data = format!("init_{f}").into_bytes();
        init_writes.insert(f.to_owned(), data.clone());
        expected.insert(f.to_owned(), data);
    }
    let init_patch = LayerFsPatch {
        session_id: "s36".into(),
        worker_id: "w0".into(),
        write_paths: vec!["src".into()],
        read_set: BTreeSet::new(),
        writes: init_writes,
        conflict_policy: ConflictPolicy::Refuse,
    };
    ledger
        .commit_layerfs_patch(&init_patch, &BTreeMap::new())
        .unwrap();

    for step in 0..2_000u64 {
        let path = (*rng.pick(&files)).to_owned();
        let cur_bytes = expected.get(&path).unwrap().clone();
        let same_content = step.is_multiple_of(3);
        let new_bytes = if same_content {
            cur_bytes.clone()
        } else {
            format!("v_{step}_{}", rng.next_u64() & 0xffff).into_bytes()
        };

        match step % 5 {
            0 => {
                // Missing read_set MUST fail with ReadBeforeWrite even for identical-hash rewrite!
                let mut w = BTreeMap::new();
                w.insert(path.clone(), new_bytes);
                let p = LayerFsPatch {
                    session_id: "s36".into(),
                    worker_id: "w1".into(),
                    write_paths: vec!["src".into()],
                    read_set: BTreeSet::new(),
                    writes: w,
                    conflict_policy: ConflictPolicy::Refuse,
                };
                let res = ledger.commit_layerfs_patch(&p, &BTreeMap::new());
                assert!(
                    matches!(res, Err(EviternError::LayerFsConflict { .. })),
                    "INV-36 ReadBeforeWrite bypassed on step {step} (same_content={same_content}): {res:?}"
                );
            }
            1 => {
                // Stale expected_heads MUST fail with ConflictPolicy::Refuse and NOT poison cas_head_cache
                let mut rs = BTreeSet::new();
                rs.insert(path.clone());
                let mut w = BTreeMap::new();
                w.insert(path.clone(), new_bytes);
                let mut stale = BTreeMap::new();
                stale.insert(path.clone(), Some("0".repeat(64)));
                let p = LayerFsPatch {
                    session_id: "s36".into(),
                    worker_id: "w1".into(),
                    write_paths: vec!["src".into()],
                    read_set: rs,
                    writes: w,
                    conflict_policy: ConflictPolicy::Refuse,
                };
                let res = ledger.commit_layerfs_patch(&p, &stale);
                assert!(
                    matches!(res, Err(EviternError::LayerFsConflict { .. })),
                    "INV-36 ConflictPolicy::Refuse bypassed on step {step}: {res:?}"
                );
            }
            2 => {
                // Disallowed write_paths MUST fail and rollback cleanly
                let mut rs = BTreeSet::new();
                rs.insert(path.clone());
                let mut w = BTreeMap::new();
                w.insert(path.clone(), new_bytes);
                let p = LayerFsPatch {
                    session_id: "s36".into(),
                    worker_id: "w1".into(),
                    write_paths: vec!["other".into()],
                    read_set: rs,
                    writes: w,
                    conflict_policy: ConflictPolicy::Refuse,
                };
                assert!(ledger.commit_layerfs_patch(&p, &BTreeMap::new()).is_err());
            }
            _ => {
                // Valid commit (both identical-hash rewrite and new-content write)
                let mut rs = BTreeSet::new();
                rs.insert(path.clone());
                let mut w = BTreeMap::new();
                w.insert(path.clone(), new_bytes.clone());
                let p = LayerFsPatch {
                    session_id: "s36".into(),
                    worker_id: "w1".into(),
                    write_paths: vec!["src".into()],
                    read_set: rs,
                    writes: w,
                    conflict_policy: ConflictPolicy::Refuse,
                };
                ledger.commit_layerfs_patch(&p, &BTreeMap::new()).unwrap();
                expected.insert(path.clone(), new_bytes);
            }
        }

        // Periodically verify SQLite CAS matches expected model byte-for-byte
        if step % 25 == 0 {
            for (k, v) in &expected {
                let (_hash, got) = ledger.read_cas_file(k).unwrap().unwrap();
                assert_eq!(
                    &got, v,
                    "INV-36 cas_head_cache/SQLite drift on {k} at step {step}"
                );
            }
        }
    }
}

#[test]
fn prop_inv38_flat_tree_optchat_and_tool_search_refs_into_2k() {
    let mut rng = Rng::new(0x3838);

    // 1. Flat-tree OptChatEngine + O(N) sawtooth merge exactness across 200+ msgs
    for trial in 0..200u64 {
        let low = rng.range(120, 400) as usize;
        let high = low + rng.range(100, 400) as usize;
        let mut eng = OptChatEngine::new(128_000, 0.65).with_sawtooth_bounds(low, high);
        let msg_count = rng.range(40, 220) as usize;
        for i in 0..msg_count {
            let body = format!("trial={trial} msg={i} payload={}", rng.next_u64());
            eng.push_message(i as u64, "user", &body);
            if i % 5 == 0 {
                eng.maybe_sawtooth_merge();
            }
            if i % 19 == 0 {
                let _ = eng.swap_at_turn_boundary();
            }
        }
        // Verify every flat-tree view entry resolves and exact view_bytes() matches
        let mut recomputed = 0usize;
        for entry in &eng.view {
            let opt = eng.view_node_str(entry.level, entry.index);
            assert!(opt.is_some(), "INV-38 missing flat-tree node");
            if let Some(s) = opt {
                recomputed += s.len() + 16;
            }
        }
        assert_eq!(
            eng.view_bytes(),
            recomputed,
            "INV-38 flat-tree view_bytes mismatch on trial {trial}"
        );
    }

    // 2. tool_search_refs_into exact parity with tool_search across 2,000 queries (reusing Vec)
    let mut reg = McpRegistry::new(128_000).unwrap();
    let domains = [
        "git", "sql", "http", "kv", "cache", "file", "search", "lint", "test", "deploy",
    ];
    let verbs = [
        "read", "write", "diff", "query", "scan", "purge", "sync", "check",
    ];
    for i in 0..256usize {
        let d = domains[i % domains.len()];
        let v = verbs[(i / domains.len()) % verbs.len()];
        reg.register_tool_mid_window(McpToolDef {
            name: format!("{d}_{v}_{i}"),
            server: format!("srv_{}", i % 8),
            description: format!("Perform {v} on {d} subsystem item {i}"),
            input_schema: "{}".into(),
            ts_signature: "() => void".into(),
            est_schema_tokens: 16,
        });
    }
    let mut buf = Vec::with_capacity(32);
    for case in 0..2_000u64 {
        let d = *rng.pick(&domains);
        let v = *rng.pick(&verbs);
        let q = if case.is_multiple_of(3) {
            format!("{d} {v}")
        } else {
            d.to_owned()
        };
        let limit = match case % 5 {
            0 => 1,
            1 => 5,
            2 => 16,
            3 => 24,
            _ => 0,
        };
        let expected = reg.tool_search(&q, limit);
        reg.tool_search_refs_into(&q, limit, &mut buf);
        assert_eq!(
            buf.len(),
            expected.len(),
            "INV-38 tool_search_refs_into len mismatch on case {case}"
        );
        for (i, ((def_ref, sc_ref), hit)) in buf.iter().zip(expected.iter()).enumerate() {
            assert_eq!(def_ref.name, hit.name, "INV-38 name mismatch at {i}");
            assert_eq!(def_ref.server, hit.server, "INV-38 server mismatch at {i}");
            assert_eq!(
                sc_ref.to_bits(),
                hit.score.to_bits(),
                "INV-38 score bits mismatch at {i}"
            );
        }
    }
}

#[test]
fn prop_inv38_incremental_prefix_digest_buf_and_gcd_offset_5k() {
    use evitern_core::IncrementalPrefixHasher;

    let mut rng = Rng::new(0x3839);

    // 1. IncrementalPrefixHasher::digest_hex_buf bit-for-bit parity with digest_hex
    let base_env = PromptEnvelope {
        session_id: "s38".into(),
        epoch_id: 1,
        tools_json: "[]".into(),
        system_prompt: "sys".into(),
        frozen_memory_view: "mem".into(),
        sealed_optchat_blocks: Vec::new(),
        raw_followup: Vec::new(),
    };
    let mut hasher = IncrementalPrefixHasher::from_envelope(&base_env);
    for step in 0..5_000u64 {
        if step % 25 == 0 {
            hasher = IncrementalPrefixHasher::from_envelope(&base_env);
        }
        let blk = PrefixBlock {
            label: format!("blk_{step}"),
            content: format!("payload_{step}_{}", rng.next_u64()),
        };
        hasher.push_sealed(&blk);
        let buf = hasher.digest_hex_buf();
        let owned = hasher.digest_hex();
        assert_eq!(
            &buf[..],
            owned.as_bytes(),
            "INV-38 digest_hex_buf != digest_hex at step {step}"
        );
    }

    // 2. GcdDetector::detected_offset constant-offset parity
    let mut det = GcdDetector::new(1);
    assert_eq!(det.detected_offset(), None);
    for &tok in &[244u64, 372, 1140, 3828] {
        det.observe(tok);
    }
    assert_eq!(
        det.detected_offset(),
        Some(116),
        "INV-38 detected_offset != Some(116) on [244, 372, 1140, 3828]"
    );

    for case in 0..5_000u64 {
        let offset = rng.range(0, 127);
        let mut d = GcdDetector::new(1);
        let mut cur = offset + 128;
        for s in [1u64, 2, 3, 5, 7] {
            d.observe(cur);
            cur += s * 128;
        }
        assert_eq!(
            d.detected_offset(),
            Some(offset),
            "INV-38 detected_offset mismatch on case {case} offset={offset}"
        );
    }
}

#[test]
fn prop_inv40_adaptive_throttle_and_staggered_waves_5k() {
    use evitern_core::{
        AdaptiveSwarmThrottle, DEFAULT_REPLICA_SAFE_CONCURRENCY, KvSpillEvent, plan_staggered_waves,
    };

    let mut rng = Rng::new(0x4040);

    // 1. AdaptiveSwarmThrottle: cap <= 3, monotonic step-down on ReplicaSpill (min 1),
    //    bounded recovery after 3 consecutive good hits (hit_pct >= 90.0).
    for case in 0..2_000u64 {
        let requested_cap = rng.range(0, 12) as usize;
        let mut throttle = AdaptiveSwarmThrottle::new(requested_cap);
        let init_cap = requested_cap.clamp(1, DEFAULT_REPLICA_SAFE_CONCURRENCY);
        assert_eq!(throttle.current_concurrency(), init_cap);
        assert!(throttle.current_concurrency() <= DEFAULT_REPLICA_SAFE_CONCURRENCY);
        assert!(throttle.current_concurrency() >= 1);

        let mut expected_conc = init_cap;
        let max_recovery_cap = requested_cap.max(1);
        let mut good_streak = 0u32;

        for step in 0..40usize {
            let kind = rng.range(0, 4);
            let event = match kind {
                0 => KvSpillEvent::ReplicaSpill {
                    turn: step + 2,
                    prompt_tokens: 1024,
                    prev_cached: 512,
                },
                1 => KvSpillEvent::WarmHit {
                    hit_pct: 90.0 + (rng.range(0, 100) as f64) * 0.1,
                },
                2 => KvSpillEvent::WarmHit {
                    hit_pct: (rng.range(0, 899) as f64) * 0.1,
                },
                3 => KvSpillEvent::PartialDrop {
                    hit_pct: 40.0,
                    prev_hit_pct: 85.0,
                },
                _ => KvSpillEvent::Cold,
            };

            let prev_conc = throttle.current_concurrency();
            let next_conc = throttle.record_outcome(&event);
            assert_eq!(next_conc, throttle.current_concurrency());

            match event {
                KvSpillEvent::ReplicaSpill { .. } => {
                    expected_conc = expected_conc.saturating_sub(1).max(1);
                    good_streak = 0;
                    assert!(
                        next_conc <= prev_conc,
                        "INV-40 step-down violated at case={case} step={step}"
                    );
                }
                KvSpillEvent::WarmHit { hit_pct } if hit_pct >= 90.0 => {
                    good_streak += 1;
                    if good_streak >= 3 {
                        expected_conc = (expected_conc + 1).min(max_recovery_cap);
                        good_streak = 0;
                    }
                }
                KvSpillEvent::WarmHit { .. }
                | KvSpillEvent::PartialDrop { .. }
                | KvSpillEvent::Cold => {}
            }

            assert!(next_conc >= 1, "INV-40 concurrency dropped below 1");
            assert_eq!(
                next_conc, expected_conc,
                "INV-40 throttle mismatch at case={case} step={step}"
            );
        }
    }

    // 2. plan_staggered_waves: exact coverage 0..worker_count, Wave 0 = [(0, 0)],
    //    subsequent wave sizes <= max_in_flight.max(1), monotonic intra-wave stagger.
    assert!(plan_staggered_waves(0, 3, 250).is_empty());
    for case in 0..3_000u64 {
        let worker_count = rng.range(1, 32) as usize;
        let max_in_flight = rng.range(0, 6) as usize;
        let stagger_ms = rng.range(0, 1000);
        let waves = plan_staggered_waves(worker_count, max_in_flight, stagger_ms);

        assert!(
            !waves.is_empty(),
            "INV-40 empty waves for worker_count={worker_count}"
        );
        assert_eq!(
            waves[0],
            vec![(0, 0)],
            "INV-40 Wave 0 must be single-flight leader [(0, 0)] at case={case}"
        );

        let effective_cap = max_in_flight.max(1);
        let mut seen = Vec::with_capacity(worker_count);
        for (w_idx, wave) in waves.iter().enumerate() {
            if w_idx > 0 {
                assert!(
                    wave.len() <= effective_cap,
                    "INV-40 wave {w_idx} exceeded cap {effective_cap} at case={case}"
                );
                for (pos, &(worker_id, delay_ms)) in wave.iter().enumerate() {
                    assert_eq!(
                        delay_ms,
                        (pos as u64) * stagger_ms,
                        "INV-40 intra-wave stagger mismatch at case={case}"
                    );
                    seen.push(worker_id);
                }
            } else {
                seen.push(wave[0].0);
            }
        }
        let expected_workers: Vec<usize> = (0..worker_count).collect();
        assert_eq!(
            seen, expected_workers,
            "INV-40 worker coverage mismatch at case={case}"
        );
    }

    // 3. Closed-loop AdaptiveSwarmThrottle::next_wave dynamic re-slicing under interleaved spills/hits.
    for case in 0..2_000u64 {
        let total_workers = rng.range(0, 24) as usize;
        let max_cap = rng.range(1, 8) as usize;
        let stagger_ms = rng.range(0, 500);
        let mut throttle = AdaptiveSwarmThrottle::new(max_cap);
        let mut cursor = 0usize;
        let mut seen = Vec::with_capacity(total_workers);
        let mut wave_num = 0usize;

        while cursor < total_workers {
            let conc_before = throttle.current_concurrency();
            let wave = throttle.next_wave(cursor, total_workers, stagger_ms);
            assert!(
                !wave.is_empty(),
                "INV-40 next_wave empty before completion at case={case}"
            );
            if wave_num == 0 {
                assert_eq!(wave, vec![(0, 0)]);
            } else {
                assert!(
                    wave.len() <= conc_before,
                    "INV-40 next_wave len {} > conc {} at case={case}",
                    wave.len(),
                    conc_before
                );
                for (pos, &(_, delay)) in wave.iter().enumerate() {
                    assert_eq!(delay, (pos as u64) * stagger_ms);
                }
            }
            for &(wid, _) in &wave {
                seen.push(wid);
                let ev = if rng.range(0, 3) == 0 {
                    KvSpillEvent::ReplicaSpill {
                        turn: wid + 1,
                        prompt_tokens: 1_000,
                        prev_cached: 900,
                    }
                } else {
                    KvSpillEvent::WarmHit { hit_pct: 99.0 }
                };
                let _ = throttle.record_outcome(&ev);
            }
            cursor += wave.len();
            wave_num += 1;
        }
        assert!(
            throttle
                .next_wave(cursor, total_workers, stagger_ms)
                .is_empty()
        );
        let expected: Vec<usize> = (0..total_workers).collect();
        assert_eq!(
            seen, expected,
            "INV-40 next_wave coverage mismatch at case={case}"
        );
    }
}

#[test]
fn prop_inv41_kv_keepalive_scheduler_5k() {
    use evitern_core::KvKeepAliveScheduler;

    let mut rng = Rng::new(0x4141);

    for case in 0..5_000u64 {
        let interval_s = rng.range(0, 120);
        let max_pings = rng.range(0, 5) as u32;
        let mut sched = KvKeepAliveScheduler::new(interval_s, max_pings);
        let mut now_s = rng.range(1_000, 10_000);
        sched.record_activity(now_s);
        let mut last_ts = now_s;
        let mut expected_pings = 0u32;

        for step in 0..25usize {
            let dt = rng.range(0, 150);
            now_s = now_s.saturating_add(dt);

            if rng.range(0, 5) == 0 {
                sched.record_activity(now_s);
                last_ts = now_s;
                expected_pings = 0;
                assert_eq!(sched.pings_sent_this_idle(), 0);
                continue;
            }

            let prompt_tokens = if rng.range(0, 4) == 0 {
                rng.range(0, 255)
            } else {
                rng.range(256, 32_000)
            };
            let in_m = (rng.range(1, 500) as f64) * 0.01;
            let cached_m = (rng.range(0, 600) as f64) * 0.01;

            let got = sched.should_ping(now_s, prompt_tokens, in_m, cached_m);
            let break_even = (prompt_tokens as f64) * cached_m < (prompt_tokens as f64) * in_m;
            let expected = interval_s > 0
                && expected_pings < max_pings
                && now_s.saturating_sub(last_ts) >= interval_s
                && prompt_tokens >= 256
                && break_even;

            assert_eq!(
                got,
                expected,
                "INV-41 should_ping mismatch at case={case} step={step} interval={interval_s} pings={expected_pings}/{max_pings} dt={} tok={prompt_tokens} in_m={in_m} cached_m={cached_m}",
                now_s.saturating_sub(last_ts)
            );

            if got {
                sched.record_ping(now_s);
                last_ts = now_s;
                expected_pings += 1;
                assert_eq!(sched.pings_sent_this_idle(), expected_pings);
                assert!(
                    sched.pings_sent_this_idle() <= max_pings,
                    "INV-41 exceeded max_pings_per_idle"
                );
            }
        }
    }
}

#[test]
fn prop_inv42_kv_spill_detector_classification_5k() {
    use evitern_core::{KvSpillDetector, KvSpillEvent};

    let mut rng = Rng::new(0x4242);

    for case in 0..5_000u64 {
        let mut det = KvSpillDetector::new();
        let mut prev_prompt = 0u64;
        let mut prev_cached = 0u64;
        let mut prev_hit_pct = 0.0f64;
        let mut prev_warmed = false;
        let mut expected_spills = 0u64;
        let mut expected_consec = 0u64;

        let turns = rng.range(1, 20) as usize;
        for turn in 1..=turns {
            let prompt_tokens = if rng.range(0, 8) == 0 {
                rng.range(0, 255)
            } else {
                rng.range(256, 40_000)
            };
            let cached_tokens = if prompt_tokens == 0 || rng.range(0, 4) == 0 {
                0
            } else {
                rng.range(0, prompt_tokens)
            };
            let usage = TurnUsage {
                prompt_tokens,
                cached_tokens,
                output_tokens: rng.range(1, 200),
            };
            let hit_pct = if prompt_tokens == 0 {
                0.0
            } else {
                (cached_tokens.min(prompt_tokens) as f64 / prompt_tokens as f64) * 100.0
            };

            let ev = det.observe_turn(turn, usage);

            if turn <= 1 || prev_prompt == 0 {
                assert!(
                    matches!(ev, KvSpillEvent::Cold),
                    "INV-42 expected Cold at case={case} turn={turn}, got {ev:?}"
                );
                expected_consec = 0;
            } else if prompt_tokens >= 256 && prev_warmed && cached_tokens == 0 {
                assert!(
                    matches!(
                        ev,
                        KvSpillEvent::ReplicaSpill {
                            turn: t,
                            prompt_tokens: pt,
                            prev_cached: pc,
                        } if t == turn && pt == prompt_tokens && pc == prev_cached
                    ),
                    "INV-42 expected ReplicaSpill at case={case} turn={turn}, got {ev:?}"
                );
                expected_spills += 1;
                expected_consec += 1;
            } else if hit_pct + 20.0 < prev_hit_pct {
                assert!(
                    matches!(ev, KvSpillEvent::PartialDrop { .. }),
                    "INV-42 expected PartialDrop at case={case} turn={turn}, got {ev:?}"
                );
                expected_consec = 0;
            } else {
                assert!(
                    matches!(ev, KvSpillEvent::WarmHit { .. }),
                    "INV-42 expected WarmHit at case={case} turn={turn}, got {ev:?}"
                );
                expected_consec = 0;
            }

            assert_eq!(det.spill_count(), expected_spills);
            assert_eq!(det.consecutive_spills(), expected_consec);
            assert!((det.last_hit_pct() - hit_pct).abs() < 1e-9);

            prev_prompt = prompt_tokens;
            prev_cached = cached_tokens;
            prev_hit_pct = hit_pct;
            if prompt_tokens > 0 {
                prev_warmed = true;
            }
        }
    }
}

#[test]
fn sec09_windows_reserved_device_names_and_ads_rejected() {
    let rejected = [
        // NTFS Alternate Data Streams & embedded colons
        "src/file.txt:hidden",
        "src/file.txt::$DATA",
        "a:b",
        "dir/sub:stream/file.rs",
        // Windows reserved device names (bare, nested, with extensions, mixed case)
        "CON",
        "con",
        "PRN",
        "AUX",
        "NUL",
        "NUL.txt",
        "src/CON.rs",
        "src/com1",
        "src/COM9.log",
        "src/lpt1.txt",
        "LPT9",
        // Trailing dots and spaces
        "src/file.rs.",
        "src/file.rs ",
        "src./main.rs",
        "src /main.rs",
    ];
    for bad in rejected {
        assert!(
            canonical_rel_path(bad).is_err(),
            "SEC-09 failed to reject dangerous path: {bad:?}"
        );
    }

    // Legitimate paths with similar prefixes must still be accepted
    for good in [
        "src/console.rs",
        "src/null_check.rs",
        "src/com10.rs",
        "src/lpt0.rs",
        "src/auxiliary.rs",
    ] {
        assert!(
            canonical_rel_path(good).is_ok(),
            "SEC-09 falsely rejected valid path: {good:?}"
        );
    }
}

#[test]
fn sec15_sec16_config_plaintext_http_and_header_injection_blocked() {
    use evitern_core::AuthMode;

    let make_cfg = |prov: ProviderConfig| {
        let mut cfg = Config::default();
        cfg.providers.insert("p".into(), prov);
        cfg
    };

    // SEC-15: Plaintext http:// with credentials to non-loopback MUST be rejected
    for mode in [AuthMode::ApiKey, AuthMode::OAuth] {
        let prov = ProviderConfig {
            base_url: "http://api.example.com/v1".into(),
            auth_mode: mode,
            ..ProviderConfig::default()
        };
        assert!(
            make_cfg(prov).validate_structure().is_err(),
            "SEC-15 allowed plaintext http:// with {mode:?} to non-loopback"
        );
    }

    // SEC-15: Plaintext http:// usage_endpoint to non-loopback with credentials MUST be rejected
    let prov_bad_usage = ProviderConfig {
        base_url: "https://api.example.com/v1".into(),
        usage_endpoint: Some("http://metrics.example.com/usage".into()),
        auth_mode: AuthMode::ApiKey,
        ..ProviderConfig::default()
    };
    assert!(
        make_cfg(prov_bad_usage).validate_structure().is_err(),
        "SEC-15 allowed plaintext http:// usage_endpoint with credentials"
    );

    // SEC-15: Loopback http:// and AuthMode::None and https:// MUST be allowed
    for (url, mode) in [
        ("http://localhost:8080/v1", AuthMode::ApiKey),
        ("http://127.0.0.1:8080/v1", AuthMode::ApiKey),
        ("http://[::1]:8080/v1", AuthMode::ApiKey),
        ("http://api.example.com/v1", AuthMode::None),
        ("https://api.example.com/v1", AuthMode::ApiKey),
    ] {
        let prov = ProviderConfig {
            base_url: url.into(),
            auth_mode: mode,
            ..ProviderConfig::default()
        };
        assert!(
            make_cfg(prov).validate_structure().is_ok(),
            "SEC-15 falsely rejected {url} with {mode:?}"
        );
    }

    // SEC-16: CRLF / NUL in headers or session_header MUST be rejected
    for (k, v) in [
        ("x-bad\r\n", "val"),
        ("x-ok", "val\r\nInjected: 1"),
        ("x-ok", "val\nInjected: 1"),
        ("x-ok", "val\0null"),
    ] {
        let mut headers = BTreeMap::new();
        headers.insert(k.into(), v.into());
        let prov = ProviderConfig {
            base_url: "https://api.example.com/v1".into(),
            headers,
            ..ProviderConfig::default()
        };
        assert!(
            make_cfg(prov).validate_structure().is_err(),
            "SEC-16 allowed CRLF/NUL header ({k:?}: {v:?})"
        );
    }

    // SEC-16: Reserved headers in headers or session_header MUST be rejected
    for reserved in [
        "Host",
        "Content-Length",
        "Transfer-Encoding",
        "Connection",
        "Authorization",
        "x-api-key",
    ] {
        let mut headers = BTreeMap::new();
        headers.insert(reserved.into(), "spoof".into());
        let prov = ProviderConfig {
            base_url: "https://api.example.com/v1".into(),
            headers,
            ..ProviderConfig::default()
        };
        assert!(
            make_cfg(prov).validate_structure().is_err(),
            "SEC-16 allowed reserved header {reserved:?} in headers"
        );

        let prov_sess = ProviderConfig {
            base_url: "https://api.example.com/v1".into(),
            session_header: Some(reserved.into()),
            ..ProviderConfig::default()
        };
        assert!(
            make_cfg(prov_sess).validate_structure().is_err(),
            "SEC-16 allowed reserved header {reserved:?} in session_header"
        );
    }

    // SEC-16: Valid custom header and session_header MUST be accepted
    let mut headers = BTreeMap::new();
    headers.insert("x-custom-trace".into(), "abc-123".into());
    let prov_ok = ProviderConfig {
        base_url: "https://api.example.com/v1".into(),
        headers,
        session_header: Some("x-session-id".into()),
        ..ProviderConfig::default()
    };
    assert!(make_cfg(prov_ok).validate_structure().is_ok());
}

#[test]
fn sec18_expanded_secret_scrubber_formats() {
    let scrubber = match SecretScrubber::new() {
        Ok(s) => s,
        Err(e) => panic!("SecretScrubber::new failed: {e}"),
    };
    let rk_synth = format!("{}{}", "rk_live_", "1234567890abcdef1234567890");
    let sk_synth = format!("{}{}", "sk_live_", "1234567890abcdef1234567890");
    let secrets: [&str; 9] = [
        "sk-ant-api03-1234567890abcdef1234567890",
        "github_pat_11ABCDEF0123456789_xyz9876543210",
        "pypi-AgEIcHlwaS5vcmcCJDEyMzQ1Njc4OTA",
        "whsec_1234567890abcdef1234567890",
        "ASIAIOSFODNN7EXAMPLE",
        "xapp-1-A0123456789-1234567890123-abcdef0123456789",
        "dop_v1_abcdef0123456789abcdef0123456789",
        &rk_synth,
        &sk_synth,
    ];
    for secret in secrets {
        let input = format!("token={secret} end");
        let scrubbed = scrubber.scrub(&input);
        assert!(
            !scrubbed.contains(secret),
            "SEC-18 failed to scrub secret format: {secret}"
        );
        assert!(
            scrubbed.contains("[REDACTED"),
            "SEC-18 missing redaction marker for: {secret} (got: {scrubbed})"
        );
    }
}

#[test]
fn sec22_terminal_ansi_escape_sanitization() {
    let raw =
        "hello \x1b[31mred\x1b[0m \x1b]52;c;SGVsbG8=\x07 \x1b]0;pwned\x1b\\ world\x07\nline2\tok";
    let clean = sanitize_terminal_text(raw);
    assert!(!clean.contains('\x1b'), "SEC-22 ESC leaked: {clean:?}");
    assert!(!clean.contains('\x07'), "SEC-22 BEL leaked: {clean:?}");
    assert!(clean.contains("hello"), "SEC-22 stripped printable text");
    assert!(clean.contains("world"), "SEC-22 stripped printable text");
    assert!(clean.contains("line2\tok"), "SEC-22 stripped tab/newline");
}

#[test]
fn bug_c01_multi_process_layerfs_sees_peer_commits() {
    let dir = std::env::temp_dir().join(format!("evitern_bug_c01_{}", evitern_core::unique_id()));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        panic!("create_dir_all failed: {e}");
    }
    let db_path = dir.join("ledger.sqlite3");

    let mut proc_a = match DurableStepLedger::open(&db_path) {
        Ok(l) => l,
        Err(e) => panic!("open proc_a failed: {e}"),
    };
    let mut proc_b = match DurableStepLedger::open(&db_path) {
        Ok(l) => l,
        Err(e) => panic!("open proc_b failed: {e}"),
    };

    // Process B commits src/a.rs
    let mut wb = BTreeMap::new();
    wb.insert("src/a.rs".into(), b"from_b".to_vec());
    let patch_b = LayerFsPatch {
        session_id: "s1".into(),
        worker_id: "w_b".into(),
        write_paths: vec!["src".into()],
        read_set: BTreeSet::new(),
        writes: wb,
        conflict_policy: ConflictPolicy::Refuse,
    };
    if let Err(e) = proc_b.commit_layerfs_patch(&patch_b, &BTreeMap::new()) {
        panic!("proc_b commit failed: {e}");
    }

    // Process A (stale in-memory cache) tries to overwrite src/a.rs without reading -> ReadBeforeWrite
    let mut wa = BTreeMap::new();
    wa.insert("src/a.rs".into(), b"from_a".to_vec());
    let patch_a_no_read = LayerFsPatch {
        session_id: "s1".into(),
        worker_id: "w_a".into(),
        write_paths: vec!["src".into()],
        read_set: BTreeSet::new(),
        writes: wa.clone(),
        conflict_policy: ConflictPolicy::Refuse,
    };
    assert!(
        proc_a
            .commit_layerfs_patch(&patch_a_no_read, &BTreeMap::new())
            .is_err(),
        "BUG-C01: Process A must see Process B's commit and enforce ReadBeforeWrite"
    );

    // Process A with read_set containing src/a.rs + stale base hash -> ConflictPolicy::Refuse
    let mut rs = BTreeSet::new();
    rs.insert("src/a.rs".into());
    let mut stale_base = BTreeMap::new();
    stale_base.insert("src/a.rs".into(), Some("0000000000000000".into()));
    let patch_a_conflict = LayerFsPatch {
        session_id: "s1".into(),
        worker_id: "w_a".into(),
        write_paths: vec!["src".into()],
        read_set: rs,
        writes: wa,
        conflict_policy: ConflictPolicy::Refuse,
    };
    assert!(
        proc_a
            .commit_layerfs_patch(&patch_a_conflict, &stale_base)
            .is_err(),
        "BUG-C01: Process A must enforce ConflictPolicy::Refuse against Process B's commit"
    );

    drop(proc_a);
    drop(proc_b);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bug_c02_validate_provider_url_authority_and_ipv6_hardening() {
    for bad in ["http://evil.com\\@localhost/v1", "http://[::1]evil.com/v1"] {
        assert!(
            evitern_core::validate_provider_url(bad, evitern_core::AuthMode::ApiKey).is_err(),
            "BUG-C02: validate_provider_url accepted malicious URL: {bad}"
        );
    }
    for good in ["http://[::1]:8080/v1", "http://localhost:8080/v1"] {
        assert!(
            evitern_core::validate_provider_url(good, evitern_core::AuthMode::ApiKey).is_ok(),
            "BUG-C02: validate_provider_url rejected valid loopback URL: {good}"
        );
    }
}

#[test]
fn bug_c03_c06_optchat_zoom_zero_and_duplicate_push_parity() {
    let mut eng = OptChatEngine::new(1024, 0.7);
    let tr = vec![TranscriptEntry {
        id: 0,
        session_id: "s".into(),
        kind: TranscriptKind::User,
        body: "hello world".into(),
        byte_len: 11,
        created_at: "2026-01-01T00:00:00Z".into(),
    }];
    eng.push_message(0, "user", "hello world");

    // BUG-C03: zoom(0, 0, &tr) MUST return Missing { id: 0, n: 0 }
    assert_eq!(
        eng.zoom(0, 0, &tr),
        evitern_core::ZoomResult::Missing { id: 0, n: 0 }
    );

    // BUG-C06: duplicate push_message index preserves cur_view_bytes parity
    let updated = "hello world updated longer content";
    eng.push_message(0, "user", updated);
    assert_eq!(eng.view.len(), 1, "BUG-C06: duplicate ViewEntry pushed");
    let mut fresh = OptChatEngine::new(1024, 0.7);
    fresh.push_message(0, "user", updated);
    assert_eq!(
        eng.view_bytes(),
        fresh.view_bytes(),
        "BUG-C06: cur_view_bytes drifted from fresh engine view_bytes"
    );
}

#[test]
fn bug_c04_compress_blob_az1_magic_prefix_roundtrip() {
    let raw = b"AZ1\0raw_payload";
    let compressed = evitern_core::compress_blob(raw);
    let decompressed = match evitern_core::decompress_blob(&compressed) {
        Ok(v) => v,
        Err(e) => panic!("BUG-C04: decompress_blob failed on AZ1-prefixed payload: {e}"),
    };
    assert_eq!(decompressed, raw.to_vec());
}

#[test]
fn bug_c08_request_economics_non_finite_never_poisons_summary() {
    let mut tracker = evitern_core::RequestEconomicsTracker::new();
    let usage = TurnUsage {
        prompt_tokens: 1_000,
        cached_tokens: 500,
        output_tokens: 200,
    };
    tracker.record_request(
        100,
        200,
        f64::INFINITY,
        usage,
        true,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    );
    tracker.record_request(100, 200, f64::NAN, usage, true, 3.0, 0.3, 15.0);
    let s = tracker.summary();
    assert!(
        s.total_cost_usd.is_finite(),
        "BUG-C08: total_cost_usd poisoned"
    );
    assert!(
        s.cost_per_success_usd.is_finite(),
        "BUG-C08: cost_per_success_usd poisoned"
    );
    assert!(
        s.p50_latency_ms.is_finite(),
        "BUG-C08: p50_latency_ms poisoned"
    );
    assert!(
        s.p95_latency_ms.is_finite(),
        "BUG-C08: p95_latency_ms poisoned"
    );
    assert!(s.kv_hit_pct.is_finite(), "BUG-C08: kv_hit_pct poisoned");
}

#[test]
fn bug2_c01_optchat_overwrite_merged_leaf_updates_ancestors_no_dup() {
    let mut eng = OptChatEngine::new(1024, 0.7).with_sawtooth_bounds(10, 40);
    eng.push_message(0, "user", "alpha zero");
    eng.push_message(1, "user", "beta one");
    let merges = eng.maybe_sawtooth_merge();
    assert_eq!(
        merges, 1,
        "BUG2-C01: expected merge of (0,1) into level-1 node"
    );
    assert_eq!(eng.view.len(), 1);
    assert_eq!(eng.view[0].level, 1);
    assert_eq!(eng.view[0].index, 0);

    // Overwrite leaf 0 while it is covered by merged level-1 parent (1, 0)
    eng.push_message(0, "user", "ALPHA_UPDATED_LONGER_CONTENT");
    assert_eq!(
        eng.view.len(),
        1,
        "BUG2-C01: overwriting merged leaf must not push duplicate level-0 ViewEntry"
    );
    assert_eq!(eng.view[0].level, 1);
    assert_eq!(eng.view[0].index, 0);
    let parent_text = eng.view_node_str(1, 0);
    assert!(
        parent_text.is_some_and(|t| t.contains("ALPHA_UPDATED_LONGER_CONTENT")),
        "BUG2-C01: ancestor summary must be recomputed on leaf overwrite"
    );
    let expected_bytes = parent_text.map_or(0, |t| t.len() + 16);
    assert_eq!(
        eng.view_bytes(),
        expected_bytes,
        "BUG2-C01: cur_view_bytes must match updated merged parent"
    );
}

#[test]
fn bug2_c02_validate_provider_url_rejects_bad_ports_and_empty_ipv6() {
    for bad in [
        "http://[]/v1",
        "http://[]:8080/v1",
        "http://[::1]:99999/v1",
        "http://[::1]:abc/v1",
        "http://localhost:evil/v1",
        "https://api.example.com:80:80/v1",
        "https://api.example.com:70000/v1",
        "https://api.example.com:/v1",
    ] {
        assert!(
            evitern_core::validate_provider_url(bad, evitern_core::AuthMode::None).is_err(),
            "BUG2-C02: should reject malformed URL: {bad}"
        );
    }
    for good in [
        "http://[::1]:8080/v1",
        "https://api.example.com:443/v1",
        "http://localhost:11434/v1",
    ] {
        assert!(
            evitern_core::validate_provider_url(good, evitern_core::AuthMode::ApiKey).is_ok(),
            "BUG2-C02: should accept valid URL: {good}"
        );
    }
}

#[test]
fn bug2_c03_adaptive_throttle_malformed_serde_safe() {
    let malformed = serde_json::json!({
        "max_cap": 0usize,
        "current": usize::MAX,
        "good_streak": 2u32
    });
    let parsed: Result<evitern_core::AdaptiveSwarmThrottle, _> = serde_json::from_value(malformed);
    assert!(parsed.is_ok(), "BUG2-C03: deserialization should succeed");
    if let Ok(mut throttle) = parsed {
        assert_eq!(throttle.current_concurrency(), 1);
        let wave = throttle.next_wave(1, 10, 100);
        assert_eq!(wave.len(), 1);
        let c1 = throttle.record_outcome(&evitern_core::KvSpillEvent::WarmHit { hit_pct: 95.0 });
        assert_eq!(c1, 1);
        let c2 = throttle.record_outcome(&evitern_core::KvSpillEvent::ReplicaSpill {
            turn: 2,
            prompt_tokens: 1_000,
            prev_cached: 900,
        });
        assert_eq!(c2, 1);
    }
}

#[test]
fn bug2_c04_c05_keepalive_economics_negatives_and_stagger_saturating() {
    let sched = evitern_core::KvKeepAliveScheduler::new(10, 3);
    assert!(!sched.should_ping(20, 1000, -1.0, -5.0));
    assert!(!sched.should_ping(20, 1000, f64::NAN, 0.1));
    assert!(!sched.should_ping(20, 1000, f64::INFINITY, 0.1));
    assert!(sched.should_ping(20, 1000, 3.0, 0.3));

    let mut tracker = evitern_core::RequestEconomicsTracker::new();
    let usage = TurnUsage {
        prompt_tokens: 1_000,
        cached_tokens: 500,
        output_tokens: 200,
    };
    tracker.record_request(100, 200, -50.0, usage, true, -3.0, -0.3, -15.0);
    let s = tracker.summary();
    assert!(s.total_cost_usd >= 0.0 && s.total_cost_usd.is_finite());
    assert!(s.p50_latency_ms >= 0.0 && s.p50_latency_ms.is_finite());

    // BUG2-C05: saturating stagger calculation
    assert_eq!(
        evitern_core::WarmupState::propagation_stagger_ms(usize::MAX),
        u64::MAX
    );

    // BUG2-R01 core half: non-finite sampling params filtered out
    let role = RoleBinding::new("openai".into(), "gpt-4o".into(), None);
    let guard =
        ProviderProtocolGuard::build(&role, Some(f64::NAN), Some(f64::INFINITY), 1024, false);
    assert!(guard.is_ok());
    if let Ok(g) = guard {
        assert_eq!(g.temperature, None);
        assert_eq!(g.top_p, None);
    }
}
