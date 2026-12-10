use crate::error::{EviternError, Result};
use crate::hex_lower;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub fn canonical_json_string(value: &serde_json::Value) -> Result<String> {
    Ok(serde_json::to_string(&canonicalize_value(value))?)
}

fn canonicalize_value(v: &serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Array(a) => {
            serde_json::Value::Array(a.iter().map(canonicalize_value).collect())
        }
        serde_json::Value::Object(m) => {
            let mut s = BTreeMap::new();
            for (k, val) in m {
                s.insert(k.clone(), canonicalize_value(val));
            }
            let mut out = serde_json::Map::with_capacity(s.len());
            for (k, val) in s {
                out.insert(k, val);
            }
            serde_json::Value::Object(out)
        }
        other => other.clone(),
    }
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

impl PromptEnvelope {
    pub fn prefix_sha256(&self) -> String {
        let mut h = Sha256::new();
        for part in [
            self.tools_json.as_bytes(),
            b"\n---\n",
            self.system_prompt.as_bytes(),
            b"\n---\n",
            self.frozen_memory_view.as_bytes(),
        ] {
            h.update(part);
        }
        for b in &self.sealed_optchat_blocks {
            h.update(b"\n---BLK:");
            h.update(b.label.as_bytes());
            h.update(b"\n");
            h.update(b.content.as_bytes());
        }
        hex_lower(&h.finalize())
    }

