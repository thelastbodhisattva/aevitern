use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::{EviternError, Result};
use crate::kv_cache::align_to_kv_page;
use crate::ledger::TranscriptEntry;

pub const MAX_NODE_BYTES: usize = 512;
pub const DEFAULT_LOW_WATER_BYTES: usize = 64_000;
pub const DEFAULT_HIGH_WATER_BYTES: usize = 128_000;

/// Explicit state machine for OptChat async background compaction + voluntary `compact_now`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompactionState {
    Idle,
    InFlight {
        target_epoch: u64,
        voluntary_note: Option<String>,
    },
    ReadyToSwap {
        target_epoch: u64,
        summary_header: String,
        covered_until_id: i64,
        aligned_tokens: usize,
    },
    Swapped {
        epoch_id: u64,
        covered_until_id: i64,
    },
}

impl CompactionState {
    pub fn start_async(self, target_epoch: u64, voluntary_note: Option<String>) -> Result<Self> {
        match self {
            Self::Idle | Self::Swapped { .. } => Ok(Self::InFlight {
                target_epoch,
                voluntary_note,
            }),
            other => Err(EviternError::InvalidTransition {
                machine: "CompactionState",
                from: format!("{other:?}"),
                to: "InFlight".to_owned(),
            }),
        }
    }

    pub fn mark_ready(
        self,
        summary_header: String,
        covered_until_id: i64,
        raw_header_tokens: usize,
        kv_page_size: Option<u64>,
    ) -> Result<Self> {
        match self {
            Self::InFlight { target_epoch, .. } => {
                let aligned_tokens = align_to_kv_page(raw_header_tokens, kv_page_size);
                Ok(Self::ReadyToSwap {
                    target_epoch,
                    summary_header,
                    covered_until_id,
                    aligned_tokens,
                })
            }
            other => Err(EviternError::InvalidTransition {
                machine: "CompactionState",
                from: format!("{other:?}"),
                to: "ReadyToSwap".to_owned(),
            }),
        }
    }

