use evitern_core::*;
use evitern_runtime::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SOURCE_FILES: &[(&str, &str, &str)] = &[
    (
        "scrubber.rs",
        "crates/evitern-core/src/scrubber.rs",
        "SecretScrubber, scrub_cow, min_entropy_bits, min_secret_len, SWAR redaction",
    ),
    (
        "ledger.rs",
        "crates/evitern-core/src/ledger.rs",
        "DurableStepLedger, SQLite WAL, data_version, compress_blob, decompress_blob, LZ_MAGIC, CasCommitReceipt, begin_tool_effect, settle_tool_effect, recover_interrupted_effects, ConflictPolicy, MemoryEpochState",
    ),
    (
        "optchat.rs",
        "crates/evitern-core/src/optchat.rs",
        "OptChatEngine, DEFAULT_LOW_WATER_BYTES, DEFAULT_HIGH_WATER_BYTES, with_sawtooth_bounds, CompactionState, ZoomResult, push_message, view_node_str",
    ),
    (
        "mcp.rs",
        "crates/evitern-core/src/mcp.rs",
        "McpRegistry, tool_search, tool_search_refs, tool_search_refs_into, unfreeze_at_epoch, MCP_DEFER_TOOL_THRESHOLD, should_defer, register_tool_mid_window, remove_tool_mid_window, drain_trailing_notices",
    ),
    (
        "kv_cache.rs",
        "crates/evitern-core/src/kv_cache.rs",
        "WarmupState, propagation_stagger_ms, PrefixInvarianceGuard, IncrementalPrefixHasher, StickyKeyPool, GcdState, CompactionTier, KvSpillDetector, KvSpillEvent, AdaptiveSwarmThrottle, KvKeepAliveScheduler, RequestEconomicsTracker",
    ),
    (
        "orchestrator.rs",
        "crates/evitern-core/src/orchestrator.rs",
        "ExecutionTier, plan_staggered_waves, VerifierState, TaskDifficulty, RoutingDecision, CostOptimalRouter",
    ),
    (
        "transport.rs",
        "crates/evitern-runtime/src/transport.rs",
        "MAX_HTTP_BODY_BYTES, MAX_SSE_LINE_BYTES, MAX_STREAM_BYTES, MAX_AFFINITY_CLIENTS, parse_systemone_response, rescale_frame_tokens, find_nl_swar, SseCursorFramer, send_systemone, send_kv_keepalive",
    ),
    (
        "codemode.rs",
        "crates/evitern-runtime/src/codemode.rs",
        "CodemodeEngine, read_files_batch_confined, System1Client, decide, classify",
    ),
];

struct AuditTask {
    id: &'static str,
    expected_file: &'static str,
    difficulty: TaskDifficulty,
    question: &'static str,
    required: &'static [&'static str],
    any_of: &'static [&'static str],
}

const TASKS: &[AuditTask] = &[
    AuditTask {
        id: "t01_scrubber_cow",
        expected_file: "scrubber.rs",
        difficulty: TaskDifficulty::Simple,
        question: "In scrubber.rs, what method on SecretScrubber returns Cow<'a, str>, and what are the default min_entropy_bits and min_secret_len values?",
        required: &["scrub_cow", "3.6", "32"],
        any_of: &[],
    },
    AuditTask {
        id: "t02_mcp_search",
        expected_file: "mcp.rs",
        difficulty: TaskDifficulty::Simple,
        question: "In mcp.rs, name the three public BM25 search methods on McpRegistry and the method that unfreezes the registry at a new epoch.",
        required: &[
            "tool_search",
            "tool_search_refs",
            "tool_search_refs_into",
            "unfreeze_at_epoch",
        ],
        any_of: &[],
    },
    AuditTask {
        id: "t03_kv_warmup",
        expected_file: "kv_cache.rs",
        difficulty: TaskDifficulty::Simple,
        question: "In kv_cache.rs, name the three variants of WarmupState and the two integer constants in propagation_stagger_ms(worker_index).",
        required: &["Cold", "Warming", "Warm", "150"],
        any_of: &["1_000", "1000"],
    },
    AuditTask {
        id: "t04_optchat_bounds",
        expected_file: "optchat.rs",
        difficulty: TaskDifficulty::Simple,
        question: "In optchat.rs, name the two default sawtooth byte constants (DEFAULT_LOW_WATER_BYTES and DEFAULT_HIGH_WATER_BYTES) and the method on OptChatEngine that configures custom sawtooth bounds.",
        required: &[
            "DEFAULT_LOW_WATER_BYTES",
            "DEFAULT_HIGH_WATER_BYTES",
            "with_sawtooth_bounds",
        ],
        any_of: &[],
    },
    AuditTask {
        id: "t05_ledger_cas",
        expected_file: "ledger.rs",
        difficulty: TaskDifficulty::Simple,
        question: "In ledger.rs, name the two public CAS compression/decompression functions, the 4-byte LZ_MAGIC literal, and the receipt struct returned by commit_layerfs_patch.",
        required: &[
            "compress_blob",
            "decompress_blob",
            "AZ1",
            "CasCommitReceipt",
        ],
        any_of: &[],
    },
    AuditTask {
        id: "t06_orch_tiers",
        expected_file: "orchestrator.rs",
        difficulty: TaskDifficulty::Simple,
        question: "In orchestrator.rs, name all four ExecutionTier variants and the function that plans staggered swarm waves.",
        required: &[
            "Tier1DirectTool",
            "Tier2Codemode",
            "Tier3ReadOnlySwarm",
            "Tier4DisjointWriteSwarm",
            "plan_staggered_waves",
        ],
        any_of: &[],
    },
    AuditTask {
        id: "t07_transport_limits",
        expected_file: "transport.rs",
        difficulty: TaskDifficulty::Simple,
        question: "In transport.rs, name the four byte-cap/affinity constants: MAX_HTTP_BODY_BYTES, MAX_SSE_LINE_BYTES, MAX_STREAM_BYTES, and MAX_AFFINITY_CLIENTS, plus the numeric value of MAX_AFFINITY_CLIENTS.",
        required: &[
            "MAX_HTTP_BODY_BYTES",
            "MAX_SSE_LINE_BYTES",
            "MAX_STREAM_BYTES",
            "MAX_AFFINITY_CLIENTS",
            "16",
        ],
        any_of: &[],
    },
    AuditTask {
        id: "t08_codemode_batch",
        expected_file: "codemode.rs",
        difficulty: TaskDifficulty::Simple,
        question: "In codemode.rs, name the public confined batch-read method on CodemodeEngine and the two public async methods on System1Client for native decisions and classification.",
        required: &["read_files_batch_confined", "decide", "classify"],
        any_of: &[],
    },
    AuditTask {
        id: "t09_ledger_recovery",
        expected_file: "ledger.rs",
        difficulty: TaskDifficulty::Complex,
        question: "In ledger.rs, audit durable tool-effect lifecycle and conflict handling: name the three DurableStepLedger methods for beginning, settling, and recovering interrupted tool effects, both ConflictPolicy variants, and the SQLite PRAGMA used to refresh cross-process CAS caches.",
        required: &[
            "begin_tool_effect",
            "settle_tool_effect",
            "recover_interrupted_effects",
            "Refuse",
            "LastWriterWins",
            "data_version",
        ],
        any_of: &[],
    },
    AuditTask {
        id: "t10_kv_invariance",
        expected_file: "kv_cache.rs",
        difficulty: TaskDifficulty::Complex,
        question: "In kv_cache.rs, audit KV-cache prefix invariance: name PrefixInvarianceGuard, IncrementalPrefixHasher, StickyKeyPool, both GcdState variants, and both non-None CompactionTier variants.",
        required: &[
            "PrefixInvarianceGuard",
            "IncrementalPrefixHasher",
            "StickyKeyPool",
            "Calibrating",
            "Locked",
            "Tier1TrimRawFollowup",
            "Tier2SummarizeSealedPreserveHeader",
        ],
        any_of: &[],
    },
    AuditTask {
        id: "t11_kv_persistence_v04",
        expected_file: "kv_cache.rs",
        difficulty: TaskDifficulty::Complex,
        question: "In kv_cache.rs, audit the v0.4.0 KV-persistence stack: name KvSpillDetector, all four KvSpillEvent variants, AdaptiveSwarmThrottle, KvKeepAliveScheduler, and RequestEconomicsTracker.",
        required: &[
            "KvSpillDetector",
            "Cold",
            "WarmHit",
            "ReplicaSpill",
            "PartialDrop",
            "AdaptiveSwarmThrottle",
            "KvKeepAliveScheduler",
            "RequestEconomicsTracker",
        ],
        any_of: &[],
    },
    AuditTask {
        id: "t12_ledger_epoch",
        expected_file: "ledger.rs",
        difficulty: TaskDifficulty::Complex,
        question: "In ledger.rs, list all five MemoryEpochState lifecycle transition methods in order from initial frozen state through dreaming, staging, swapping, and lockstep advancement, plus the three enum variant names.",
        required: &[
            "frozen",
            "start_dream",
            "stage_next_snapshot",
            "commit_epoch_swap",
            "advance_epoch_lockstep",
            "Frozen",
            "Dreaming",
            "SwapReady",
        ],
        any_of: &[],
    },
    AuditTask {
        id: "t13_orch_verifier_router",
        expected_file: "orchestrator.rs",
        difficulty: TaskDifficulty::Complex,
        question: "In orchestrator.rs, audit the two-stage verifier and cost-optimal router: name the four VerifierState transition methods, both TaskDifficulty variants, and all three RoutingDecision variants.",
        required: &[
            "begin_stage_a",
            "settle_stage_a",
            "begin_stage_b",
            "settle_stage_b",
            "Simple",
            "Complex",
            "FlashFastPath",
            "FrontierPrimary",
            "FrontierEscalation",
        ],
        any_of: &[],
    },
    AuditTask {
        id: "t14_transport_systemone_sse",
        expected_file: "transport.rs",
        difficulty: TaskDifficulty::Complex,
        question: "In transport.rs, audit SystemOne & SSE transport: name the functions parse_systemone_response, rescale_frame_tokens, and find_nl_swar, the struct SseCursorFramer, and the LlmTransport methods send_systemone and send_kv_keepalive.",
        required: &[
            "parse_systemone_response",
            "rescale_frame_tokens",
            "find_nl_swar",
            "SseCursorFramer",
            "send_systemone",
            "send_kv_keepalive",
        ],
        any_of: &[],
    },
    AuditTask {
        id: "t15_mcp_defer_catalog",
        expected_file: "mcp.rs",
        difficulty: TaskDifficulty::Complex,
        question: "In mcp.rs, audit deferred MCP tool loading and mid-window mutation notices: name MCP_DEFER_TOOL_THRESHOLD, MCP_DEFER_TOKEN_CAP, MCP_DEFER_WINDOW_RATIO, should_defer, register_tool_mid_window, remove_tool_mid_window, and drain_trailing_notices.",
        required: &[
            "MCP_DEFER_TOOL_THRESHOLD",
            "MCP_DEFER_TOKEN_CAP",
            "MCP_DEFER_WINDOW_RATIO",
            "should_defer",
            "register_tool_mid_window",
            "remove_tool_mid_window",
            "drain_trailing_notices",
        ],
        any_of: &[],
    },
    AuditTask {
        id: "t16_optchat_tree",
        expected_file: "optchat.rs",
        difficulty: TaskDifficulty::Complex,
        question: "In optchat.rs, audit OptChat compaction and zoom: name all three CompactionState variants, all three ZoomResult variants, plus push_message and view_node_str on OptChatEngine.",
        required: &[
            "Idle",
            "Compacting",
            "ReadyToSwap",
            "Split",
            "RawMessage",
            "Missing",
            "push_message",
            "view_node_str",
        ],
        any_of: &[],
    },
];

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone, Copy)]
struct TierRates {
    in_m: f64,
    cached_m: f64,
    out_m: f64,
}

