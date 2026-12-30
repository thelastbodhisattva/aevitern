use evitern_core::{
    BUILTIN_SYSTEM_PROMPT, CODEMODE_TYPED_STUBS, DurableStepLedger, EviternError, KvSpillDetector,
    KvSpillEvent, McpRegistry, PrefixInvarianceGuard, PromptEnvelope, ProtocolFormat,
    ProviderConfig, Result, RoleBinding, ShadowCompactionFsm, StickyKeyPool, SubagentRequest,
    SubagentRole, TranscriptKind, TurnUsage, WarmupState, compute_kv_metrics, hex_lower, unique_id,
};
use evitern_runtime::{
    ChatMessage, DeadlineWatch, LlmRequest, LlmTransport, SwarmParentContext,
    apply_ready_shadow_swap, chat_msg_prefix_block, execute_subagent_swarm_hermetic,
};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const BASE_URL: &str = "https://api.subq.ai/v1";
const MODEL: &str = "subq-savant-1.5";
const SYSTEM_PROMPT: &str =
    "You are a precise Rust software engineer. Keep replies concise and exact.";

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn current_binary_provenance() -> Result<(String, u64)> {
    let exe = std::env::current_exe()?;
    let bytes = fs::read(&exe)?;
    Ok((hex_lower(&sha256_bytes(&bytes)), bytes.len() as u64))
}

fn subq_provider_and_role() -> (ProviderConfig, RoleBinding) {
    let prov = ProviderConfig {
        protocol: ProtocolFormat::OpenAiCompatible,
        base_url: BASE_URL.into(),
        api_key_env: Some("AEVITERN_LIVE_API_KEY".into()),
        ..ProviderConfig::default()
    };
    let role = RoleBinding {
        provider: "subq".into(),
        model: MODEL.into(),
        context_window: Some(4_194_304),
        max_output_tokens: Some(4_096),
        ..RoleBinding::default()
    };
    (prov, role)
}

fn collect_rs_corpus(root: &Path) -> Vec<(String, String)> {
    let mut files = Vec::new();
    let mut stack = vec![root.join("crates")];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().and_then(|e| e.to_str()) == Some("rs")
                && let Ok(txt) = fs::read_to_string(&p)
            {
                let rel = p
                    .strip_prefix(root)
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .replace('\\', "/");
                files.push((rel, txt));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

fn build_salted_corpus(files: &[(String, String)], target_tokens: usize, salt: &str) -> String {
    // SubQ Savant 1.5 averages ~3.55 bytes/token on Rust source.
    let target_bytes = (target_tokens as f64 * 3.55) as usize;
    let mut out = String::with_capacity(target_bytes + 65_536);
    out.push_str(&format!(
        "=== RUST_TRANSPORT_CORPUS salt={salt} target_tokens={target_tokens} ===\n"
    ));
    let mut pass = 0usize;
    while out.len() < target_bytes {
        for (rel, body) in files {
            if out.len() >= target_bytes {
                break;
            }
            out.push_str(&format!(
                "\n--- FILE {rel} pass={pass} salt={salt} ---\n{body}\n"
            ));
        }
        pass += 1;
    }
    out
}

fn b128_retention_pct(prev_prompt: u64, cached: u64) -> f64 {
    let ceil = (prev_prompt / 128) * 128;
    if ceil == 0 {
        0.0
    } else {
        (cached as f64 / ceil as f64) * 100.0
    }
}

async fn run_rust_kv_ladder(api_key: String) -> Result<()> {
    let (binary_sha256, binary_bytes) = current_binary_provenance()?;
    let workspace = PathBuf::from(r"D:\aevitern");
    let corpus_files = collect_rs_corpus(&workspace);
    let (provider, role) = subq_provider_and_role();
    let transport = LlmTransport::new()?.with_sse_idle_timeouts(300_000, 120_000);
    let tiers: &[(&str, usize, u64)] = &[
        ("250K", 250_000, 0),
        ("1.0M", 1_000_000, 0),
        ("2.0M", 2_000_000, 65),
        ("3.7M", 3_700_000, 65),
    ];
    let prompts = [
        "Acknowledge the salted Rust corpus header and reply with ONLY: COLD_OK",
        "From the salted corpus, reply with ONLY: WARM_1_OK",
        "Confirm prefix continuity and reply with ONLY: WARM_2_OK",
        "Final warm check. Reply with ONLY: WARM_3_OK",
    ];
    let mut tier_results = Vec::new();
    let mut total_guard_drifts = 0u64;
    let mut total_spills = 0u64;
    let run_t0 = Instant::now();

    for (label, target_tokens, cooldown_s) in tiers {
        if *cooldown_s > 0 {
            eprintln!("[rust-kv-ladder] cooling down {cooldown_s}s before tier {label}...");
            tokio::time::sleep(Duration::from_secs(*cooldown_s)).await;
        }
        let salt = unique_id();
        let corpus = build_salted_corpus(&corpus_files, *target_tokens, &salt);
        let session_id = format!("rust-kv-{label}-{salt}");
        let mut messages = vec![
            ChatMessage::new("system", SYSTEM_PROMPT),
            ChatMessage::new("user", format!("{corpus}\n\n{}", prompts[0])),
        ];
        let make_env = |msgs: &[ChatMessage]| PromptEnvelope {
            session_id: session_id.clone(),
            epoch_id: 1,
            tools_json: "[]".into(),
            system_prompt: SYSTEM_PROMPT.into(),
            frozen_memory_view: String::new(),
            sealed_optchat_blocks: msgs.iter().skip(1).map(chat_msg_prefix_block).collect(),
            raw_followup: Vec::new(),
        };
        let init_env = make_env(&messages);
        let hdr_sha = init_env.epoch_header_sha256();
        let mut guard = PrefixInvarianceGuard::new(1, hdr_sha.clone());
        let pool = StickyKeyPool::new(session_id.clone(), 1, hdr_sha, 1)?;
        let cache_key = pool.prompt_cache_key().to_owned();
        let mut spill_det = KvSpillDetector::new();

        let mut turns_json = Vec::new();
        let mut tier_usages: Vec<TurnUsage> = Vec::new();
        let mut prev_usage: Option<TurnUsage> = None;
        let mut tier_spills = 0u64;
        let mut tier_drifts = 0u64;
        let mut warm_prompt_sum = 0u64;
        let mut warm_cached_sum = 0u64;
        let mut warm_ttft_sum_ms = 0.0f64;
        let mut warm_count = 0u64;
        let mut cold_ttft_ms = 0.0f64;
        let mut cold_prompt = 0u64;

        for (t_idx, prompt_text) in prompts.iter().enumerate() {
            if t_idx > 0 {
                messages.push(ChatMessage::new("user", *prompt_text));
            }
            let env = make_env(&messages);
            if guard.verify_detailed(&env).is_err() {
                tier_drifts += 1;
                total_guard_drifts += 1;
            }
            let mut req = LlmRequest::simple(messages.clone(), 128, true);
            req.prompt_cache_key = Some(cache_key.clone());
            let dl = DeadlineWatch::with_timeout(Duration::from_secs(360));
            let t0 = Instant::now();
            let resp = transport
                .send(&provider, &role, Some(&api_key), &req, Some(&dl))
                .await?;
            let wall_s = t0.elapsed().as_secs_f64();
            let ttft_ms = if resp.throughput.ttft_ms > 0.0 {
                resp.throughput.ttft_ms
            } else {
                wall_s * 1000.0
            };
            let spill_ev = spill_det.observe_turn(t_idx, resp.usage);
            if matches!(spill_ev, KvSpillEvent::ReplicaSpill { .. }) {
                tier_spills += 1;
                total_spills += 1;
            }
            tier_usages.push(resp.usage);
            let rust_metrics = compute_kv_metrics(&tier_usages);
            let raw_hit_pct = if resp.usage.prompt_tokens > 0 {
                (resp.usage.cached_tokens as f64 / resp.usage.prompt_tokens as f64) * 100.0
            } else {
                0.0
            };
            let b128_pct =
                prev_usage.map(|pu| b128_retention_pct(pu.prompt_tokens, resp.usage.cached_tokens));
            if t_idx == 0 {
                cold_ttft_ms = ttft_ms;
                cold_prompt = resp.usage.prompt_tokens;
            } else {
                warm_prompt_sum += resp.usage.prompt_tokens;
                warm_cached_sum += resp.usage.cached_tokens;
                warm_ttft_sum_ms += ttft_ms;
                warm_count += 1;
            }
            eprintln!(
                "[rust-kv-ladder] tier={label} T{t_idx} prompt={} cached={} hit={:.2}% ttft={:.2}s wall={:.2}s",
                resp.usage.prompt_tokens,
                resp.usage.cached_tokens,
                raw_hit_pct,
                ttft_ms / 1000.0,
                wall_s
            );
            turns_json.push(json!({
                "turn": t_idx,
                "prompt_tokens": resp.usage.prompt_tokens,
                "cached_tokens": resp.usage.cached_tokens,
                "output_tokens": resp.usage.output_tokens,
                "ttft_ms": (ttft_ms * 100.0).round() / 100.0,
                "wall_s": (wall_s * 100.0).round() / 100.0,
                "raw_hit_pct": (raw_hit_pct * 100.0).round() / 100.0,
                "rust_kv_efficiency_pct": (rust_metrics.kv_efficiency_ratio * 10_000.0).round() / 100.0,
                "subq_b128_retention_pct": b128_pct.map(|v| (v * 100.0).round() / 100.0),
                "spill_event": format!("{spill_ev:?}"),
            }));
            messages.push(ChatMessage::new("assistant", resp.text.clone()));
            prev_usage = Some(resp.usage);
        }

        let mean_warm_ttft_ms = if warm_count > 0 {
            warm_ttft_sum_ms / warm_count as f64
        } else {
            0.0
        };
        let warm_kv_hit_pct = if warm_prompt_sum > 0 {
            (warm_cached_sum as f64 / warm_prompt_sum as f64) * 100.0
        } else {
            0.0
        };
        let speedup = if mean_warm_ttft_ms > 0.0 {
            cold_ttft_ms / mean_warm_ttft_ms
        } else {
            0.0
        };
        tier_results.push(json!({
            "tier": label,
            "target_tokens": target_tokens,
            "cold_prompt_tokens": cold_prompt,
            "cold_ttft_s": (cold_ttft_ms / 10.0).round() / 100.0,
            "mean_warm_ttft_s": (mean_warm_ttft_ms / 10.0).round() / 100.0,
            "ttft_speedup": (speedup * 100.0).round() / 100.0,
            "warm_kv_hit_pct": (warm_kv_hit_pct * 10_000.0).round() / 10_000.0,
            "guard_drift_count": tier_drifts,
            "kv_spill_detector_spills": tier_spills,
            "prompt_cache_key": cache_key,
            "turns": turns_json,
        }));
    }

    let affinity_keys = transport.affinity_pool_keys().await;
    let out_path = workspace.join(r"results\v121\live_rust_transport_4m_ladder.json");
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let payload = json!({
        "benchmark": "live_rust_transport_4m_ladder",
        "model": MODEL,
        "base_url": BASE_URL,
        "transport": "evitern_runtime::LlmTransport (compiled Rust release)",
        "binary_sha256": binary_sha256,
        "binary_bytes": binary_bytes,
        "total_wall_s": (run_t0.elapsed().as_secs_f64() * 100.0).round() / 100.0,
        "total_guard_drift_count": total_guard_drifts,
        "total_kv_spill_detector_spills": total_spills,
        "affinity_pool_keys_count": affinity_keys.len(),
        "affinity_pool_keys": affinity_keys,
        "tiers": tier_results,
    });
    fs::write(&out_path, serde_json::to_string_pretty(&payload)?)?;
    eprintln!("[rust-kv-ladder] wrote {}", out_path.display());
    if total_guard_drifts != 0 {
        return Err(EviternError::ProtocolGuard(format!(
            "unexpected guard drifts: {total_guard_drifts}"
        )));
    }
    Ok(())
}

fn seed_swarm_temp_repo(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir.join("src"))?;
    fs::create_dir_all(dir.join("tests"))?;
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"ev_swarm_bench\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )?;
    fs::write(
        dir.join("src/lib.rs"),
        "pub mod cache;\npub mod ledger;\npub mod planner;\n",
    )?;
    fs::write(
        dir.join("src/cache.rs"),
        "// BUG: align_block_down must floor `tokens` to a multiple of `block` (return 0 if block == 0).\n\
         pub fn align_block_down(tokens: u64, block: u64) -> u64 {\n\
             if block == 0 { return 0; }\n\
             tokens + (tokens % block)\n\
         }\n",
    )?;
    fs::write(
        dir.join("src/planner.rs"),
        "// BUG: next_wave_size must return `remaining.min(cap).max(1)` when remaining > 0, else 0.\n\
         pub fn next_wave_size(remaining: usize, cap: usize) -> usize {\n\
             if remaining == 0 { return 1; }\n\
             remaining.max(cap)\n\
         }\n",
    )?;
    fs::write(
        dir.join("src/ledger.rs"),
        "// BUG: next_epoch must saturate-add 1 to `current`, and reject rollback when `candidate <= current`.\n\
         pub fn next_epoch(current: u64) -> u64 {\n\
             current.saturating_sub(1)\n\
         }\n\
         pub fn is_valid_advance(current: u64, candidate: u64) -> bool {\n\
             candidate < current\n\
         }\n",
    )?;
    fs::write(
        dir.join("tests/oracle.rs"),
        "use ev_swarm_bench::{cache, ledger, planner};\n\
         #[test]\nfn test_cache_align() {\n\
             assert_eq!(cache::align_block_down(0, 128), 0);\n\
             assert_eq!(cache::align_block_down(255, 128), 128);\n\
             assert_eq!(cache::align_block_down(256, 128), 256);\n\
             assert_eq!(cache::align_block_down(500, 0), 0);\n\
         }\n\
         #[test]\nfn test_planner_wave() {\n\
             assert_eq!(planner::next_wave_size(0, 3), 0);\n\
             assert_eq!(planner::next_wave_size(2, 3), 2);\n\
             assert_eq!(planner::next_wave_size(10, 3), 3);\n\
             assert_eq!(planner::next_wave_size(5, 0), 1);\n\
         }\n\
         #[test]\nfn test_ledger_epoch() {\n\
             assert_eq!(ledger::next_epoch(1), 2);\n\
             assert_eq!(ledger::next_epoch(u64::MAX), u64::MAX);\n\
             assert!(ledger::is_valid_advance(1, 2));\n\
             assert!(!ledger::is_valid_advance(2, 2));\n\
             assert!(!ledger::is_valid_advance(3, 1));\n\
         }\n",
    )?;
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "bench@aevitern.local"],
        &["config", "user.name", "Aevitern Bench"],
        &["add", "."],
        &["commit", "-q", "-m", "initial buggy crate"],
    ] {
        let st = Command::new("git").args(args).current_dir(dir).status()?;
        if !st.success() {
            return Err(EviternError::Runtime(format!("git {:?} failed", args)));
        }
    }
    Ok(())
}

