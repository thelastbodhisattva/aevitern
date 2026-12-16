use crate::error::{EviternError, Result};
use crate::hex_lower;
use crate::ledger::MemoryEpochState;
use crate::mcp::McpRegistry;
use crate::prompt::OutputStyleEpochState;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

macro_rules! decl_kv_types {
    () => {
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub struct PrefixBlock { pub label: String, pub content: String }
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub struct PromptEnvelope {
            pub session_id: String, pub epoch_id: u64, pub tools_json: String,
            pub system_prompt: String, pub frozen_memory_view: String,
            pub sealed_optchat_blocks: Vec<PrefixBlock>, pub raw_followup: Vec<PrefixBlock>,
        }
        #[derive(Debug, Clone)]
        pub struct IncrementalPrefixHasher { current: Sha256, header_sha256: String, sealed_count: usize }
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub struct PrefixInvarianceGuard { epoch_id: u64, expected_header_sha256: String, sealed_len: usize }
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub struct StickyKeyPool { session_id: String, epoch_id: u64, header_sha256: String, pool_size: usize, immutable_key: String, miss_count: u64 }
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum GcdState { Calibrating, Locked { page_size: u64, epoch_id: u64 } }
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub struct GcdDetector { state: GcdState, epoch_id: u64, samples: Vec<u64>, max_samples: usize }
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum CompactionTier { None, Tier1TrimRawFollowup, Tier2SummarizeSealedPreserveHeader }
        #[derive(Debug, Clone, Copy, Default)]
        pub struct EpochCoordinator;
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
        pub struct TurnUsage { pub prompt_tokens: u64, pub cached_tokens: u64, pub output_tokens: u64 }
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        pub struct CostSavingsTelemetry { pub baseline_usd: f64, pub actual_usd: f64, pub saved_usd: f64, pub savings_pct: f64, pub total_prompt_tokens: u64, pub total_cached_tokens: u64, pub total_output_tokens: u64 }
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        pub struct KvEfficiencyMetrics { pub raw_warm_kv_hit_ratio: f64, pub discrete_ceiling_ratio: f64, pub kv_efficiency_ratio: f64, pub warm_turns_counted: usize }
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        pub struct ThroughputMetrics { pub ttft_ms: f64, pub total_wall_s: f64, pub visible_output_tokens: u64, pub end_to_end_wall_tps: f64, pub sustained_decode_tps: Option<f64>, pub post_ttft_decode_tps: f64, pub rolling_tps_p50: Option<f64>, pub rolling_tps_p95: Option<f64> }
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub enum WarmupState { Cold, Warming { leader_id: String }, Warm { prefix_sha256: String } }
        impl WarmupState {
            pub fn start_single_flight(self, leader_id: String) -> Result<Self> { match self { Self::Cold => Ok(Self::Warming { leader_id }), o => Err(EviternError::transition(format!("{o:?}"), "Warming")) } }
            pub fn complete_warmup(self, prefix_sha256: String) -> Result<Self> { match self { Self::Warming { .. } => Ok(Self::Warm { prefix_sha256 }), o => Err(EviternError::transition(format!("{o:?}"), "Warm")) } }
            pub fn propagation_stagger_ms(worker_index: usize) -> u64 { 1_000u64.saturating_add((worker_index as u64).saturating_mul(150)) }
        }
        pub fn gcd_u64(mut a: u64, mut b: u64) -> u64 { while b != 0 { (a, b) = (b, a % b); } a }
        pub fn snap_to_page_boundary(tokens: u64, page_size: Option<u64>) -> u64 { match page_size { Some(p) if p > 0 => (tokens / p) * p, _ => tokens } }
        pub fn page_align_padding_tokens(tokens: u64, page_size: Option<u64>) -> u64 { match page_size { Some(p) if p > 0 => (p - (tokens % p)) % p, _ => 0 } }
        impl PromptEnvelope {
            pub fn prefix_sha256(&self) -> String { let mut h = hash_hdr(&self.tools_json, &self.system_prompt, &self.frozen_memory_view, b"\n---\n"); for b in &self.sealed_optchat_blocks { feed_blk(&mut h, b); } hex_lower(&h.finalize()) }
            pub fn epoch_header_sha256(&self) -> String { hex_lower(&hash_hdr(&self.tools_json, &self.system_prompt, &self.frozen_memory_view, b"\0").finalize()) }
            pub fn incremental_hasher(&self) -> IncrementalPrefixHasher { IncrementalPrefixHasher::from_envelope(self) }
        }
        impl PrefixInvarianceGuard {
            pub fn new(epoch_id: u64, expected_header_sha256: String) -> Self { Self { epoch_id, expected_header_sha256, sealed_len: 0 } }
            pub fn verify(&mut self, env: &PromptEnvelope) -> Result<String> {
                if env.epoch_id != self.epoch_id { return Err(EviternError::ProtocolGuard(format!("prefix epoch mismatch: expected {}, got {}", self.epoch_id, env.epoch_id))); }
                if env.epoch_header_sha256() != self.expected_header_sha256 { return Err(EviternError::ProtocolGuard("mid-epoch prefix header drift detected".into())); }
                if env.sealed_optchat_blocks.len() < self.sealed_len { return Err(EviternError::ProtocolGuard("mid-epoch sealed_optchat_blocks shrunk".into())); }
                self.sealed_len = env.sealed_optchat_blocks.len();
                Ok(env.prefix_sha256())
            }
            pub fn advance_epoch(&mut self, next: u64, hdr: String) -> Result<()> {
                if next <= self.epoch_id { return Err(EviternError::transition(format!("epoch({})", self.epoch_id), format!("epoch({next})"))); }
                (self.epoch_id, self.expected_header_sha256, self.sealed_len) = (next, hdr, 0);
                Ok(())
            }
        }
        impl StickyKeyPool {
            pub fn new(session_id: String, epoch_id: u64, header_sha256: String, pool_size: usize) -> Result<Self> {
                if !(1..=16).contains(&pool_size) { return Err(EviternError::Config("sticky pool_size must be in 1..=16".into())); }
                let immutable_key = derive_key(&session_id, epoch_id, &header_sha256);
                Ok(Self { session_id, epoch_id, header_sha256, pool_size, immutable_key, miss_count: 0 })
            }
            pub fn prompt_cache_key(&self) -> &str { &self.immutable_key }
            pub fn record_miss(&mut self) { self.miss_count = self.miss_count.saturating_add(1); }
            pub fn miss_count(&self) -> u64 { self.miss_count }
            pub fn pool_size(&self) -> usize { self.pool_size }
            pub fn epoch_id(&self) -> u64 { self.epoch_id }
            pub fn advance_epoch(&mut self, next: u64, hdr: String) -> Result<()> {
                if next <= self.epoch_id { return Err(EviternError::transition(format!("epoch({})", self.epoch_id), format!("epoch({next})"))); }
                (self.epoch_id, self.header_sha256, self.miss_count) = (next, hdr, 0);
                self.immutable_key = derive_key(&self.session_id, self.epoch_id, &self.header_sha256);
                Ok(())
            }
        }
    };
}
decl_kv_types!();

