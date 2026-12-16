#[path = "../src/tui.rs"]
#[allow(dead_code)]
mod tui;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use evitern_core::*;
use evitern_runtime::*;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use serde::Serialize;
use serde_json::json;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tui::{HudScratch, HudTelemetry, render_hud};

const SOURCE_FILES: &[&str] = &[
    "crates/evitern-core/src/scrubber.rs",
    "crates/evitern-core/src/ledger.rs",
    "crates/evitern-core/src/optchat.rs",
    "crates/evitern-core/src/mcp.rs",
    "crates/evitern-core/src/kv_cache.rs",
    "crates/evitern-core/src/orchestrator.rs",
    "crates/evitern-runtime/src/transport.rs",
    "crates/evitern-runtime/src/codemode.rs",
];

struct AuditQ {
    id: &'static str,
    question: &'static str,
    required: &'static [&'static str],
}

const SEQUENTIAL_TASKS: &[AuditQ] = &[
    AuditQ {
        id: "t1:scrubber",
        question: "In scrubber.rs, what method on SecretScrubber returns Cow<'a, str>, and what are default min_entropy_bits and min_secret_len? Answer in 1 line.",
        required: &["scrub_cow", "3.6", "32"],
    },
    AuditQ {
        id: "t2:mcp",
        question: "In mcp.rs, name the three public BM25 search methods on McpRegistry and the epoch unfreeze method. Answer in 1 line.",
        required: &[
            "tool_search",
            "tool_search_refs",
            "tool_search_refs_into",
            "unfreeze_at_epoch",
        ],
    },
    AuditQ {
        id: "t3:kv_cache",
        question: "In kv_cache.rs, name the three WarmupState variants and the two stagger constants in propagation_stagger_ms. Answer in 1 line.",
        required: &["Cold", "Warming", "Warm", "150"],
    },
    AuditQ {
        id: "t4:optchat",
        question: "In optchat.rs, name DEFAULT_LOW_WATER_BYTES, DEFAULT_HIGH_WATER_BYTES, and the method configuring custom bounds. Answer in 1 line.",
        required: &[
            "DEFAULT_LOW_WATER_BYTES",
            "DEFAULT_HIGH_WATER_BYTES",
            "with_sawtooth_bounds",
        ],
    },
    AuditQ {
        id: "t5:ledger",
        question: "In ledger.rs, name the CAS compress/decompress functions, the LZ_MAGIC literal, and the commit receipt struct. Answer in 1 line.",
        required: &[
            "compress_blob",
            "decompress_blob",
            "AZ1",
            "CasCommitReceipt",
        ],
    },
    AuditQ {
        id: "t6:orchestrator",
        question: "In orchestrator.rs, name all four ExecutionTier variants and the staggered wave planner function. Answer in 1 line.",
        required: &[
            "Tier1DirectTool",
            "Tier2Codemode",
            "Tier3ReadOnlySwarm",
            "Tier4DisjointWriteSwarm",
            "plan_staggered_waves",
        ],
    },
    AuditQ {
        id: "t7:transport",
        question: "In transport.rs, name MAX_HTTP_BODY_BYTES, MAX_SSE_LINE_BYTES, MAX_STREAM_BYTES, and MAX_AFFINITY_CLIENTS with its numeric value. Answer in 1 line.",
        required: &[
            "MAX_HTTP_BODY_BYTES",
            "MAX_SSE_LINE_BYTES",
            "MAX_STREAM_BYTES",
            "MAX_AFFINITY_CLIENTS",
            "16",
        ],
    },
    AuditQ {
        id: "t8:codemode",
        question: "In codemode.rs, name CodemodeEngine's confined batch file reader method and System1Client's native decision method. Answer in 1 line.",
        required: &["read_files_batch_confined", "decide"],
    },
];