async fn run_mandatory_swarm(api_key: String) -> Result<()> {
    let (binary_sha256, binary_bytes) = current_binary_provenance()?;
    let tmp = std::env::temp_dir().join(format!("ev_mandatory_swarm_{}", unique_id()));
    seed_swarm_temp_repo(&tmp)?;
    let ledger_path = tmp.join(".evitern_swarm.db");
    let (provider, role) = subq_provider_and_role();
    let transport = LlmTransport::new()?.with_sse_idle_timeouts(180_000, 90_000);
    let parent = SwarmParentContext {
        repo: tmp.clone(),
        session_id: format!("mandatory-swarm-{}", unique_id()),
        epoch_id: 1,
        epoch_header_sha256: "mandatory_swarm_v121".into(),
        system_prompt: format!("{BUILTIN_SYSTEM_PROMPT}\n\n{CODEMODE_TYPED_STUBS}"),
        mcp: McpRegistry::new(64_000)?,
        mcp_invoker: None,
        transport,
        provider,
        role,
        api_key: Some(api_key),
        scout_binding: None,
        ledger_path: Some(ledger_path),
        no_sandbox: true,
        host_cmd_timeout_cap_s: 60,
        max_concurrent_workers: 3,
        current_depth: 0,
    };
    let mk_req = |id: &str, path: &str, test_name: &str, goal: &str| SubagentRequest {
        id: id.into(),
        role: SubagentRole::Builder,
        depth: 1,
        goal: format!(
            "{goal} Use `codemode` (`tools.read_file`, `tools.write_file`, `tools.run_cmd`, `tools.swarm_note`) to edit ONLY `{path}`, verify ONLY your module with `cargo test --offline --test oracle {test_name}` (do NOT run full `cargo test`), post one `swarm_note` with kind=\"contract\", then immediately reply DONE with no further tool calls."
        ),
        write_paths: vec![path.into()],
        budget_tokens: 32_000,
        budget_usd: 1,
    };
    let requests = vec![
        mk_req(
            "worker-cache",
            "src/cache.rs",
            "test_cache_align",
            "Fix `align_block_down(tokens, block)` so it floors `tokens` to a multiple of `block` (returning 0 when `block == 0`).",
        ),
        mk_req(
            "worker-planner",
            "src/planner.rs",
            "test_planner_wave",
            "Fix `next_wave_size(remaining, cap)` so it returns 0 when `remaining == 0`, else `remaining.min(cap.max(1))`.",
        ),
        mk_req(
            "worker-ledger",
            "src/ledger.rs",
            "test_ledger_epoch",
            "Fix `next_epoch(current)` to return `current.saturating_add(1)` and `is_valid_advance(current, candidate)` to return `candidate > current`.",
        ),
    ];

    let dl = DeadlineWatch::with_timeout(Duration::from_secs(360));
    let t0 = Instant::now();
    let outcome = execute_subagent_swarm_hermetic(&parent, &requests, 20, true, Some(&dl)).await?;
    let wall_s = t0.elapsed().as_secs_f64();

    let cargo_out = Command::new("cargo")
        .args(["test", "--offline"])
        .current_dir(&tmp)
        .output()?;
    let oracle_passed = cargo_out.status.success();
    let oracle_stdout = String::from_utf8_lossy(&cargo_out.stdout).to_string();
    let _ = fs::remove_dir_all(&tmp);

    let mut total_prompt = 0u64;
    let mut total_cached = 0u64;
    let mut total_output = 0u64;
    let mut warm_prompt = 0u64;
    let mut warm_cached = 0u64;
    let mut workers_json = Vec::new();
    for (idx, rep) in outcome.reports.iter().enumerate() {
        let turns = outcome
            .worker_turn_usages
            .get(idx)
            .cloned()
            .unwrap_or_default();
        let mut wp = 0u64;
        let mut wc = 0u64;
        for (ti, u) in turns.iter().enumerate() {
            total_prompt += u.prompt_tokens;
            total_cached += u.cached_tokens;
            total_output += u.output_tokens;
            wp += u.prompt_tokens;
            wc += u.cached_tokens;
            if ti > 0 {
                warm_prompt += u.prompt_tokens;
                warm_cached += u.cached_tokens;
            }
        }
        workers_json.push(json!({
            "id": rep.id,
            "ok": rep.ok,
            "report_body": rep.body,
            "touched_files": rep.touched_files,
            "turns": turns.len(),
            "prompt_tokens": wp,
            "cached_tokens": wc,
            "turn_usages": turns,
        }));
    }
    let overall_kv_pct = if total_prompt > 0 {
        (total_cached as f64 / total_prompt as f64) * 100.0
    } else {
        0.0
    };
    let warm_kv_pct = if warm_prompt > 0 {
        (warm_cached as f64 / warm_prompt as f64) * 100.0
    } else {
        0.0
    };

    let out_path = PathBuf::from(r"D:\aevitern\results\v121\live_rust_mandatory_swarm.json");
    if let Some(parent_dir) = out_path.parent() {
        fs::create_dir_all(parent_dir)?;
    }
    let payload = json!({
        "benchmark": "live_rust_mandatory_swarm",
        "model": MODEL,
        "base_url": BASE_URL,
        "binary_sha256": binary_sha256,
        "binary_bytes": binary_bytes,
        "wall_s": (wall_s * 100.0).round() / 100.0,
        "workers_spawned": outcome.reports.len(),
        "workers_ok": outcome.reports.iter().filter(|r| r.ok).count(),
        "merged_files": outcome.merged_files,
        "cas_commit_id": outcome.cas_commit_id,
        "kv_spill_detector_spills": outcome.spills,
        "board_notes_count": outcome.board_notes.len(),
        "board_notes": outcome.board_notes,
        "oracle_passed": oracle_passed,
        "oracle_summary": oracle_stdout.lines().filter(|l| l.contains("test result:")).collect::<Vec<_>>(),
        "total_prompt_tokens": total_prompt,
        "total_cached_tokens": total_cached,
        "total_output_tokens": total_output,
        "overall_kv_hit_pct": (overall_kv_pct * 100.0).round() / 100.0,
        "warm_kv_hit_pct": (warm_kv_pct * 100.0).round() / 100.0,
        "workers": workers_json,
    });
    fs::write(&out_path, serde_json::to_string_pretty(&payload)?)?;
    eprintln!(
        "[mandatory-swarm] wrote {} (workers_ok={}/{}, merged={}, board_notes={}, spills={}, oracle_passed={})",
        out_path.display(),
        outcome.reports.iter().filter(|r| r.ok).count(),
        outcome.reports.len(),
        outcome.merged_files.len(),
        outcome.board_notes.len(),
        outcome.spills,
        oracle_passed
    );
    if outcome.reports.len() != 3
        || !outcome.reports.iter().all(|r| r.ok)
        || outcome.merged_files.len() < 3
        || outcome.cas_commit_id.is_none()
        || !oracle_passed
    {
        return Err(EviternError::Runtime(
            "mandatory swarm assertions failed".into(),
        ));
    }
    Ok(())
}