    pub fn epoch_header_sha256(&self) -> String {
        let mut h = Sha256::new();
        h.update(self.tools_json.as_bytes());
        h.update(b"\0");
        h.update(self.system_prompt.as_bytes());
        h.update(b"\0");
        h.update(self.frozen_memory_view.as_bytes());
        hex_lower(&h.finalize())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StickyKeyPool {
    session_id: String,
    epoch_id: u64,
    header_sha256: String,
    pool_size: usize,
    immutable_key: String,
    miss_count: u64,
}

impl StickyKeyPool {
    pub fn new(
        session_id: String,
        epoch_id: u64,
        header_sha256: String,
        pool_size: usize,
    ) -> Result<Self> {
        if pool_size == 0 || pool_size > 16 {
            return Err(EviternError::Config(
                "sticky pool_size must be in 1..=16".into(),
            ));
        }
        let immutable_key = derive_immutable_key(&session_id, epoch_id, &header_sha256);
        Ok(Self {
            session_id,
            epoch_id,
            header_sha256,
            pool_size,
            immutable_key,
            miss_count: 0,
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
    pub fn advance_epoch(&mut self, next_epoch: u64, new_header_sha256: String) -> Result<()> {
        if next_epoch <= self.epoch_id {
            return Err(EviternError::InvalidTransition {
                from: format!("epoch({})", self.epoch_id),
                to: format!("epoch({next_epoch})"),
            });
        }
        self.epoch_id = next_epoch;
        self.header_sha256 = new_header_sha256;
        self.immutable_key =
            derive_immutable_key(&self.session_id, self.epoch_id, &self.header_sha256);
        self.miss_count = 0;
        Ok(())
    }
}

fn derive_immutable_key(sid: &str, ep: u64, hdr: &str) -> String {
    let mut h = Sha256::new();
    h.update((sid.len() as u64).to_le_bytes());
    h.update(sid.as_bytes());
    h.update(ep.to_le_bytes());
    h.update((hdr.len() as u64).to_le_bytes());
    h.update(hdr.as_bytes());
    format!("aevitern-{}", &hex_lower(&h.finalize())[..24])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GcdState {
    Calibrating,
    Locked { page_size: u64, epoch_id: u64 },
}

/// Harmonic-resistant, monotonically epoched GCD KV page-size detector (fixes INV-06).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcdDetector {
    state: GcdState,
    epoch_id: u64,
    samples: Vec<u64>,
    max_samples: usize,
}

impl GcdDetector {
    pub fn new(epoch_id: u64) -> Self {
        Self {
            state: GcdState::Calibrating,
            epoch_id,
            samples: Vec::new(),
            max_samples: 64,
        }
    }
    pub fn state(&self) -> GcdState {
        self.state
    }
    pub fn detected_page_size(&self) -> Option<u64> {
        match self.state {
            GcdState::Calibrating => None,
            GcdState::Locked { page_size, .. } => Some(page_size),
        }
    }
    pub fn reset_for_new_epoch(&mut self, next_epoch: u64) -> Result<()> {
        if next_epoch <= self.epoch_id {
            return Err(EviternError::InvalidTransition {
                from: format!("gcd({})", self.epoch_id),
                to: format!("gcd({next_epoch})"),
            });
        }
        self.epoch_id = next_epoch;
        self.state = GcdState::Calibrating;
        self.samples.clear();
        Ok(())
    }

    pub fn observe(&mut self, cached_tokens: u64) -> GcdState {
        if cached_tokens == 0 || matches!(self.state, GcdState::Locked { .. }) {
            return self.state;
        }
        if self.samples.len() == self.max_samples {
            self.samples.remove(0);
        }
        self.samples.push(cached_tokens);
        if self.samples.len() < 4 {
            return self.state;
        }
        let mut counts: BTreeMap<u64, usize> = BTreeMap::new();
        let mut pairs = 0usize;
        for i in 0..self.samples.len() {
            for j in (i + 1)..self.samples.len() {
                if self.samples[i] == self.samples[j] {
                    continue;
                }
                let g = gcd_u64(self.samples[i], self.samples[j]);
                if (16..=4096).contains(&g) && g.is_power_of_two() {
                    *counts.entry(g).or_insert(0) += 1;
                    pairs += 1;
                }
            }
        }
        if pairs >= 3
            && let Some((&cand, &cnt)) = counts.iter().max_by_key(|&(_, c)| *c)
            && cnt * 10 >= pairs * 7
            && cand <= 256
            && self.samples.iter().filter(|&&s| s % cand == 0).count() * 10
                >= self.samples.len() * 8
        {
            self.state = GcdState::Locked {
                page_size: cand,
                epoch_id: self.epoch_id,
            };
        }
        self.state
    }
}

pub fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnUsage {
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KvEfficiencyMetrics {
    pub raw_warm_kv_hit_ratio: f64,
    pub discrete_ceiling_ratio: f64,
    pub kv_efficiency_ratio: f64,
    pub warm_turns_counted: usize,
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
        let (prev, curr) = (w[0], w[1]);
        p_sum += u128::from(curr.prompt_tokens);
        c_sum += u128::from(curr.cached_tokens.min(curr.prompt_tokens));
        let max_reuse = u128::from(prev.prompt_tokens)
            .saturating_add(u128::from(prev.output_tokens))
            .min(u128::from(curr.prompt_tokens));
        ceil_sum += max_reuse;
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
    let eff = if ceil > 0.0 {
        (raw / ceil).clamp(0.0, 1.0)
    } else {
        0.0
    };
    KvEfficiencyMetrics {
        raw_warm_kv_hit_ratio: raw,
        discrete_ceiling_ratio: ceil,
        kv_efficiency_ratio: eff,
        warm_turns_counted: turns.len() - 1,
    }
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

pub fn compute_throughput(
    ttft_ms: f64,
    total_wall_s: f64,
    visible_output_tokens: u64,
    frame_tokens: &[(f64, u64)],
) -> ThroughputMetrics {
    let e2e = if total_wall_s > 0.0 {
        visible_output_tokens as f64 / total_wall_s
    } else {
        0.0
    };
    let decode_s = (total_wall_s - ttft_ms / 1_000.0).max(0.0);
    let post_ttft = if decode_s > 0.001 {
        visible_output_tokens as f64 / decode_s
    } else {
        e2e
    };
    let sustained = (visible_output_tokens >= 1_000 && decode_s > 0.05)
        .then(|| visible_output_tokens as f64 / decode_s);
    let mut rates = Vec::new();
    for (i, &(t_end, _)) in frame_tokens.iter().enumerate() {
        let mut tok = 0u64;
        let mut t_start = t_end;
        for &(t, n) in frame_tokens[..=i].iter().rev() {
            if t_end - t > 1.0 {
                break;
            }
            tok += n;
            t_start = t;
        }
        let dt = t_end - t_start;
        if dt >= 0.25 && tok > 0 {
            rates.push(tok as f64 / dt);
        }
    }
    rates.sort_by(f64::total_cmp);
    let pct = |q: f64| {
        (!rates.is_empty()).then(|| rates[((rates.len() as f64 * q) as usize).min(rates.len() - 1)])
    };
    ThroughputMetrics {
        ttft_ms,
        total_wall_s,
        visible_output_tokens,
        end_to_end_wall_tps: e2e,
        sustained_decode_tps: sustained,
        post_ttft_decode_tps: post_ttft,
        rolling_tps_p50: pct(0.50),
        rolling_tps_p95: pct(0.95),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WarmupState {
    Cold,
    Warming { leader_id: String },
    Warm { prefix_sha256: String },
}

impl WarmupState {
    pub fn start_single_flight(self, leader_id: String) -> Result<Self> {
        match self {
            Self::Cold => Ok(Self::Warming { leader_id }),
            o => Err(EviternError::InvalidTransition {
                from: format!("{o:?}"),
                to: "Warming".into(),
            }),
        }
    }
    pub fn complete_warmup(self, prefix_sha256: String) -> Result<Self> {
        match self {
            Self::Warming { .. } => Ok(Self::Warm { prefix_sha256 }),
            o => Err(EviternError::InvalidTransition {
                from: format!("{o:?}"),
                to: "Warm".into(),
            }),
        }
    }
    pub fn propagation_stagger_ms(worker_index: usize) -> u64 {
        1_000 + (worker_index as u64) * 150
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
    fn supermajority_gcd_locks_with_outlier_resistance_and_no_flapping() -> Result<()> {
        let mut d = GcdDetector::new(1);
        for s in [1024, 1152, 1280, 1408, 1536, 1664, 1799] {
            d.observe(s);
        }
        assert_eq!(d.detected_page_size(), Some(128));
        d.observe(999_999);
        assert_eq!(d.detected_page_size(), Some(128));
        assert!(d.reset_for_new_epoch(1).is_err());
        d.reset_for_new_epoch(2)?;
        assert_eq!(d.detected_page_size(), None);
        Ok(())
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
}
