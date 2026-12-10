use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{EviternError, Result};

/// Byte-deterministic prompt wire envelope serialized strictly in the order:
/// `[tools][system][frozen_memory_view][sealed_optchat_blocks][raw_followup]`.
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
    /// Serializes the immutable prefix (`[tools][system][frozen_memory_view][sealed_optchat_blocks]`)
    /// using deterministic framing so identical logical prefixes produce identical SHA-256 bytes.
    pub fn canonical_prefix_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(
            self.tools_json.len() + self.system_prompt.len() + self.frozen_memory_view.len() + 256,
        );
        push_framed(&mut buf, "tools", &self.tools_json);
        push_framed(&mut buf, "system", &self.system_prompt);
        push_framed(&mut buf, "frozen_memory_view", &self.frozen_memory_view);
        for block in &self.sealed_optchat_blocks {
            push_framed(
                &mut buf,
                &format!("optchat:{}", block.label),
                &block.content,
            );
        }
        buf
    }

    pub fn canonical_full_bytes(&self) -> Vec<u8> {
        let mut buf = self.canonical_prefix_bytes();
        for block in &self.raw_followup {
            push_framed(
                &mut buf,
                &format!("followup:{}", block.label),
                &block.content,
            );
        }
        buf
    }

    pub fn prefix_sha256(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.canonical_prefix_bytes());
        hex_lower(&hasher.finalize())
    }

    /// Epoch hash covering `[tools][system][frozen_memory_view]` only (stable across all turns in an epoch).
    pub fn epoch_header_sha256(&self) -> String {
        let mut buf = Vec::new();
        push_framed(&mut buf, "tools", &self.tools_json);
        push_framed(&mut buf, "system", &self.system_prompt);
        push_framed(&mut buf, "frozen_memory_view", &self.frozen_memory_view);
        let mut hasher = Sha256::new();
        hasher.update(buf);
        hex_lower(&hasher.finalize())
    }
}

fn push_framed(out: &mut Vec<u8>, tag: &str, body: &str) {
    out.extend_from_slice(&(tag.len() as u32).to_be_bytes());
    out.extend_from_slice(tag.as_bytes());
    out.extend_from_slice(&(body.len() as u64).to_be_bytes());
    out.extend_from_slice(body.as_bytes());
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// Immutable `prompt_cache_key` anchored strictly to `(session_id, prefix_epoch_hash)` even when
/// `slot_count > 1`. Never mutates key suffixes on misses and never inspects `cf-colo`/`Set-Cookie`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StickyKeyPool {
    session_id: String,
    slot_count: usize,
    current_epoch: u64,
    epoch_hash: String,
    active_key: String,
    misses_observed: u64,
}

impl StickyKeyPool {
    pub fn new(
        session_id: String,
        epoch_id: u64,
        epoch_hash: String,
        slot_count: usize,
    ) -> Result<Self> {
        if slot_count == 0 {
            return Err(EviternError::Config("slot_count must be >= 1".to_owned()));
        }
        let active_key = derive_immutable_key(&session_id, &epoch_hash);
        Ok(Self {
            session_id,
            slot_count,
            current_epoch: epoch_id,
            epoch_hash,
            active_key,
            misses_observed: 0,
        })
    }

    pub fn prompt_cache_key(&self) -> &str {
        &self.active_key
    }

    pub fn slot_count(&self) -> usize {
        self.slot_count
    }

    /// Records a cache miss without mutating `prompt_cache_key` (anti-thrash invariant).
    pub fn record_miss(&mut self) {
        self.misses_observed = self.misses_observed.saturating_add(1);
    }

    pub fn misses_observed(&self) -> u64 {
        self.misses_observed
    }

    /// Only advances the key when the epoch actually advances (compaction/memory swap boundary).
    pub fn advance_epoch(&mut self, next_epoch: u64, next_epoch_hash: String) -> Result<()> {
        if next_epoch <= self.current_epoch {
            return Err(EviternError::InvalidTransition {
                machine: "StickyKeyPool",
                from: format!("epoch {}", self.current_epoch),
                to: format!("epoch {next_epoch}"),
            });
        }
        self.current_epoch = next_epoch;
        self.epoch_hash = next_epoch_hash;
        self.active_key = derive_immutable_key(&self.session_id, &self.epoch_hash);
        Ok(())
    }
}

fn derive_immutable_key(session_id: &str, epoch_hash: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"evitern:prompt_cache_key:v1:");
    hasher.update(session_id.as_bytes());
    hasher.update(b":");
    hasher.update(epoch_hash.as_bytes());
    let digest = hex_lower(&hasher.finalize());
    format!("evk_{}", &digest[..32])
}

