use crate::error::{EviternError, Result};
use crate::kv_cache::PrefixBlock;
use crate::ledger::TranscriptEntry;
use serde::{Deserialize, Serialize};

pub const DEFAULT_LOW_WATER_BYTES: usize = 32 * 1024;
pub const DEFAULT_HIGH_WATER_BYTES: usize = 64 * 1024;
const MAX_NODE_BYTES: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompactionState {
    Idle,
    Compacting {
        target_epoch: u64,
        covered_until_msg_index: u64,
    },
    ReadyToSwap {
        target_epoch: u64,
        covered_until_msg_index: u64,
        summary_text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeNode {
    pub level: u32,
    pub index: u64,
    pub text: String,
    pub byte_len: usize,
}

impl TreeNode {
    #[inline]
    pub fn span_len(&self) -> u64 {
        1u64.checked_shl(self.level).unwrap_or(u64::MAX)
    }
    #[inline]
    pub fn span_start(&self) -> u64 {
        self.index.saturating_mul(self.span_len())
    }
    #[inline]
    pub fn span_last(&self) -> u64 {
        self.span_start()
            .saturating_add(self.span_len())
            .saturating_sub(1)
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

/// Flat-vector binary summary tree (O(1) level/index lookup, O(log N) amortized push; fixes INV-09).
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
    levels: Vec<Vec<Option<TreeNode>>>,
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
            levels: Vec::new(),
            view: Vec::new(),
        }
    }

    pub fn with_sawtooth_bounds(mut self, low_bytes: usize, high_bytes: usize) -> Self {
        self.low_water_bytes = low_bytes.min(high_bytes);
        self.high_water_bytes = low_bytes.max(high_bytes);
        self
    }

    #[inline]
    fn get_node(&self, level: u32, index: u64) -> Option<&TreeNode> {
        self.levels
            .get(level as usize)?
            .get(index as usize)?
            .as_ref()
    }

    #[inline]
    fn set_node(&mut self, level: u32, index: u64, node: TreeNode) {
        let l = level as usize;
        if self.levels.len() <= l {
            self.levels.resize_with(l + 1, Vec::new);
        }
        let row = &mut self.levels[l];
        let idx = index as usize;
        if row.len() <= idx {
            row.resize_with(idx + 1, || None);
        }
        row[idx] = Some(node);
    }

    /// O(log N) leaf insertion + flat-vector bottom-up parent propagation (zero BTreeMap allocations).
    pub fn push_message(&mut self, index: u64, kind: &str, text: &str) {
        let mut line = String::with_capacity((kind.len() + 2 + text.len()).min(MAX_NODE_BYTES));
        line.push_str(kind);
        line.push_str(": ");
        let rem = MAX_NODE_BYTES.saturating_sub(line.len());
        if text.is_ascii()
            && !text
                .as_bytes()
                .iter()
                .take(rem)
                .any(|&b| b == b'\r' || b == b'\n')
        {
            line.push_str(&text[..text.len().min(rem)]);
        } else {
            for ch in text.chars() {
                let c = if matches!(ch, '\r' | '\n') { ' ' } else { ch };
                if line.len() + c.len_utf8() > MAX_NODE_BYTES {
                    break;
                }
                line.push(c);
            }
        }
        let byte_len = line.len();
        self.set_node(
            0,
            index,
            TreeNode {
                level: 0,
                index,
                text: line,
                byte_len,
            },
        );
        self.view.push(ViewEntry { level: 0, index });
        self.total_messages = self.total_messages.max(index.saturating_add(1));

        let mut lvl = 0u32;
        let mut cur = index;
        while lvl < 63 {
            let left_i = cur & !1;
            let parent_i = left_i / 2;
            if self.get_node(lvl + 1, parent_i).is_some() {
                break;
            }
            let (Some(lt), Some(rt)) = (
                self.get_node(lvl, left_i).map(|n| n.text.as_str()),
                self.get_node(lvl, left_i | 1).map(|n| n.text.as_str()),
            ) else {
                break;
            };
            let mut merged = String::with_capacity(96);
            append_trunc(&mut merged, lt, 40);
            merged.push_str(" // ");
            append_trunc(&mut merged, rt, 40);
            let bl = merged.len();
            self.set_node(
                lvl + 1,
                parent_i,
                TreeNode {
                    level: lvl + 1,
                    index: parent_i,
                    text: merged,
                    byte_len: bl,
                },
            );
            lvl += 1;
            cur = parent_i;
        }
    }

    pub fn view_bytes(&self) -> usize {
        self.view
            .iter()
            .filter_map(|e| self.get_node(e.level, e.index).map(|n| n.byte_len + 16))
            .sum()
    }

    pub fn sawtooth_headroom_kb(&self) -> f64 {
        self.high_water_bytes.saturating_sub(self.view_bytes()) as f64 / 1024.0
    }

    pub fn maybe_sawtooth_merge(&mut self) -> usize {
        if self.view_bytes() <= self.high_water_bytes {
            return 0;
        }
        let mut merges = 0usize;
        while self.view_bytes() > self.low_water_bytes {
            let mut best: Option<(usize, f64, u32, u64)> = None;
            for pos in 0..self.view.len().saturating_sub(1) {
                let (a, b) = (self.view[pos], self.view[pos + 1]);
                if a.level != b.level || !a.index.is_multiple_of(2) || b.index != a.index + 1 {
                    continue;
                }
                let (pl, pi) = (a.level + 1, a.index / 2);
                let Some(p) = self.get_node(pl, pi) else {
                    continue;
                };
                let due =
                    self.total_messages.saturating_sub(p.span_last()) as f64 / p.span_len() as f64;
                if best.is_none_or(|(_, d, _, _)| due > d) {
                    best = Some((pos, due, pl, pi));
                }
            }
            let Some((pos, _, pl, pi)) = best else {
                break;
            };
            self.view[pos] = ViewEntry {
                level: pl,
                index: pi,
            };
            self.view.remove(pos + 1);
            merges += 1;
        }
        merges
    }

    pub fn should_trigger_async_compaction(&self, current_tokens: usize) -> bool {
        matches!(self.compaction_state, CompactionState::Idle)
            && current_tokens as f64 >= (self.context_window_tokens as f64) * self.soft_water_ratio
    }

    pub fn start_async_compaction(&mut self, covered_until_msg_index: u64) -> Result<u64> {
        if !matches!(self.compaction_state, CompactionState::Idle) {
            return Err(EviternError::InvalidTransition {
                from: format!("{:?}", self.compaction_state),
                to: "Compacting".into(),
            });
        }
        let target_epoch = self.epoch_id + 1;
        self.compaction_state = CompactionState::Compacting {
            target_epoch,
            covered_until_msg_index,
        };
        Ok(target_epoch)
    }

    pub fn finish_background_summary(&mut self, summary_text: String) -> Result<()> {
        match self.compaction_state {
            CompactionState::Compacting {
                target_epoch,
                covered_until_msg_index,
            } => {
                self.compaction_state = CompactionState::ReadyToSwap {
                    target_epoch,
                    covered_until_msg_index,
                    summary_text,
                };
                Ok(())
            }
            _ => Err(EviternError::InvalidTransition {
                from: format!("{:?}", self.compaction_state),
                to: "ReadyToSwap".into(),
            }),
        }
    }

    pub fn swap_at_turn_boundary(&mut self) -> Result<bool> {
        let CompactionState::ReadyToSwap {
            target_epoch,
            covered_until_msg_index,
            summary_text,
        } = self.compaction_state.clone()
        else {
            return Ok(false);
        };
        self.epoch_id = target_epoch;
        self.sealed_header = Some(summary_text);
        self.view.retain(|e| {
            let len = 1u64.checked_shl(e.level).unwrap_or(u64::MAX);
            e.index
                .saturating_mul(len)
                .saturating_add(len)
                .saturating_sub(1)
                > covered_until_msg_index
        });
        self.compaction_state = CompactionState::Idle;
        Ok(true)
    }

    pub fn render_sealed_blocks(&self) -> Vec<PrefixBlock> {
        let mut out =
            Vec::with_capacity(self.view.len() + usize::from(self.sealed_header.is_some()));
        if let Some(ref hdr) = self.sealed_header {
            out.push(PrefixBlock {
                label: format!("sealed_epoch_{}", self.epoch_id),
                content: hdr.clone(),
            });
        }
        for e in &self.view {
            if let Some(n) = self.get_node(e.level, e.index) {
                out.push(PrefixBlock {
                    label: format!("{}+{}", n.span_start(), n.span_len()),
                    content: n.text.clone(),
                });
            }
        }
        out
    }

    pub fn zoom(&self, id: u64, n: u64, transcript: &[TranscriptEntry]) -> ZoomResult {
        if n <= 1 {
            return match transcript.get(id as usize) {
                Some(row) => ZoomResult::RawMessage {
                    id: row.id,
                    kind: row.kind.as_str().into(),
                    body: row.body.clone(),
                },
                None => ZoomResult::Missing { id, n },
            };
        }
        if !n.is_power_of_two() || !id.is_multiple_of(n) {
            return ZoomResult::Missing { id, n };
        }
        let half = n / 2;
        let child_lvl = half.trailing_zeros();
        let left_i = id / half;
        match (
            self.get_node(child_lvl, left_i),
            self.get_node(child_lvl, left_i + 1),
        ) {
            (Some(l), Some(r)) => ZoomResult::Split {
                left: l.text.clone(),
                right: r.text.clone(),
            },
            _ => ZoomResult::Missing { id, n },
        }
    }
}

fn append_trunc(out: &mut String, s: &str, max_b: usize) {
    let mut end = s.len().min(max_b);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    out.push_str(&s[..end]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::TranscriptKind;

    #[test]
    fn taelin_due_formula_matches_rollback_push_at_t10() {
        let mut eng = OptChatEngine::new(200_000, 0.6).with_sawtooth_bounds(100, 200);
        for i in 0..10 {
            eng.push_message(
                i,
                "user",
                &format!("turn {i} payload padding to cross high water"),
            );
        }
        assert!(eng.maybe_sawtooth_merge() > 0 && eng.view_bytes() <= 200);
    }

    #[test]
    fn async_compaction_swaps_atomically_and_zoom_recovers_lossless_message() -> Result<()> {
        let mut eng = OptChatEngine::new(10_000, 0.6);
        let mut tr = Vec::new();
        for i in 0..4u64 {
            let body = format!("message-{i}-detail");
            eng.push_message(i, "assistant", &body);
            tr.push(TranscriptEntry {
                id: i as i64 + 1,
                session_id: "s".into(),
                kind: TranscriptKind::Assistant,
                body,
                byte_len: 16,
                created_at: "t".into(),
            });
        }
        assert!(
            matches!(eng.zoom(0, 1, &tr), ZoomResult::RawMessage { ref body, .. } if body == "message-0-detail")
        );
        assert!(matches!(eng.zoom(0, 2, &tr), ZoomResult::Split { .. }));
        let next = eng.start_async_compaction(1)?;
        assert_eq!(next, 2);
        eng.finish_background_summary("summary 0..1".into())?;
        assert!(eng.swap_at_turn_boundary()? && eng.epoch_id == 2 && eng.view.len() == 2);
        Ok(())
    }
}
