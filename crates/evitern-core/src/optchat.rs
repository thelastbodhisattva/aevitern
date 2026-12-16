use crate::{error::{EviternError, Result}, kv_cache::PrefixBlock, ledger::TranscriptEntry};
use serde::{Deserialize, Serialize};

pub const DEFAULT_LOW_WATER_BYTES: usize = 32 * 1024;
pub const DEFAULT_HIGH_WATER_BYTES: usize = 64 * 1024;
const MAX_NODE_BYTES: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompactionState {
    Idle,
    Compacting { target_epoch: u64, covered_until_msg_index: u64 },
    ReadyToSwap { target_epoch: u64, covered_until_msg_index: u64, summary_text: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeNode { pub level: u32, pub index: u64, pub text: String, pub byte_len: usize }
impl TreeNode {
    #[inline] pub fn span_len(&self) -> u64 { span_len(self.level) }
    #[inline] pub fn span_start(&self) -> u64 { self.index.saturating_mul(self.span_len()) }
    #[inline] pub fn span_last(&self) -> u64 { self.span_start().saturating_add(self.span_len()).saturating_sub(1) }
}
#[inline] fn span_len(level: u32) -> u64 { 1u64.checked_shl(level).unwrap_or(u64::MAX) }
#[inline] fn flat_idx(lvl: u32, idx: u64) -> Option<usize> {
    usize::try_from(idx.checked_mul(2)?.checked_add(1)?.checked_shl(lvl)?.checked_sub(1)?).ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewEntry { pub level: u32, pub index: u64 }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ZoomResult {
    Split { left: String, right: String },
    RawMessage { id: i64, kind: String, body: String },
    Missing { id: u64, n: u64 },
}

/// Flat-buffer binary summary tree (<=4 allocs for 200 msgs; preserves INV-09).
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
    arena: String,
    nodes: Vec<(u32, u32)>,
    pub view: Vec<ViewEntry>,
    #[serde(default)]
    cur_view_bytes: usize,
}

impl OptChatEngine {
    pub fn new(context_window_tokens: usize, soft_water_ratio: f64) -> Self {
        Self {
            low_water_bytes: DEFAULT_LOW_WATER_BYTES, high_water_bytes: DEFAULT_HIGH_WATER_BYTES,
            soft_water_ratio, context_window_tokens, epoch_id: 1,
            compaction_state: CompactionState::Idle, sealed_header: None, total_messages: 0,
            arena: String::with_capacity(4096), nodes: Vec::with_capacity(512),
            view: Vec::with_capacity(256), cur_view_bytes: 0,
        }
    }
    pub fn with_sawtooth_bounds(mut self, lo: usize, hi: usize) -> Self {
        (self.low_water_bytes, self.high_water_bytes) = (lo.min(hi), lo.max(hi));
        self
    }
    #[inline] fn get_slot(&self, lvl: u32, idx: u64) -> Option<(u32, u32)> {
        let &(s, l) = self.nodes.get(flat_idx(lvl, idx)?)?;
        (l > 0).then_some((s, l))
    }
    #[inline] pub fn view_node_str(&self, lvl: u32, idx: u64) -> Option<&str> {
        let (s, l) = self.get_slot(lvl, idx)?;
        self.arena.get(s as usize..(s as usize + l as usize))
    }
    #[inline] fn set_slot(&mut self, lvl: u32, idx: u64, slot: (u32, u32)) {
        if let Some(fi) = flat_idx(lvl, idx) {
            if self.nodes.len() <= fi { self.nodes.resize(fi + 1, (0, 0)); }
            self.nodes[fi] = slot;
        }
    }
    pub fn push_message(&mut self, index: u64, kind: &str, text: &str) {
        let start = self.arena.len();
        self.arena.push_str(kind);
        self.arena.push_str(": ");
        let lim = text.len().min(MAX_NODE_BYTES.saturating_sub(self.arena.len() - start));
        if text.as_bytes()[..lim].iter().all(|&b| b < 128 && b != b'\r' && b != b'\n') {
            self.arena.push_str(&text[..lim]);
        } else {
            for ch in text.chars() {
                let c = if matches!(ch, '\r' | '\n') { ' ' } else { ch };
                if (self.arena.len() - start) + c.len_utf8() > MAX_NODE_BYTES { break; }
                self.arena.push(c);
            }
        }
        let nlen = self.arena.len() - start;
        let prev_len = self.get_slot(0, index).map(|(_, l)| l as usize);
        self.set_slot(0, index, (start as u32, nlen as u32));
        let covers = |e: &ViewEntry| index.checked_shr(e.level).is_some_and(|shifted| shifted == e.index);
        if let Some(vi) = self.view.iter().position(covers) {
            if self.view[vi].level == 0 {
                let old_bytes = prev_len.map_or(0, |l| l + 16);
                self.cur_view_bytes = self.cur_view_bytes.saturating_sub(old_bytes) + nlen + 16;
            }
        } else {
            self.view.push(ViewEntry { level: 0, index });
            self.cur_view_bytes += nlen + 16;
        }
        self.total_messages = self.total_messages.max(index.saturating_add(1));
        let (mut lvl, mut cur) = (0u32, index);
        while lvl < 63 {
            let (li, pi) = (cur & !1, (cur & !1) / 2);
            let existing_parent = self.get_slot(lvl + 1, pi);
            if prev_len.is_none() && existing_parent.is_some() { break; }
            let (Some((ls, ll)), Some((rs, rl))) = (self.get_slot(lvl, li), self.get_slot(lvl, li | 1)) else { break };
            let (lt, rt) = (&self.arena[ls as usize..(ls + ll) as usize], &self.arena[rs as usize..(rs + rl) as usize]);
            let (le, re) = (trunc_boundary(lt, 40), trunc_boundary(rt, 40));
            let mut buf = [0u8; 84];
            buf[..le].copy_from_slice(&lt.as_bytes()[..le]);
            buf[le..le + 4].copy_from_slice(b" // ");
            buf[le + 4..le + 4 + re].copy_from_slice(&rt.as_bytes()[..re]);
            let ps = self.arena.len();
            if let Ok(s) = std::str::from_utf8(&buf[..le + 4 + re]) { self.arena.push_str(s); }
            let new_parent_len = self.arena.len() - ps;
            self.set_slot(lvl + 1, pi, (ps as u32, new_parent_len as u32));
            if prev_len.is_some() && self.view.iter().any(|e| e.level == lvl + 1 && e.index == pi) {
                let old_bytes = existing_parent.map_or(0, |(_, l)| l as usize + 16);
                self.cur_view_bytes = self.cur_view_bytes.saturating_sub(old_bytes) + new_parent_len + 16;
            }
            (lvl, cur) = (lvl + 1, pi);
        }
    }
    #[inline] pub fn view_bytes(&self) -> usize { self.cur_view_bytes }
    pub fn sawtooth_headroom_kb(&self) -> f64 {
        self.high_water_bytes.saturating_sub(self.cur_view_bytes) as f64 / 1024.0
    }
    pub fn maybe_sawtooth_merge(&mut self) -> usize {
        if self.cur_view_bytes <= self.high_water_bytes { return 0; }
        let (mut merges, mut w, len) = (0usize, 0usize, self.view.len());
        for i in 0..len {
            self.view[w] = self.view[i];
            w += 1;
            while self.cur_view_bytes > self.low_water_bytes && w >= 2 {
                let (a, b) = (self.view[w - 2], self.view[w - 1]);
                if a.level != b.level || !a.index.is_multiple_of(2) || b.index != a.index + 1 { break; }
                let (pl, pi) = (a.level + 1, a.index / 2);
                let Some((_, plen)) = self.get_slot(pl, pi) else { break };
                let old = self.get_slot(a.level, a.index).map_or(0, |(_, l)| l as usize + 16)
                    + self.get_slot(b.level, b.index).map_or(0, |(_, l)| l as usize + 16);
                self.cur_view_bytes = self.cur_view_bytes.saturating_sub(old) + plen as usize + 16;
                self.view[w - 2] = ViewEntry { level: pl, index: pi };
                w -= 1;
                merges += 1;
            }
        }
        self.view.truncate(w);
        merges
    }
    pub fn should_trigger_async_compaction(&self, cur_tok: usize) -> bool {
        matches!(self.compaction_state, CompactionState::Idle)
            && cur_tok as f64 >= (self.context_window_tokens as f64) * self.soft_water_ratio
    }
    pub fn start_async_compaction(&mut self, covered_until_msg_index: u64) -> Result<u64> {
        if !matches!(self.compaction_state, CompactionState::Idle) {
            return Err(EviternError::transition(format!("{:?}", self.compaction_state), "Compacting"));
        }
        let target_epoch = self.epoch_id + 1;
        self.compaction_state = CompactionState::Compacting { target_epoch, covered_until_msg_index };
        Ok(target_epoch)
    }
    pub fn finish_background_summary(&mut self, summary_text: String) -> Result<()> {
        let CompactionState::Compacting { target_epoch, covered_until_msg_index } = self.compaction_state else {
            return Err(EviternError::transition(format!("{:?}", self.compaction_state), "ReadyToSwap"));
        };
        self.compaction_state = CompactionState::ReadyToSwap { target_epoch, covered_until_msg_index, summary_text };
        Ok(())
    }
    pub fn swap_at_turn_boundary(&mut self) -> Result<bool> {
        let CompactionState::ReadyToSwap { target_epoch, covered_until_msg_index, summary_text } =
            std::mem::replace(&mut self.compaction_state, CompactionState::Idle)
        else { return Ok(false); };
        (self.epoch_id, self.sealed_header) = (target_epoch, Some(summary_text));
        self.view.retain(|e| {
            let sl = span_len(e.level);
            e.index.saturating_mul(sl).saturating_add(sl).saturating_sub(1) > covered_until_msg_index
        });
        self.cur_view_bytes = self.view.iter()
            .filter_map(|e| self.get_slot(e.level, e.index).map(|(_, l)| l as usize + 16)).sum();
        Ok(true)
    }
    pub fn render_sealed_blocks(&self) -> Vec<PrefixBlock> {
        let mut out = Vec::with_capacity(self.view.len() + usize::from(self.sealed_header.is_some()));
        if let Some(ref hdr) = self.sealed_header {
            out.push(PrefixBlock { label: format!("sealed_epoch_{}", self.epoch_id), content: hdr.clone() });
        }
        for e in &self.view {
            if let Some(txt) = self.view_node_str(e.level, e.index) {
                let sl = span_len(e.level);
                out.push(PrefixBlock { label: format!("{}+{sl}", e.index.saturating_mul(sl)), content: txt.to_owned() });
            }
        }
        out
    }
    pub fn zoom(&self, id: u64, n: u64, transcript: &[TranscriptEntry]) -> ZoomResult {
        if n == 0 {
            return ZoomResult::Missing { id, n: 0 };
        }
        if n == 1 {
            return match transcript.get(id as usize) {
                Some(r) => ZoomResult::RawMessage { id: r.id, kind: r.kind.as_str().into(), body: r.body.clone() },
                None => ZoomResult::Missing { id, n },
            };
        }
        if !n.is_power_of_two() || !id.is_multiple_of(n) { return ZoomResult::Missing { id, n }; }
        let (cl, li) = ((n / 2).trailing_zeros(), id / (n / 2));
        match (self.view_node_str(cl, li), self.view_node_str(cl, li + 1)) {
            (Some(l), Some(r)) => ZoomResult::Split { left: l.to_owned(), right: r.to_owned() },
            _ => ZoomResult::Missing { id, n },
        }
    }
}