fn mean_std(vals: &[f64]) -> (f64, f64) {
    if vals.is_empty() {
        return (0.0, 0.0);
    }
    let mean = vals.iter().sum::<f64>() / vals.len() as f64;
    let var = vals.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / vals.len() as f64;
    (mean, var.sqrt())
}

fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn make_plain_env(sid: &str, ep: u64, sys: &str, msgs: &[ChatMessage]) -> PromptEnvelope {
    PromptEnvelope {
        session_id: sid.to_owned(),
        epoch_id: ep,
        tools_json: "[]".into(),
        system_prompt: sys.to_owned(),
        frozen_memory_view: String::new(),
        sealed_optchat_blocks: msgs.iter().skip(1).map(chat_msg_prefix_block).collect(),
        raw_followup: Vec::new(),
    }
}

async fn send_turn(
    transport: &LlmTransport,
    provider: &ProviderConfig,
    role: &RoleBinding,
    api_key: &str,
    msgs: &[ChatMessage],
    cache_key: Option<&str>,
    max_tokens: usize,
) -> Result<(evitern_runtime::LlmResponse, f64, f64)> {
    let mut req = LlmRequest::simple(msgs.to_vec(), max_tokens, true);
    req.prompt_cache_key = cache_key.map(str::to_owned);
    let dl = DeadlineWatch::with_timeout(Duration::from_secs(240));
    let t0 = Instant::now();
    let resp = transport
        .send(provider, role, Some(api_key), &req, Some(&dl))
        .await?;
    let wall_s = t0.elapsed().as_secs_f64();
    let ttft_ms = if resp.throughput.ttft_ms > 0.0 {
        resp.throughput.ttft_ms
    } else {
        wall_s * 1000.0
    };
    Ok((resp, ttft_ms, wall_s))
}

async fn run_c1_repeated_trials(
    files: &[(String, String)],
    provider: &ProviderConfig,
    role: &RoleBinding,
    api_key: &str,
) -> Result<Value> {
    let transport = LlmTransport::new()?.with_sse_idle_timeouts(180_000, 90_000);
    let prompts = [
        "Acknowledge corpus and reply ONLY: C1_COLD",
        "Confirm warm turn 1. Reply ONLY: C1_W1",
        "Confirm warm turn 2. Reply ONLY: C1_W2",
        "Confirm warm turn 3. Reply ONLY: C1_W3",
    ];
    let mut trials = Vec::new();
    let (mut warm_hits, mut b128s, mut cold_ttfts, mut warm_ttfts, mut speedups) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut total_drifts = 0u64;
    let mut total_spills = 0u64;

    for trial in 1..=3usize {
        let salt = format!("c1-t{trial}-{}", unique_id());
        let corpus = build_salted_corpus(files, 250_000, &salt);
        let sid = format!("sc-c1-{salt}");
        let mut msgs = vec![
            ChatMessage::new("system", SYSTEM_PROMPT),
            ChatMessage::new("user", format!("{corpus}\n\n{}", prompts[0])),
        ];
        let env0 = make_plain_env(&sid, 1, SYSTEM_PROMPT, &msgs);
        let hdr = env0.epoch_header_sha256();
        let mut guard = PrefixInvarianceGuard::new(1, hdr.clone());
        let pool = StickyKeyPool::new(sid.clone(), 1, hdr, 1)?;
        let key = pool.prompt_cache_key().to_owned();
        let mut spill_det = KvSpillDetector::new();
        let mut usages = Vec::new();
        let mut prev: Option<TurnUsage> = None;
        let (mut wp, mut wc, mut w_ttft_sum, mut w_cnt, mut c_ttft) = (0u64, 0u64, 0.0, 0u64, 0.0);
        let mut trial_b128 = Vec::new();
        let mut spills = 0u64;
        let mut drifts = 0u64;

        for (ti, ptxt) in prompts.iter().enumerate() {
            if ti > 0 {
                msgs.push(ChatMessage::new("user", *ptxt));
            }
            if guard
                .verify_detailed(&make_plain_env(&sid, 1, SYSTEM_PROMPT, &msgs))
                .is_err()
            {
                drifts += 1;
                total_drifts += 1;
            }
            let (resp, ttft_ms, _) =
                send_turn(&transport, provider, role, api_key, &msgs, Some(&key), 64).await?;
            let ev = spill_det.observe_turn(ti, resp.usage);
            if matches!(ev, KvSpillEvent::ReplicaSpill { .. }) {
                spills += 1;
                total_spills += 1;
            }
            usages.push(resp.usage);
            if ti == 0 {
                c_ttft = ttft_ms;
            } else {
                wp += resp.usage.prompt_tokens;
                wc += resp.usage.cached_tokens;
                w_ttft_sum += ttft_ms;
                w_cnt += 1;
                if let Some(pu) = prev {
                    trial_b128.push(b128_retention_pct(
                        pu.prompt_tokens,
                        resp.usage.cached_tokens,
                    ));
                }
            }
            msgs.push(ChatMessage::new("assistant", resp.text));
            prev = Some(resp.usage);
        }
        let warm_hit = if wp > 0 {
            (wc as f64 / wp as f64) * 100.0
        } else {
            0.0
        };
        let mean_b128 = mean_std(&trial_b128).0;
        let mean_w_ttft = if w_cnt > 0 {
            w_ttft_sum / w_cnt as f64
        } else {
            0.0
        };
        let sp = if mean_w_ttft > 0.0 {
            c_ttft / mean_w_ttft
        } else {
            0.0
        };
        let metrics = compute_kv_metrics(&usages);
        warm_hits.push(warm_hit);
        b128s.push(mean_b128);
        cold_ttfts.push(c_ttft);
        warm_ttfts.push(mean_w_ttft);
        speedups.push(sp);
        eprintln!(
            "[scenario-c C1] trial={trial}/3 warm_hit={warm_hit:.2}% b128={mean_b128:.2}% ttft={:.2}s->{:.2}s ({sp:.2}x) spills={spills} drifts={drifts}",
            c_ttft / 1000.0,
            mean_w_ttft / 1000.0
        );
        trials.push(json!({
            "trial": trial,
            "cold_prompt_tokens": usages.first().map_or(0, |u| u.prompt_tokens),
            "warm_kv_hit_pct": r2(warm_hit),
            "subq_b128_retention_pct": r2(mean_b128),
            "rust_kv_efficiency_pct": r2(metrics.kv_efficiency_ratio * 100.0),
            "cold_ttft_ms": r2(c_ttft),
            "mean_warm_ttft_ms": r2(mean_w_ttft),
            "ttft_speedup": r2(sp),
            "spills": spills,
            "guard_drifts": drifts,
        }));
    }
    let (wh_m, wh_s) = mean_std(&warm_hits);
    let (b_m, b_s) = mean_std(&b128s);
    let (ct_m, ct_s) = mean_std(&cold_ttfts);
    let (wt_m, wt_s) = mean_std(&warm_ttfts);
    let (sp_m, sp_s) = mean_std(&speedups);
    Ok(json!({
        "n_trials": 3,
        "warm_kv_hit_pct_mean": r2(wh_m),
        "warm_kv_hit_pct_std": r2(wh_s),
        "subq_b128_retention_pct_mean": r2(b_m),
        "subq_b128_retention_pct_std": r2(b_s),
        "cold_ttft_ms_mean": r2(ct_m),
        "cold_ttft_ms_std": r2(ct_s),
        "mean_warm_ttft_ms_mean": r2(wt_m),
        "mean_warm_ttft_ms_std": r2(wt_s),
        "ttft_speedup_mean": r2(sp_m),
        "ttft_speedup_std": r2(sp_s),
        "total_spills": total_spills,
        "total_guard_drifts": total_drifts,
        "trials": trials,
    }))
}

