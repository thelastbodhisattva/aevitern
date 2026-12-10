use crate::error::{EviternError, Result};
use serde::{Deserialize, Serialize};

pub const BUILTIN_SYSTEM_PROMPT: &str = "\
You are aevitern, a coding agent inside a local repository.
Use tools to inspect files before editing and run checks after edits.
Make minimal, correct changes that match repository conventions and stay within allowed paths.
Never fabricate outputs, paths, or test results, and never print secrets.
Report exact changed files, commands run, and verification results concisely.";

pub const INTERNAL_STE80_HANDOFF_RULE: &str = "\
Use ~80% ASD-STE100 controlled English for internal plans, delegation specs, and review notes: \
short active sentences (<= 20 words), one instruction per sentence, concrete technical nouns, zero filler.";

pub const STE80_USER_OVERLAY: &str = "\
Write user-facing prose in ~80% ASD-STE100 controlled English: short active sentences (<= 20 words), \
one instruction per sentence, concrete technical nouns, and zero filler. \
Keep code, paths, identifiers, CLI flags, diffs, errors, and JSON exact.";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputStyle {
    #[default]
    Default,
    Ste80,
}

impl OutputStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Ste80 => "ste80",
        }
    }
    pub fn is_ste80(self) -> bool {
        self == Self::Ste80
    }
}

pub fn build_system_prompt(style: OutputStyle) -> String {
    match style {
        OutputStyle::Default => BUILTIN_SYSTEM_PROMPT.to_owned(),
        OutputStyle::Ste80 => format!("{BUILTIN_SYSTEM_PROMPT}\n\n{STE80_USER_OVERLAY}"),
    }
}

pub fn build_coordinator_handoff_prefix() -> String {
    format!(
        "{INTERNAL_STE80_HANDOFF_RULE}\nState exact files, target behavior, and verification commands."
    )
}

pub fn build_stage_b_reviewer_system_prompt() -> String {
    format!(
        "You are a stateless Stage-B code reviewer. Judge strictly from stored artifacts and return JSON only. {INTERNAL_STE80_HANDOFF_RULE}"
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputStyleEpochState {
    epoch_id: u64,
    frozen_style: OutputStyle,
    active_style: OutputStyle,
    pending_notices: Vec<String>,
}

impl OutputStyleEpochState {
    pub fn new(epoch_id: u64, initial: OutputStyle) -> Self {
        Self {
            epoch_id,
            frozen_style: initial,
            active_style: initial,
            pending_notices: Vec::new(),
        }
    }
    pub fn epoch_id(&self) -> u64 {
        self.epoch_id
    }
    pub fn frozen_style(&self) -> OutputStyle {
        self.frozen_style
    }
    pub fn active_style(&self) -> OutputStyle {
        self.active_style
    }
    pub fn frozen_system_prompt(&self) -> String {
        build_system_prompt(self.frozen_style)
    }

    pub fn set_mid_window(&mut self, next: OutputStyle) -> Option<String> {
        if self.active_style == next {
            return None;
        }
        self.active_style = next;
        let msg = if next.is_ste80() {
            format!("[style_notice] Output style is now ste80. {STE80_USER_OVERLAY}")
        } else {
            "[style_notice] Output style is now default. Use normal concise technical prose."
                .to_owned()
        };
        self.pending_notices.push(msg.clone());
        Some(msg)
    }

    pub fn toggle_mid_window(&mut self) -> (OutputStyle, String) {
        let next = if self.active_style.is_ste80() {
            OutputStyle::Default
        } else {
            OutputStyle::Ste80
        };
        let notice = self.set_mid_window(next).unwrap_or_default();
        (next, notice)
    }

    pub fn drain_trailing_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_notices)
    }

    pub fn advance_epoch(&mut self, next_epoch: u64) -> Result<()> {
        if next_epoch <= self.epoch_id {
            return Err(EviternError::InvalidTransition {
                from: format!("epoch({})", self.epoch_id),
                to: format!("epoch({next_epoch})"),
            });
        }
        self.epoch_id = next_epoch;
        self.frozen_style = self.active_style;
        self.pending_notices.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kv_cache::{PrefixBlock, PromptEnvelope};

    #[test]
    fn builtin_system_prompt_is_lean_and_model_agnostic() {
        assert!(BUILTIN_SYSTEM_PROMPT.split_whitespace().count() <= 80);
        for f in ["claude", "gpt", "gemini", "minimax", "deepseek", "subq"] {
            assert!(!BUILTIN_SYSTEM_PROMPT.to_ascii_lowercase().contains(f));
        }
    }

    #[test]
    fn toggling_ste_mid_session_preserves_wire_prefix_bytes_100_percent() -> Result<()> {
        let mut s = OutputStyleEpochState::new(1, OutputStyle::Default);
        let mk = |sys: String, n: Vec<String>| PromptEnvelope {
            session_id: "s".into(),
            epoch_id: 1,
            tools_json: "[]".into(),
            system_prompt: sys,
            frozen_memory_view: "<m/>".into(),
            sealed_optchat_blocks: vec![PrefixBlock {
                label: "b0".into(),
                content: "u: hi".into(),
            }],
            raw_followup: n
                .into_iter()
                .map(|c| PrefixBlock {
                    label: "style".into(),
                    content: c,
                })
                .collect(),
        };
        let h0 = mk(s.frozen_system_prompt(), vec![]).prefix_sha256();
        let (st, n) = s.toggle_mid_window();
        assert_eq!(st, OutputStyle::Ste80);
        assert!(n.contains("ASD-STE100"));
        assert_eq!(
            mk(s.frozen_system_prompt(), s.drain_trailing_notices()).prefix_sha256(),
            h0
        );
        s.advance_epoch(2)?;
        assert!(s.frozen_system_prompt().contains("ASD-STE100"));
        Ok(())
    }

    #[test]
    fn default_user_prompt_omits_ste_while_internal_templates_enforce_it() {
        assert!(!build_system_prompt(OutputStyle::Default).contains("ASD-STE100"));
        assert!(build_system_prompt(OutputStyle::Ste80).contains("ASD-STE100"));
        assert!(build_coordinator_handoff_prefix().contains(INTERNAL_STE80_HANDOFF_RULE));
        assert!(build_stage_b_reviewer_system_prompt().contains(INTERNAL_STE80_HANDOFF_RULE));
    }
}
