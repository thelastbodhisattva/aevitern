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