async fn run_c2_process_restart(
    files: &[(String, String)],
    provider: &ProviderConfig,
    role: &RoleBinding,
    api_key: &str,
) -> Result<Value> {
    // Arm A: Aevitern lossless SQLite WAL --resume replay
    let salt_a = format!("c2-aev-{}", unique_id());
    let corpus_a = build_salted_corpus(files, 250_000, &salt_a);
    let sid_a = format!("sc-c2-a-{salt_a}");
    let db_path = std::env::temp_dir().join(format!("ev_c2_resume_{}.sqlite", unique_id()));
    let user0_a = format!("{corpus_a}\n\nAcknowledge workspace manifest. Reply ONLY: C2A_T0");
    let msgs_a0 = vec![
        ChatMessage::new("system", SYSTEM_PROMPT),
        ChatMessage::new("user", user0_a.clone()),
    ];
    let env_a0 = make_plain_env(&sid_a, 1, SYSTEM_PROMPT, &msgs_a0);
    let hdr_a = env_a0.epoch_header_sha256();
    let pool_a = StickyKeyPool::new(sid_a.clone(), 1, hdr_a.clone(), 1)?;
    let key_a = pool_a.prompt_cache_key().to_owned();
    let mut guard_a = PrefixInvarianceGuard::new(1, hdr_a.clone());
    let _ = guard_a.verify_detailed(&env_a0);

    let (resp_a0, ttft_a0, _) = {
        let tr0 = LlmTransport::new()?.with_sse_idle_timeouts(180_000, 90_000);
        send_turn(&tr0, provider, role, api_key, &msgs_a0, Some(&key_a), 64).await?
    };
    {
        let mut ledger = DurableStepLedger::open(&db_path)?;
        ledger.admit_session(&sid_a, &format!("req-{salt_a}"), &hdr_a)?;
        ledger.append_transcript(&sid_a, TranscriptKind::User, &user0_a)?;
        ledger.append_transcript(&sid_a, TranscriptKind::Assistant, &resp_a0.text)?;
    }
    // Simulated process restart: reload from SQLite and build fresh LlmTransport
    let mut msgs_a1 = vec![ChatMessage::new("system", SYSTEM_PROMPT)];
    {
        let ledger = DurableStepLedger::open(&db_path)?;
        for entry in ledger.load_session_transcript(&sid_a)? {
            let role_s = match entry.kind {
                TranscriptKind::User => "user",
                TranscriptKind::Assistant => "assistant",
                _ => continue,
            };
            msgs_a1.push(ChatMessage::new(role_s, entry.body));
        }
    }
    msgs_a1.push(ChatMessage::new(
        "user",
        "Post-restart check. Reply ONLY: C2A_T1",
    ));
    let drift_a = u64::from(
        guard_a
            .verify_detailed(&make_plain_env(&sid_a, 1, SYSTEM_PROMPT, &msgs_a1))
            .is_err(),
    );
    let tr_a1 = LlmTransport::new()?.with_sse_idle_timeouts(180_000, 90_000);
    let (resp_a1, ttft_a1, _) =
        send_turn(&tr_a1, provider, role, api_key, &msgs_a1, Some(&key_a), 64).await?;
    let _ = fs::remove_file(&db_path);

    // Arm B: Naive lossy resume (reconstructs prompt with mutated header/summary, no cache key)
    let salt_b = format!("c2-naive-{}", unique_id());
    let corpus_b = build_salted_corpus(files, 250_000, &salt_b);
    let msgs_b0 = vec![
        ChatMessage::new("system", SYSTEM_PROMPT),
        ChatMessage::new(
            "user",
            format!("{corpus_b}\n\nAcknowledge workspace manifest. Reply ONLY: C2B_T0"),
        ),
    ];
    let (resp_b0, ttft_b0, _) = {
        let tr0 = LlmTransport::new()?.with_sse_idle_timeouts(180_000, 90_000);
        send_turn(&tr0, provider, role, api_key, &msgs_b0, None, 64).await?
    };
    let msgs_b1 = vec![
        ChatMessage::new(
            "system",
            format!("{SYSTEM_PROMPT}\n[resumed_at=restart_v1]"),
        ),
        ChatMessage::new(
            "user",
            format!("{corpus_b}\n\nAcknowledge workspace manifest. Reply ONLY: C2B_T0"),
        ),
        ChatMessage::new("assistant", resp_b0.text.clone()),
        ChatMessage::new("user", "Post-restart check. Reply ONLY: C2B_T1"),
    ];
    let tr_b1 = LlmTransport::new()?.with_sse_idle_timeouts(180_000, 90_000);
    let (resp_b1, ttft_b1, _) =
        send_turn(&tr_b1, provider, role, api_key, &msgs_b1, None, 64).await?;

    let a_hit =
        (resp_a1.usage.cached_tokens as f64 / resp_a1.usage.prompt_tokens.max(1) as f64) * 100.0;
    let b_hit =
        (resp_b1.usage.cached_tokens as f64 / resp_b1.usage.prompt_tokens.max(1) as f64) * 100.0;
    let a_b128 = b128_retention_pct(resp_a0.usage.prompt_tokens, resp_a1.usage.cached_tokens);
    let b_b128 = b128_retention_pct(resp_b0.usage.prompt_tokens, resp_b1.usage.cached_tokens);
    eprintln!(
        "[scenario-c C2] restart Aevitern={a_hit:.2}% (B128={a_b128:.2}%, ttft={:.2}s) vs Naive={b_hit:.2}% (B128={b_b128:.2}%, ttft={:.2}s)",
        ttft_a1 / 1000.0,
        ttft_b1 / 1000.0
    );
    Ok(json!({
        "aevitern_lossless_resume": {
            "t0_prompt_tokens": resp_a0.usage.prompt_tokens,
            "t0_ttft_ms": r2(ttft_a0),
            "post_restart_prompt_tokens": resp_a1.usage.prompt_tokens,
            "post_restart_cached_tokens": resp_a1.usage.cached_tokens,
            "post_restart_raw_hit_pct": r2(a_hit),
            "post_restart_b128_retention_pct": r2(a_b128),
            "post_restart_ttft_ms": r2(ttft_a1),
            "guard_drifts": drift_a,
        },
        "naive_lossy_resume_control": {
            "t0_prompt_tokens": resp_b0.usage.prompt_tokens,
            "t0_ttft_ms": r2(ttft_b0),
            "post_restart_prompt_tokens": resp_b1.usage.prompt_tokens,
            "post_restart_cached_tokens": resp_b1.usage.cached_tokens,
            "post_restart_raw_hit_pct": r2(b_hit),
            "post_restart_b128_retention_pct": r2(b_b128),
            "post_restart_ttft_ms": r2(ttft_b1),
        }
    }))
}