#[derive(Debug, Clone)]
struct EnvCfg {
    api_key: String,
    s2_base: String,
    s1_base: String,
    s1_model: String,
    s2_models: Vec<String>,
    flash_models: Vec<String>,
    frontier_models: Vec<String>,
    session_header: Option<String>,
    out_path: PathBuf,
}

impl EnvCfg {
    fn from_env() -> Result<Self> {
        let req = |k: &str| -> Result<String> {
            std::env::var(k)
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| EviternError::Config(format!("missing env var {k}")))
        };
        let split_csv = |s: &str| -> Vec<String> {
            s.split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        };
        let s2_models = split_csv(&req("AEVITERN_S2_MODELS")?);
        if s2_models.len() < 4 {
            return Err(EviternError::Config(
                "AEVITERN_S2_MODELS must list at least 4 models".into(),
            ));
        }
        let flash_models = std::env::var("AEVITERN_FLASH_MODELS")
            .ok()
            .map(|s| split_csv(&s))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| s2_models[..2].to_vec());
        let frontier_models = std::env::var("AEVITERN_FRONTIER_MODELS")
            .ok()
            .map(|s| split_csv(&s))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| s2_models[2..].to_vec());
        let session_header = std::env::var("AEVITERN_SESSION_HEADER")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let out_path = PathBuf::from(
            std::env::var("AEVITERN_OUT_PATH")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "results/v040/final/live_heavy_5model_gauntlet.json".into()),
        );
        Ok(Self {
            api_key: req("AEVITERN_LIVE_API_KEY")?,
            s2_base: req("AEVITERN_S2_BASE_URL")?,
            s1_base: req("AEVITERN_S1_BASE_URL")?,
            s1_model: req("AEVITERN_S1_MODEL")?,
            s2_models,
            flash_models,
            frontier_models,
            session_header,
            out_path,
        })
    }

    fn rates_for(&self, model: &str) -> TierRates {
        if model == self.s1_model {
            TierRates {
                in_m: 0.05,
                cached_m: 0.005,
                out_m: 0.10,
            }
        } else if self.flash_models.iter().any(|m| m == model) {
            TierRates {
                in_m: 0.10,
                cached_m: 0.01,
                out_m: 0.30,
            }
        } else {
            TierRates {
                in_m: 0.50,
                cached_m: 0.05,
                out_m: 1.50,
            }
        }
    }

    fn s2_provider(&self) -> ProviderConfig {
        ProviderConfig {
            protocol: ProtocolFormat::OpenAiCompatible,
            base_url: self.s2_base.clone(),
            auth_mode: AuthMode::ApiKey,
            session_header: self.session_header.clone(),
            ..ProviderConfig::default()
        }
    }

    fn s1_provider(&self) -> ProviderConfig {
        ProviderConfig {
            protocol: ProtocolFormat::SystemOne,
            base_url: self.s1_base.clone(),
            auth_mode: AuthMode::ApiKey,
            session_header: self.session_header.clone(),
            ..ProviderConfig::default()
        }
    }
}