/// Explicit state machine for Online Supermajority GCD KV-Page Auto-Detection.
/// Infers provider page granularity (`128`, `1088`, `MFlashKV`, multi-modal `(16, 1088)`, etc.)
/// using `>= 75%` supermajority match + last 4 consecutive aligned observations, `< 16` noise-floor
/// fallback, and zero mid-epoch flapping once locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GcdState {
    Unlocked,
    Candidate {
        page_size: u64,
        aligned_streak: usize,
    },
    Locked {
        page_size: u64,
        locked_epoch: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcdDetector {
    state: GcdState,
    current_epoch: u64,
    samples: Vec<u64>,
    noise_floor: u64,
}

const KNOWN_CANDIDATE_PAGES: &[u64] = &[1088, 1024, 512, 256, 128, 64, 32, 16];

impl GcdDetector {
    pub fn new(epoch: u64) -> Self {
        Self {
            state: GcdState::Unlocked,
            current_epoch: epoch,
            samples: Vec::new(),
            noise_floor: 16,
        }
    }

    pub fn state(&self) -> GcdState {
        self.state
    }

    pub fn detected_page_size(&self) -> Option<u64> {
        match self.state {
            GcdState::Locked { page_size, .. } => Some(page_size),
            GcdState::Candidate { page_size, .. } => Some(page_size),
            GcdState::Unlocked => None,
        }
    }

    pub fn observe(&mut self, cached_tokens: u64) -> GcdState {
        if cached_tokens < self.noise_floor {
            return self.state;
        }
        self.samples.push(cached_tokens);
        // Never flap mid-epoch once locked.
        if let GcdState::Locked { .. } = self.state {
            return self.state;
        }

        let mut candidates: Vec<u64> = KNOWN_CANDIDATE_PAGES.to_vec();
        // Also consider pairwise GCDs strictly over distinct pairs (i < j, a != b) so identical
        // cached_tokens on fixed-prefix turns never falsely lock a self-GCD.
        let recent: Vec<u64> = self.samples.iter().rev().take(6).copied().collect();
        if recent.len() >= 2 {
            for (i, &a) in recent.iter().enumerate() {
                for &b in recent.iter().skip(i + 1) {
                    if a == b {
                        continue;
                    }
                    let g = gcd_u64(a, b);
                    if g >= self.noise_floor && g <= 4096 && !candidates.contains(&g) {
                        candidates.push(g);
                    }
                }
            }
        }
        candidates.sort_unstable_by(|a, b| b.cmp(a));

        let total = self.samples.len();
        for cand in candidates {
            if cand < self.noise_floor {
                continue;
            }
            let matching = self
                .samples
                .iter()
                .filter(|&&s| s.is_multiple_of(cand))
                .count();
            let last4_aligned = total >= 4
                && self.samples[total - 4..]
                    .iter()
                    .all(|&s| s.is_multiple_of(cand));
            // Supermajority >= 75% (matching * 4 >= total * 3)
            if matching * 4 >= total * 3 {
                if last4_aligned {
                    self.state = GcdState::Locked {
                        page_size: cand,
                        locked_epoch: self.current_epoch,
                    };
                    return self.state;
                }
                let streak = self
                    .samples
                    .iter()
                    .rev()
                    .take_while(|&&s| s.is_multiple_of(cand))
                    .count();
                self.state = GcdState::Candidate {
                    page_size: cand,
                    aligned_streak: streak,
                };
                return self.state;
            }
        }
        self.state = GcdState::Unlocked;
        self.state
    }

    pub fn on_epoch_advance(&mut self, next_epoch: u64) {
        self.current_epoch = next_epoch;
        if let GcdState::Locked { page_size, .. } = self.state {
            self.state = GcdState::Locked {
                page_size,
                locked_epoch: next_epoch,
            };
        } else {
            self.samples.clear();
            self.state = GcdState::Unlocked;
        }
    }
}

pub fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnUsage {
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct KvMetricsSnapshot {
    pub total_prompt_tokens: u64,
    pub total_cached_tokens: u64,
    pub raw_warm_kv_hit_ratio: f64,
    pub discrete_ceiling_ratio: f64,
    pub kv_efficiency_ratio: f64,
    pub closed_form_cold_start_ceiling: f64,
}

/// Computes mathematically honest KV cache metrics (never exceeds 100.0%).
/// Corrected discrete ceiling accounts for RadixAttention/vLLM output tokens:
///   `sum_{t>=1} min(P_{t-1} + O_{t-1}, P_t) / sum_{t>=0} P_t`
pub fn compute_kv_metrics(turns: &[TurnUsage]) -> KvMetricsSnapshot {
    if turns.is_empty() {
        return KvMetricsSnapshot {
            total_prompt_tokens: 0,
            total_cached_tokens: 0,
            raw_warm_kv_hit_ratio: 0.0,
            discrete_ceiling_ratio: 0.0,
            kv_efficiency_ratio: 0.0,
            closed_form_cold_start_ceiling: 0.0,
        };
    }
    let total_p: u64 = turns.iter().map(|t| t.prompt_tokens).sum();
    let total_c: u64 = turns.iter().map(|t| t.cached_tokens).sum();
    // Warm raw hit excludes turn 0 (cold prefill) if T > 1, or reports full ratio if seeded (t0 cached > 0).
    let (warm_p, warm_c) = if turns.len() > 1 && turns[0].cached_tokens == 0 {
        (
            turns[1..].iter().map(|t| t.prompt_tokens).sum::<u64>(),
            turns[1..].iter().map(|t| t.cached_tokens).sum::<u64>(),
        )
    } else {
        (total_p, total_c)
    };
    let raw_warm = if warm_p == 0 {
        0.0
    } else {
        (warm_c as f64 / warm_p as f64).min(1.0)
    };

    // Discrete ceiling across all turns (turn 0 contributes its own observed cached_tokens if pre-seeded, else 0).
    let mut max_cacheable: u64 = turns[0].cached_tokens.min(turns[0].prompt_tokens);
    for w in turns.windows(2) {
        let prev_total = w[0].prompt_tokens.saturating_add(w[0].output_tokens);
        max_cacheable = max_cacheable.saturating_add(prev_total.min(w[1].prompt_tokens));
    }
    let discrete_ceiling = if total_p == 0 {
        0.0
    } else {
        (max_cacheable as f64 / total_p as f64).min(1.0)
    };

    let observed_overall = if total_p == 0 {
        0.0
    } else {
        (total_c as f64 / total_p as f64).min(1.0)
    };
    let efficiency = if discrete_ceiling <= f64::EPSILON {
        0.0
    } else {
        (observed_overall / discrete_ceiling).min(1.0)
    };

    // Closed-form cold-start ceiling: 1 - 1 / (P_0 / d + T / 2)
    // Average growth delta is measured strictly over positive growth steps (excluding compaction drops).
    let p0 = turns[0].prompt_tokens as f64;
    let t_count = turns.len() as f64;
    let positive_deltas: Vec<u64> = turns
        .windows(2)
        .filter_map(|w| {
            w[1].prompt_tokens
                .checked_sub(w[0].prompt_tokens)
                .filter(|&d| d > 0)
        })
        .collect();
    let avg_delta = if !positive_deltas.is_empty() {
        positive_deltas.iter().sum::<u64>() as f64 / positive_deltas.len() as f64
    } else {
        p0.max(1.0)
    };
    let denom = (p0 / avg_delta) + (t_count / 2.0);
    let closed_form = if denom <= 1.0 {
        0.0
    } else {
        (1.0 - 1.0 / denom).clamp(0.0, 1.0)
    };

    KvMetricsSnapshot {
        total_prompt_tokens: total_p,
        total_cached_tokens: total_c,
        raw_warm_kv_hit_ratio: raw_warm,
        discrete_ceiling_ratio: discrete_ceiling,
        kv_efficiency_ratio: efficiency,
        closed_form_cold_start_ceiling: closed_form,
    }
}

/// Strict throughput separation:
/// - `ttft_ms`: time to first visible token.
/// - `sustained_decode_tps`: computed ONLY when `visible_tokens >= 1_000`, discarding first 10% of SSE frames.
/// - `end_to_end_wall_tps`: strictly `visible_tokens / total_wall_s`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThroughputMetrics {
    pub ttft_ms: f64,
    pub sustained_decode_tps: Option<f64>,
    pub end_to_end_wall_tps: f64,
    pub visible_tokens: u64,
    pub total_wall_s: f64,
}

impl ThroughputMetrics {
    /// `frame_timestamps_s`: monotonic arrival timestamps (seconds from request start) and visible tokens per SSE frame.
    pub fn from_sse_frames(
        ttft_ms: f64,
        total_wall_s: f64,
        frame_tokens: &[(f64, u64)],
        visible_tokens: u64,
    ) -> Self {
        let e2e = if total_wall_s > 0.0 {
            visible_tokens as f64 / total_wall_s
        } else {
            0.0
        };
        let sustained = if visible_tokens >= 1_000 && frame_tokens.len() >= 10 {
            let skip = (frame_tokens.len() / 10).max(1);
            let slice = &frame_tokens[skip..];
            if let (Some(first), Some(last)) = (slice.first(), slice.last()) {
                let dt = last.0 - first.0;
                // Exclude first frame's tokens so numerator matches strictly the interval (first.0, last.0].
                let toks: u64 = slice.iter().skip(1).map(|(_, t)| *t).sum();
                if dt > 0.0 && toks > 0 {
                    Some(toks as f64 / dt)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        Self {
            ttft_ms,
            sustained_decode_tps: sustained,
            end_to_end_wall_tps: e2e,
            visible_tokens,
            total_wall_s,
        }
    }
}

/// Aligns a byte/token boundary downward to the detected KV page granularity without padding.
pub fn align_to_kv_page(tokens: usize, page_size: Option<u64>) -> usize {
    let Some(page) = page_size else {
        return tokens;
    };
    let p = usize::try_from(page).unwrap_or(1).max(1);
    (tokens / p) * p
}

/// Deterministic JSON canonicalizer using BTreeMap key ordering for wire-stable tool schemas.
pub fn canonical_json_string(value: &serde_json::Value) -> Result<String> {
    let sorted = sort_json_value(value);
    Ok(serde_json::to_string(&sorted)?)
}

fn sort_json_value(v: &serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Object(map) => {
            let mut ordered = BTreeMap::new();
            for (k, val) in map {
                ordered.insert(k.clone(), sort_json_value(val));
            }
            let mut out = serde_json::Map::new();
            for (k, val) in ordered {
                out.insert(k, val);
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.iter().map(sort_json_value).collect())
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sticky_pool_key_is_immutable_across_misses_even_with_multiple_slots() -> Result<()> {
        let mut pool = StickyKeyPool::new("sess-1".to_owned(), 1, "abc".to_owned(), 4)?;
        let initial = pool.prompt_cache_key().to_owned();
        pool.record_miss();
        pool.record_miss();
        assert_eq!(pool.prompt_cache_key(), initial);
        assert_eq!(pool.misses_observed(), 2);
        pool.advance_epoch(2, "def".to_owned())?;
        assert_ne!(pool.prompt_cache_key(), initial);
        Ok(())
    }

    #[test]
    fn supermajority_gcd_locks_with_outlier_resistance_and_no_flapping() {
        let mut det = GcdDetector::new(1);
        // 1 outlier (500) + 4 aligned to 1088 -> 4/5 = 80% >= 75% and last 4 aligned!
        assert!(matches!(
            det.observe(500),
            GcdState::Unlocked | GcdState::Candidate { .. }
        ));
        det.observe(1088 * 2);
        det.observe(1088 * 3);
        det.observe(1088 * 4);
        let state = det.observe(1088 * 5);
        assert_eq!(
            state,
            GcdState::Locked {
                page_size: 1088,
                locked_epoch: 1
            }
        );
        // Subsequent noise never flaps locked state mid-epoch
        assert_eq!(
            det.observe(999),
            GcdState::Locked {
                page_size: 1088,
                locked_epoch: 1
            }
        );

        // H-4 regression: 4 identical cached_tokens=2048 MUST NOT falsely lock self-GCD 2048
        let mut det2 = GcdDetector::new(1);
        for _ in 0..4 {
            det2.observe(2048);
        }
        assert_eq!(det2.detected_page_size(), Some(1024));
    }

    #[test]
    fn discrete_ceiling_accounts_for_output_tokens_and_never_exceeds_one() {
        let turns = vec![
            TurnUsage {
                prompt_tokens: 10_000,
                cached_tokens: 0,
                output_tokens: 500,
            },
            TurnUsage {
                prompt_tokens: 10_600,
                cached_tokens: 10_496,
                output_tokens: 400,
            },
            TurnUsage {
                prompt_tokens: 11_100,
                cached_tokens: 10_992,
                output_tokens: 300,
            },
        ];
        let snap = compute_kv_metrics(&turns);
        assert!(snap.kv_efficiency_ratio > 0.99);
        assert!(snap.kv_efficiency_ratio <= 1.0);
        assert!(snap.discrete_ceiling_ratio <= 1.0);
    }

    #[test]
    fn sustained_decode_tps_requires_at_least_1000_visible_tokens() {
        let frames: Vec<(f64, u64)> = (0..20).map(|i| (0.5 + i as f64 * 0.1, 40)).collect();
        let short = ThroughputMetrics::from_sse_frames(500.0, 2.5, &frames, 800);
        assert!(short.sustained_decode_tps.is_none());

        let long_frames: Vec<(f64, u64)> = (0..20).map(|i| (0.5 + i as f64 * 0.1, 60)).collect();
        let long = ThroughputMetrics::from_sse_frames(500.0, 2.5, &long_frames, 1_200);
        assert!(long.sustained_decode_tps.is_some());
    }
}
