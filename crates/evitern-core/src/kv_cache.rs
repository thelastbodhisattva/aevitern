use crate::error::{EviternError, Result};
use crate::ledger::MemoryEpochState;
use crate::mcp::McpRegistry;
use crate::prompt::OutputStyleEpochState;
use serde::{Deserialize, Serialize};

pub const DEFAULT_REPLICA_SAFE_CONCURRENCY: usize = 3;
pub const DEFAULT_TURN0_COMMIT_DELAY_MS: u64 = 1_500;
pub const KV_SPILL_MIN_PROMPT_TOKENS: u64 = 1_024;
pub const DEFAULT_FREE_MODEL_CACHE_RATIO: f64 = 0.10;

#[inline]
fn san_f(v: f64) -> f64 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrefixBlock {
    pub label: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptEnvelope {
    pub session_id: String,
    pub epoch_id: u64,
    pub tools_json: String,
    pub system_prompt: String,
    pub frozen_memory_view: String,
    pub sealed_optchat_blocks: Vec<PrefixBlock>,
    pub raw_followup: Vec<PrefixBlock>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrefixDriftBlame {
    pub segment: String,
    pub block_index: Option<usize>,
    pub expected_hash: String,
    pub actual_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrefixInvarianceGuard {
    epoch_id: u64,
    expected_header_sha256: String,
    sealed_len: usize,
    #[serde(default)]
    tools_hash: Option<String>,
    #[serde(default)]
    system_hash: Option<String>,
    #[serde(default)]
    memory_hash: Option<String>,
    #[serde(default)]
    block_hashes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StickyKeyPool {
    session_id: String,
    epoch_id: u64,
    header_sha256: String,
    pool_size: usize,
    immutable_key: String,
    miss_count: u64,
    #[serde(default)]
    shared_pool: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct EpochCoordinator;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnUsage {
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostSavingsTelemetry {
    pub baseline_usd: f64,
    pub actual_usd: f64,
    pub saved_usd: f64,
    pub savings_pct: f64,
    pub total_prompt_tokens: u64,
    pub total_cached_tokens: u64,
    pub total_output_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KvEfficiencyMetrics {
    pub raw_warm_kv_hit_ratio: f64,
    pub discrete_ceiling_ratio: f64,
    pub kv_efficiency_ratio: f64,
    pub warm_turns_counted: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThroughputMetrics {
    pub ttft_ms: f64,
    pub total_wall_s: f64,
    pub visible_output_tokens: u64,
    pub end_to_end_wall_tps: f64,
    pub sustained_decode_tps: Option<f64>,
    pub post_ttft_decode_tps: f64,
    pub rolling_tps_p50: Option<f64>,
    pub rolling_tps_p95: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WarmupState {
    Cold,
    Warming { leader_id: String },
    Warm { prefix_sha256: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdaptiveSwarmThrottle {
    max_cap: usize,
    current: usize,
    good_streak: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KvKeepAliveScheduler {
    interval_s: u64,
    max_pings_per_idle: u32,
    last_activity_or_ping_s: u64,
    pings_sent: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EconomicsSummary {
    pub total_requests: u64,
    pub successes: u64,
    pub success_rate_pct: f64,
    pub cost_per_success_usd: f64,
    pub bytes_per_success: f64,
    pub p50_latency_ms: f64,
    pub p95_latency_ms: f64,
    pub kv_hit_pct: f64,
    pub total_cost_usd: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RequestEconomicsTracker {
    total_requests: u64,
    successes: u64,
    total_bytes: u64,
    total_prompt_tokens: u64,
    total_cached_tokens: u64,
    total_cost_usd: f64,
    latencies_ms: Vec<f64>,
}

impl WarmupState {
    pub fn start_single_flight(self, leader_id: String) -> Result<Self> {
        match self {
            Self::Cold => Ok(Self::Warming { leader_id }),
            o => Err(EviternError::transition(format!("{o:?}"), "Warming")),
        }
    }

    pub fn complete_warmup(self, prefix_sha256: String) -> Result<Self> {
        match self {
            Self::Warming { .. } => Ok(Self::Warm { prefix_sha256 }),
            o => Err(EviternError::transition(format!("{o:?}"), "Warm")),
        }
    }

    pub fn propagation_stagger_ms(worker_index: usize) -> u64 {
        1_000u64.saturating_add((worker_index as u64).saturating_mul(150))
    }
}

pub fn first_turn_commit_delay_ms(turn_idx: usize, turn_wall_ms: u64, min_commit_ms: u64) -> u64 {
    if turn_idx == 0 {
        min_commit_ms.saturating_sub(turn_wall_ms)
    } else {
        0
    }
}

fn hash_hdr(tools: &str, sys: &str, mem: &str, sep: &[u8]) -> blake3::Hasher {
    let mut h = blake3::Hasher::new();
    for s in [tools.as_bytes(), sys.as_bytes(), mem.as_bytes()] {
        h.update(&(s.len() as u64).to_le_bytes());
        h.update(s);
        h.update(sep);
    }
    h
}

fn hash_str(s: &str) -> String {
    blake3::hash(s.as_bytes()).to_hex().to_string()
}

fn feed_blk(h: &mut blake3::Hasher, b: &PrefixBlock) {
    h.update(b"\n---BLK:");
    h.update(&(b.label.len() as u64).to_le_bytes());
    h.update(b.label.as_bytes());
    h.update(&(b.content.len() as u64).to_le_bytes());
    h.update(b.content.as_bytes());
}

fn hash_block(b: &PrefixBlock) -> String {
    let mut h = blake3::Hasher::new();
    feed_blk(&mut h, b);
    h.finalize().to_hex().to_string()
}

fn derive_key(sid: &str, ep: u64, hdr: &str) -> String {
    let mut h = blake3::Hasher::new();
    for p in [
        &(sid.len() as u64).to_le_bytes()[..],
        sid.as_bytes(),
        &ep.to_le_bytes()[..],
        &(hdr.len() as u64).to_le_bytes()[..],
        hdr.as_bytes(),
    ] {
        h.update(p);
    }
    let hex = h.finalize().to_hex();
    format!("aevitern-{}", &hex.as_str()[..24])
}

impl PromptEnvelope {
    pub fn prefix_sha256(&self) -> String {
        let mut h = hash_hdr(
            &self.tools_json,
            &self.system_prompt,
            &self.frozen_memory_view,
            b"\n---\n",
        );
        for b in &self.sealed_optchat_blocks {
            feed_blk(&mut h, b);
        }
        h.finalize().to_hex().to_string()
    }

    pub fn epoch_header_sha256(&self) -> String {
        hash_hdr(
            &self.tools_json,
            &self.system_prompt,
            &self.frozen_memory_view,
            b"\0",
        )
        .finalize()
        .to_hex()
        .to_string()
    }
}

impl PrefixInvarianceGuard {
    pub fn new(epoch_id: u64, expected_header_sha256: String) -> Self {
        Self {
            epoch_id,
            expected_header_sha256,
            sealed_len: 0,
            tools_hash: None,
            system_hash: None,
            memory_hash: None,
            block_hashes: Vec::new(),
        }
    }

    pub fn verify_detailed(
        &mut self,
        env: &PromptEnvelope,
    ) -> std::result::Result<String, PrefixDriftBlame> {
        if env.epoch_id != self.epoch_id {
            return Err(PrefixDriftBlame {
                segment: "epoch_id".into(),
                block_index: None,
                expected_hash: self.epoch_id.to_string(),
                actual_hash: env.epoch_id.to_string(),
            });
        }
        let actual_hdr = env.epoch_header_sha256();
        if actual_hdr != self.expected_header_sha256 {
            let (th, sh, mh) = (
                hash_str(&env.tools_json),
                hash_str(&env.system_prompt),
                hash_str(&env.frozen_memory_view),
            );
            for (seg, exp, act) in [
                ("tools_json", &self.tools_hash, th),
                ("system_prompt", &self.system_hash, sh),
                ("frozen_memory_view", &self.memory_hash, mh),
            ] {
                if let Some(e) = exp
                    && *e != act
                {
                    return Err(PrefixDriftBlame {
                        segment: seg.into(),
                        block_index: None,
                        expected_hash: e.clone(),
                        actual_hash: act,
                    });
                }
            }
            return Err(PrefixDriftBlame {
                segment: "header".into(),
                block_index: None,
                expected_hash: self.expected_header_sha256.clone(),
                actual_hash: actual_hdr,
            });
        }
        if self.tools_hash.is_none() {
            self.tools_hash = Some(hash_str(&env.tools_json));
            self.system_hash = Some(hash_str(&env.system_prompt));
            self.memory_hash = Some(hash_str(&env.frozen_memory_view));
        }
        if env.sealed_optchat_blocks.len() < self.sealed_len {
            return Err(PrefixDriftBlame {
                segment: "sealed_optchat_blocks".into(),
                block_index: Some(env.sealed_optchat_blocks.len()),
                expected_hash: self.sealed_len.to_string(),
                actual_hash: env.sealed_optchat_blocks.len().to_string(),
            });
        }
        for (idx, exp) in self.block_hashes.iter().enumerate() {
            let act = hash_block(&env.sealed_optchat_blocks[idx]);
            if *exp != act {
                return Err(PrefixDriftBlame {
                    segment: "sealed_optchat_block".into(),
                    block_index: Some(idx),
                    expected_hash: exp.clone(),
                    actual_hash: act,
                });
            }
        }
        for b in &env.sealed_optchat_blocks[self.block_hashes.len()..] {
            self.block_hashes.push(hash_block(b));
        }
        self.sealed_len = env.sealed_optchat_blocks.len();
        Ok(env.prefix_sha256())
    }

    pub fn verify(&mut self, env: &PromptEnvelope) -> Result<String> {
        self.verify_detailed(env).map_err(|b| {
            EviternError::ProtocolGuard(format!(
                "mid-epoch prefix drift in {}{}: expected {}, got {}",
                b.segment,
                b.block_index.map_or(String::new(), |i| format!("[{i}]")),
                b.expected_hash,
                b.actual_hash
            ))
        })
    }

    pub fn advance_epoch(&mut self, next: u64, hdr: String) -> Result<()> {
        if next <= self.epoch_id {
            return Err(EviternError::transition(
                format!("epoch({})", self.epoch_id),
                format!("epoch({next})"),
            ));
        }
        (self.epoch_id, self.expected_header_sha256, self.sealed_len) = (next, hdr, 0);
        (self.tools_hash, self.system_hash, self.memory_hash) = (None, None, None);
        self.block_hashes.clear();
        Ok(())
    }
}

impl StickyKeyPool {
    pub fn shared_prefix_key(header_sha256: &str) -> String {
        let mut h = blake3::Hasher::new();
        for p in [
            b"shared:".as_slice(),
            &(header_sha256.len() as u64).to_le_bytes()[..],
            header_sha256.as_bytes(),
        ] {
            h.update(p);
        }
        let hex = h.finalize().to_hex();
        format!("aevitern-shared-{}", &hex.as_str()[..24])
    }

    pub fn new_shared(epoch_id: u64, header_sha256: String, pool_size: usize) -> Result<Self> {
        if !(1..=16).contains(&pool_size) {
            return Err(EviternError::Config(
                "sticky pool_size must be in 1..=16".into(),
            ));
        }
        let immutable_key = Self::shared_prefix_key(&header_sha256);
        Ok(Self {
            session_id: String::new(),
            epoch_id,
            header_sha256,
            pool_size,
            immutable_key,
            miss_count: 0,
            shared_pool: true,
        })
    }

    pub fn new(
        session_id: String,
        epoch_id: u64,
        header_sha256: String,
        pool_size: usize,
    ) -> Result<Self> {
        if !(1..=16).contains(&pool_size) {
            return Err(EviternError::Config(
                "sticky pool_size must be in 1..=16".into(),
            ));
        }
        let immutable_key = derive_key(&session_id, epoch_id, &header_sha256);
        Ok(Self {
            session_id,
            epoch_id,
            header_sha256,
            pool_size,
            immutable_key,
            miss_count: 0,
            shared_pool: false,
        })
    }

    pub fn prompt_cache_key(&self) -> &str {
        &self.immutable_key
    }

    pub fn record_miss(&mut self) {
        self.miss_count = self.miss_count.saturating_add(1);
    }

    pub fn miss_count(&self) -> u64 {
        self.miss_count
    }

    pub fn pool_size(&self) -> usize {
        self.pool_size
    }

    pub fn epoch_id(&self) -> u64 {
        self.epoch_id
    }

    pub fn advance_epoch(&mut self, next: u64, hdr: String) -> Result<()> {
        if next <= self.epoch_id {
            return Err(EviternError::transition(
                format!("epoch({})", self.epoch_id),
                format!("epoch({next})"),
            ));
        }
        (self.epoch_id, self.header_sha256, self.miss_count) = (next, hdr, 0);
        self.immutable_key = if self.shared_pool {
            Self::shared_prefix_key(&self.header_sha256)
        } else {
            derive_key(&self.session_id, self.epoch_id, &self.header_sha256)
        };
        Ok(())
    }
}

impl AdaptiveSwarmThrottle {
    pub fn new(max_cap: usize) -> Self {
        let max_cap = max_cap.max(1);
        Self {
            max_cap,
            current: max_cap.clamp(1, DEFAULT_REPLICA_SAFE_CONCURRENCY),
            good_streak: 0,
        }
    }

    pub fn current_concurrency(&self) -> usize {
        self.current.clamp(1, self.max_cap.max(1))
    }

    pub fn record_outcome(&mut self, event: &KvSpillEvent) -> usize {
        let cap = self.max_cap.max(1);
        self.current = self.current.clamp(1, cap);
        match event {
            KvSpillEvent::ReplicaSpill { .. } => {
                self.current = self.current.saturating_sub(1).max(1);
                self.good_streak = 0;
            }
            KvSpillEvent::WarmHit { hit_pct } if *hit_pct >= 90.0 => {
                self.good_streak = self.good_streak.saturating_add(1);
                if self.good_streak >= 3 {
                    self.current = self.current.saturating_add(1).min(cap).max(1);
                    self.good_streak = 0;
                }
            }
            _ => {}
        }
        self.current
    }

    pub fn next_wave(
        &self,
        next_worker_idx: usize,
        total_workers: usize,
        stagger_ms: u64,
    ) -> Vec<(usize, u64)> {
        if next_worker_idx >= total_workers {
            return Vec::new();
        }
        if next_worker_idx == 0 {
            return vec![(0, 0)];
        }
        let end = next_worker_idx
            .saturating_add(self.current_concurrency())
            .min(total_workers);
        (next_worker_idx..end)
            .enumerate()
            .map(|(pos, wid)| (wid, (pos as u64).saturating_mul(stagger_ms)))
            .collect()
    }

    pub fn next_wave_post_trunk(&self, remaining: usize, trunk_warmed: bool) -> usize {
        if remaining == 0 {
            return 0;
        }
        if trunk_warmed {
            remaining.min(self.current_concurrency())
        } else {
            1
        }
    }
}

impl KvKeepAliveScheduler {
    pub fn new(interval_s: u64, max_pings_per_idle: u32) -> Self {
        Self {
            interval_s,
            max_pings_per_idle,
            last_activity_or_ping_s: 0,
            pings_sent: 0,
        }
    }

    pub fn record_activity(&mut self, now_s: u64) {
        self.last_activity_or_ping_s = now_s;
        self.pings_sent = 0;
    }

    pub fn should_ping(&self, now_s: u64, prompt_tokens: u64, in_m: f64, cached_m: f64) -> bool {
        self.interval_s > 0
            && self.pings_sent < self.max_pings_per_idle
            && now_s.saturating_sub(self.last_activity_or_ping_s) >= self.interval_s
            && prompt_tokens >= 256
            && in_m.is_finite()
            && cached_m.is_finite()
            && in_m >= 0.0
            && cached_m >= 0.0
            && ((in_m == 0.0 && cached_m == 0.0)
                || (prompt_tokens as f64 * cached_m) < (prompt_tokens as f64 * in_m))
    }

    pub fn record_ping(&mut self, now_s: u64) {
        self.last_activity_or_ping_s = now_s;
        self.pings_sent = self.pings_sent.saturating_add(1);
    }

    pub fn pings_sent_this_idle(&self) -> u32 {
        self.pings_sent
    }
}

impl RequestEconomicsTracker {
    pub fn new() -> Self {
        Self::default()
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "records per-request economics telemetry"
    )]
    pub fn record_request(
        &mut self,
        bytes_tx: u64,
        bytes_rx: u64,
        latency_ms: f64,
        usage: TurnUsage,
        succeeded: bool,
        in_m: f64,
        cached_m: f64,
        out_m: f64,
    ) {
        let (latency_ms, in_m, cached_m, out_m) = (
            san_f(latency_ms),
            san_f(in_m),
            san_f(cached_m),
            san_f(out_m),
        );
        self.total_requests = self.total_requests.saturating_add(1);
        if succeeded {
            self.successes = self.successes.saturating_add(1);
        }
        self.total_bytes = self
            .total_bytes
            .saturating_add(bytes_tx.saturating_add(bytes_rx));
        let cached = usage.cached_tokens.min(usage.prompt_tokens);
        let uncached = usage.prompt_tokens.saturating_sub(cached);
        self.total_prompt_tokens = self.total_prompt_tokens.saturating_add(usage.prompt_tokens);
        self.total_cached_tokens = self.total_cached_tokens.saturating_add(cached);
        let req_cost = (uncached as f64 * in_m
            + cached as f64 * cached_m
            + usage.output_tokens as f64 * out_m)
            / 1_000_000.0;
        if req_cost.is_finite() {
            self.total_cost_usd += req_cost.max(0.0);
        }
        self.latencies_ms.push(latency_ms);
    }

    pub fn summary(&self) -> EconomicsSummary {
        let mut sorted = self.latencies_ms.clone();
        sorted.sort_by(f64::total_cmp);
        let pct = |q: f64| {
            if sorted.is_empty() {
                0.0
            } else {
                sorted[((sorted.len() as f64 * q) as usize).min(sorted.len() - 1)]
            }
        };
        let ratio = |num: f64, den: u64| if den > 0 { num / den as f64 } else { 0.0 };
        EconomicsSummary {
            total_requests: self.total_requests,
            successes: self.successes,
            success_rate_pct: ratio(self.successes as f64 * 100.0, self.total_requests),
            cost_per_success_usd: ratio(self.total_cost_usd, self.successes),
            bytes_per_success: ratio(self.total_bytes as f64, self.successes),
            p50_latency_ms: pct(0.50),
            p95_latency_ms: pct(0.95),
            kv_hit_pct: ratio(
                self.total_cached_tokens as f64 * 100.0,
                self.total_prompt_tokens,
            ),
            total_cost_usd: self.total_cost_usd,
        }
    }
}

pub fn canonical_json_string(value: &serde_json::Value) -> Result<String> {
    let mut out = Vec::with_capacity(128);
    write_canonical(value, &mut out)?;
    String::from_utf8(out).map_err(|e| EviternError::ProtocolGuard(e.to_string()))
}

fn write_canonical(v: &serde_json::Value, out: &mut Vec<u8>) -> Result<()> {
    match v {
        serde_json::Value::Array(a) => {
            out.push(b'[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_canonical(x, out)?;
            }
            out.push(b']');
        }
        serde_json::Value::Object(m) => {
            let mut kv: Vec<_> = m.iter().collect();
            kv.sort_unstable_by_key(|&(k, _)| k.as_str());
            out.push(b'{');
            for (i, (k, val)) in kv.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                serde_json::to_writer(&mut *out, k)?;
                out.push(b':');
                write_canonical(val, out)?;
            }
            out.push(b'}');
        }
        other => serde_json::to_writer(out, other)?,
    }
    Ok(())
}

impl EpochCoordinator {
    pub fn advance_all(
        next: u64,
        mcp: &mut McpRegistry,
        style: &mut OutputStyleEpochState,
        pool: &mut StickyKeyPool,
        mem: MemoryEpochState,
        hdr: String,
    ) -> Result<MemoryEpochState> {
        if next <= mcp.epoch_id()
            || next <= style.epoch_id()
            || next <= pool.epoch_id()
            || next <= mem.active_epoch()
        {
            return Err(EviternError::transition(
                format!("epoch({})", pool.epoch_id()),
                format!("epoch({next})"),
            ));
        }
        let next_mem = match mem {
            MemoryEpochState::SwapReady { .. } => mem.commit_epoch_swap(next)?,
            o => o.advance_epoch_lockstep(next)?,
        };
        mcp.unfreeze_at_epoch(next)?;
        style.advance_epoch(next)?;
        pool.advance_epoch(next, hdr)?;
        Ok(next_mem)
    }

    pub fn recover_from_drift(
        guard: &mut PrefixInvarianceGuard,
        mcp: &mut McpRegistry,
        style: &mut OutputStyleEpochState,
        pool: &mut StickyKeyPool,
        mem: MemoryEpochState,
        new_hdr: String,
    ) -> Result<(u64, MemoryEpochState)> {
        let next = guard
            .epoch_id
            .max(mcp.epoch_id())
            .max(style.epoch_id())
            .max(pool.epoch_id())
            .max(mem.active_epoch())
            .saturating_add(1);
        let next_mem = Self::advance_all(next, mcp, style, pool, mem, new_hdr.clone())?;
        guard.advance_epoch(next, new_hdr)?;
        Ok((next, next_mem))
    }
}

pub fn compute_cost_savings(
    turns: &[TurnUsage],
    in_m: f64,
    c_m: f64,
    out_m: f64,
) -> CostSavingsTelemetry {
    let (in_m, c_m, out_m) = (san_f(in_m), san_f(c_m), san_f(out_m));
    let (p, c, o) = turns.iter().fold((0u64, 0u64, 0u64), |(p, c, o), t| {
        (
            p.saturating_add(t.prompt_tokens),
            c.saturating_add(t.cached_tokens.min(t.prompt_tokens)),
            o.saturating_add(t.output_tokens),
        )
    });
    let baseline = (p as f64 * in_m + o as f64 * out_m) / 1_000_000.0;
    let actual = ((p - c) as f64 * in_m + c as f64 * c_m + o as f64 * out_m) / 1_000_000.0;
    let saved = (baseline - actual).max(0.0);
    CostSavingsTelemetry {
        baseline_usd: baseline,
        actual_usd: actual,
        saved_usd: saved,
        savings_pct: if baseline > 0.0 {
            (saved / baseline) * 100.0
        } else {
            0.0
        },
        total_prompt_tokens: p,
        total_cached_tokens: c,
        total_output_tokens: o,
    }
}

pub fn compute_kv_metrics(turns: &[TurnUsage]) -> KvEfficiencyMetrics {
    if turns.len() < 2 {
        return KvEfficiencyMetrics {
            raw_warm_kv_hit_ratio: 0.0,
            discrete_ceiling_ratio: 0.0,
            kv_efficiency_ratio: 0.0,
            warm_turns_counted: 0,
        };
    }
    let (mut p_sum, mut c_sum, mut ceil_sum) = (0u128, 0u128, 0u128);
    for w in turns.windows(2) {
        p_sum += u128::from(w[1].prompt_tokens);
        c_sum += u128::from(w[1].cached_tokens.min(w[1].prompt_tokens));
        ceil_sum += u128::from(w[0].prompt_tokens)
            .saturating_add(u128::from(w[0].output_tokens))
            .min(u128::from(w[1].prompt_tokens));
    }
    let raw = if p_sum > 0 {
        c_sum as f64 / p_sum as f64
    } else {
        0.0
    };
    let ceil = if p_sum > 0 {
        (ceil_sum as f64 / p_sum as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    KvEfficiencyMetrics {
        raw_warm_kv_hit_ratio: raw,
        discrete_ceiling_ratio: ceil,
        kv_efficiency_ratio: if ceil > 0.0 {
            (raw / ceil).clamp(0.0, 1.0)
        } else {
            0.0
        },
        warm_turns_counted: turns.len() - 1,
    }
}

pub fn compute_throughput(
    ttft_ms: f64,
    total_wall_s: f64,
    vis: u64,
    frames: &[(f64, u64)],
) -> ThroughputMetrics {
    let fin = |v: f64| if v.is_finite() && v > 0.0 { v } else { 0.0 };
    let (ttft_ms, total_wall_s) = (san_f(ttft_ms), san_f(total_wall_s));
    let e2e = if total_wall_s > 0.0 {
        fin(vis as f64 / total_wall_s)
    } else {
        0.0
    };
    let dec = (total_wall_s - ttft_ms / 1_000.0).max(0.0);
    let mut rates = Vec::new();
    let mut clean: Vec<(f64, u64)> = Vec::with_capacity(frames.len());
    let mut prev_t = 0.0f64;
    for &(t, n) in frames {
        if t.is_finite() && t >= prev_t {
            clean.push((t, n));
            prev_t = t;
        }
    }
    let (mut left, mut win_tok) = (0usize, 0u128);
    for (i, &(t_end, n)) in clean.iter().enumerate() {
        win_tok += u128::from(n);
        while left <= i && t_end - clean[left].0 > 1.0 {
            win_tok -= u128::from(clean[left].1);
            left += 1;
        }
        let dt = t_end - clean[left].0;
        let tok = win_tok.min(u128::from(u64::MAX)) as u64;
        if dt >= 0.25 && tok > 0 {
            let r = fin(tok as f64 / dt);
            if r > 0.0 {
                rates.push(r);
            }
        }
    }
    rates.sort_by(f64::total_cmp);
    let pct = |q: f64| {
        (!rates.is_empty()).then(|| rates[((rates.len() as f64 * q) as usize).min(rates.len() - 1)])
    };
    ThroughputMetrics {
        ttft_ms,
        total_wall_s,
        visible_output_tokens: vis,
        end_to_end_wall_tps: e2e,
        sustained_decode_tps: (vis >= 1_000 && dec > 0.05).then(|| fin(vis as f64 / dec)),
        post_ttft_decode_tps: if dec > 0.001 {
            fin(vis as f64 / dec)
        } else {
            e2e
        },
        rolling_tps_p50: pct(0.50),
        rolling_tps_p95: pct(0.95),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum KvSpillEvent {
    Cold,
    WarmHit {
        hit_pct: f64,
    },
    ReplicaSpill {
        turn: usize,
        prompt_tokens: u64,
        prev_cached: u64,
    },
    PartialDrop {
        hit_pct: f64,
        prev_hit_pct: f64,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct KvSpillDetector {
    prev_prompt: u64,
    prev_cached: u64,
    prev_hit_pct: f64,
    prev_warmed: bool,
    #[serde(default)]
    trunk_prompt: u64,
    spill_count: u64,
    consecutive_spills: u64,
    last_hit_pct: f64,
}

impl KvSpillDetector {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn seeded_from_trunk(trunk_prompt_tokens: usize) -> Self {
        let trunk = trunk_prompt_tokens as u64;
        if trunk == 0 {
            return Self::new();
        }
        Self {
            prev_prompt: trunk,
            prev_cached: trunk,
            prev_hit_pct: 0.0,
            prev_warmed: true,
            trunk_prompt: trunk,
            spill_count: 0,
            consecutive_spills: 0,
            last_hit_pct: 0.0,
        }
    }

    pub fn observe_turn(&mut self, turn: usize, usage: TurnUsage) -> KvSpillEvent {
        let cached = usage.cached_tokens.min(usage.prompt_tokens);
        let hit_pct = if usage.prompt_tokens > 0 {
            (cached as f64 / usage.prompt_tokens as f64) * 100.0
        } else {
            0.0
        };
        let is_fork_turn1 = self.trunk_prompt > 0 && turn <= 1;
        let baseline_prev_cached = if is_fork_turn1 {
            self.trunk_prompt
        } else {
            self.prev_cached
        };
        let baseline_hit_pct = if is_fork_turn1 {
            if usage.prompt_tokens > 0 {
                (self.trunk_prompt.min(usage.prompt_tokens) as f64 / usage.prompt_tokens as f64)
                    * 100.0
            } else {
                0.0
            }
        } else {
            self.prev_hit_pct
        };
        let is_cold = if is_fork_turn1 {
            false
        } else {
            turn <= 1 || self.prev_prompt == 0
        };
        let event = if is_cold {
            KvSpillEvent::Cold
        } else if usage.prompt_tokens >= KV_SPILL_MIN_PROMPT_TOKENS
            && self.prev_warmed
            && usage.cached_tokens == 0
        {
            self.spill_count = self.spill_count.saturating_add(1);
            self.consecutive_spills = self.consecutive_spills.saturating_add(1);
            KvSpillEvent::ReplicaSpill {
                turn,
                prompt_tokens: usage.prompt_tokens,
                prev_cached: baseline_prev_cached,
            }
        } else if hit_pct + 20.0 < baseline_hit_pct {
            self.consecutive_spills = 0;
            KvSpillEvent::PartialDrop {
                hit_pct,
                prev_hit_pct: baseline_hit_pct,
            }
        } else {
            self.consecutive_spills = 0;
            KvSpillEvent::WarmHit { hit_pct }
        };
        self.prev_prompt = usage.prompt_tokens;
        self.prev_cached = cached;
        self.prev_hit_pct = hit_pct;
        self.last_hit_pct = hit_pct;
        if usage.prompt_tokens > 0 {
            self.prev_warmed = true;
        }
        event
    }

    pub fn spill_count(&self) -> u64 {
        self.spill_count
    }

    pub fn consecutive_spills(&self) -> u64 {
        self.consecutive_spills
    }

    pub fn last_hit_pct(&self) -> f64 {
        self.last_hit_pct
    }
}

pub fn effective_cache_ratio(in_m: f64, cached_in_m: f64) -> f64 {
    if !in_m.is_finite() || !cached_in_m.is_finite() || in_m <= 0.0 || cached_in_m < 0.0 {
        DEFAULT_FREE_MODEL_CACHE_RATIO
    } else {
        (cached_in_m / in_m).clamp(0.01, 1.0)
    }
}

pub fn despike_wire_prompt_tokens(
    prev_prompt: usize,
    wire_prompt: usize,
    byte_est: usize,
) -> usize {
    let byte_cap = byte_est.saturating_add(byte_est / 4);
    let prev_cap = if byte_est > 0 {
        prev_prompt.saturating_add(prev_prompt / 4)
    } else {
        prev_prompt.saturating_add(prev_prompt / 2)
    };
    let cap = prev_cap.max(byte_cap);
    if cap > 0 {
        wire_prompt.min(cap)
    } else {
        wire_prompt
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sticky_pool_key_is_immutable_across_misses_even_with_multiple_slots() -> Result<()> {
        let mut pool = StickyKeyPool::new("s1".into(), 1, "h1".into(), 4)?;
        let k0 = pool.prompt_cache_key().to_owned();
        for _ in 0..10 {
            pool.record_miss();
        }
        assert_eq!(pool.prompt_cache_key(), k0);
        pool.advance_epoch(2, "h2".into())?;
        assert_ne!(pool.prompt_cache_key(), k0);
        Ok(())
    }

    #[test]
    fn blake3_prefix_digest_is_64_lowercase_hex_and_deterministic() {
        let env = PromptEnvelope {
            session_id: "s".into(),
            epoch_id: 1,
            tools_json: "[{\"a\":1}]".into(),
            system_prompt: "sys".into(),
            frozen_memory_view: "mem".into(),
            sealed_optchat_blocks: vec![PrefixBlock {
                label: "b0".into(),
                content: "turn-0".into(),
            }],
            raw_followup: vec![],
        };
        let hdr = env.epoch_header_sha256();
        let pref = env.prefix_sha256();
        assert_eq!(hdr.len(), 64);
        assert_eq!(pref.len(), 64);
        assert!(
            pref.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        assert_ne!(hdr, pref);
    }

    #[test]
    fn discrete_ceiling_accounts_for_output_tokens_and_never_exceeds_one() {
        let m = compute_kv_metrics(&[
            TurnUsage {
                prompt_tokens: 10_000,
                cached_tokens: 0,
                output_tokens: 400,
            },
            TurnUsage {
                prompt_tokens: 10_600,
                cached_tokens: 10_240,
                output_tokens: 200,
            },
        ]);
        assert!(
            m.discrete_ceiling_ratio <= 1.0
                && m.kv_efficiency_ratio > 0.98
                && m.kv_efficiency_ratio <= 1.0
        );
    }

    #[test]
    fn sustained_decode_tps_requires_at_least_1000_visible_tokens() {
        assert!(
            compute_throughput(200.0, 2.0, 500, &[])
                .sustained_decode_tps
                .is_none()
        );
        assert!(
            compute_throughput(200.0, 20.2, 1_200, &[])
                .sustained_decode_tps
                .is_some()
        );
    }

    #[test]
    fn spill_detector_classifies_cold_warm_spill_and_partial_drop() {
        let mut d = KvSpillDetector::new();
        assert_eq!(
            d.observe_turn(
                1,
                TurnUsage {
                    prompt_tokens: 2_000,
                    cached_tokens: 0,
                    output_tokens: 50
                }
            ),
            KvSpillEvent::Cold
        );
        assert_eq!(
            d.observe_turn(
                2,
                TurnUsage {
                    prompt_tokens: 2_000,
                    cached_tokens: 1_900,
                    output_tokens: 50
                }
            ),
            KvSpillEvent::WarmHit { hit_pct: 95.0 }
        );
        assert_eq!(d.last_hit_pct(), 95.0);
        assert_eq!(
            d.observe_turn(
                3,
                TurnUsage {
                    prompt_tokens: 2_000,
                    cached_tokens: 0,
                    output_tokens: 50
                }
            ),
            KvSpillEvent::ReplicaSpill {
                turn: 3,
                prompt_tokens: 2_000,
                prev_cached: 1_900
            }
        );
        assert_eq!(d.spill_count(), 1);
        assert_eq!(d.consecutive_spills(), 1);
        assert_eq!(
            d.observe_turn(
                4,
                TurnUsage {
                    prompt_tokens: 2_000,
                    cached_tokens: 1_800,
                    output_tokens: 50
                }
            ),
            KvSpillEvent::WarmHit { hit_pct: 90.0 }
        );
        assert_eq!(d.consecutive_spills(), 0);
        assert_eq!(
            d.observe_turn(
                5,
                TurnUsage {
                    prompt_tokens: 2_000,
                    cached_tokens: 1_000,
                    output_tokens: 50
                }
            ),
            KvSpillEvent::PartialDrop {
                hit_pct: 50.0,
                prev_hit_pct: 90.0
            }
        );
        assert_eq!(d.consecutive_spills(), 0);
    }

    #[test]
    fn spill_detector_ignores_sub_1k_prompts_and_triggers_at_1024_floor() {
        let mut d = KvSpillDetector::new();
        assert_eq!(
            d.observe_turn(
                1,
                TurnUsage {
                    prompt_tokens: 363,
                    cached_tokens: 0,
                    output_tokens: 40
                }
            ),
            KvSpillEvent::Cold
        );
        for (turn, prompt_tokens) in [(2, 543), (3, 1_000), (4, 1_023)] {
            let ev = d.observe_turn(
                turn,
                TurnUsage {
                    prompt_tokens,
                    cached_tokens: 0,
                    output_tokens: 40,
                },
            );
            assert!(!matches!(ev, KvSpillEvent::ReplicaSpill { .. }));
            assert_eq!(d.spill_count(), 0);
            assert_eq!(d.consecutive_spills(), 0);
        }
        assert_eq!(
            d.observe_turn(
                5,
                TurnUsage {
                    prompt_tokens: KV_SPILL_MIN_PROMPT_TOKENS,
                    cached_tokens: 0,
                    output_tokens: 40,
                }
            ),
            KvSpillEvent::ReplicaSpill {
                turn: 5,
                prompt_tokens: 1_024,
                prev_cached: 0
            }
        );
        assert_eq!(d.spill_count(), 1);
        assert_eq!(d.consecutive_spills(), 1);

        let mut d2 = KvSpillDetector::new();
        assert_eq!(
            d2.observe_turn(
                1,
                TurnUsage {
                    prompt_tokens: 2_048,
                    cached_tokens: 0,
                    output_tokens: 30
                }
            ),
            KvSpillEvent::Cold
        );
        assert_eq!(
            d2.observe_turn(
                2,
                TurnUsage {
                    prompt_tokens: 2_048,
                    cached_tokens: 1_920,
                    output_tokens: 30
                }
            ),
            KvSpillEvent::WarmHit {
                hit_pct: (1_920.0 / 2_048.0) * 100.0
            }
        );
        assert!(matches!(
            d2.observe_turn(
                3,
                TurnUsage {
                    prompt_tokens: 1_023,
                    cached_tokens: 0,
                    output_tokens: 30
                }
            ),
            KvSpillEvent::PartialDrop { .. }
        ));
        assert_eq!(d2.spill_count(), 0);
        assert_eq!(d2.consecutive_spills(), 0);
    }

    #[test]
    fn adaptive_swarm_throttle_steps_down_on_spill_and_recovers_after_three_good_hits() {
        let mut t = AdaptiveSwarmThrottle::new(5);
        assert_eq!(t.current_concurrency(), DEFAULT_REPLICA_SAFE_CONCURRENCY);
        let spill = KvSpillEvent::ReplicaSpill {
            turn: 2,
            prompt_tokens: 1_000,
            prev_cached: 900,
        };
        assert_eq!(t.record_outcome(&spill), 2);
        assert_eq!(t.record_outcome(&spill), 1);
        assert_eq!(t.record_outcome(&spill), 1);
        let good = KvSpillEvent::WarmHit { hit_pct: 95.0 };
        assert_eq!(t.record_outcome(&good), 1);
        assert_eq!(t.record_outcome(&good), 1);
        assert_eq!(t.record_outcome(&good), 2);
    }

    #[test]
    fn adaptive_swarm_throttle_next_wave_reslices_after_spill() {
        let mut t = AdaptiveSwarmThrottle::new(5);
        assert_eq!(t.next_wave(0, 5, 150), vec![(0, 0)]);
        let spill = KvSpillEvent::ReplicaSpill {
            turn: 2,
            prompt_tokens: 1_000,
            prev_cached: 900,
        };
        assert_eq!(t.record_outcome(&spill), 2);
        assert_eq!(t.next_wave(1, 5, 150), vec![(1, 0), (2, 150)]);
        assert_eq!(t.record_outcome(&spill), 1);
        assert_eq!(t.next_wave(3, 5, 150), vec![(3, 0)]);
        assert!(t.next_wave(5, 5, 150).is_empty());
    }

    #[test]
    fn keepalive_scheduler_enforces_interval_cap_tokens_and_breakeven() {
        let mut s = KvKeepAliveScheduler::new(60, 2);
        s.record_activity(100);
        assert!(!s.should_ping(159, 1_000, 3.0, 0.3));
        assert!(!s.should_ping(160, 200, 3.0, 0.3));
        assert!(!s.should_ping(160, 1_000, 3.0, 3.0));
        assert!(s.should_ping(160, 1_000, 3.0, 0.3));
        s.record_ping(160);
        assert_eq!(s.pings_sent_this_idle(), 1);
        assert!(!s.should_ping(219, 1_000, 3.0, 0.3));
        assert!(s.should_ping(220, 1_000, 3.0, 0.3));
        s.record_ping(220);
        assert!(!s.should_ping(300, 1_000, 3.0, 0.3));
        s.record_activity(310);
        assert_eq!(s.pings_sent_this_idle(), 0);
        assert!(s.should_ping(370, 1_000, 3.0, 0.3));
    }

    #[test]
    fn request_economics_tracker_computes_cost_bytes_latency_and_kv_hit() {
        let mut t = RequestEconomicsTracker::new();
        assert_eq!(t.summary().total_requests, 0);
        assert_eq!(t.summary().cost_per_success_usd, 0.0);
        t.record_request(
            1_000,
            500,
            120.0,
            TurnUsage {
                prompt_tokens: 1_000,
                cached_tokens: 800,
                output_tokens: 100,
            },
            true,
            2.0,
            0.2,
            10.0,
        );
        t.record_request(
            2_000,
            500,
            300.0,
            TurnUsage {
                prompt_tokens: 1_000,
                cached_tokens: 1_000,
                output_tokens: 100,
            },
            false,
            2.0,
            0.2,
            10.0,
        );
        let s = t.summary();
        assert_eq!((s.total_requests, s.successes), (2, 1));
        assert!(
            (s.success_rate_pct - 50.0).abs() < 1e-9
                && (s.bytes_per_success - 4_000.0).abs() < 1e-9
                && (s.kv_hit_pct - 90.0).abs() < 1e-9
        );
        assert!(
            s.total_cost_usd > 0.0
                && (s.cost_per_success_usd - s.total_cost_usd).abs() < 1e-12
                && s.p95_latency_ms >= s.p50_latency_ms
        );
    }

    #[test]
    fn inv02_float_nan_and_overflow_safety() {
        let cs = compute_cost_savings(
            &[TurnUsage {
                prompt_tokens: 100,
                cached_tokens: 50,
                output_tokens: 10,
            }],
            f64::NAN,
            f64::INFINITY,
            -5.0,
        );
        assert!(
            cs.actual_usd.is_finite() && cs.baseline_usd.is_finite() && cs.saved_usd.is_finite()
        );
        let tp = compute_throughput(f64::NAN, f64::INFINITY, 10, &[(0.0, u64::MAX), (0.5, 1)]);
        assert!(tp.end_to_end_wall_tps.is_finite() && tp.post_ttft_decode_tps.is_finite());
    }

    #[test]
    fn post_trunk_wave_fork_spill_detector_and_wire_despiker() {
        let mut thr = AdaptiveSwarmThrottle::new(3);
        assert_eq!(thr.next_wave_post_trunk(0, true), 0);
        assert_eq!(thr.next_wave_post_trunk(3, false), 1);
        assert_eq!(thr.next_wave_post_trunk(3, true), 3);
        assert_eq!(thr.next_wave_post_trunk(2, true), 2);
        assert_eq!(thr.next_wave_post_trunk(5, true), 3);
        thr.record_outcome(&KvSpillEvent::ReplicaSpill {
            turn: 1,
            prompt_tokens: 12_000,
            prev_cached: 12_000,
        });
        assert_eq!(thr.next_wave_post_trunk(5, true), 2);

        // Zero-trunk seed behaves identically to Cold new().
        let mut zero_det = KvSpillDetector::seeded_from_trunk(0);
        assert_eq!(
            zero_det.observe_turn(
                1,
                TurnUsage {
                    prompt_tokens: 12_000,
                    cached_tokens: 0,
                    output_tokens: 40,
                }
            ),
            KvSpillEvent::Cold
        );

        // Warm-trunk seed catches real Turn-1 ReplicaSpill on forked branches!
        let mut fork_det = KvSpillDetector::seeded_from_trunk(12_000);
        assert_eq!(
            fork_det.observe_turn(
                1,
                TurnUsage {
                    prompt_tokens: 12_500,
                    cached_tokens: 0,
                    output_tokens: 40,
                }
            ),
            KvSpillEvent::ReplicaSpill {
                turn: 1,
                prompt_tokens: 12_500,
                prev_cached: 12_000,
            }
        );
        assert_eq!(fork_det.spill_count(), 1);
        assert_eq!(fork_det.consecutive_spills(), 1);

        // Subsequent warm hit recovers consecutive_spills.
        assert_eq!(
            fork_det.observe_turn(
                2,
                TurnUsage {
                    prompt_tokens: 13_000,
                    cached_tokens: 12_350,
                    output_tokens: 40,
                }
            ),
            KvSpillEvent::WarmHit { hit_pct: 95.0 }
        );
        assert_eq!(fork_det.consecutive_spills(), 0);

        // Reusing a trunk-seeded detector across a second branch's Turn 1 still detects spills.
        assert_eq!(
            fork_det.observe_turn(
                1,
                TurnUsage {
                    prompt_tokens: 12_400,
                    cached_tokens: 0,
                    output_tokens: 30,
                }
            ),
            KvSpillEvent::ReplicaSpill {
                turn: 1,
                prompt_tokens: 12_400,
                prev_cached: 12_000,
            }
        );
        assert_eq!(fork_det.spill_count(), 2);

        // Partial trunk eviction on Turn 1 reports PartialDrop against expected trunk fraction.
        let mut partial_det = KvSpillDetector::seeded_from_trunk(12_000);
        assert!(matches!(
            partial_det.observe_turn(
                1,
                TurnUsage {
                    prompt_tokens: 12_500,
                    cached_tokens: 2_000,
                    output_tokens: 30,
                }
            ),
            KvSpillEvent::PartialDrop { hit_pct, prev_hit_pct }
                if (hit_pct - 16.0).abs() < 1e-6 && (prev_hit_pct - 96.0).abs() < 1e-6
        ));

        // Healthy warm hit on a branch with a large suffix does not false-trigger PartialDrop.
        let mut ok_det = KvSpillDetector::seeded_from_trunk(10_000);
        assert!(matches!(
            ok_det.observe_turn(
                1,
                TurnUsage {
                    prompt_tokens: 16_000,
                    cached_tokens: 10_000,
                    output_tokens: 30,
                }
            ),
            KvSpillEvent::WarmHit { hit_pct } if (hit_pct - 62.5).abs() < 1e-6
        ));

        // 2.0x gateway double-counting despiker bounds spikes without clamping real growth.
        assert_eq!(despike_wire_prompt_tokens(50_000, 100_000, 52_000), 65_000);
        assert_eq!(despike_wire_prompt_tokens(50_000, 53_000, 52_000), 53_000);
        assert_eq!(despike_wire_prompt_tokens(50_000, 82_000, 80_000), 82_000);
        assert_eq!(despike_wire_prompt_tokens(60_000, 63_000, 40_000), 63_000);
        assert_eq!(despike_wire_prompt_tokens(50_000, 100_000, 0), 75_000);
        assert_eq!(despike_wire_prompt_tokens(0, 120_000, 50_000), 62_500);
        assert_eq!(despike_wire_prompt_tokens(0, 50_000, 0), 50_000);
        assert_eq!(
            despike_wire_prompt_tokens(usize::MAX, usize::MAX, usize::MAX),
            usize::MAX
        );
    }
}