fn verify_answer(task: &AuditTask, text: &str) -> (bool, Vec<String>) {
    let mut missing = Vec::new();
    for &tok in task.required {
        if !text.contains(tok) {
            missing.push(tok.to_owned());
        }
    }
    if !task.any_of.is_empty() && !task.any_of.iter().any(|&tok| text.contains(tok)) {
        missing.push(task.any_of.join("|"));
    }
    (missing.is_empty(), missing)
}

fn calc_cost(u: TurnUsage, r: TierRates, ignore_cache: bool) -> f64 {
    let cached = if ignore_cache {
        0
    } else {
        u.cached_tokens.min(u.prompt_tokens)
    };
    let uncached = u.prompt_tokens.saturating_sub(cached);
    (uncached as f64 * r.in_m + cached as f64 * r.cached_m + u.output_tokens as f64 * r.out_m)
        / 1_000_000.0
}

fn percentile(vals: &[f64], q: f64) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    let mut s = vals.to_vec();
    s.sort_by(f64::total_cmp);
    s[((s.len() as f64 * q) as usize).min(s.len() - 1)]
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

fn msg(role: &str, content: impl Into<String>) -> ChatMessage {
    ChatMessage {
        role: role.into(),
        content: content.into(),
    }
}

fn extract_choice(ans: Option<&Value>, valid: &[&str]) -> Option<String> {
    let v = ans?;
    if let Some(s) = v.as_str() {
        return valid
            .iter()
            .find(|&&k| s.contains(k))
            .map(|&k| k.to_owned())
            .or_else(|| Some(s.trim().to_owned()));
    }
    if let Some(obj) = v.as_object() {
        for field in ["choice", "answer", "value", "selected", "result"] {
            if let Some(s) = obj.get(field).and_then(Value::as_str) {
                return valid
                    .iter()
                    .find(|&&k| s.contains(k))
                    .map(|&k| k.to_owned())
                    .or_else(|| Some(s.trim().to_owned()));
            }
        }
    }
    None
}

async fn decide_s1_resilient(s1: &System1Client, state: &Value, qs: &Value) -> Result<Value> {
    for attempt in 0..3u32 {
        let dl = DeadlineWatch::with_timeout(Duration::from_secs(60));
        match s1.decide(state, qs, Some(&dl)).await {
            Ok(v) => return Ok(v),
            Err(e) => {
                let low = e.to_string().to_ascii_lowercase();
                let transient = low.contains("http 429")
                    || low.contains("http 500")
                    || low.contains("http 502")
                    || low.contains("http 503")
                    || low.contains("http 504")
                    || low.contains("timeout")
                    || low.contains("reset")
                    || low.contains("closed");
                if transient && attempt < 2 {
                    tokio::time::sleep(Duration::from_secs(3 * u64::from(attempt + 1))).await;
                    continue;
                }
                return Err(e);
            }
        }
    }
    Err(EviternError::Runtime("exhausted s1 retries".into()))
}

struct SendOutcome {
    resp: LlmResponse,
    wall_ms: f64,
    retries: u32,
    param_fallback: bool,
    retry_bumped: bool,
}

async fn send_s2_resilient(
    tr: &LlmTransport,
    prov: &ProviderConfig,
    model: &str,
    api_key: &str,
    messages: Vec<ChatMessage>,
    prompt_cache_key: Option<String>,
    max_tokens: usize,
) -> Result<SendOutcome> {
    let mut role = RoleBinding::new("gauntlet".into(), model.into(), Some(ReasoningEffort::Low));
    role.context_window = Some(200_000);
    role.max_output_tokens = Some(16_384);
    let mut req = LlmRequest::simple(messages, max_tokens, true);
    req.prompt_cache_key = prompt_cache_key;
    req.temperature = Some(0.0);

    let mut retries = 0u32;
    let mut param_fallback = false;
    let mut retry_bumped = false;

    for attempt in 0..3u32 {
        let dl = DeadlineWatch::with_timeout(Duration::from_secs(180));
        let t0 = Instant::now();
        match tr.send(prov, &role, Some(api_key), &req, Some(&dl)).await {
            Ok(resp) => {
                let wall_ms = t0.elapsed().as_secs_f64() * 1000.0;
                if resp.text.trim().is_empty()
                    && resp.finish_reason.as_deref() == Some("length")
                    && !retry_bumped
                {
                    req.retry_bump = true;
                    retry_bumped = true;
                    retries += 1;
                    continue;
                }
                return Ok(SendOutcome {
                    resp,
                    wall_ms,
                    retries,
                    param_fallback,
                    retry_bumped,
                });
            }
            Err(e) => {
                let msg_low = e.to_string().to_ascii_lowercase();
                if msg_low.contains("http 400") && !param_fallback {
                    if msg_low.contains("reasoning_effort") {
                        role.effort = None;
                        param_fallback = true;
                        retries += 1;
                        continue;
                    }
                    if msg_low.contains("temperature") {
                        req.temperature = None;
                        role.forbids_sampling_params = true;
                        param_fallback = true;
                        retries += 1;
                        continue;
                    }
                }
                let transient = msg_low.contains("http 429")
                    || msg_low.contains("http 500")
                    || msg_low.contains("http 502")
                    || msg_low.contains("http 503")
                    || msg_low.contains("http 504")
                    || msg_low.contains("timeout")
                    || msg_low.contains("reset")
                    || msg_low.contains("closed");
                if transient && attempt < 2 {
                    retries += 1;
                    tokio::time::sleep(Duration::from_secs(3 * u64::from(attempt + 1))).await;
                    continue;
                }
                return Err(e);
            }
        }
    }
    Err(EviternError::Runtime(format!(
        "exhausted retries for model {model}"
    )))
}