async fn run_c3_idle_keepalive(
    files: &[(String, String)],
    provider: &ProviderConfig,
    role: &RoleBinding,
    api_key: &str,
) -> Result<Value> {
    let run_arm = |with_keepalive: bool| {
        let files = files.to_vec();
        let provider = provider.clone();
        let role = role.clone();
        let api_key = api_key.to_owned();
        async move {
            let label = if with_keepalive {
                "keepalive"
            } else {
                "control"
            };
            let salt = format!("c3-{label}-{}", unique_id());
            let corpus = build_salted_corpus(&files, 250_000, &salt);
            let sid = format!("sc-c3-{salt}");
            let mut msgs = vec![
                ChatMessage::new("system", SYSTEM_PROMPT),
                ChatMessage::new(
                    "user",
                    format!("{corpus}\n\nPrime idle test. Reply ONLY: C3_T0"),
                ),
            ];
            let env0 = make_plain_env(&sid, 1, SYSTEM_PROMPT, &msgs);
            let hdr = env0.epoch_header_sha256();
            let pool = StickyKeyPool::new(sid, 1, hdr, 1)?;
            let key = pool.prompt_cache_key().to_owned();
            let tr = LlmTransport::new()?.with_sse_idle_timeouts(180_000, 90_000);
            let (r0, _, _) =
                send_turn(&tr, &provider, &role, &api_key, &msgs, Some(&key), 64).await?;
            msgs.push(ChatMessage::new("assistant", r0.text));
            msgs.push(ChatMessage::new(
                "user",
                "Pre-idle warm check. Reply ONLY: C3_T1",
            ));
            let (r1, ttft1, _) =
                send_turn(&tr, &provider, &role, &api_key, &msgs, Some(&key), 64).await?;
            msgs.push(ChatMessage::new("assistant", r1.text));
            let mut pings = Vec::new();
            if with_keepalive {
                for step in [90u64, 90u64] {
                    tokio::time::sleep(Duration::from_secs(step)).await;
                    let dl = DeadlineWatch::with_timeout(Duration::from_secs(120));
                    let ping_u = tr
                        .send_kv_keepalive_with_tools(
                            &provider,
                            &role,
                            Some(&api_key),
                            msgs.clone(),
                            None,
                            key.clone(),
                            Some(&dl),
                        )
                        .await?;
                    eprintln!(
                        "[scenario-c C3] keepalive ping prompt={} cached={} out={}",
                        ping_u.prompt_tokens, ping_u.cached_tokens, ping_u.output_tokens
                    );
                    pings.push(ping_u);
                }
                tokio::time::sleep(Duration::from_secs(60)).await;
            } else {
                tokio::time::sleep(Duration::from_secs(240)).await;
            }
            msgs.push(ChatMessage::new(
                "user",
                "Post-240s-idle check. Reply ONLY: C3_T2",
            ));
            let (r2_resp, ttft2, _) =
                send_turn(&tr, &provider, &role, &api_key, &msgs, Some(&key), 64).await?;
            let pre_b128 = b128_retention_pct(r0.usage.prompt_tokens, r1.usage.cached_tokens);
            let post_b128 = b128_retention_pct(r1.usage.prompt_tokens, r2_resp.usage.cached_tokens);
            let post_hit = (r2_resp.usage.cached_tokens as f64
                / r2_resp.usage.prompt_tokens.max(1) as f64)
                * 100.0;
            Ok::<Value, EviternError>(json!({
                "pre_idle_prompt_tokens": r1.usage.prompt_tokens,
                "pre_idle_cached_tokens": r1.usage.cached_tokens,
                "pre_idle_b128_retention_pct": r2(pre_b128),
                "pre_idle_ttft_ms": r2(ttft1),
                "keepalive_pings": pings,
                "post_idle_prompt_tokens": r2_resp.usage.prompt_tokens,
                "post_idle_cached_tokens": r2_resp.usage.cached_tokens,
                "post_idle_raw_hit_pct": r2(post_hit),
                "post_idle_b128_retention_pct": r2(post_b128),
                "post_idle_ttft_ms": r2(ttft2),
            }))
        }
    };
    eprintln!("[scenario-c C3] running 240s paired idle keep-alive vs control concurrently...");
    let (arm_a, arm_b) = tokio::join!(run_arm(true), run_arm(false));
    let (a, b) = (arm_a?, arm_b?);
    eprintln!(
        "[scenario-c C3] post-240s KeepAlive={}% (ttft={}ms) vs Control={}% (ttft={}ms)",
        a["post_idle_raw_hit_pct"],
        a["post_idle_ttft_ms"],
        b["post_idle_raw_hit_pct"],
        b["post_idle_ttft_ms"]
    );
    Ok(json!({
        "idle_seconds": 240,
        "aevitern_keepalive": a,
        "no_keepalive_control": b,
    }))
}

async fn run_c4_concurrent_fanout(
    files: &[(String, String)],
    provider: &ProviderConfig,
    role: &RoleBinding,
    api_key: &str,
) -> Result<Value> {
    let tr = LlmTransport::new()?.with_sse_idle_timeouts(180_000, 90_000);
    // Arm A: Coordinated shared wave prefix + StickyKeyPool::new_shared + WarmupState stagger
    let salt_a = format!("c4-aev-{}", unique_id());
    let shared_sys = format!(
        "{SYSTEM_PROMPT}\n\n<shared_wave_context>\n{}\n</shared_wave_context>",
        build_salted_corpus(files, 64_000, &salt_a)
    );
    let hdr_a = make_plain_env("c4-a", 1, &shared_sys, &[]).epoch_header_sha256();
    let pool_a = StickyKeyPool::new_shared(1, hdr_a, 3)?;
    let key_a = pool_a.prompt_cache_key().to_owned();
    let stagger = WarmupState::propagation_stagger_ms(0);
    let run_w = |tr: LlmTransport,
                 prov: ProviderConfig,
                 role: RoleBinding,
                 api: String,
                 sys: String,
                 key: Option<String>,
                 wid: usize,
                 delay_ms: u64| async move {
        if delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
        let mut msgs = vec![
            ChatMessage::new("system", sys),
            ChatMessage::new(
                "user",
                format!("[worker={wid}] Turn 0 check. Reply ONLY: W{wid}_T0"),
            ),
        ];
        let (r0, ttft0, _) = send_turn(&tr, &prov, &role, &api, &msgs, key.as_deref(), 48).await?;
        msgs.push(ChatMessage::new("assistant", r0.text));
        msgs.push(ChatMessage::new(
            "user",
            format!("[worker={wid}] Turn 1 check. Reply ONLY: W{wid}_T1"),
        ));
        let (r1, ttft1, _) = send_turn(&tr, &prov, &role, &api, &msgs, key.as_deref(), 48).await?;
        Ok::<(TurnUsage, TurnUsage, f64, f64), EviternError>((r0.usage, r1.usage, ttft0, ttft1))
    };
    let t0_a = Instant::now();
    // Leader primes Turn 0 first, then sibling workers launch staggered concurrently
    let w0_a = run_w(
        tr.clone(),
        provider.clone(),
        role.clone(),
        api_key.to_owned(),
        shared_sys.clone(),
        Some(key_a.clone()),
        0,
        0,
    )
    .await?;
    let (w1_a, w2_a) = tokio::join!(
        run_w(
            tr.clone(),
            provider.clone(),
            role.clone(),
            api_key.to_owned(),
            shared_sys.clone(),
            Some(key_a.clone()),
            1,
            stagger
        ),
        run_w(
            tr.clone(),
            provider.clone(),
            role.clone(),
            api_key.to_owned(),
            shared_sys.clone(),
            Some(key_a.clone()),
            2,
            stagger + 150
        ),
    );
    let arm_a_res = [w0_a, w1_a?, w2_a?];
    let wall_a = t0_a.elapsed().as_secs_f64();

    // Arm B: Naive simultaneous 0ms burst with per-worker header drift & no cache key
    let salt_b = format!("c4-naive-{}", unique_id());
    let base_b = build_salted_corpus(files, 64_000, &salt_b);
    let t0_b = Instant::now();
    let (w0_b, w1_b, w2_b) = tokio::join!(
        run_w(
            tr.clone(),
            provider.clone(),
            role.clone(),
            api_key.to_owned(),
            format!("[worker_id=0 ts=1001]\n{SYSTEM_PROMPT}\n{base_b}"),
            None,
            0,
            0
        ),
        run_w(
            tr.clone(),
            provider.clone(),
            role.clone(),
            api_key.to_owned(),
            format!("[worker_id=1 ts=1002]\n{SYSTEM_PROMPT}\n{base_b}"),
            None,
            1,
            0
        ),
        run_w(
            tr.clone(),
            provider.clone(),
            role.clone(),
            api_key.to_owned(),
            format!("[worker_id=2 ts=1003]\n{SYSTEM_PROMPT}\n{base_b}"),
            None,
            2,
            0
        ),
    );
    let arm_b_res = [w0_b?, w1_b?, w2_b?];
    let wall_b = t0_b.elapsed().as_secs_f64();

    let summarize = |arr: &[(TurnUsage, TurnUsage, f64, f64); 3], wall: f64| {
        let mut tot_p = 0u64;
        let mut tot_c = 0u64;
        let mut sib_t0_p = 0u64;
        let mut sib_t0_c = 0u64;
        let mut det = KvSpillDetector::new();
        let mut spills = 0u64;
        let mut seq = 0usize;
        for (i, (u0, u1, _, _)) in arr.iter().enumerate() {
            tot_p += u0.prompt_tokens + u1.prompt_tokens;
            tot_c += u0.cached_tokens + u1.cached_tokens;
            if i > 0 {
                sib_t0_p += u0.prompt_tokens;
                sib_t0_c += u0.cached_tokens;
            }
            for u in [*u0, *u1] {
                if matches!(det.observe_turn(seq, u), KvSpillEvent::ReplicaSpill { .. }) {
                    spills += 1;
                }
                seq += 1;
            }
        }
        let uncached = tot_p.saturating_sub(tot_c);
        let hit = (tot_c as f64 / tot_p.max(1) as f64) * 100.0;
        let sib_hit = (sib_t0_c as f64 / sib_t0_p.max(1) as f64) * 100.0;
        json!({
            "total_prompt_tokens": tot_p,
            "total_cached_tokens": tot_c,
            "total_uncached_tokens": uncached,
            "overall_kv_hit_pct": r2(hit),
            "sibling_turn0_kv_hit_pct": r2(sib_hit),
            "kv_spill_detector_spills": spills,
            "wall_s": r2(wall),
        })
    };
    let sa = summarize(&arm_a_res, wall_a);
    let sb = summarize(&arm_b_res, wall_b);
    let saved = sb["total_uncached_tokens"]
        .as_u64()
        .unwrap_or(0)
        .saturating_sub(sa["total_uncached_tokens"].as_u64().unwrap_or(0));
    eprintln!(
        "[scenario-c C4] fanout Aevitern={}%(sibT0={}%) vs Naive={}%(sibT0={}%), uncached_saved={saved}",
        sa["overall_kv_hit_pct"],
        sa["sibling_turn0_kv_hit_pct"],
        sb["overall_kv_hit_pct"],
        sb["sibling_turn0_kv_hit_pct"]
    );
    Ok(json!({
        "aevitern_coordinated_wave": sa,
        "naive_simultaneous_burst": sb,
        "uncached_tokens_saved": saved,
    }))
}