pub fn canonical_json_string(value: &serde_json::Value) -> Result<String> {
    let mut out = Vec::with_capacity(128);
    write_canonical(value, &mut out)?;
    String::from_utf8(out).map_err(|e| EviternError::ProtocolGuard(e.to_string()))
}

fn write_canonical(v: &serde_json::Value, out: &mut Vec<u8>) -> Result<()> {
    match v {
        serde_json::Value::Array(a) => {
            out.push(b'[');
            for (i, x) in a.iter().enumerate() { if i > 0 { out.push(b','); } write_canonical(x, out)?; }
            out.push(b']');
        }
        serde_json::Value::Object(m) => {
            let mut kv: Vec<_> = m.iter().collect();
            kv.sort_unstable_by_key(|&(k, _)| k.as_str());
            out.push(b'{');
            for (i, (k, val)) in kv.into_iter().enumerate() {
                if i > 0 { out.push(b','); }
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

fn hash_hdr(tools: &str, sys: &str, mem: &str, sep: &[u8]) -> Sha256 {
    let mut h = Sha256::new();
    for p in [tools.as_bytes(), sep, sys.as_bytes(), sep, mem.as_bytes()] { h.update(p); }
    h
}

fn feed_blk(h: &mut Sha256, b: &PrefixBlock) {
    for p in [b"\n---BLK:", b.label.as_bytes(), b"\n", b.content.as_bytes()] { h.update(p); }
}

impl IncrementalPrefixHasher {
    pub fn from_envelope(env: &PromptEnvelope) -> Self {
        let mut current = hash_hdr(&env.tools_json, &env.system_prompt, &env.frozen_memory_view, b"\n---\n");
        for b in &env.sealed_optchat_blocks { feed_blk(&mut current, b); }
        Self { current, header_sha256: env.epoch_header_sha256(), sealed_count: env.sealed_optchat_blocks.len() }
    }
    pub fn push_sealed(&mut self, block: &PrefixBlock) { feed_blk(&mut self.current, block); self.sealed_count += 1; }
    pub fn digest_hex_buf(&self) -> [u8; 64] {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let d = self.current.clone().finalize();
        let mut out = [0u8; 64];
        for (i, &b) in d.iter().enumerate() { out[i * 2] = HEX[(b >> 4) as usize]; out[i * 2 + 1] = HEX[(b & 0x0f) as usize]; }
        out
    }
    pub fn digest_hex(&self) -> String { String::from_utf8(self.digest_hex_buf().to_vec()).unwrap_or_default() }
    pub fn digest_with_tail(&self, extra: &[PrefixBlock]) -> String {
        let mut h = self.current.clone();
        for b in extra { feed_blk(&mut h, b); }
        hex_lower(&h.finalize())
    }
    pub fn header_sha256(&self) -> &str { &self.header_sha256 }
    pub fn sealed_count(&self) -> usize { self.sealed_count }
}

fn derive_key(sid: &str, ep: u64, hdr: &str) -> String {
    let mut h = Sha256::new();
    for p in [&(sid.len() as u64).to_le_bytes()[..], sid.as_bytes(), &ep.to_le_bytes()[..], &(hdr.len() as u64).to_le_bytes()[..], hdr.as_bytes()] { h.update(p); }
    format!("aevitern-{}", &hex_lower(&h.finalize())[..24])
}

impl GcdDetector {
    pub fn new(epoch_id: u64) -> Self { Self { state: GcdState::Calibrating, epoch_id, samples: Vec::new(), max_samples: 64 } }
    pub fn state(&self) -> GcdState { self.state }
    pub fn epoch_id(&self) -> u64 { self.epoch_id }
    pub fn detected_page_size(&self) -> Option<u64> { match self.state { GcdState::Locked { page_size, .. } => Some(page_size), _ => None } }
    pub fn detected_offset(&self) -> Option<u64> { self.detected_page_size().and_then(|p| self.samples.first().map(|&s| s % p)) }
    pub fn reset_for_new_epoch(&mut self, next: u64) -> Result<()> {
        if next <= self.epoch_id { return Err(EviternError::transition(format!("gcd({})", self.epoch_id), format!("gcd({next})"))); }
        (self.epoch_id, self.state) = (next, GcdState::Calibrating);
        self.samples.clear();
        Ok(())
    }
    pub fn observe(&mut self, cached_tokens: u64) -> GcdState {
        if cached_tokens == 0 || matches!(self.state, GcdState::Locked { .. }) { return self.state; }
        if self.samples.len() == self.max_samples { self.samples.remove(0); }
        self.samples.push(cached_tokens);
        if self.samples.len() < 3 { return self.state; }
        let base = self.samples[0];
        let mut diffs: Vec<u64> = self.samples[1..].iter().map(|&s| s.abs_diff(base)).filter(|&d| d > 0).collect();
        for w in self.samples.windows(2) { let d = w[0].abs_diff(w[1]); if d > 0 { diffs.push(d); } }
        let (mut counts, mut pairs) = (BTreeMap::<u64, usize>::new(), 0usize);
        for i in 0..diffs.len() {
            for j in (i + 1)..diffs.len() {
                let p2 = 1u64 << gcd_u64(diffs[i], diffs[j]).trailing_zeros();
                if (16..=4096).contains(&p2) { *counts.entry(p2).or_insert(0) += 1; pairs += 1; }
            }
        }
        if pairs >= 3 && let Some((&cand, &cnt)) = counts.iter().max_by_key(|&(_, c)| *c)
            && cnt * 10 >= pairs * 7 && cand <= 256
            && self.samples.iter().filter(|&&s| s.abs_diff(base) % cand == 0).count() * 10 >= self.samples.len() * 8
        {
            self.state = GcdState::Locked { page_size: cand, epoch_id: self.epoch_id };
        }
        self.state
    }
}

pub fn should_compact_for_cost(prompt_tokens: u64, cached_tokens: u64, rem: u64, in_m: f64, c_m: f64, ratio: f64) -> bool {
    if rem <= 1 || prompt_tokens == 0 || !(0.05..1.0).contains(&ratio) { return false; }
    let (c, post) = (cached_tokens.min(prompt_tokens) as f64, prompt_tokens as f64 * ratio);
    post * in_m + (rem - 1) as f64 * post * c_m < rem as f64 * (c * c_m + (prompt_tokens as f64 - c).max(0.0) * in_m)
}

pub fn select_compaction_tier(used: usize, max: usize, soft_water: f64, cost_ok: bool) -> CompactionTier {
    if max == 0 { return CompactionTier::None; }
    let r = used as f64 / max as f64;
    if r >= 0.85 || (r >= soft_water && cost_ok) { CompactionTier::Tier2SummarizeSealedPreserveHeader }
    else if r >= soft_water { CompactionTier::Tier1TrimRawFollowup }
    else { CompactionTier::None }
}

impl EpochCoordinator {
    pub fn advance_all(next: u64, mcp: &mut McpRegistry, style: &mut OutputStyleEpochState, pool: &mut StickyKeyPool, gcd: &mut GcdDetector, mem: MemoryEpochState, hdr: String) -> Result<MemoryEpochState> {
        if next <= mcp.epoch_id() || next <= style.epoch_id() || next <= pool.epoch_id() || next <= gcd.epoch_id() || next <= mem.active_epoch() {
            return Err(EviternError::transition(format!("epoch({})", pool.epoch_id()), format!("epoch({next})")));
        }
        let next_mem = match mem { MemoryEpochState::SwapReady { .. } => mem.commit_epoch_swap(next)?, o => o.advance_epoch_lockstep(next)? };
        mcp.unfreeze_at_epoch(next)?;
        style.advance_epoch(next)?;
        pool.advance_epoch(next, hdr)?;
        gcd.reset_for_new_epoch(next)?;
        Ok(next_mem)
    }
}

pub fn compute_cost_savings(turns: &[TurnUsage], in_m: f64, c_m: f64, out_m: f64) -> CostSavingsTelemetry {
    let (p, c, o) = turns.iter().fold((0u64, 0u64, 0u64), |(p, c, o), t| (p.saturating_add(t.prompt_tokens), c.saturating_add(t.cached_tokens.min(t.prompt_tokens)), o.saturating_add(t.output_tokens)));
    let baseline = (p as f64 * in_m + o as f64 * out_m) / 1_000_000.0;
    let actual = ((p - c) as f64 * in_m + c as f64 * c_m + o as f64 * out_m) / 1_000_000.0;
    let saved = (baseline - actual).max(0.0);
    let savings_pct = if baseline > 0.0 { (saved / baseline) * 100.0 } else { 0.0 };
    CostSavingsTelemetry { baseline_usd: baseline, actual_usd: actual, saved_usd: saved, savings_pct, total_prompt_tokens: p, total_cached_tokens: c, total_output_tokens: o }
}

pub fn compute_kv_metrics(turns: &[TurnUsage]) -> KvEfficiencyMetrics {
    if turns.len() < 2 {
        return KvEfficiencyMetrics { raw_warm_kv_hit_ratio: 0.0, discrete_ceiling_ratio: 0.0, kv_efficiency_ratio: 0.0, warm_turns_counted: 0 };
    }
    let (mut p_sum, mut c_sum, mut ceil_sum) = (0u128, 0u128, 0u128);
    for w in turns.windows(2) {
        p_sum += u128::from(w[1].prompt_tokens);
        c_sum += u128::from(w[1].cached_tokens.min(w[1].prompt_tokens));
        ceil_sum += u128::from(w[0].prompt_tokens).saturating_add(u128::from(w[0].output_tokens)).min(u128::from(w[1].prompt_tokens));
    }
    let raw = if p_sum > 0 { c_sum as f64 / p_sum as f64 } else { 0.0 };
    let ceil = if p_sum > 0 { (ceil_sum as f64 / p_sum as f64).clamp(0.0, 1.0) } else { 0.0 };
    let eff = if ceil > 0.0 { (raw / ceil).clamp(0.0, 1.0) } else { 0.0 };
    KvEfficiencyMetrics { raw_warm_kv_hit_ratio: raw, discrete_ceiling_ratio: ceil, kv_efficiency_ratio: eff, warm_turns_counted: turns.len() - 1 }
}

pub fn compute_throughput(ttft_ms: f64, total_wall_s: f64, vis: u64, frames: &[(f64, u64)]) -> ThroughputMetrics {
    let e2e = if total_wall_s > 0.0 { vis as f64 / total_wall_s } else { 0.0 };
    let dec = (total_wall_s - ttft_ms / 1_000.0).max(0.0);
    let mut rates = Vec::new();
    for (i, &(t_end, _)) in frames.iter().enumerate() {
        let (mut tok, mut t_start) = (0u64, t_end);
        for &(t, n) in frames[..=i].iter().rev() { if t_end - t > 1.0 { break; } tok += n; t_start = t; }
        if t_end - t_start >= 0.25 && tok > 0 { rates.push(tok as f64 / (t_end - t_start)); }
    }
    rates.sort_by(f64::total_cmp);
    let pct = |q: f64| (!rates.is_empty()).then(|| rates[((rates.len() as f64 * q) as usize).min(rates.len() - 1)]);
    ThroughputMetrics {
        ttft_ms, total_wall_s, visible_output_tokens: vis, end_to_end_wall_tps: e2e,
        sustained_decode_tps: (vis >= 1_000 && dec > 0.05).then(|| vis as f64 / dec),
        post_ttft_decode_tps: if dec > 0.001 { vis as f64 / dec } else { e2e },
        rolling_tps_p50: pct(0.50), rolling_tps_p95: pct(0.95),
    }
}

pub const DEFAULT_REPLICA_SAFE_CONCURRENCY: usize = 3;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum KvSpillEvent {
    Cold,
    WarmHit { hit_pct: f64 },
    ReplicaSpill { turn: usize, prompt_tokens: u64, prev_cached: u64 },
    PartialDrop { hit_pct: f64, prev_hit_pct: f64 },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct KvSpillDetector {
    prev_prompt: u64,
    prev_cached: u64,
    prev_hit_pct: f64,
    prev_warmed: bool,
    spill_count: u64,
    consecutive_spills: u64,
    last_hit_pct: f64,
}

impl KvSpillDetector {
    pub fn new() -> Self { Self::default() }

    pub fn observe_turn(&mut self, turn: usize, usage: TurnUsage) -> KvSpillEvent {
        let cached = usage.cached_tokens.min(usage.prompt_tokens);
        let hit_pct = if usage.prompt_tokens > 0 { (cached as f64 / usage.prompt_tokens as f64) * 100.0 } else { 0.0 };
        let event = if turn <= 1 || self.prev_prompt == 0 {
            KvSpillEvent::Cold
        } else if turn >= 2 && usage.prompt_tokens >= 256 && self.prev_warmed && usage.cached_tokens == 0 {
            self.spill_count = self.spill_count.saturating_add(1);
            self.consecutive_spills = self.consecutive_spills.saturating_add(1);
            KvSpillEvent::ReplicaSpill { turn, prompt_tokens: usage.prompt_tokens, prev_cached: self.prev_cached }
        } else if hit_pct + 20.0 < self.prev_hit_pct {
            self.consecutive_spills = 0;
            KvSpillEvent::PartialDrop { hit_pct, prev_hit_pct: self.prev_hit_pct }
        } else {
            self.consecutive_spills = 0;
            KvSpillEvent::WarmHit { hit_pct }
        };
        self.prev_prompt = usage.prompt_tokens;
        self.prev_cached = cached;
        self.prev_hit_pct = hit_pct;
        self.last_hit_pct = hit_pct;
        if usage.prompt_tokens > 0 { self.prev_warmed = true; }
        event
    }

    pub fn spill_count(&self) -> u64 { self.spill_count }
    pub fn consecutive_spills(&self) -> u64 { self.consecutive_spills }
    pub fn last_hit_pct(&self) -> f64 { self.last_hit_pct }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdaptiveSwarmThrottle {
    max_cap: usize,
    current: usize,
    good_streak: u32,
}

impl AdaptiveSwarmThrottle {
    pub fn new(max_cap: usize) -> Self {
        let max_cap = max_cap.max(1);
        let current = max_cap.clamp(1, DEFAULT_REPLICA_SAFE_CONCURRENCY);
        Self { max_cap, current, good_streak: 0 }
    }

    pub fn current_concurrency(&self) -> usize { self.current.clamp(1, self.max_cap.max(1)) }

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
            .map(|(pos, worker_id)| (worker_id, (pos as u64).saturating_mul(stagger_ms)))
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KvKeepAliveScheduler {
    interval_s: u64,
    max_pings_per_idle: u32,
    last_activity_or_ping_s: u64,
    pings_sent: u32,
}

impl KvKeepAliveScheduler {
    pub fn new(interval_s: u64, max_pings_per_idle: u32) -> Self {
        Self { interval_s, max_pings_per_idle, last_activity_or_ping_s: 0, pings_sent: 0 }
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
            && (prompt_tokens as f64 * cached_m) < (prompt_tokens as f64 * in_m)
    }

    pub fn record_ping(&mut self, now_s: u64) {
        self.last_activity_or_ping_s = now_s;
        self.pings_sent = self.pings_sent.saturating_add(1);
    }

    pub fn pings_sent_this_idle(&self) -> u32 { self.pings_sent }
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

impl RequestEconomicsTracker {
    pub fn new() -> Self {
        Self::default()
    }

    #[expect(clippy::too_many_arguments, reason = "records per-request economics telemetry")]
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
        let sanitize = |v: f64| if v.is_finite() { v.max(0.0) } else { 0.0 };
        let (latency_ms, in_m, cached_m, out_m) = (
            sanitize(latency_ms),
            sanitize(in_m),
            sanitize(cached_m),
            sanitize(out_m),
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
        self.latencies_ms.push(latency_ms.max(0.0));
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
        let success_rate_pct = if self.total_requests > 0 {
            (self.successes as f64 / self.total_requests as f64) * 100.0
        } else {
            0.0
        };
        let cost_per_success_usd = if self.successes > 0 {
            self.total_cost_usd / self.successes as f64
        } else {
            0.0
        };
        let bytes_per_success = if self.successes > 0 {
            self.total_bytes as f64 / self.successes as f64
        } else {
            0.0
        };
        let kv_hit_pct = if self.total_prompt_tokens > 0 {
            (self.total_cached_tokens as f64 / self.total_prompt_tokens as f64) * 100.0
        } else {
            0.0
        };
        EconomicsSummary {
            total_requests: self.total_requests,
            successes: self.successes,
            success_rate_pct,
            cost_per_success_usd,
            bytes_per_success,
            p50_latency_ms: pct(0.50),
            p95_latency_ms: pct(0.95),
            kv_hit_pct,
            total_cost_usd: self.total_cost_usd,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sticky_pool_key_is_immutable_across_misses_even_with_multiple_slots() -> Result<()> {
        let mut pool = StickyKeyPool::new("s1".into(), 1, "h1".into(), 4)?;
        let k0 = pool.prompt_cache_key().to_owned();
        for _ in 0..10 { pool.record_miss(); }
        assert_eq!(pool.prompt_cache_key(), k0);
        pool.advance_epoch(2, "h2".into())?;
        assert_ne!(pool.prompt_cache_key(), k0);
        Ok(())
    }
    #[test]
    fn supermajority_gcd_locks_with_outlier_resistance_and_no_flapping() -> Result<()> {
        let mut d = GcdDetector::new(1);
        for s in [1024, 1152, 1280, 1408, 1536, 1664, 1799] { d.observe(s); }
        assert_eq!(d.detected_page_size(), Some(128));
        assert_eq!(d.detected_offset(), Some(0));
        d.observe(999_999);
        assert_eq!(d.detected_page_size(), Some(128));
        assert!(d.reset_for_new_epoch(1).is_err());
        d.reset_for_new_epoch(2)?;
        assert_eq!(d.detected_page_size(), None);
        assert_eq!(d.detected_offset(), None);
        Ok(())
    }
    #[test]
    fn incremental_hasher_matches_full_prefix_sha256_bit_for_bit() {
        let mut env = PromptEnvelope {
            session_id: "s".into(), epoch_id: 1, tools_json: "[{\"a\":1}]".into(),
            system_prompt: "sys".into(), frozen_memory_view: "mem".into(),
            sealed_optchat_blocks: vec![], raw_followup: vec![],
        };
        let mut h = env.incremental_hasher();
        assert_eq!(h.digest_hex(), env.prefix_sha256());
        assert_eq!(&h.digest_hex_buf(), env.prefix_sha256().as_bytes());
        for i in 0..5 {
            let b = PrefixBlock { label: format!("b{i}"), content: format!("turn-{i}") };
            env.sealed_optchat_blocks.push(b.clone());
            h.push_sealed(&b);
            assert_eq!(h.digest_hex(), env.prefix_sha256());
            assert_eq!(&h.digest_hex_buf(), env.prefix_sha256().as_bytes());
        }
    }
    #[test]
    fn discrete_ceiling_accounts_for_output_tokens_and_never_exceeds_one() {
        let m = compute_kv_metrics(&[
            TurnUsage { prompt_tokens: 10_000, cached_tokens: 0, output_tokens: 400 },
            TurnUsage { prompt_tokens: 10_600, cached_tokens: 10_240, output_tokens: 200 },
        ]);
        assert!(m.discrete_ceiling_ratio <= 1.0 && m.kv_efficiency_ratio > 0.98 && m.kv_efficiency_ratio <= 1.0);
    }
    #[test]
    fn differential_gcd_locks_constant_offset_provider() {
        let mut d = GcdDetector::new(1);
        for s in [244, 1140, 3828] { d.observe(s); }
        assert_eq!(d.detected_page_size(), Some(128));
        assert_eq!(d.detected_offset(), Some(116));
    }
    #[test]
    fn sustained_decode_tps_requires_at_least_1000_visible_tokens() {
        assert!(compute_throughput(200.0, 2.0, 500, &[]).sustained_decode_tps.is_none());
        assert!(compute_throughput(200.0, 20.2, 1_200, &[]).sustained_decode_tps.is_some());
    }
    #[test]
    fn spill_detector_classifies_cold_warm_spill_and_partial_drop() {
        let mut d = KvSpillDetector::new();
        assert_eq!(d.observe_turn(1, TurnUsage { prompt_tokens: 1_000, cached_tokens: 0, output_tokens: 50 }), KvSpillEvent::Cold);
        assert_eq!(d.observe_turn(2, TurnUsage { prompt_tokens: 1_000, cached_tokens: 950, output_tokens: 50 }), KvSpillEvent::WarmHit { hit_pct: 95.0 });
        assert_eq!(d.last_hit_pct(), 95.0);
        assert_eq!(d.observe_turn(3, TurnUsage { prompt_tokens: 1_000, cached_tokens: 0, output_tokens: 50 }), KvSpillEvent::ReplicaSpill { turn: 3, prompt_tokens: 1_000, prev_cached: 950 });
        assert_eq!(d.spill_count(), 1);
        assert_eq!(d.consecutive_spills(), 1);
        assert_eq!(d.observe_turn(4, TurnUsage { prompt_tokens: 1_000, cached_tokens: 900, output_tokens: 50 }), KvSpillEvent::WarmHit { hit_pct: 90.0 });
        assert_eq!(d.consecutive_spills(), 0);
        assert_eq!(d.observe_turn(5, TurnUsage { prompt_tokens: 1_000, cached_tokens: 500, output_tokens: 50 }), KvSpillEvent::PartialDrop { hit_pct: 50.0, prev_hit_pct: 90.0 });
        assert_eq!(d.consecutive_spills(), 0);
    }
    #[test]
    fn adaptive_swarm_throttle_steps_down_on_spill_and_recovers_after_three_good_hits() {
        let mut t = AdaptiveSwarmThrottle::new(5);
        assert_eq!(t.current_concurrency(), DEFAULT_REPLICA_SAFE_CONCURRENCY);
        let spill = KvSpillEvent::ReplicaSpill { turn: 2, prompt_tokens: 1_000, prev_cached: 900 };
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
        let spill = KvSpillEvent::ReplicaSpill { turn: 2, prompt_tokens: 1_000, prev_cached: 900 };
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
        let empty = t.summary();
        assert_eq!(empty.total_requests, 0);
        assert_eq!(empty.cost_per_success_usd, 0.0);
        t.record_request(
            1_000,
            500,
            120.0,
            TurnUsage { prompt_tokens: 1_000, cached_tokens: 800, output_tokens: 100 },
            true,
            2.0,
            0.2,
            10.0,
        );
        t.record_request(
            2_000,
            500,
            300.0,
            TurnUsage { prompt_tokens: 1_000, cached_tokens: 1_000, output_tokens: 100 },
            false,
            2.0,
            0.2,
            10.0,
        );
        let s = t.summary();
        assert_eq!(s.total_requests, 2);
        assert_eq!(s.successes, 1);
        assert!((s.success_rate_pct - 50.0).abs() < 1e-9);
        assert!((s.bytes_per_success - 4_000.0).abs() < 1e-9);
        assert!((s.kv_hit_pct - 90.0).abs() < 1e-9);
        assert!(s.total_cost_usd > 0.0);
        assert!((s.cost_per_success_usd - s.total_cost_usd).abs() < 1e-12);
        assert!(s.p95_latency_ms >= s.p50_latency_ms);
    }
}