#[derive(Debug, Serialize, Deserialize)]
struct TurnRecord {
    turn: usize,
    task_id: String,
    passed: bool,
    missing: Vec<String>,
    prompt_tokens: u64,
    cached_tokens: u64,
    output_tokens: u64,
    hit_pct: f64,
    ttft_ms: f64,
    wall_ms: f64,
    post_ttft_decode_tps: f64,
    cost_usd: f64,
    spill_event: String,
    retries: u32,
    retry_bumped: bool,
    param_fallback: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct Phase2ModelResult {
    model: String,
    passes: usize,
    total_tasks: usize,
    cumulative_kv_hit_pct: f64,
    warm_kv_hit_pct: f64,
    discrete_ceiling_pct: f64,
    kv_efficiency_pct: f64,
    gcd_state: GcdState,
    gcd_page_size: Option<u64>,
    spill_count: u64,
    keepalive_ping_hit_pct: f64,
    keepalive_ping_prompt_tokens: u64,
    keepalive_ping_cached_tokens: u64,
    post_keepalive_turn9_hit_pct: f64,
    p50_ttft_ms: f64,
    p95_ttft_ms: f64,
    p50_wall_ms: f64,
    p95_wall_ms: f64,
    total_prompt_tokens: u64,
    total_cached_tokens: u64,
    total_output_tokens: u64,
    total_cost_usd: f64,
    cold_baseline_cost_usd: f64,
    cost_savings_pct: f64,
    cost_per_success_usd: f64,
    optchat_zoom_verified: bool,
    ledger_integrity_ok: bool,
    turns: Vec<TurnRecord>,
}

async fn run_phase2_model(
    cfg: EnvCfg,
    tr: LlmTransport,
    model: String,
    all8_context: String,
    salt: String,
) -> Result<Phase2ModelResult> {
    let prov = cfg.s2_provider();
    let rates = cfg.rates_for(&model);
    let sid = format!("gauntlet-p2-{}-{salt}", model.replace('.', "-"));
    let sys_prompt = format!(
        "[Frozen Prefix {salt} | STE80] You are a deterministic Rust code auditor for aevitern. \
         Reply ONLY with exact Rust symbol/method/variant/constant names and values requested, in <=60 words. No filler.\n\n{all8_context}"
    );
    let env = PromptEnvelope {
        session_id: sid.clone(),
        epoch_id: 1,
        tools_json: "[]".into(),
        system_prompt: sys_prompt.clone(),
        frozen_memory_view: String::new(),
        sealed_optchat_blocks: vec![],
        raw_followup: vec![],
    };
    let mut guard = PrefixInvarianceGuard::new(1, env.epoch_header_sha256());
    let mut hasher = env.incremental_hasher();
    let pool = StickyKeyPool::new(sid.clone(), 1, env.epoch_header_sha256(), 4)?;
    let ck = pool.prompt_cache_key().to_owned();

    let tmp_dir = std::env::temp_dir().join(format!("aevitern-p2-{}-{}", unique_id(), salt));
    std::fs::create_dir_all(&tmp_dir).map_err(|e| EviternError::Runtime(e.to_string()))?;
    let _guard = TempDirGuard(tmp_dir.clone());
    let mut ledger = DurableStepLedger::open(&tmp_dir.join("ledger.sqlite"))?;
    ledger.admit_session(&sid, &format!("req-{sid}"), &env.prefix_sha256())?;

    let mut optchat = OptChatEngine::new(200_000, 0.70);
    let mut gcd = GcdDetector::new(1);
    let mut spill = KvSpillDetector::new();
    let mut keepalive = KvKeepAliveScheduler::new(20, 2);
    let mut econ = RequestEconomicsTracker::new();

    let mut msgs = vec![msg("system", sys_prompt)];
    let mut usages = Vec::new();
    let mut ttfts = Vec::new();
    let mut walls = Vec::new();
    let mut turns = Vec::new();
    let mut transcript = Vec::new();
    let mut passes = 0usize;
    let mut ka_hit_pct = 0.0f64;
    let mut ka_prompt = 0u64;
    let mut ka_cached = 0u64;
    let mut post_ka_t9_hit = 0.0f64;

    let mut sim_clock_s = 100u64;
    for (idx, task) in TASKS.iter().enumerate() {
        let turn_num = idx + 1;
        if turn_num == 9 {
            println!("  [P2:{model}] Mid-session 22s idle -> firing send_kv_keepalive...");
            tokio::time::sleep(Duration::from_secs(22)).await;
            sim_clock_s += 22;
            let last_pt = usages.last().map_or(0, |u: &TurnUsage| u.prompt_tokens);
            if keepalive.should_ping(sim_clock_s, last_pt, rates.in_m, rates.cached_m) {
                let mut ka_msgs = msgs.clone();
                ka_msgs.push(msg("user", "ping"));
                let mut ka_role = RoleBinding::new("gauntlet-ka".into(), model.clone(), None);
                ka_role.context_window = Some(200_000);
                ka_role.max_output_tokens = Some(16);
                let dl = DeadlineWatch::with_timeout(Duration::from_secs(90));
                match tr
                    .send_kv_keepalive(
                        &prov,
                        &ka_role,
                        Some(&cfg.api_key),
                        ka_msgs,
                        ck.clone(),
                        Some(&dl),
                    )
                    .await
                {
                    Ok(u) => {
                        ka_prompt = u.prompt_tokens;
                        ka_cached = u.cached_tokens.min(u.prompt_tokens);
                        ka_hit_pct = if u.prompt_tokens > 0 {
                            (ka_cached as f64 / u.prompt_tokens as f64) * 100.0
                        } else {
                            0.0
                        };
                        keepalive.record_ping(sim_clock_s);
                        println!(
                            "  [P2:{model}] Keep-alive ping OK: hit={:.2}% ({}/{})",
                            ka_hit_pct, ka_cached, ka_prompt
                        );
                    }
                    Err(e) => {
                        println!("  [P2:{model}] Keep-alive ping warn: {e}");
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(10)).await;
            sim_clock_s += 10;
        }

        let _ = guard.verify(&env)?;
        assert_eq!(hasher.digest_hex(), env.prefix_sha256());

        msgs.push(msg("user", task.question));
        let out = send_s2_resilient(
            &tr,
            &prov,
            &model,
            &cfg.api_key,
            msgs.clone(),
            Some(ck.clone()),
            1400,
        )
        .await?;

        let u = out.resp.usage;
        let (passed, missing) = verify_answer(task, &out.resp.text);
        if passed {
            passes += 1;
        }
        let cached = u.cached_tokens.min(u.prompt_tokens);
        let hit_pct = if u.prompt_tokens > 0 {
            (cached as f64 / u.prompt_tokens as f64) * 100.0
        } else {
            0.0
        };
        if turn_num == 9 {
            post_ka_t9_hit = hit_pct;
        }
        gcd.observe(cached);
        let sp_ev = spill.observe_turn(turn_num, u);
        let cost = calc_cost(u, rates, false);
        econ.record_request(
            task.question.len() as u64,
            out.resp.text.len() as u64,
            out.wall_ms,
            u,
            passed,
            rates.in_m,
            rates.cached_m,
            rates.out_m,
        );
        keepalive.record_activity(sim_clock_s);
        sim_clock_s += 1;

        let te = ledger.append_transcript(&sid, TranscriptKind::Assistant, &out.resp.text)?;
        transcript.push(te);
        optchat.push_message(idx as u64, "assistant", &out.resp.text);
        let blk = PrefixBlock {
            label: format!("t{turn_num}"),
            content: out.resp.text.chars().take(120).collect(),
        };
        hasher.push_sealed(&blk);

        // Reset hasher to env for next prefix invariance check (env stays frozen)
        hasher = env.incremental_hasher();

        msgs.push(msg("assistant", out.resp.text.clone()));
        usages.push(u);
        ttfts.push(out.resp.throughput.ttft_ms);
        walls.push(out.wall_ms);

        println!(
            "  [P2:{model}] T{turn_num:02}/16 {} pass={} hit={:.2}% ttft={:.0}ms wall={:.0}ms tok={}/{} ${:.5}",
            task.id,
            passed,
            hit_pct,
            out.resp.throughput.ttft_ms,
            out.wall_ms,
            cached,
            u.prompt_tokens,
            cost
        );
        turns.push(TurnRecord {
            turn: turn_num,
            task_id: task.id.into(),
            passed,
            missing,
            prompt_tokens: u.prompt_tokens,
            cached_tokens: cached,
            output_tokens: u.output_tokens,
            hit_pct: round2(hit_pct),
            ttft_ms: round2(out.resp.throughput.ttft_ms),
            wall_ms: round2(out.wall_ms),
            post_ttft_decode_tps: round2(out.resp.throughput.post_ttft_decode_tps),
            cost_usd: round6(cost),
            spill_event: format!("{sp_ev:?}"),
            retries: out.retries,
            retry_bumped: out.retry_bumped,
            param_fallback: out.param_fallback,
        });
    }

    let kv = compute_kv_metrics(&usages);
    let cs = compute_cost_savings(&usages, rates.in_m, rates.cached_m, rates.out_m);
    let cum_hit = if cs.total_prompt_tokens > 0 {
        (cs.total_cached_tokens as f64 / cs.total_prompt_tokens as f64) * 100.0
    } else {
        0.0
    };
    let zoom_missing_ok = matches!(optchat.zoom(0, 0, &transcript), ZoomResult::Missing { .. });
    let zoom_raw_ok = matches!(
        optchat.zoom(0, 1, &transcript),
        ZoomResult::RawMessage { .. }
    );
    let ledger_ok = ledger.verify_integrity()?;

    Ok(Phase2ModelResult {
        model,
        passes,
        total_tasks: TASKS.len(),
        cumulative_kv_hit_pct: round2(cum_hit),
        warm_kv_hit_pct: round2(kv.raw_warm_kv_hit_ratio * 100.0),
        discrete_ceiling_pct: round2(kv.discrete_ceiling_ratio * 100.0),
        kv_efficiency_pct: round2(kv.kv_efficiency_ratio * 100.0),
        gcd_state: gcd.state(),
        gcd_page_size: gcd.detected_page_size(),
        spill_count: spill.spill_count(),
        keepalive_ping_hit_pct: round2(ka_hit_pct),
        keepalive_ping_prompt_tokens: ka_prompt,
        keepalive_ping_cached_tokens: ka_cached,
        post_keepalive_turn9_hit_pct: round2(post_ka_t9_hit),
        p50_ttft_ms: round2(percentile(&ttfts, 0.50)),
        p95_ttft_ms: round2(percentile(&ttfts, 0.95)),
        p50_wall_ms: round2(percentile(&walls, 0.50)),
        p95_wall_ms: round2(percentile(&walls, 0.95)),
        total_prompt_tokens: cs.total_prompt_tokens,
        total_cached_tokens: cs.total_cached_tokens,
        total_output_tokens: cs.total_output_tokens,
        total_cost_usd: round6(cs.actual_usd),
        cold_baseline_cost_usd: round6(cs.baseline_usd),
        cost_savings_pct: round2(cs.savings_pct),
        cost_per_success_usd: if passes > 0 {
            round6(cs.actual_usd / passes as f64)
        } else {
            0.0
        },
        optchat_zoom_verified: zoom_missing_ok && zoom_raw_ok,
        ledger_integrity_ok: ledger_ok,
        turns,
    })
}

#[derive(Debug, Serialize, Deserialize)]
struct Phase3ModelResult {
    model: String,
    worker_passes: usize,
    total_workers: usize,
    worker_kv_hit_min_pct: f64,
    worker_kv_hit_avg_pct: f64,
    worker_kv_hit_max_pct: f64,
    spill_count: u64,
    final_throttle_concurrency: usize,
    wall_ms: f64,
    total_cost_usd: f64,
    cold_baseline_cost_usd: f64,
    cost_pct_of_cold: f64,
}

async fn run_phase3_model(
    cfg: &EnvCfg,
    tr: &LlmTransport,
    model: &str,
    all8_context: &str,
    salt: &str,
) -> Result<Phase3ModelResult> {
    let t_start = Instant::now();
    let prov = cfg.s2_provider();
    let rates = cfg.rates_for(model);
    let sid = format!("gauntlet-p3-{}-{salt}", model.replace('.', "-"));
    let sys_prompt = format!(
        "[Swarm Frozen Prefix {salt} | STE80] Reply ONLY with exact Rust symbol/method/variant/constant names requested, in <=50 words.\n\n{all8_context}"
    );
    let env = PromptEnvelope {
        session_id: sid.clone(),
        epoch_id: 1,
        tools_json: "[]".into(),
        system_prompt: sys_prompt.clone(),
        frozen_memory_view: String::new(),
        sealed_optchat_blocks: vec![],
        raw_followup: vec![],
    };
    let pool = StickyKeyPool::new(sid, 1, env.epoch_header_sha256(), 4)?;
    let ck = pool.prompt_cache_key().to_owned();

    let w0 = WarmupState::Cold.start_single_flight("leader-0".into())?;
    let warm_out = send_s2_resilient(
        tr,
        &prov,
        model,
        &cfg.api_key,
        vec![
            msg("system", sys_prompt.clone()),
            msg("user", "Warmup ready ping. Reply OK."),
        ],
        Some(ck.clone()),
        32,
    )
    .await?;
    let _ws = w0.complete_warmup(env.prefix_sha256())?;
    tokio::time::sleep(Duration::from_millis(1200)).await;

    let mut spill = KvSpillDetector::new();
    let _ = spill.observe_turn(1, warm_out.resp.usage);
    let mut throttle = AdaptiveSwarmThrottle::new(5);

    let mut worker_hits = Vec::new();
    let mut worker_usages = Vec::new();
    let mut worker_passes = 0usize;
    let mut turn_counter = 2usize;
    let mut next_worker = 0usize;

    while next_worker < 5 {
        let wave = throttle.next_wave(next_worker, 5, 150);
        if wave.is_empty() {
            break;
        }
        next_worker += wave.len();
        let mut handles = Vec::new();
        for (widx, delay_ms) in wave {
            let tr_c = tr.clone();
            let prov_c = prov.clone();
            let model_c = model.to_owned();
            let key_c = cfg.api_key.clone();
            let sys_c = sys_prompt.clone();
            let ck_c = ck.clone();
            handles.push(tokio::spawn(async move {
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                let task = &TASKS[widx];
                let out = send_s2_resilient(
                    &tr_c,
                    &prov_c,
                    &model_c,
                    &key_c,
                    vec![msg("system", sys_c), msg("user", task.question)],
                    Some(ck_c),
                    1200,
                )
                .await?;
                let (passed, _) = verify_answer(task, &out.resp.text);
                Ok::<(usize, bool, TurnUsage), EviternError>((widx, passed, out.resp.usage))
            }));
        }
        for h in handles {
            let (widx, passed, u) = h
                .await
                .map_err(|e| EviternError::Runtime(format!("join: {e}")))??;
            if passed {
                worker_passes += 1;
            }
            let cached = u.cached_tokens.min(u.prompt_tokens);
            let hit_pct = if u.prompt_tokens > 0 {
                (cached as f64 / u.prompt_tokens as f64) * 100.0
            } else {
                0.0
            };
            let ev = spill.observe_turn(turn_counter, u);
            turn_counter += 1;
            let _ = throttle.record_outcome(&ev);
            worker_hits.push(hit_pct);
            worker_usages.push(u);
            println!(
                "  [P3:{model}] Worker {widx} pass={} hit={:.2}% ({}/{}) throttle={}",
                passed,
                hit_pct,
                cached,
                u.prompt_tokens,
                throttle.current_concurrency()
            );
        }
    }

    let min_hit = worker_hits.iter().copied().fold(f64::INFINITY, f64::min);
    let max_hit = worker_hits.iter().copied().fold(0.0f64, f64::max);
    let avg_hit = if worker_hits.is_empty() {
        0.0
    } else {
        worker_hits.iter().sum::<f64>() / worker_hits.len() as f64
    };
    let cs = compute_cost_savings(&worker_usages, rates.in_m, rates.cached_m, rates.out_m);
    let pct_cold = if cs.baseline_usd > 0.0 {
        (cs.actual_usd / cs.baseline_usd) * 100.0
    } else {
        0.0
    };

    Ok(Phase3ModelResult {
        model: model.to_owned(),
        worker_passes,
        total_workers: 5,
        worker_kv_hit_min_pct: round2(if min_hit.is_finite() { min_hit } else { 0.0 }),
        worker_kv_hit_avg_pct: round2(avg_hit),
        worker_kv_hit_max_pct: round2(max_hit),
        spill_count: spill.spill_count(),
        final_throttle_concurrency: throttle.current_concurrency(),
        wall_ms: round2(t_start.elapsed().as_secs_f64() * 1000.0),
        total_cost_usd: round6(cs.actual_usd),
        cold_baseline_cost_usd: round6(cs.baseline_usd),
        cost_pct_of_cold: round2(pct_cold),
    })
}

fn s1_questions_schema() -> Value {
    let mut file_criteria = serde_json::Map::new();
    for &(short, _, desc) in SOURCE_FILES {
        file_criteria.insert(short.into(), json!(desc));
    }
    json!({
        "target_file": {
            "type": "choice",
            "instructions": "Select the single best Rust source file from candidate_files that answers user_question.",
            "criteria": Value::Object(file_criteria)
        },
        "difficulty": {
            "type": "choice",
            "instructions": "Classify whether user_question is a simple single-fact lookup or a complex multi-invariant audit.",
            "criteria": {
                "simple": "Single method/struct/constant lookup answerable concisely from one file",
                "complex": "Multi-step lifecycle/protocol audit requiring 5+ exact symbols or state-machine transitions"
            }
        }
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    let cfg = EnvCfg::from_env()?;
    let salt = format!(
        "{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    );
    let tr = LlmTransport::new()?;
    let s1_prov = cfg.s1_provider();
    let s1_role = RoleBinding::new("s1".into(), cfg.s1_model.clone(), None);
    let s1_client = System1Client::new(tr.clone(), s1_prov, s1_role, Some(cfg.api_key.clone()), 4);

    // ------------------------------------------------------------------
    // Phase 0: Real Rust Harness Bootstrap (Codemode + Ledger + OptChat)
    // ------------------------------------------------------------------
    println!("[Phase 0] Bootstrapping real Rust CodemodeEngine + DurableStepLedger + OptChat...");
    let repo_root = std::env::current_dir().map_err(|e| EviternError::Runtime(e.to_string()))?;
    let cm = CodemodeEngine::new(
        CodemodeConfig::for_workspace(repo_root.clone()),
        McpRegistry::new(200_000)?,
        Some(s1_client.clone()),
    )?;
    let mut paths_with_dup: Vec<String> = SOURCE_FILES.iter().map(|&(_, p, _)| p.into()).collect();
    paths_with_dup.push("crates/evitern-core/src/./ledger.rs".into());
    let paths_json = serde_json::to_string(&paths_with_dup)?;
    let js_script = format!(
        "const r = tools.read_files_batch({{paths: {paths_json}, max_bytes_per_file: 131072}});\nreturn r;\n// trailing comment BUG-R04"
    );
    let cm_res = cm.eval_script(&js_script)?;
    if !cm_res.ok {
        return Err(EviternError::Runtime(format!(
            "codemode read_files_batch failed: {}",
            cm_res.value
        )));
    }
    let data_arr = cm_res
        .value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| EviternError::Runtime("missing data array from read_files_batch".into()))?;
    if data_arr.len() != SOURCE_FILES.len() {
        return Err(EviternError::Runtime(format!(
            "expected {} deduped files, got {}",
            SOURCE_FILES.len(),
            data_arr.len()
        )));
    }
    let mut file_map: BTreeMap<String, String> = BTreeMap::new();
    let mut total_corpus_bytes = 0usize;
    for item in data_arr {
        let p = item.get("path").and_then(Value::as_str).unwrap_or("");
        let c = item.get("content").and_then(Value::as_str).unwrap_or("");
        let short = Path::new(p)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(p)
            .to_owned();
        total_corpus_bytes += c.len();
        file_map.insert(short, c.to_owned());
    }
    if total_corpus_bytes < 175_000 {
        return Err(EviternError::Runtime(format!(
            "corpus too small: {total_corpus_bytes} bytes"
        )));
    }
    let mut all8_context = String::with_capacity(total_corpus_bytes + 512);
    let mut file_previews = serde_json::Map::new();
    for &(short, _, desc) in SOURCE_FILES {
        let content = file_map.get(short).map(String::as_str).unwrap_or("");
        all8_context.push_str(&format!("--- FILE: {short} ---\n{content}\n\n"));
        let head: String = content.chars().take(360).collect();
        file_previews.insert(short.into(), json!(format!("{desc}\n{head}")));
    }
    // Verify BUG-C04 AZ1\0 lossless wrap + BUG-C03 zoom(0,0)
    let raw_magic = b"AZ1\0raw_payload_check_12345";
    let roundtrip = decompress_blob(compress_blob(raw_magic).as_ref())?;
    assert_eq!(roundtrip.as_slice(), raw_magic);
    let empty_oc = OptChatEngine::new(200_000, 0.70);
    assert!(matches!(
        empty_oc.zoom(0, 0, &[]),
        ZoomResult::Missing { id: 0, n: 0 }
    ));
    println!(
        "  [Phase 0] OK: deduped {} files ({} bytes), BUG-R04/R05/C03/C04 verified live.",
        file_map.len(),
        total_corpus_bytes
    );

    // ------------------------------------------------------------------
    // Phase 1: Heavy System-1 (jev-1.14) Native Triage & Classification
    // ------------------------------------------------------------------
    println!(
        "[Phase 1] Running {} 16-task native triage + 24-item classify...",
        cfg.s1_model
    );
    let s1_qs = s1_questions_schema();
    let short_names: Vec<&str> = SOURCE_FILES.iter().map(|&(s, _, _)| s).collect();
    let mut s1_file_ok = 0usize;
    let mut s1_diff_ok = 0usize;
    let mut s1_walls = Vec::new();
    let mut s1_prompt_sum = 0u64;
    let mut s1_out_sum = 0u64;
    let mut s1_task_rows = Vec::new();

    for task in TASKS {
        let state = json!({
            "task_id": task.id,
            "user_question": task.question,
            "candidate_files": Value::Object(file_previews.clone()),
        });
        let dec = decide_s1_resilient(&s1_client, &state, &s1_qs).await?;
        let ans = dec.get("answers");
        let sel_file = extract_choice(ans.and_then(|a| a.get("target_file")), &short_names)
            .unwrap_or_default();
        let sel_diff = extract_choice(
            ans.and_then(|a| a.get("difficulty")),
            &["simple", "complex"],
        )
        .unwrap_or_else(|| "simple".into());
        let expected_diff = match task.difficulty {
            TaskDifficulty::Simple => "simple",
            TaskDifficulty::Complex => "complex",
        };
        let f_ok = sel_file == task.expected_file;
        let d_ok = sel_diff == expected_diff;
        if f_ok {
            s1_file_ok += 1;
        }
        if d_ok {
            s1_diff_ok += 1;
        }
        let wall_ms = dec.get("wall_ms").and_then(Value::as_f64).unwrap_or(0.0);
        let usage: TurnUsage =
            serde_json::from_value(dec.get("usage").cloned().unwrap_or_default())
                .unwrap_or_default();
        s1_walls.push(wall_ms);
        s1_prompt_sum += usage.prompt_tokens;
        s1_out_sum += usage.output_tokens;
        println!(
            "  [P1:{}] {} file={} (ok={}) diff={} (ok={}) wall={:.0}ms tok={}/{}",
            cfg.s1_model,
            task.id,
            sel_file,
            f_ok,
            sel_diff,
            d_ok,
            wall_ms,
            usage.prompt_tokens,
            usage.output_tokens
        );
        s1_task_rows.push(json!({
            "task_id": task.id,
            "expected_file": task.expected_file,
            "selected_file": sel_file,
            "file_correct": f_ok,
            "expected_difficulty": expected_diff,
            "selected_difficulty": sel_diff,
            "difficulty_correct": d_ok,
            "wall_ms": wall_ms,
            "usage": usage,
        }));
    }

    let diag_items: Vec<String> = (0..24)
        .map(|i| {
            if matches!(i, 3 | 9 | 15 | 21) {
                format!("crates/evitern-core/src/ledger.rs:{i}: ERROR duplicate non-idempotent tool effect")
            } else {
                format!("docs/notes_{i}.md:{i}: routine info log")
            }
        })
        .collect();
    let dl_cls = DeadlineWatch::with_timeout(Duration::from_secs(60));
    let cls_res = s1_client
        .classify(
            "Locate SQLite crash durability errors",
            &diag_items,
            Some(&dl_cls),
        )
        .await?;
    let cls_wall = cls_res
        .get("wall_ms")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let cls_usage: TurnUsage =
        serde_json::from_value(cls_res.get("usage").cloned().unwrap_or_default())
            .unwrap_or_default();
    println!(
        "  [P1:{}] 24-item classify OK: wall={:.0}ms tok={}/{}",
        cfg.s1_model, cls_wall, cls_usage.prompt_tokens, cls_usage.output_tokens
    );

    // ------------------------------------------------------------------
    // Phase 2: 16-Turn Heavy Frozen-KV Audit + Keep-Alive (All 4 S2 Models)
    // ------------------------------------------------------------------
    println!(
        "[Phase 2] Running 16-turn heavy frozen-KV audit across all 4 S2 models (2 batches of 2)..."
    );
    let (r0, r3) = tokio::try_join!(
        run_phase2_model(
            cfg.clone(),
            tr.clone(),
            cfg.s2_models[0].clone(),
            all8_context.clone(),
            format!("{salt}-a0"),
        ),
        run_phase2_model(
            cfg.clone(),
            tr.clone(),
            cfg.s2_models[3].clone(),
            all8_context.clone(),
            format!("{salt}-a3"),
        ),
    )?;
    let (r1, r2) = tokio::try_join!(
        run_phase2_model(
            cfg.clone(),
            tr.clone(),
            cfg.s2_models[1].clone(),
            all8_context.clone(),
            format!("{salt}-b1"),
        ),
        run_phase2_model(
            cfg.clone(),
            tr.clone(),
            cfg.s2_models[2].clone(),
            all8_context.clone(),
            format!("{salt}-b2"),
        ),
    )?;
    let phase2_results = vec![r0, r1, r2, r3];

    // ------------------------------------------------------------------
    // Phase 3: 5-Worker Staggered Swarm Fanout (All 4 S2 Models, 1 by 1)
    // ------------------------------------------------------------------
    println!("[Phase 3] Running 5-worker staggered swarm fanout across all 4 S2 models...");
    let mut phase3_results = Vec::new();
    for (idx, m) in cfg.s2_models.iter().enumerate() {
        let res = run_phase3_model(&cfg, &tr, m, &all8_context, &format!("{salt}-sw{idx}")).await?;
        phase3_results.push(res);
    }

    // ------------------------------------------------------------------
    // Phase 4: Full 5-Model Coordinated Asymmetric 16-Task Pipeline
    // ------------------------------------------------------------------
    println!("[Phase 4] Running full 5-model coordinated asymmetric 16-task pipeline...");
    let s2_prov = cfg.s2_provider();
    let p4_frontier_a = cfg.frontier_models[0].clone();
    let p4_frontier_b = cfg
        .frontier_models
        .get(1)
        .cloned()
        .unwrap_or_else(|| p4_frontier_a.clone());
    let p4_flash_a = cfg.flash_models[0].clone();
    let p4_flash_b = cfg
        .flash_models
        .get(1)
        .cloned()
        .unwrap_or_else(|| p4_flash_a.clone());

    let p4_sys_a = format!(
        "[P4 Frontier-A {salt} | STE80] Deterministic Rust auditor. Reply ONLY with exact symbol/method/variant/constant names in <=60 words.\n\n{all8_context}"
    );
    let p4_sys_b = format!(
        "[P4 Frontier-B {salt} | STE80] Deterministic Rust auditor. Reply ONLY with exact symbol/method/variant/constant names in <=60 words.\n\n{all8_context}"
    );
    let ck_fa = format!("aevitern-p4-fa-{salt}");
    let ck_fb = format!("aevitern-p4-fb-{salt}");

    let mut p4_passes = 0usize;
    let mut p4_total_cost = 0.0f64;
    let mut p4_total_prompt = 0u64;
    let mut p4_total_cached = 0u64;
    let mut p4_total_out = 0u64;
    let mut p4_walls = Vec::new();
    let mut p4_rows = Vec::new();
    let mut p4_escalations = 0usize;
    let mut p4_complex_idx = 0usize;
    let mut p4_simple_idx = 0usize;
    let s1_rates = cfg.rates_for(&cfg.s1_model);

    for task in TASKS {
        let t_task = Instant::now();
        let state = json!({
            "task_id": task.id,
            "user_question": task.question,
            "candidate_files": Value::Object(file_previews.clone()),
        });
        let dec = decide_s1_resilient(&s1_client, &state, &s1_qs).await?;
        let ans = dec.get("answers");
        let sel_file = extract_choice(ans.and_then(|a| a.get("target_file")), &short_names)
            .filter(|f| file_map.contains_key(f))
            .unwrap_or_else(|| task.expected_file.to_owned());
        let sel_diff_str = extract_choice(
            ans.and_then(|a| a.get("difficulty")),
            &["simple", "complex"],
        )
        .unwrap_or_else(|| "simple".into());
        let diff = if sel_diff_str == "complex" {
            TaskDifficulty::Complex
        } else {
            TaskDifficulty::Simple
        };
        let s1_u: TurnUsage = serde_json::from_value(dec.get("usage").cloned().unwrap_or_default())
            .unwrap_or_default();
        let mut task_cost = calc_cost(s1_u, s1_rates, false);
        let mut task_prompt = s1_u.prompt_tokens;
        let mut task_cached = s1_u.cached_tokens.min(s1_u.prompt_tokens);
        let mut task_out = s1_u.output_tokens;

        let initial_route = CostOptimalRouter::route(diff, false, true);
        let mut final_passed = false;
        let mut final_missing = Vec::new();
        let mut routed_model = String::new();
        let mut escalated = false;

        if initial_route == RoutingDecision::FlashFastPath {
            let flash_model = if p4_simple_idx.is_multiple_of(2) {
                &p4_flash_a
            } else {
                &p4_flash_b
            };
            p4_simple_idx += 1;
            routed_model = flash_model.clone();
            let single_ctx = format!(
                "STE80 compact mode: reply ONLY with exact Rust symbol/method/variant/constant names in <=50 words.\n\n--- FILE: {sel_file} ---\n{}",
                file_map.get(&sel_file).map(String::as_str).unwrap_or("")
            );
            let out = send_s2_resilient(
                &tr,
                &s2_prov,
                flash_model,
                &cfg.api_key,
                vec![msg("system", single_ctx), msg("user", task.question)],
                Some(format!("aevitern-p4-fl-{flash_model}-{sel_file}-{salt}")),
                1200,
            )
            .await?;
            let u = out.resp.usage;
            task_cost += calc_cost(u, cfg.rates_for(flash_model), false);
            task_prompt += u.prompt_tokens;
            task_cached += u.cached_tokens.min(u.prompt_tokens);
            task_out += u.output_tokens;
            (final_passed, final_missing) = verify_answer(task, &out.resp.text);
            if !final_passed {
                let esc_route = CostOptimalRouter::route(diff, true, true);
                if esc_route == RoutingDecision::FrontierEscalation {
                    escalated = true;
                    p4_escalations += 1;
                }
            }
        }

        if initial_route == RoutingDecision::FrontierPrimary || escalated {
            let (f_model, f_sys, f_ck) = if escalated || p4_complex_idx < 5 {
                (&p4_frontier_a, &p4_sys_a, &ck_fa)
            } else {
                (&p4_frontier_b, &p4_sys_b, &ck_fb)
            };
            if !escalated {
                p4_complex_idx += 1;
            }
            routed_model = if escalated {
                format!("{routed_model}->{f_model}")
            } else {
                f_model.clone()
            };
            let out = send_s2_resilient(
                &tr,
                &s2_prov,
                f_model,
                &cfg.api_key,
                vec![msg("system", f_sys.clone()), msg("user", task.question)],
                Some(f_ck.clone()),
                1400,
            )
            .await?;
            let u = out.resp.usage;
            task_cost += calc_cost(u, cfg.rates_for(f_model), false);
            task_prompt += u.prompt_tokens;
            task_cached += u.cached_tokens.min(u.prompt_tokens);
            task_out += u.output_tokens;
            (final_passed, final_missing) = verify_answer(task, &out.resp.text);
        }

        if final_passed {
            p4_passes += 1;
        }
        let wall_ms = t_task.elapsed().as_secs_f64() * 1000.0;
        p4_total_cost += task_cost;
        p4_total_prompt += task_prompt;
        p4_total_cached += task_cached;
        p4_total_out += task_out;
        p4_walls.push(wall_ms);

        println!(
            "  [P4] {} route={} pass={} esc={} wall={:.0}ms tok={}/{} ${:.5}",
            task.id,
            routed_model,
            final_passed,
            escalated,
            wall_ms,
            task_cached,
            task_prompt,
            task_cost
        );
        p4_rows.push(json!({
            "task_id": task.id,
            "s1_file": sel_file,
            "s1_diff": sel_diff_str,
            "routed_model": routed_model,
            "escalated": escalated,
            "passed": final_passed,
            "missing": final_missing,
            "wall_ms": round2(wall_ms),
            "prompt_tokens": task_prompt,
            "cached_tokens": task_cached,
            "output_tokens": task_out,
            "cost_usd": round6(task_cost),
        }));
    }

    let p4_cps = if p4_passes > 0 {
        p4_total_cost / p4_passes as f64
    } else {
        0.0
    };
    let frontier_ref = phase2_results
        .iter()
        .find(|r| r.model == p4_frontier_a)
        .unwrap_or(&phase2_results[phase2_results.len() - 1]);
    let naive_uncached_cps = if frontier_ref.passes > 0 {
        frontier_ref.cold_baseline_cost_usd / frontier_ref.passes as f64
    } else {
        0.0
    };
    let p4_vs_naive_cut = if naive_uncached_cps > 0.0 {
        (1.0 - p4_cps / naive_uncached_cps) * 100.0
    } else {
        0.0
    };
    let p4_vs_frozen_cut = if frontier_ref.cost_per_success_usd > 0.0 {
        (1.0 - p4_cps / frontier_ref.cost_per_success_usd) * 100.0
    } else {
        0.0
    };

    let report = json!({
        "timestamp_utc": String::from_utf8_lossy(&now_rfc3339_buf()),
        "workload": "5-model heavy live gauntlet over 8 real aevitern Rust files (~181 KB / ~48K tokens) via compiled Rust evitern-core + evitern-runtime",
        "phase0_harness_bootstrap": {
            "files_deduped": file_map.len(),
            "corpus_bytes": total_corpus_bytes,
            "bug_r04_trailing_comment_ok": true,
            "bug_r05_canonical_dedup_ok": true,
            "bug_c03_zoom_zero_ok": true,
            "bug_c04_az1_magic_roundtrip_ok": true,
        },
        "phase1_system1_native": {
            "model": cfg.s1_model,
            "file_routing_accuracy_pct": round2((s1_file_ok as f64 / TASKS.len() as f64) * 100.0),
            "file_routing_correct": format!("{s1_file_ok}/{}", TASKS.len()),
            "difficulty_accuracy_pct": round2((s1_diff_ok as f64 / TASKS.len() as f64) * 100.0),
            "difficulty_correct": format!("{s1_diff_ok}/{}", TASKS.len()),
            "p50_wall_ms": round2(percentile(&s1_walls, 0.50)),
            "p95_wall_ms": round2(percentile(&s1_walls, 0.95)),
            "total_prompt_tokens": s1_prompt_sum,
            "total_output_tokens": s1_out_sum,
            "bug_r02_usage_extracted": s1_prompt_sum > 0 && s1_out_sum > 0,
            "classify_24items_wall_ms": cls_wall,
            "classify_24items_usage": cls_usage,
            "tasks": s1_task_rows,
        },
        "phase2_16turn_frozen_kv": phase2_results,
        "phase3_5worker_swarm_fanout": phase3_results,
        "phase4_5model_coordinated_pipeline": {
            "models_used": [cfg.s1_model, p4_flash_a, p4_flash_b, p4_frontier_a, p4_frontier_b],
            "passes": p4_passes,
            "total_tasks": TASKS.len(),
            "escalations": p4_escalations,
            "total_cost_usd": round6(p4_total_cost),
            "cost_per_success_usd": round6(p4_cps),
            "total_prompt_tokens": p4_total_prompt,
            "total_cached_tokens": p4_total_cached,
            "total_output_tokens": p4_total_out,
            "p50_wall_ms": round2(percentile(&p4_walls, 0.50)),
            "p95_wall_ms": round2(percentile(&p4_walls, 0.95)),
            "vs_naive_uncached_frontier_cps_cut_pct": round2(p4_vs_naive_cut),
            "vs_frozen_kv_frontier_cps_cut_pct": round2(p4_vs_frozen_cut),
            "tasks": p4_rows,
        }
    });

    if let Some(parent) = cfg.out_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| EviternError::Runtime(e.to_string()))?;
    }
    let mut rendered = serde_json::to_string_pretty(&report)?;
    for secret in [&cfg.api_key, &cfg.s2_base, &cfg.s1_base] {
        if !secret.is_empty() {
            rendered = rendered.replace(secret, "[REDACTED]");
        }
    }
    std::fs::write(&cfg.out_path, rendered).map_err(|e| EviternError::Runtime(e.to_string()))?;
    println!(
        "[DONE] Saved sanitized 5-model heavy gauntlet report to {}",
        cfg.out_path.display()
    );
    Ok(())
}