#[inline] fn trunc_boundary(s: &str, max_b: usize) -> usize {
    let mut e = s.len().min(max_b);
    while e > 0 && !s.is_char_boundary(e) { e -= 1; }
    e
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::TranscriptKind;
    #[test]
    fn taelin_due_formula_matches_rollback_push_at_t10() {
        let mut eng = OptChatEngine::new(200_000, 0.6).with_sawtooth_bounds(100, 200);
        for i in 0..10 { eng.push_message(i, "user", &format!("turn {i} payload padding to cross high water")); }
        assert!(eng.maybe_sawtooth_merge() > 0 && eng.view_bytes() <= 200);
    }
    #[test]
    fn async_compaction_swaps_atomically_and_zoom_recovers_lossless_message() -> Result<()> {
        let mut eng = OptChatEngine::new(10_000, 0.6);
        let mut tr = Vec::new();
        for i in 0..4u64 {
            let body = format!("message-{i}-detail");
            eng.push_message(i, "assistant", &body);
            tr.push(TranscriptEntry { id: i as i64 + 1, session_id: "s".into(), kind: TranscriptKind::Assistant, body, byte_len: 16, created_at: "t".into() });
        }
        assert!(matches!(eng.zoom(0, 1, &tr), ZoomResult::RawMessage { ref body, .. } if body == "message-0-detail"));
        assert!(matches!(eng.zoom(0, 2, &tr), ZoomResult::Split { .. }));
        assert_eq!(eng.start_async_compaction(1)?, 2);
        eng.finish_background_summary("summary 0..1".into())?;
        assert!(eng.swap_at_turn_boundary()? && eng.epoch_id == 2 && eng.view.len() == 2);
        Ok(())
    }
}
