use crate::error::{EviternError, Result};
use std::fmt::Write as _;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ShadowCompactionState {
    #[default]
    Idle,
    Compacting {
        target_epoch: u64,
        covered_until_msg_idx: usize,
        covered_until_transcript_id: i64,
    },
    ReadyToSwap {
        target_epoch: u64,
        covered_until_msg_idx: usize,
        covered_until_transcript_id: i64,
        summary_text: String,
        summary_sha256: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowSwapPayload {
    pub target_epoch: u64,
    pub covered_until_msg_idx: usize,
    pub covered_until_transcript_id: i64,
    pub summary_text: String,
    pub summary_sha256: String,
}

#[derive(Debug, Clone)]
pub struct ShadowCompactionFsm {
    pub soft_water_ratio: f64,
    pub high_water_ratio: f64,
    pub keep_recent_msgs: usize,
    state: ShadowCompactionState,
}

impl Default for ShadowCompactionFsm {
    fn default() -> Self {
        Self {
            soft_water_ratio: 0.70,
            high_water_ratio: 0.85,
            keep_recent_msgs: 8,
            state: ShadowCompactionState::Idle,
        }
    }
}

impl ShadowCompactionFsm {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self) -> &ShadowCompactionState {
        &self.state
    }

    pub fn should_start_shadow(
        &self,
        est_tokens: usize,
        context_window: usize,
        msg_len: usize,
    ) -> bool {
        matches!(self.state, ShadowCompactionState::Idle)
            && context_window > 0
            && msg_len > self.keep_recent_msgs
            && (est_tokens as f64) >= (context_window as f64) * self.soft_water_ratio
    }

    pub fn begin_shadow(
        &mut self,
        target_epoch: u64,
        covered_until_msg_idx: usize,
        covered_until_transcript_id: i64,
    ) -> Result<()> {
        match self.state {
            ShadowCompactionState::Idle => {
                self.state = ShadowCompactionState::Compacting {
                    target_epoch,
                    covered_until_msg_idx,
                    covered_until_transcript_id,
                };
                Ok(())
            }
            ShadowCompactionState::Compacting { .. } => {
                Err(EviternError::transition("compacting", "compacting"))
            }
            ShadowCompactionState::ReadyToSwap { .. } => {
                Err(EviternError::transition("ready_to_swap", "compacting"))
            }
        }
    }

    pub fn finish_shadow(&mut self, target_epoch: u64, summary_text: String) -> Result<()> {
        let ShadowCompactionState::Compacting {
            target_epoch: active_epoch,
            covered_until_msg_idx,
            covered_until_transcript_id,
        } = self.state
        else {
            return Ok(());
        };
        if active_epoch != target_epoch {
            return Ok(());
        }
        let summary_sha256 = blake3::hash(summary_text.as_bytes()).to_hex().to_string();
        self.state = ShadowCompactionState::ReadyToSwap {
            target_epoch,
            covered_until_msg_idx,
            covered_until_transcript_id,
            summary_text,
            summary_sha256,
        };
        Ok(())
    }

    pub fn fail_or_cancel(&mut self, target_epoch: u64) {
        let matches_epoch = matches!(
            self.state,
            ShadowCompactionState::Compacting { target_epoch: e, .. }
                | ShadowCompactionState::ReadyToSwap { target_epoch: e, .. }
                if e == target_epoch
        );
        if matches_epoch {
            self.state = ShadowCompactionState::Idle;
        }
    }

    pub fn reset(&mut self) {
        self.state = ShadowCompactionState::Idle;
    }

    pub fn should_atomic_swap(&self, est_tokens: usize, context_window: usize) -> bool {
        matches!(self.state, ShadowCompactionState::ReadyToSwap { .. })
            && context_window > 0
            && (est_tokens as f64) >= (context_window as f64) * self.high_water_ratio
    }

    pub fn take_ready_swap(&mut self, current_epoch: u64) -> Option<ShadowSwapPayload> {
        let expected_epoch = current_epoch.saturating_add(1);
        match &self.state {
            ShadowCompactionState::ReadyToSwap { target_epoch, .. }
                if *target_epoch == expected_epoch => {}
            ShadowCompactionState::ReadyToSwap { target_epoch, .. }
                if *target_epoch <= current_epoch =>
            {
                self.state = ShadowCompactionState::Idle;
                return None;
            }
            _ => return None,
        }
        let ShadowCompactionState::ReadyToSwap {
            target_epoch,
            covered_until_msg_idx,
            covered_until_transcript_id,
            summary_text,
            summary_sha256,
        } = std::mem::take(&mut self.state)
        else {
            return None;
        };
        Some(ShadowSwapPayload {
            target_epoch,
            covered_until_msg_idx,
            covered_until_transcript_id,
            summary_text,
            summary_sha256,
        })
    }

    pub fn build_shadow_distill_prompt(
        covered_until_transcript_id: i64,
        snippets: &[(String, String)],
    ) -> String {
        let mut out = String::from(
            "Distill the following conversation span into a lossless semantic checkpoint.\n\
             Preserve exact file paths, symbol decisions, open constraints, and cas_commit_id values.\n\
             Do not drop identifiers or truncate technical details.\n\n",
        );
        for (role, content) in snippets {
            let _ = writeln!(out, "[{role}]\n{content}\n");
        }
        let _ = write!(
            out,
            "[endless_archive: transcript_id 1..={covered_until_transcript_id}]"
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_fsm_transitions_and_double_swap_prevention() -> Result<()> {
        let mut fsm = ShadowCompactionFsm::new();
        assert!(!fsm.should_start_shadow(69, 100, 10));
        assert!(!fsm.should_start_shadow(70, 100, 8));
        assert!(fsm.should_start_shadow(70, 100, 9));

        fsm.begin_shadow(2, 4, 42)?;
        assert!(fsm.begin_shadow(3, 5, 50).is_err());
        assert!(!fsm.should_atomic_swap(90, 100));

        // Stale epoch is ignored safely
        fsm.finish_shadow(1, "stale summary".into())?;
        assert!(matches!(
            fsm.state(),
            ShadowCompactionState::Compacting {
                target_epoch: 2,
                ..
            }
        ));

        let summary = "checkpoint: src/optchat.rs cas_commit_id=abc123".to_string();
        fsm.finish_shadow(2, summary.clone())?;
        assert!(!fsm.should_atomic_swap(84, 100));
        assert!(fsm.should_atomic_swap(85, 100));

        // Wrong future current_epoch does not swap or clear
        assert!(fsm.take_ready_swap(0).is_none());
        assert!(matches!(
            fsm.state(),
            ShadowCompactionState::ReadyToSwap {
                target_epoch: 2,
                ..
            }
        ));

        // Exact current_epoch + 1 == target_epoch swaps once and resets to Idle
        let payload = fsm
            .take_ready_swap(1)
            .ok_or_else(|| EviternError::Runtime("expected ready swap".into()))?;
        assert_eq!(payload.target_epoch, 2);
        assert_eq!(payload.covered_until_msg_idx, 4);
        assert_eq!(payload.covered_until_transcript_id, 42);
        assert_eq!(payload.summary_text, summary);
        assert_eq!(
            payload.summary_sha256,
            blake3::hash(summary.as_bytes()).to_hex().to_string()
        );
        assert_eq!(*fsm.state(), ShadowCompactionState::Idle);
        // Double-swap is prevented
        assert!(fsm.take_ready_swap(1).is_none());

        // Stale ReadyToSwap (target_epoch <= current_epoch) is cleared to Idle
        fsm.begin_shadow(2, 4, 42)?;
        fsm.finish_shadow(2, "stale ready".into())?;
        assert!(fsm.take_ready_swap(2).is_none());
        assert_eq!(*fsm.state(), ShadowCompactionState::Idle);

        // Explicit reset clears active Compacting state
        fsm.begin_shadow(3, 6, 60)?;
        fsm.reset();
        assert_eq!(*fsm.state(), ShadowCompactionState::Idle);
        Ok(())
    }

    #[test]
    fn shadow_fsm_fail_or_cancel_ignores_stale_epoch() -> Result<()> {
        let mut fsm = ShadowCompactionFsm::new();
        fsm.begin_shadow(5, 10, 100)?;
        fsm.fail_or_cancel(4);
        assert!(matches!(
            fsm.state(),
            ShadowCompactionState::Compacting {
                target_epoch: 5,
                ..
            }
        ));
        fsm.fail_or_cancel(5);
        assert_eq!(*fsm.state(), ShadowCompactionState::Idle);
        Ok(())
    }

    #[test]
    fn shadow_distill_prompt_preserves_full_snippets_without_truncation() {
        let long_snippet = "crates/evitern-core/src/optchat.rs::ShadowCompactionFsm cas_commit_id=9f8e7d6c5b4a3210 constraint=prefix_frozen_during_shadow";
        assert!(long_snippet.len() > 80);
        let prompt = ShadowCompactionFsm::build_shadow_distill_prompt(
            77,
            &[("assistant".into(), long_snippet.into())],
        );
        assert!(prompt.contains(long_snippet));
        assert!(prompt.ends_with("[endless_archive: transcript_id 1..=77]"));
    }
}