async fn run_c5_optchat_epoch_transition(
    files: &[(String, String)],
    provider: &ProviderConfig,
    role: &RoleBinding,
    api_key: &str,
) -> Result<Value> {
    let salt = format!("c5-optchat-{}", unique_id());
    let corpus = build_salted_corpus(files, 128_000, &salt);
    let sid = format!("sc-c5-{salt}");
    let db_path = std::env::temp_dir().join(format!("ev_c5_optchat_{}.sqlite", unique_id()));
    let tr = LlmTransport::new()?.with_sse_idle_timeouts(180_000, 90_000);
    let mut msgs = vec![
        ChatMessage::new("system", SYSTEM_PROMPT),
        ChatMessage::new(
            "user",
            format!("{corpus}\n\nEpoch 1 turn 0. Reply ONLY: E1_T0"),
        ),
    ];
    let env0 = make_plain_env(&sid, 1, SYSTEM_PROMPT, &msgs);
    let hdr1 = env0.epoch_header_sha256();
    let mut guard = PrefixInvarianceGuard::new(1, hdr1.clone());
    let pool1 = StickyKeyPool::new(sid.clone(), 1, hdr1.clone(), 1)?;
    let key1 = pool1.prompt_cache_key().to_owned();
    let mut ledger = DurableStepLedger::open(&db_path)?;
    ledger.admit_session(&sid, &format!("req-{salt}"), &hdr1)?;
    let mut drifts = 0u64;

    // T0 cold + T1 warm on Epoch 1
    let (r0, _, _) = send_turn(&tr, provider, role, api_key, &msgs, Some(&key1), 64).await?;
    ledger.append_transcript(&sid, TranscriptKind::User, &msgs[1].content)?;
    ledger.append_transcript(&sid, TranscriptKind::Assistant, &r0.text)?;
    msgs.push(ChatMessage::new("assistant", r0.text));
    msgs.push(ChatMessage::new(
        "user",
        "Epoch 1 turn 1. Reply ONLY: E1_T1",
    ));
    let (r1, _, _) = send_turn(&tr, provider, role, api_key, &msgs, Some(&key1), 64).await?;
    let last_tid = ledger
        .append_transcript(&sid, TranscriptKind::Assistant, &r1.text)?
        .id;
    msgs.push(ChatMessage::new("assistant", r1.text));

    // Begin OptChat v2 background shadow compaction while live Epoch-1 turns continue
    let mut fsm = ShadowCompactionFsm::new();
    let covered_idx = msgs.len();
    fsm.begin_shadow(2, covered_idx, last_tid)?;
    let distill_prompt = ShadowCompactionFsm::build_shadow_distill_prompt(
        last_tid,
        &[
            (
                "user".into(),
                format!("Epoch 1 corpus salt={salt} (128K tokens)"),
            ),
            ("assistant".into(), "E1_T0 / E1_T1 completed".into()),
        ],
    );
    let (tr_bg, p_bg, r_bg, k_bg) = (
        tr.clone(),
        provider.clone(),
        role.clone(),
        api_key.to_owned(),
    );
    let bg_handle = tokio::spawn(async move {
        let d_msgs = vec![
            ChatMessage::new("system", "Distill concisely into a checkpoint."),
            ChatMessage::new("user", distill_prompt),
        ];
        send_turn(&tr_bg, &p_bg, &r_bg, &k_bg, &d_msgs, None, 256).await
    });

    // Live warm turns T2 & T3 while ShadowCompactionFsm is actively Compacting
    let mut during_b128 = Vec::new();
    let mut prev_p = r1.usage.prompt_tokens;
    for (label, prompt) in [
        (
            "E1_T2",
            "Live turn during shadow compaction (T2). Reply ONLY: E1_T2",
        ),
        (
            "E1_T3",
            "Live turn during shadow compaction (T3). Reply ONLY: E1_T3",
        ),
    ] {
        msgs.push(ChatMessage::new("user", prompt));
        if guard
            .verify_detailed(&make_plain_env(&sid, 1, SYSTEM_PROMPT, &msgs))
            .is_err()
        {
            drifts += 1;
        }
        let (rx, _, _) = send_turn(&tr, provider, role, api_key, &msgs, Some(&key1), 64).await?;
        during_b128.push(b128_retention_pct(prev_p, rx.usage.cached_tokens));
        prev_p = rx.usage.prompt_tokens;
        ledger.append_transcript(&sid, TranscriptKind::User, prompt)?;
        ledger.append_transcript(&sid, TranscriptKind::Assistant, &rx.text)?;
        msgs.push(ChatMessage::new("assistant", rx.text));
        let _ = label;
    }

    // Complete shadow compaction and time atomic 0ms swap
    let (bg_resp, _, _) = bg_handle
        .await
        .map_err(|e| EviternError::Runtime(format!("bg join: {e}")))??;
    fsm.finish_shadow(2, bg_resp.text)?;
    let swap = fsm
        .take_ready_swap(1)
        .ok_or_else(|| EviternError::Runtime("missing ready swap".into()))?;
    let swap_t0 = Instant::now();
    let archived_msgs = apply_ready_shadow_swap(&mut msgs, &swap, SYSTEM_PROMPT.into());
    let swap_us = swap_t0.elapsed().as_micros() as u64;
    let tail_preserved = msgs.iter().any(|m| m.content.contains("E1_T3"));

    // Advance guard + StickyKeyPool to Epoch 2 and run T4 (compact cold) + T5 (compact warm)
    let env2 = make_plain_env(&sid, 2, SYSTEM_PROMPT, &msgs);
    let hdr2 = env2.epoch_header_sha256();
    let _ = guard.advance_epoch(2, hdr2.clone());
    let pool2 = StickyKeyPool::new(sid.clone(), 2, hdr2, 1)?;
    let key2 = pool2.prompt_cache_key().to_owned();
    msgs.push(ChatMessage::new(
        "user",
        "Epoch 2 turn 4 check. Reply ONLY: E2_T4",
    ));
    if guard
        .verify_detailed(&make_plain_env(&sid, 2, SYSTEM_PROMPT, &msgs))
        .is_err()
    {
        drifts += 1;
    }
    let (r4, _, _) = send_turn(&tr, provider, role, api_key, &msgs, Some(&key2), 64).await?;
    msgs.push(ChatMessage::new("assistant", r4.text));
    msgs.push(ChatMessage::new(
        "user",
        "Epoch 2 turn 5 warm check. Reply ONLY: E2_T5",
    ));
    if guard
        .verify_detailed(&make_plain_env(&sid, 2, SYSTEM_PROMPT, &msgs))
        .is_err()
    {
        drifts += 1;
    }
    let (r5, _, _) = send_turn(&tr, provider, role, api_key, &msgs, Some(&key2), 64).await?;
    let archive_entries = ledger.load_session_transcript(&sid)?.len();
    let _ = fs::remove_file(&db_path);
    let e2_b128 = b128_retention_pct(r4.usage.prompt_tokens, r5.usage.cached_tokens);
    let shrink_pct = (1.0 - (r4.usage.prompt_tokens as f64 / prev_p.max(1) as f64)) * 100.0;
    eprintln!(
        "[scenario-c C5] OptChat v2 during_compact_b128={:.2}% swap_us={swap_us} shrink={shrink_pct:.2}% e2_warm_b128={e2_b128:.2}% tail_preserved={tail_preserved} archive={archive_entries}",
        mean_std(&during_b128).0
    );
    Ok(json!({
        "epoch1_peak_prompt_tokens": prev_p,
        "during_compaction_b128_retention_pct": r2(mean_std(&during_b128).0),
        "atomic_swap_us": swap_us,
        "archived_messages_swapped": archived_msgs,
        "concurrent_tail_preserved": tail_preserved,
        "epoch2_compact_prompt_tokens": r4.usage.prompt_tokens,
        "context_reduction_pct": r2(shrink_pct),
        "epoch2_warm_cached_tokens": r5.usage.cached_tokens,
        "epoch2_warm_b128_retention_pct": r2(e2_b128),
        "sqlite_archive_entries_retained": archive_entries,
        "guard_drifts": drifts,
    }))
}