    pub fn swap_at_turn_boundary(self) -> Result<(Self, String, u64, i64, usize)> {
        match self {
            Self::ReadyToSwap {
                target_epoch,
                summary_header,
                covered_until_id,
                aligned_tokens,
            } => Ok((
                Self::Swapped {
                    epoch_id: target_epoch,
                    covered_until_id,
                },
                summary_header,
                target_epoch,
                covered_until_id,
                aligned_tokens,
            )),
            other => Err(EviternError::InvalidTransition {
                machine: "CompactionState",
                from: format!("{other:?}"),
                to: "Swapped".to_owned(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeNode {
    pub level: u32,
    pub index: u64,
    pub text: String,
    pub byte_len: usize,
}

impl TreeNode {
    pub fn span_start(&self) -> u64 {
        self.index.saturating_mul(1u64 << self.level)
    }

    pub fn span_len(&self) -> u64 {
        1u64 << self.level
    }

    pub fn span_last(&self) -> u64 {
        self.span_start()
            .saturating_add(self.span_len())
            .saturating_sub(1)
    }

    pub fn render_line(&self) -> String {
        let single = self.text.replace(['\r', '\n'], " ");
        format!("{}+{}|{single}", self.span_start(), self.span_len())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewEntry {
    pub level: u32,
    pub index: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ZoomResult {
    Split { left: String, right: String },
    RawMessage { id: i64, kind: String, body: String },
    Missing { id: u64, n: u64 },
}

/// OptChat binary summary tree + Taelin rollback-push sawtooth (`due = (T - last) / 2^l`)
/// + async `0.6 L_max` compaction + lossless `zoom(id, n)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OptChatEngine {
    pub low_water_bytes: usize,
    pub high_water_bytes: usize,
    pub soft_water_ratio: f64,
    pub context_window_tokens: usize,
    pub epoch_id: u64,
    pub compaction_state: CompactionState,
    pub sealed_header: Option<String>,
    pub total_messages: u64,
    pub nodes: BTreeMap<(u32, u64), TreeNode>,
    pub view: Vec<ViewEntry>,
}

impl OptChatEngine {
    pub fn new(context_window_tokens: usize, soft_water_ratio: f64) -> Self {
        Self {
            low_water_bytes: DEFAULT_LOW_WATER_BYTES,
            high_water_bytes: DEFAULT_HIGH_WATER_BYTES,
            soft_water_ratio,
            context_window_tokens,
            epoch_id: 1,
            compaction_state: CompactionState::Idle,
            sealed_header: None,
            total_messages: 0,
            nodes: BTreeMap::new(),
            view: Vec::new(),
        }
    }

    pub fn with_sawtooth_bounds(mut self, low_bytes: usize, high_bytes: usize) -> Self {
        self.low_water_bytes = low_bytes;
        self.high_water_bytes = high_bytes;
        self
    }

    /// Appends a message leaf (`node(0, i)`) clipped deterministically to `<= 512` UTF-8 bytes
    /// (zero mutation of prior view lines between sawtooth batches).
    pub fn push_message(&mut self, index: u64, kind: &str, text: &str) {
        let line = truncate_utf8(
            &format!("{kind}: {}", text.replace(['\r', '\n'], " ")),
            MAX_NODE_BYTES,
        );
        let byte_len = line.len();
        self.nodes.insert(
            (0, index),
            TreeNode {
                level: 0,
                index,
                text: line,
                byte_len,
            },
        );
        self.view.push(ViewEntry { level: 0, index });
        self.total_messages = self.total_messages.max(index.saturating_add(1));
        self.build_ready_parents();
    }

    /// Pre-builds parent nodes for completed sibling pairs so sawtooth batch merges never stall.
    fn build_ready_parents(&mut self) {
        let mut level = 0u32;
        loop {
            let mut created_any = false;
            let keys: Vec<u64> = self
                .nodes
                .keys()
                .filter_map(|&(l, idx)| if l == level { Some(idx) } else { None })
                .collect();
            for idx in keys {
                if !idx.is_multiple_of(2) {
                    continue;
                }
                let parent_idx = idx / 2;
                if self.nodes.contains_key(&(level + 1, parent_idx)) {
                    continue;
                }
                if let (Some(left), Some(right)) = (
                    self.nodes.get(&(level, idx)),
                    self.nodes.get(&(level, idx + 1)),
                ) {
                    let merged =
                        truncate_utf8(&format!("{} ; {}", left.text, right.text), MAX_NODE_BYTES);
                    let byte_len = merged.len();
                    self.nodes.insert(
                        (level + 1, parent_idx),
                        TreeNode {
                            level: level + 1,
                            index: parent_idx,
                            text: merged,
                            byte_len,
                        },
                    );
                    created_any = true;
                }
            }
            if !created_any {
                break;
            }
            level += 1;
        }
    }

    pub fn view_bytes(&self) -> usize {
        self.view
            .iter()
            .filter_map(|e| self.nodes.get(&(e.level, e.index)))
            .map(|n| n.render_line().len() + 1)
            .sum()
    }

    pub fn sawtooth_headroom_kb(&self) -> f64 {
        let rem = self.high_water_bytes.saturating_sub(self.view_bytes());
        rem as f64 / 1024.0
    }

    /// Runs a sawtooth batch merge strictly when `view_bytes() > high_water_bytes`, merging the
    /// most-due sibling pairs using Taelin's exact priority `due = (T - last) / 2^l` (NOT `first`),
    /// picking the oldest on ties, until `view_bytes() <= low_water_bytes`.
    pub fn maybe_sawtooth_merge(&mut self) -> usize {
        if self.view_bytes() <= self.high_water_bytes {
            return 0;
        }
        let mut merges = 0usize;
        while self.view_bytes() > self.low_water_bytes {
            let Some(pos) = self.pick_most_due_sibling_pair() else {
                break;
            };
            let left = self.view[pos];
            let parent = ViewEntry {
                level: left.level + 1,
                index: left.index / 2,
            };
            if !self.nodes.contains_key(&(parent.level, parent.index)) {
                break;
            }
            self.view[pos] = parent;
            self.view.remove(pos + 1);
            merges += 1;
        }
        merges
    }

    fn pick_most_due_sibling_pair(&self) -> Option<usize> {
        let mut best: Option<(usize, f64, u64)> = None;
        for pos in 0..self.view.len().saturating_sub(1) {
            let a = self.view[pos];
            let b = self.view[pos + 1];
            if a.level != b.level || !a.index.is_multiple_of(2) || b.index != a.index + 1 {
                continue;
            }
            if !self.nodes.contains_key(&(a.level + 1, a.index / 2)) {
                continue;
            }
            let Some(right_node) = self.nodes.get(&(b.level, b.index)) else {
                continue;
            };
            let last = right_node.span_last();
            let scale = (1u64 << a.level) as f64;
            let due = self.total_messages.saturating_sub(last) as f64 / scale;
            let start = a.index.saturating_mul(1u64 << a.level);
            match best {
                None => best = Some((pos, due, start)),
                Some((_, best_due, best_start)) => {
                    if due > best_due + 1e-9
                        || ((due - best_due).abs() <= 1e-9 && start < best_start)
                    {
                        best = Some((pos, due, start));
                    }
                }
            }
        }
        best.map(|(pos, _, _)| pos)
    }

    pub fn should_trigger_async_compaction(&self, active_context_tokens: usize) -> bool {
        let threshold = (self.context_window_tokens as f64 * self.soft_water_ratio) as usize;
        matches!(
            self.compaction_state,
            CompactionState::Idle | CompactionState::Swapped { .. }
        ) && active_context_tokens >= threshold
    }

    /// Triggers background async compaction (at `0.6 L_max`) or voluntary `tools.compact_now(note?)`.
    pub fn trigger_compaction(&mut self, voluntary_note: Option<String>) -> Result<u64> {
        let next_epoch = self.epoch_id.saturating_add(1);
        let next_state = self
            .compaction_state
            .clone()
            .start_async(next_epoch, voluntary_note)?;
        self.compaction_state = next_state;
        Ok(next_epoch)
    }

    pub fn finish_async_compaction(
        &mut self,
        summary_header: String,
        covered_until_id: i64,
        kv_page_size: Option<u64>,
    ) -> Result<()> {
        let raw_tokens = summary_header.len().div_ceil(4);
        let next = self.compaction_state.clone().mark_ready(
            summary_header,
            covered_until_id,
            raw_tokens,
            kv_page_size,
        )?;
        self.compaction_state = next;
        Ok(())
    }

    /// Swaps the GCD-page-aligned summary header atomically at the next turn boundary (zero blocking stall)
    /// and prunes covered entries from `self.view` so active context genuinely shrinks.
    pub fn apply_turn_boundary_swap(&mut self) -> Result<bool> {
        if !matches!(self.compaction_state, CompactionState::ReadyToSwap { .. }) {
            return Ok(false);
        }
        let (next_state, header, next_epoch, covered_until_id, aligned_tokens) =
            self.compaction_state.clone().swap_at_turn_boundary()?;
        let aligned_header = if aligned_tokens > 0 {
            truncate_utf8(&header, aligned_tokens.saturating_mul(4))
        } else {
            header
        };
        let covered_u64 = u64::try_from(covered_until_id).unwrap_or(0);
        self.view.retain(|entry| {
            self.nodes
                .get(&(entry.level, entry.index))
                .is_some_and(|node| node.span_last() >= covered_u64)
        });
        self.compaction_state = next_state;
        self.sealed_header = Some(aligned_header);
        self.epoch_id = next_epoch;
        Ok(true)
    }

    /// Renders `<chat>` in 4-line sealed blocks + verbatim `<working_ledger>` outside OptChat summaries.
    pub fn render_chat_blocks(&self, working_ledger_rendered: &str) -> Vec<String> {
        let mut lines = Vec::with_capacity(self.view.len() + 2);
        if let Some(ref hdr) = self.sealed_header {
            lines.push(format!(
                "<epoch_summary epoch=\"{}\">{hdr}</epoch_summary>",
                self.epoch_id
            ));
        }
        if !working_ledger_rendered.is_empty() {
            lines.push(working_ledger_rendered.to_owned());
        }
        for entry in &self.view {
            if let Some(node) = self.nodes.get(&(entry.level, entry.index)) {
                lines.push(node.render_line());
            }
        }
        // Group into deterministic 4-line blocks matching UniiChat's cache-mark framing.
        lines.chunks(4).map(|chunk| chunk.join("\n")).collect()
    }

    /// Lossless `tools.zoom({ id, n })`: splits a summary node `id+n` into its two `n/2` children,
    /// or returns the full lossless raw transcript entry from SQLite WAL when `n == 1`.
    pub fn zoom(&self, id: u64, n: u64, transcript: &[TranscriptEntry]) -> ZoomResult {
        if n == 0 {
            return ZoomResult::Missing { id, n };
        }
        if n == 1 {
            if let Some(entry) = transcript.get(usize::try_from(id).unwrap_or(usize::MAX)) {
                return ZoomResult::RawMessage {
                    id: entry.id,
                    kind: entry.kind.as_str().to_owned(),
                    body: entry.body.clone(),
                };
            }
            return ZoomResult::Missing { id, n };
        }
        if !n.is_power_of_two() || !id.is_multiple_of(n) {
            return ZoomResult::Missing { id, n };
        }
        let level = n.trailing_zeros();
        let child_level = level.saturating_sub(1);
        let child_idx = (id / n).saturating_mul(2);
        match (
            self.nodes.get(&(child_level, child_idx)),
            self.nodes.get(&(child_level, child_idx + 1)),
        ) {
            (Some(l), Some(r)) => ZoomResult::Split {
                left: l.render_line(),
                right: r.render_line(),
            },
            _ => ZoomResult::Missing { id, n },
        }
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::TranscriptKind;

    #[test]
    fn taelin_due_formula_matches_rollback_push_at_t10() {
        let mut engine = OptChatEngine::new(100_000, 0.6).with_sawtooth_bounds(10, 20);
        for i in 0..10 {
            engine.push_message(i, "user", &format!("msg-{i}"));
        }
        // Build the exact state at T=10: 0+4, 4+4, 8+1, 9+1
        engine.view = vec![
            ViewEntry { level: 2, index: 0 },
            ViewEntry { level: 2, index: 1 },
            ViewEntry { level: 0, index: 8 },
            ViewEntry { level: 0, index: 9 },
        ];
        // Under (T - last) / 2^l: pair (8+1, 9+1) has due=(10-9)/1=1.0, pair (0+4,4+4) has due=(10-7)/4=0.75.
        // So 8+1 & 9+1 MUST merge first (NOT 0+4 & 4+4).
        let pos = engine.pick_most_due_sibling_pair();
        assert_eq!(pos, Some(2));
    }

    #[test]
    fn async_compaction_swaps_atomically_and_zoom_recovers_lossless_message() -> Result<()> {
        let mut engine = OptChatEngine::new(10_000, 0.6);
        let raw = vec![
            TranscriptEntry {
                id: 1,
                session_id: "s1".to_owned(),
                kind: TranscriptKind::User,
                body: "exact secret-free constraint value 42".to_owned(),
                byte_len: 37,
                created_at: "2026-01-01T00:00:00Z".to_owned(),
            },
            TranscriptEntry {
                id: 2,
                session_id: "s1".to_owned(),
                kind: TranscriptKind::Assistant,
                body: "acknowledged".to_owned(),
                byte_len: 12,
                created_at: "2026-01-01T00:00:01Z".to_owned(),
            },
        ];
        engine.push_message(0, "user", &raw[0].body);
        engine.push_message(1, "assistant", &raw[1].body);

        assert!(engine.should_trigger_async_compaction(6_000));
        let target_epoch = engine.trigger_compaction(Some("milestone".to_owned()))?;
        assert_eq!(target_epoch, 2);
        engine.finish_async_compaction("Summary of turns 0..1".to_owned(), 2, Some(128))?;
        assert!(engine.apply_turn_boundary_swap()?);
        assert_eq!(engine.epoch_id, 2);

        // H-2 regression: view must be pruned after turn-boundary swap
        assert!(engine.view.is_empty());

        assert!(matches!(engine.zoom(0, 2, &raw), ZoomResult::Split { .. }));
        assert!(matches!(
            engine.zoom(0, 0, &raw),
            ZoomResult::Missing { .. }
        ));
        match engine.zoom(0, 1, &raw) {
            ZoomResult::RawMessage { body, .. } => assert!(body.contains("value 42")),
            other => return Err(EviternError::Runtime(format!("unexpected zoom: {other:?}"))),
        }
        Ok(())
    }
}