const SWARM_TASKS: &[AuditQ] = &[
    AuditQ {
        id: "w0:spill",
        question: "In kv_cache.rs, name all four KvSpillEvent variants. Answer in 1 line.",
        required: &["Cold", "WarmHit", "ReplicaSpill", "PartialDrop"],
    },
    AuditQ {
        id: "w1:throttle",
        question: "In kv_cache.rs, name AdaptiveSwarmThrottle's per-wave dynamic re-slicing method and KvKeepAliveScheduler's ping check method. Answer in 1 line.",
        required: &["next_wave", "should_ping"],
    },
    AuditQ {
        id: "w2:router",
        question: "In orchestrator.rs, name all three RoutingDecision variants on CostOptimalRouter. Answer in 1 line.",
        required: &["FlashFastPath", "FrontierPrimary", "FrontierEscalation"],
    },
];

#[derive(Debug, Serialize)]
struct FrameDump {
    duration_ms: u64,
    tag: String,
    rows: Vec<Vec<(String, String, String, bool)>>,
}

fn color_name(c: Color) -> String {
    match c {
        Color::Reset => "reset".into(),
        Color::Black => "black".into(),
        Color::Red => "red".into(),
        Color::Green => "green".into(),
        Color::Yellow => "yellow".into(),
        Color::Blue => "blue".into(),
        Color::Magenta => "magenta".into(),
        Color::Cyan => "cyan".into(),
        Color::Gray => "gray".into(),
        Color::DarkGray => "dark_gray".into(),
        Color::White => "white".into(),
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        _ => "reset".into(),
    }
}

fn capture(
    term: &mut Terminal<TestBackend>,
    hud: &HudTelemetry,
    sc: &mut HudScratch,
    frames: &mut Vec<FrameDump>,
    duration_ms: u64,
    tag: &str,
) -> Result<()> {
    term.draw(|f| render_hud(f, hud, sc))
        .map_err(|e| EviternError::Runtime(format!("demo draw: {e}")))?;
    let buf = term.backend().buffer();
    let (w, h) = (buf.area.width, buf.area.height);
    let mut rows = Vec::with_capacity(h as usize);
    for y in 0..h {
        let mut row = Vec::with_capacity(w as usize);
        for x in 0..w {
            let cell = &buf[(x, y)];
            row.push((
                cell.symbol().to_string(),
                color_name(cell.fg),
                color_name(cell.bg),
                cell.modifier.contains(Modifier::BOLD),
            ));
        }
        rows.push(row);
    }
    frames.push(FrameDump {
        duration_ms,
        tag: tag.into(),
        rows,
    });
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn type_cmd(
    cmd: &str,
    term: &mut Terminal<TestBackend>,
    hud: &mut HudTelemetry,
    sc: &mut HudScratch,
    cfg: &Config,
    ledger: &mut DurableStepLedger,
    mem: &mut MemoryEpochState,
    frames: &mut Vec<FrameDump>,
    after_ms: u64,
    tag: &str,
) -> Result<()> {
    for ch in cmd.chars() {
        hud.handle_key(
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            cfg,
            ledger,
            mem,
        );
        capture(term, hud, sc, frames, 55, "")?;
    }
    capture(term, hud, sc, frames, 180, "")?;
    hud.handle_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        cfg,
        ledger,
        mem,
    );
    capture(term, hud, sc, frames, after_ms, tag)
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default.into())
}

fn verify_answer(q: &AuditQ, text: &str) -> bool {
    q.required.iter().all(|tok| text.contains(tok))
}

fn msg(role: &str, content: impl Into<String>) -> ChatMessage {
    ChatMessage {
        role: role.into(),
        content: content.into(),
    }
}