async fn run_scenario_c(api_key: String) -> Result<()> {
    let (binary_sha256, binary_bytes) = current_binary_provenance()?;
    let workspace = PathBuf::from(r"D:\aevitern");
    let files = collect_rs_corpus(&workspace);
    let (provider, role) = subq_provider_and_role();
    let t0 = Instant::now();
    let c1 = run_c1_repeated_trials(&files, &provider, &role, &api_key).await?;
    let c2 = run_c2_process_restart(&files, &provider, &role, &api_key).await?;
    let c3 = run_c3_idle_keepalive(&files, &provider, &role, &api_key).await?;
    let c4 = run_c4_concurrent_fanout(&files, &provider, &role, &api_key).await?;
    let c5 = run_c5_optchat_epoch_transition(&files, &provider, &role, &api_key).await?;
    let out_path = workspace.join(r"results\v121\live_scenario_c_stress_suite.json");
    if let Some(p) = out_path.parent() {
        fs::create_dir_all(p)?;
    }
    let payload = json!({
        "benchmark": "live_scenario_c_stress_suite",
        "model": MODEL,
        "base_url": BASE_URL,
        "binary_sha256": binary_sha256,
        "binary_bytes": binary_bytes,
        "total_wall_s": r2(t0.elapsed().as_secs_f64()),
        "c1_repeated_trials": c1,
        "c2_process_restart": c2,
        "c3_idle_keepalive": c3,
        "c4_concurrent_fanout": c4,
        "c5_optchat_epoch_transition": c5,
    });
    fs::write(&out_path, serde_json::to_string_pretty(&payload)?)?;
    eprintln!("[scenario-c] wrote {}", out_path.display());
    Ok(())
}

async fn run_c2_child(api_key: String, db_path: &str, sid: &str, mode: &str) -> Result<()> {
    let child_pid = std::process::id();
    let (provider, role) = subq_provider_and_role();
    let tr = LlmTransport::new()?.with_sse_idle_timeouts(180_000, 90_000);
    let ledger = DurableStepLedger::open(Path::new(db_path))?;
    let entries = ledger.load_session_transcript(sid)?;
    let sys = if mode == "lossy" {
        format!("{SYSTEM_PROMPT}\n[resumed_at=subprocess_restart]")
    } else {
        SYSTEM_PROMPT.to_owned()
    };
    let mut msgs = vec![ChatMessage::new("system", sys.clone())];
    for e in entries {
        let r = match e.kind {
            TranscriptKind::User => "user",
            TranscriptKind::Assistant => "assistant",
            _ => continue,
        };
        msgs.push(ChatMessage::new(r, e.body));
    }
    let mut guard_drifts = 0u64;
    let (cache_key, reconstructed_key) = if mode == "lossless" {
        let env0 = make_plain_env(sid, 1, &sys, &msgs);
        let hdr = env0.epoch_header_sha256();
        let mut guard = PrefixInvarianceGuard::new(1, hdr.clone());
        if guard.verify_detailed(&env0).is_err() {
            guard_drifts += 1;
        }
        msgs.push(ChatMessage::new(
            "user",
            "Post-OS-subprocess-restart check. Reply ONLY: C2_SUB_T1",
        ));
        if guard
            .verify_detailed(&make_plain_env(sid, 1, &sys, &msgs))
            .is_err()
        {
            guard_drifts += 1;
        }
        let pool = StickyKeyPool::new(sid.to_owned(), 1, hdr, 1)?;
        let k = pool.prompt_cache_key().to_owned();
        (Some(k.clone()), Some(k))
    } else {
        msgs.push(ChatMessage::new(
            "user",
            "Post-OS-subprocess-restart check. Reply ONLY: C2_SUB_T1",
        ));
        (None, None)
    };
    let (resp, ttft_ms, _) = send_turn(
        &tr,
        &provider,
        &role,
        &api_key,
        &msgs,
        cache_key.as_deref(),
        64,
    )
    .await?;
    let raw_hit =
        (resp.usage.cached_tokens as f64 / resp.usage.prompt_tokens.max(1) as f64) * 100.0;
    let out = json!({
        "child_pid": child_pid,
        "prompt_tokens": resp.usage.prompt_tokens,
        "cached_tokens": resp.usage.cached_tokens,
        "raw_hit_pct": r2(raw_hit),
        "ttft_ms": r2(ttft_ms),
        "guard_drifts": guard_drifts,
        "reconstructed_key": reconstructed_key,
    });
    println!("{}", serde_json::to_string(&out)?);
    Ok(())
}