async fn send_s2_resilient(
    tr: &LlmTransport,
    prov: &ProviderConfig,
    model: &str,
    api_key: &str,
    messages: Vec<ChatMessage>,
    prompt_cache_key: String,
    max_tokens: usize,
) -> Result<(LlmResponse, u64)> {
    let mut role = RoleBinding::new("demo".into(), model.into(), Some(ReasoningEffort::Low));
    role.context_window = Some(200_000);
    role.max_output_tokens = Some(16_384);
    let mut req = LlmRequest::simple(messages, max_tokens, true);
    req.prompt_cache_key = Some(prompt_cache_key);
    req.temperature = Some(0.0);

    for attempt in 0..3u32 {
        let dl = DeadlineWatch::with_timeout(Duration::from_secs(180));
        let t0 = Instant::now();
        match tr.send(prov, &role, Some(api_key), &req, Some(&dl)).await {
            Ok(resp) => return Ok((resp, t0.elapsed().as_millis() as u64)),
            Err(e) => {
                let low = e.to_string().to_ascii_lowercase();
                if low.contains("http 400") && low.contains("reasoning_effort") {
                    role.effort = None;
                    continue;
                }
                if low.contains("http 400") && low.contains("temperature") {
                    req.temperature = None;
                    role.forbids_sampling_params = true;
                    continue;
                }
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_secs(2 * u64::from(attempt + 1))).await;
                    continue;
                }
                return Err(e);
            }
        }
    }
    Err(EviternError::Runtime("exhausted s2 retries".into()))
}

#[tokio::main]
async fn main() -> Result<()> {
    let out_path = std::env::args()
        .nth(1)
        .map_or_else(|| PathBuf::from("target/demo_frames.json"), PathBuf::from);
    let api_key = std::env::var("AEVITERN_LIVE_API_KEY")
        .map_err(|_| EviternError::Config("AEVITERN_LIVE_API_KEY env var is required".into()))?;
    let s2_base = env_or(
        "AEVITERN_S2_BASE_URL",
        "https://opencode.ai/inference/go/v1",
    );
    let s1_base = env_or(
        "AEVITERN_S1_BASE_URL",
        "https://opencode.ai/inference/go/systemone/v1/systemone",
    );
    let s1_model = env_or("AEVITERN_S1_MODEL", "jev-1.14");
    let s2_model = env_or("AEVITERN_S2_MODEL", "muse-ember-1.1");
    let session_header = env_or("AEVITERN_SESSION_HEADER", "x-opencode-session");

    let s2_prov = ProviderConfig {
        protocol: ProtocolFormat::OpenAiCompatible,
        base_url: s2_base,
        auth_mode: AuthMode::ApiKey,
        session_header: Some(session_header.clone()),
        ..ProviderConfig::default()
    };
    let s1_prov = ProviderConfig {
        protocol: ProtocolFormat::SystemOne,
        base_url: s1_base,
        auth_mode: AuthMode::ApiKey,
        session_header: Some(session_header),
        ..ProviderConfig::default()
    };

    let mut cfg = Config::default();
    cfg.orchestration.mode = OrchestrationMode::Asymmetric;
    cfg.roles.coordinator = Some(RoleBinding::new(
        "go".into(),
        s2_model.clone(),
        Some(ReasoningEffort::Low),
    ));
    cfg.roles.worker = Some(RoleBinding::new("go".into(), s1_model.clone(), None));

    let mut ledger = DurableStepLedger::open_in_memory()?;
    let mut mem = MemoryEpochState::frozen(1, "8f4c2a19d0e7".into(), "repo-rules".into());
    let mut hud = HudTelemetry::from_config(&cfg);
    hud.last_render_us = 29;

    let mut term = Terminal::new(TestBackend::new(128, 30))
        .map_err(|e| EviternError::Runtime(format!("demo term: {e}")))?;
    let mut sc = HudScratch::with_capacity();
    let mut frames = Vec::new();

    // 1. Real confined batch ingestion of 8 Rust source files
    let cm = CodemodeEngine::new(
        CodemodeConfig::for_workspace(PathBuf::from(".")),
        McpRegistry::new(1)?,
        None,
    )?;
    let paths: Vec<String> = SOURCE_FILES.iter().map(|&s| s.to_owned()).collect();
    let files = cm.read_files_batch_confined(&paths, 128 * 1024)?;
    let corpus_bytes: usize = files.iter().map(|(_, c)| c.len()).sum();
    let mut corpus = String::with_capacity(corpus_bytes + 1024);
    for (p, content) in &files {
        corpus.push_str("=== FILE: ");
        corpus.push_str(p);
        corpus.push_str(" ===\n");
        corpus.push_str(content);
        corpus.push('\n');
    }

    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let session_id = format!("demo-{now_s}");
    let env = PromptEnvelope {
        session_id: session_id.clone(),
        epoch_id: 1,
        tools_json: "[]".into(),
        system_prompt: BUILTIN_SYSTEM_PROMPT.into(),
        frozen_memory_view: "repo=aevitern v0.4.0".into(),
        sealed_optchat_blocks: vec![PrefixBlock {
            label: "corpus".into(),
            content: corpus.clone(),
        }],
        raw_followup: Vec::new(),
    };
    let hasher = env.incremental_hasher();
    let prefix_hex = hasher.digest_hex();
    let pool = StickyKeyPool::new(session_id, 1, prefix_hex.clone(), 1)?;
    let ck = pool.prompt_cache_key().to_owned();
    let mut gcd = GcdDetector::new(1);

    hud.thinking_state = ThinkingViewState::Steps(vec![
        ThinkingStep {
            role: ThinkingRole::Search,
            summary: format!(
                "read_files_batch_confined: {} files ({} B) | sha256={}...",
                files.len(),
                corpus_bytes,
                &prefix_hex[..12]
            ),
        },
        ThinkingStep {
            role: ThinkingRole::Plan,
            summary: format!("StickyKeyPool locked (ep=1) | routing via System-1 ({s1_model})"),
        },
    ]);
    hud.push_log(format!(
        "[live] ingested {} Rust files ({corpus_bytes} B), prefix sha256={}...",
        files.len(),
        &prefix_hex[..12]
    ));
    capture(&mut term, &hud, &mut sc, &mut frames, 950, "init")?;

    // 2. Real System-1 live triage call
    let tr = LlmTransport::new()?;
    let s1 = System1Client::new(
        tr.clone(),
        s1_prov,
        RoleBinding::new("s1".into(), s1_model.clone(), None),
        Some(api_key.clone()),
        4,
    );
    let s1_t0 = Instant::now();
    let s1_dl = DeadlineWatch::with_timeout(Duration::from_secs(45));
    let s1_res = s1
        .decide(
            &json!({"task": SEQUENTIAL_TASKS[0].question, "files": SOURCE_FILES}),
            &json!({"file": {"question": "Which file?", "options": SOURCE_FILES}}),
            Some(&s1_dl),
        )
        .await;
    let s1_ms = s1_t0.elapsed().as_millis() as u64;
    let s1_note = match s1_res {
        Ok(_) => format!("[s1:{s1_model}] native SystemOne triage ok in {s1_ms} ms"),
        Err(e) => format!("[s1:{s1_model}] fallback ({s1_ms} ms): {e}"),
    };
    hud.push_log(&s1_note);
    capture(&mut term, &hud, &mut sc, &mut frames, 700, "")?;

    // 3. Real live 8-turn heavy frozen-KV session
    let mut messages = vec![msg(
        "system",
        format!("{BUILTIN_SYSTEM_PROMPT}\n\n# Frozen Codebase Corpus\n{corpus}"),
    )];
    let mut all_usage: Vec<TurnUsage> = Vec::new();
    let mut total_prompt_tok = 0u64;
    let mut total_cached_tok = 0u64;
    let mut passes = 0usize;

    for (idx, q) in SEQUENTIAL_TASKS.iter().enumerate() {
        let turn_num = idx + 1;
        messages.push(msg("user", q.question));
        let (resp, wall_ms) = send_s2_resilient(
            &tr,
            &s2_prov,
            &s2_model,
            &api_key,
            messages.clone(),
            ck.clone(),
            512,
        )
        .await?;
        let ok = verify_answer(q, &resp.text);
        if ok {
            passes += 1;
        }
        messages.push(msg("assistant", resp.text.clone()));

        let u = resp.usage;
        total_prompt_tok = total_prompt_tok.saturating_add(u.prompt_tokens);
        total_cached_tok = total_cached_tok.saturating_add(u.cached_tokens);
        all_usage.push(u);
        if u.cached_tokens > 0 {
            gcd.observe(u.cached_tokens);
        }

        let savings = compute_cost_savings(&all_usage, 0.50, 0.05, 1.50);
        let kv_m = compute_kv_metrics(&all_usage);
        hud.ctx_tokens = u.prompt_tokens as usize;
        hud.gcd_page_size = gcd.detected_page_size();
        hud.kv_efficiency_pct = kv_m.kv_efficiency_ratio * 100.0;
        hud.cumulative_cost_usd = savings.actual_usd;
        hud.saved_usd = savings.saved_usd;
        hud.wire_bytes = hud
            .wire_bytes
            .saturating_add((corpus_bytes as u64) + (q.question.len() as u64));
        hud.record_turn_usage(turn_num, u);

        let snippet: String = resp
            .text
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .chars()
            .take(56)
            .collect();
        hud.thinking_state = ThinkingViewState::Steps(vec![
            ThinkingStep {
                role: ThinkingRole::Verify,
                summary: format!(
                    "LIVE {} {} | {} ms | {}/{} tok ({:.1}% KV hit)",
                    q.id,
                    if ok { "PASS" } else { "MISS" },
                    wall_ms,
                    u.cached_tokens,
                    u.prompt_tokens,
                    hud.warm_kv_hit_pct
                ),
            },
            ThinkingStep {
                role: ThinkingRole::Search,
                summary: format!("ans: {snippet}"),
            },
        ]);
        hud.push_log(format!(
            "[T{turn_num} {}] {} | {:.1}% KV ({}/{}t) | {wall_ms}ms | {snippet}",
            q.id,
            if ok { "PASS" } else { "MISS" },
            hud.warm_kv_hit_pct,
            u.cached_tokens,
            u.prompt_tokens,
        ));
        let tag = if turn_num == 5 { "live_warm" } else { "" };
        capture(&mut term, &hud, &mut sc, &mut frames, 700, tag)?;

        // Mid-session /ste on + /memory after Turn 5 (proves prefix stays frozen live on Turn 6!)
        if turn_num == 5 {
            type_cmd(
                "/ste on",
                &mut term,
                &mut hud,
                &mut sc,
                &cfg,
                &mut ledger,
                &mut mem,
                &mut frames,
                750,
                "",
            )?;
            if let Some(notice) = hud.log_lines.last().cloned() {
                messages.push(msg("user", notice));
            }
            type_cmd(
                "/memory Keep SQLite WAL synchronous=FULL",
                &mut term,
                &mut hud,
                &mut sc,
                &cfg,
                &mut ledger,
                &mut mem,
                &mut frames,
                650,
                "",
            )?;
        }

        // After Turn 6: Tab autocomplete /ca -> /cache + real live send_kv_keepalive ping
        if turn_num == 6 {
            for ch in "/ca".chars() {
                hud.handle_key(
                    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                    &cfg,
                    &mut ledger,
                    &mut mem,
                );
                capture(&mut term, &hud, &mut sc, &mut frames, 60, "")?;
            }
            hud.handle_key(
                KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
                &cfg,
                &mut ledger,
                &mut mem,
            );
            capture(&mut term, &hud, &mut sc, &mut frames, 220, "")?;
            hud.handle_key(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &cfg,
                &mut ledger,
                &mut mem,
            );
            capture(&mut term, &hud, &mut sc, &mut frames, 850, "")?;

            let ka_t0 = Instant::now();
            let ka_role =
                RoleBinding::new("ka".into(), s2_model.clone(), Some(ReasoningEffort::Low));
            let ka_dl = DeadlineWatch::with_timeout(Duration::from_secs(60));
            let ka_msgs = vec![messages[0].clone(), msg("user", "ping")];
            if let Ok(ka_u) = tr
                .send_kv_keepalive(
                    &s2_prov,
                    &ka_role,
                    Some(&api_key),
                    ka_msgs,
                    ck.clone(),
                    Some(&ka_dl),
                )
                .await
            {
                let ka_ms = ka_t0.elapsed().as_millis() as u64;
                hud.push_log(format!(
                    "[keepalive] 1-tok HTTPS heartbeat ok in {ka_ms}ms ({}/{} cached)",
                    ka_u.cached_tokens, ka_u.prompt_tokens
                ));
                capture(&mut term, &hud, &mut sc, &mut frames, 700, "")?;
            }
        }
    }

    // 4. Real live 3-worker staggered swarm fanout (AdaptiveSwarmThrottle::next_wave)
    let mut throttle = AdaptiveSwarmThrottle::new(2);
    let mut next_w = 0usize;
    let mut swarm_passes = 0usize;
    let base_sys = messages[0].clone();
    while next_w < SWARM_TASKS.len() {
        let wave = throttle.next_wave(next_w, SWARM_TASKS.len(), 150);
        let mut handles = Vec::new();
        for &(w_idx, delay_ms) in &wave {
            let tr_c = tr.clone();
            let prov_c = s2_prov.clone();
            let model_c = s2_model.clone();
            let key_c = api_key.clone();
            let ck_c = ck.clone();
            let sys_c = base_sys.clone();
            let q_ref = &SWARM_TASKS[w_idx];
            let q_text = q_ref.question.to_owned();
            handles.push(tokio::spawn(async move {
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                let res = send_s2_resilient(
                    &tr_c,
                    &prov_c,
                    &model_c,
                    &key_c,
                    vec![sys_c, msg("user", q_text)],
                    ck_c,
                    384,
                )
                .await;
                (w_idx, res)
            }));
        }
        for h in handles {
            let (w_idx, res) = h
                .await
                .map_err(|e| EviternError::Runtime(format!("swarm join: {e}")))?;
            let (resp, wall_ms) = res?;
            let q = &SWARM_TASKS[w_idx];
            let ok = verify_answer(q, &resp.text);
            if ok {
                swarm_passes += 1;
                passes += 1;
            }
            let u = resp.usage;
            total_prompt_tok = total_prompt_tok.saturating_add(u.prompt_tokens);
            total_cached_tok = total_cached_tok.saturating_add(u.cached_tokens);
            all_usage.push(u);
            let ev = hud.record_turn_usage(SEQUENTIAL_TASKS.len() + w_idx + 1, u);
            throttle.record_outcome(&ev);
            let savings = compute_cost_savings(&all_usage, 0.50, 0.05, 1.50);
            let kv_m = compute_kv_metrics(&all_usage);
            hud.kv_efficiency_pct = kv_m.kv_efficiency_ratio * 100.0;
            hud.cumulative_cost_usd = savings.actual_usd;
            hud.saved_usd = savings.saved_usd;
            hud.push_log(format!(
                "[swarm {}] {} | {:.1}% KV ({}/{}t) | {wall_ms}ms",
                q.id,
                if ok { "PASS" } else { "MISS" },
                hud.warm_kv_hit_pct,
                u.cached_tokens,
                u.prompt_tokens
            ));
        }
        next_w += wave.len();
        capture(&mut term, &hud, &mut sc, &mut frames, 800, "live_swarm")?;
    }

    // 5. Live /dream + /compact lockstep epoch 2
    type_cmd(
        "/dream",
        &mut term,
        &mut hud,
        &mut sc,
        &cfg,
        &mut ledger,
        &mut mem,
        &mut frames,
        650,
        "",
    )?;
    type_cmd(
        "/compact",
        &mut term,
        &mut hud,
        &mut sc,
        &cfg,
        &mut ledger,
        &mut mem,
        &mut frames,
        900,
        "",
    )?;

    let total_tasks = SEQUENTIAL_TASKS.len() + SWARM_TASKS.len();
    hud.push_log(format!(
        "[summary] {passes}/{total_tasks} PASS ({swarm_passes}/3 swarm) | {total_prompt_tok} live tok | {:.2}% KV | ${:.4} saved",
        hud.warm_kv_hit_pct, hud.saved_usd
    ));
    capture(&mut term, &hud, &mut sc, &mut frames, 2_500, "live_final")?;

    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&out_path, serde_json::to_vec(&frames)?)?;
    println!(
        "LIVE_DEMO_SUMMARY frames={} passes={}/{} total_prompt_tok={} total_cached_tok={} warm_kv_hit_pct={:.2} saved_usd={:.4}",
        frames.len(),
        passes,
        total_tasks,
        total_prompt_tok,
        total_cached_tok,
        hud.warm_kv_hit_pct,
        hud.saved_usd
    );
    Ok(())
}