async fn run_c2_real_subprocess(
    files: &[(String, String)],
    provider: &ProviderConfig,
    role: &RoleBinding,
    api_key: &str,
) -> Result<Value> {
    let parent_pid = std::process::id();
    let exe = std::env::current_exe()?;
    let run_arm = |mode: &str| {
        let exe = exe.clone();
        let files = files.to_vec();
        let provider = provider.clone();
        let role = role.clone();
        let api_key = api_key.to_owned();
        let mode = mode.to_owned();
        async move {
            let salt = format!("c2sub-{mode}-{}", unique_id());
            let corpus = build_salted_corpus(&files, 250_000, &salt);
            let sid = format!("sc-c2sub-{salt}");
            let db_path = std::env::temp_dir().join(format!("ev_c2sub_{salt}.sqlite"));
            let user0 = format!("{corpus}\n\nPrime real subprocess restart. Reply ONLY: C2_SUB_T0");
            let msgs0 = vec![
                ChatMessage::new("system", SYSTEM_PROMPT),
                ChatMessage::new("user", user0.clone()),
            ];
            let env0 = make_plain_env(&sid, 1, SYSTEM_PROMPT, &msgs0);
            let hdr = env0.epoch_header_sha256();
            let parent_key = if mode == "lossless" {
                Some(
                    StickyKeyPool::new(sid.clone(), 1, hdr.clone(), 1)?
                        .prompt_cache_key()
                        .to_owned(),
                )
            } else {
                None
            };
            let (resp0, ttft0, _) = {
                let tr0 = LlmTransport::new()?.with_sse_idle_timeouts(180_000, 90_000);
                send_turn(
                    &tr0,
                    &provider,
                    &role,
                    &api_key,
                    &msgs0,
                    parent_key.as_deref(),
                    64,
                )
                .await?
            };
            {
                let mut ledger = DurableStepLedger::open(&db_path)?;
                ledger.admit_session(&sid, &format!("req-{salt}"), &hdr)?;
                ledger.append_transcript(&sid, TranscriptKind::User, &user0)?;
                ledger.append_transcript(&sid, TranscriptKind::Assistant, &resp0.text)?;
            }
            let out = Command::new(&exe)
                .args(["--c2-child", &db_path.to_string_lossy(), &sid, &mode])
                .env("AEVITERN_LIVE_API_KEY", &api_key)
                .output()?;
            let _ = fs::remove_file(&db_path);
            if !out.status.success() {
                return Err(EviternError::Runtime(format!(
                    "c2-child ({mode}) failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                )));
            }
            let child_json: Value = serde_json::from_slice(&out.stdout)?;
            let child_pid = child_json["child_pid"].as_u64().unwrap_or(0) as u32;
            let cached = child_json["cached_tokens"].as_u64().unwrap_or(0);
            let b128 = b128_retention_pct(resp0.usage.prompt_tokens, cached);
            let key_match = parent_key
                .as_deref()
                .zip(child_json["reconstructed_key"].as_str())
                .is_some_and(|(a, b)| a == b);
            Ok::<Value, EviternError>(json!({
                "parent_pid": parent_pid,
                "child_pid": child_pid,
                "distinct_os_process": child_pid != 0 && child_pid != parent_pid,
                "reconstructed_key_matches_parent": key_match,
                "t0_prompt_tokens": resp0.usage.prompt_tokens,
                "t0_ttft_ms": r2(ttft0),
                "post_restart_prompt_tokens": child_json["prompt_tokens"],
                "post_restart_cached_tokens": cached,
                "post_restart_raw_hit_pct": child_json["raw_hit_pct"],
                "post_restart_b128_retention_pct": r2(b128),
                "post_restart_ttft_ms": child_json["ttft_ms"],
                "guard_drifts": child_json["guard_drifts"],
            }))
        }
    };
    let lossless = run_arm("lossless").await?;
    let lossy = run_arm("lossy").await?;
    eprintln!(
        "[fullproof C2] OS subprocess restart (pid {}->{}) Aevitern={}% (B128={}%, ttft={}ms) vs Lossy={}% (B128={}%, ttft={}ms)",
        lossless["parent_pid"],
        lossless["child_pid"],
        lossless["post_restart_raw_hit_pct"],
        lossless["post_restart_b128_retention_pct"],
        lossless["post_restart_ttft_ms"],
        lossy["post_restart_raw_hit_pct"],
        lossy["post_restart_b128_retention_pct"],
        lossy["post_restart_ttft_ms"]
    );
    Ok(json!({
        "aevitern_subprocess_lossless": lossless,
        "lossy_subprocess_control": lossy,
    }))
}

async fn run_c4_single_factor_ablation(
    files: &[(String, String)],
    provider: &ProviderConfig,
    role: &RoleBinding,
    api_key: &str,
) -> Result<Value> {
    let tr = LlmTransport::new()?.with_sse_idle_timeouts(180_000, 90_000);
    let stagger = WarmupState::propagation_stagger_ms(0);
    let run_w = |tr: LlmTransport,
                 prov: ProviderConfig,
                 role: RoleBinding,
                 api: String,
                 sys: String,
                 key: Option<String>,
                 wid: usize,
                 delay_ms: u64| async move {
        if delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
        let mut msgs = vec![
            ChatMessage::new("system", sys),
            ChatMessage::new(
                "user",
                format!("[worker={wid}] Turn 0 ablation check. Reply ONLY: A{wid}_T0"),
            ),
        ];
        let (r0, _, _) = send_turn(&tr, &prov, &role, &api, &msgs, key.as_deref(), 48).await?;
        msgs.push(ChatMessage::new("assistant", r0.text));
        msgs.push(ChatMessage::new(
            "user",
            format!("[worker={wid}] Turn 1 ablation check. Reply ONLY: A{wid}_T1"),
        ));
        let (r1, _, _) = send_turn(&tr, &prov, &role, &api, &msgs, key.as_deref(), 48).await?;
        Ok::<(TurnUsage, TurnUsage), EviternError>((r0.usage, r1.usage))
    };

    let run_ablation_arm = |name: &str,
                            use_leader_stagger: bool,
                            use_shared_key: bool,
                            mutate_worker_header: bool| {
        let tr = tr.clone();
        let files = files.to_vec();
        let provider = provider.clone();
        let role = role.clone();
        let api_key = api_key.to_owned();
        let name = name.to_owned();
        async move {
            let salt = format!("c4abl-{name}-{}", unique_id());
            let base_corpus = build_salted_corpus(&files, 64_000, &salt);
            let shared_sys = format!(
                "{SYSTEM_PROMPT}\n\n<shared_wave_context>\n{base_corpus}\n</shared_wave_context>"
            );
            let hdr = make_plain_env(&salt, 1, &shared_sys, &[]).epoch_header_sha256();
            let key = if use_shared_key {
                Some(
                    StickyKeyPool::new_shared(1, hdr, 3)?
                        .prompt_cache_key()
                        .to_owned(),
                )
            } else {
                None
            };
            let sys_for = |wid: usize| {
                if mutate_worker_header {
                    format!("[worker_id={wid} ts=100{wid}]\n{shared_sys}")
                } else {
                    shared_sys.clone()
                }
            };
            let t0 = Instant::now();
            let arr = if use_leader_stagger {
                let w0 = run_w(
                    tr.clone(),
                    provider.clone(),
                    role.clone(),
                    api_key.clone(),
                    sys_for(0),
                    key.clone(),
                    0,
                    0,
                )
                .await?;
                let (w1, w2) = tokio::join!(
                    run_w(
                        tr.clone(),
                        provider.clone(),
                        role.clone(),
                        api_key.clone(),
                        sys_for(1),
                        key.clone(),
                        1,
                        stagger
                    ),
                    run_w(
                        tr.clone(),
                        provider.clone(),
                        role.clone(),
                        api_key.clone(),
                        sys_for(2),
                        key.clone(),
                        2,
                        stagger + 150
                    ),
                );
                [w0, w1?, w2?]
            } else {
                let (w0, w1, w2) = tokio::join!(
                    run_w(
                        tr.clone(),
                        provider.clone(),
                        role.clone(),
                        api_key.clone(),
                        sys_for(0),
                        key.clone(),
                        0,
                        0
                    ),
                    run_w(
                        tr.clone(),
                        provider.clone(),
                        role.clone(),
                        api_key.clone(),
                        sys_for(1),
                        key.clone(),
                        1,
                        0
                    ),
                    run_w(
                        tr.clone(),
                        provider.clone(),
                        role.clone(),
                        api_key.clone(),
                        sys_for(2),
                        key.clone(),
                        2,
                        0
                    ),
                );
                [w0?, w1?, w2?]
            };
            let wall_s = t0.elapsed().as_secs_f64();
            let (mut tot_p, mut tot_c, mut sib_p, mut sib_c) = (0u64, 0u64, 0u64, 0u64);
            let mut det = KvSpillDetector::new();
            let (mut spills, mut seq) = (0u64, 0usize);
            for (i, (u0, u1)) in arr.iter().enumerate() {
                tot_p += u0.prompt_tokens + u1.prompt_tokens;
                tot_c += u0.cached_tokens + u1.cached_tokens;
                if i > 0 {
                    sib_p += u0.prompt_tokens;
                    sib_c += u0.cached_tokens;
                }
                for u in [*u0, *u1] {
                    if matches!(det.observe_turn(seq, u), KvSpillEvent::ReplicaSpill { .. }) {
                        spills += 1;
                    }
                    seq += 1;
                }
            }
            let uncached = tot_p.saturating_sub(tot_c);
            let hit = (tot_c as f64 / tot_p.max(1) as f64) * 100.0;
            let sib_hit = (sib_c as f64 / sib_p.max(1) as f64) * 100.0;
            eprintln!(
                "[fullproof C4] {name}: overall={hit:.2}% sibT0={sib_hit:.2}% uncached={uncached} spills={spills} wall={wall_s:.2}s"
            );
            Ok::<Value, EviternError>(json!({
                "arm": name,
                "leader_stagger": use_leader_stagger,
                "shared_key": use_shared_key,
                "header_invariant": !mutate_worker_header,
                "total_prompt_tokens": tot_p,
                "total_cached_tokens": tot_c,
                "total_uncached_tokens": uncached,
                "overall_kv_hit_pct": r2(hit),
                "sibling_turn0_kv_hit_pct": r2(sib_hit),
                "kv_spill_detector_spills": spills,
                "wall_s": r2(wall_s),
            }))
        }
    };

    let arm1 = run_ablation_arm("arm1_full_coordinated", true, true, false).await?;
    let arm2 = run_ablation_arm("arm2_ablate_stagger_and_leader", false, true, false).await?;
    let arm3 = run_ablation_arm("arm3_ablate_shared_key", true, false, false).await?;
    let arm4 = run_ablation_arm("arm4_ablate_header_invariance", true, true, true).await?;
    Ok(json!({
        "arm1_full_coordinated": arm1,
        "arm2_ablate_stagger_and_leader": arm2,
        "arm3_ablate_shared_key": arm3,
        "arm4_ablate_header_invariance": arm4,
    }))
}

async fn run_c2_subprocess_and_c4_ablation(api_key: String) -> Result<()> {
    let (binary_sha256, binary_bytes) = current_binary_provenance()?;
    let workspace = PathBuf::from(r"D:\aevitern");
    let files = collect_rs_corpus(&workspace);
    let (provider, role) = subq_provider_and_role();
    let t0 = Instant::now();
    let c2 = run_c2_real_subprocess(&files, &provider, &role, &api_key).await?;
    let c4 = run_c4_single_factor_ablation(&files, &provider, &role, &api_key).await?;
    let out_path = workspace.join(r"results\v122\live_c2_subprocess_and_c4_ablation.json");
    if let Some(p) = out_path.parent() {
        fs::create_dir_all(p)?;
    }
    let payload = json!({
        "benchmark": "live_c2_subprocess_and_c4_ablation",
        "model": MODEL,
        "base_url": BASE_URL,
        "binary_sha256": binary_sha256,
        "binary_bytes": binary_bytes,
        "total_wall_s": r2(t0.elapsed().as_secs_f64()),
        "c2_real_os_subprocess_restart": c2,
        "c4_single_factor_ablation": c4,
    });
    fs::write(&out_path, serde_json::to_string_pretty(&payload)?)?;
    eprintln!("[fullproof] wrote {}", out_path.display());
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let api_key = std::env::var("AEVITERN_LIVE_API_KEY")
        .map_err(|_| EviternError::Runtime("AEVITERN_LIVE_API_KEY env var is required".into()))?;
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--c2-child")
        && args.len() >= pos + 4
    {
        run_c2_child(api_key, &args[pos + 1], &args[pos + 2], &args[pos + 3]).await
    } else if args.iter().any(|a| a == "--mandatory-swarm") {
        run_mandatory_swarm(api_key).await
    } else if args.iter().any(|a| a == "--rust-kv-ladder") {
        run_rust_kv_ladder(api_key).await
    } else if args.iter().any(|a| a == "--scenario-c") {
        run_scenario_c(api_key).await
    } else if args.iter().any(|a| a == "--c2-subprocess-and-c4-ablation") {
        run_c2_subprocess_and_c4_ablation(api_key).await
    } else {
        let _: Value = json!({"usage": "pass --mandatory-swarm, --rust-kv-ladder, --scenario-c, or --c2-subprocess-and-c4-ablation"});
        Err(EviternError::Runtime(
            "pass --mandatory-swarm, --rust-kv-ladder, --scenario-c, or --c2-subprocess-and-c4-ablation".into(),
        ))
    }
}
