use serde::{Deserialize, Serialize};

use crate::error::{EviternError, Result};
use crate::orchestrator::SubagentRequest;

/// Single lean, immutable built-in `[system]` runtime contract prompt authored at ~80% ASD-STE100.
/// Strictly descriptive of Evitern's runtime contract (`<= 300` words), zero hardcoded models or
/// providers, and does NOT force STE formatting onto default user-facing replies.
pub const BUILTIN_SYSTEM_PROMPT: &str = "\
You are a coding agent inside Evitern. Evitern runs one loop: it sends this conversation, executes your tool calls, and appends the results. You choose your own strategy and pacing.

Execution:
- Use `codemode` to run JavaScript over `tools.*`.
- Call `tools.search_tools` to inspect available tool signatures.
- Each `tools.*` call returns `{ ok: true, data }` or `{ ok: false, error }`. It does not throw.
- If a tool call fails, read `result.error` and recover inside your script.
- Set `timeout_s` on `tools.run_cmd` to match the command duration. Do not poll slow commands with short timeouts.

Memory and Context:
- Evitern stores full transcripts in SQLite WAL.
- Call `tools.zoom({ id, n })` to read archived details.
- Call `tools.compact_now({ note })` after a finished subtask to shrink active context.
- Active constraints live in `working_ledger`. Obey every active constraint until closed.
- After each turn, Evitern appends one status line (`[evitern] turn | wall_rem | ctx | kv | cost`).

Delegation and Verification:
- If you must inspect 5 or more files, call `tools.spawn_subagents({ read_only: true })` to map them in parallel.
- Do not use write subagents for coupled edits.
- When you reply without a tool call, the host runs compilation and tests first, then runs an independent diff review.
- If verification rejects your patch, fix every reported failure.
- When verification passes, state the changed files, test results, and open risks.";

/// Always-on one-line 80% ASD-STE100 rule appended strictly to internal machine-to-machine
/// templates (subagent workers, Stage-B reviewer, and `working_ledger` schema guidance).
pub const INTERNAL_STE80_HANDOFF_RULE: &str = "Write findings at ~80% ASD-STE100: short sentences (<= 20 words), active voice, one meaning per term, exact file paths, zero filler.";

/// Trailing user-message notice emitted when `/ste` is enabled mid-session (zero prefix mutation).
pub const USER_STE80_STYLE_NOTICE: &str = "[evitern-style] Write user-facing replies at ~80% ASD-STE100: short sentences, active voice, one idea per sentence, one term per concept, keep explicit caveats and technical terms.";

/// Trailing user-message notice emitted when `/ste` is turned off mid-session (zero prefix mutation).
pub const USER_DEFAULT_STYLE_NOTICE: &str =
    "[evitern-style] Output style set to default natural prose for user-facing replies.";

/// Opt-in user-facing reply formatting mode (`evitern.toml`: `output_style = "default" | "ste80"`).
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
        matches!(self, Self::Ste80)
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" | "off" => Ok(Self::Default),
            "ste80" | "on" => Ok(Self::Ste80),
            other => Err(EviternError::Config(format!(
                "invalid output_style '{other}'; expected default|ste80"
            ))),
        }
    }
}

/// Explicit KV-cache-safe state machine for opt-in `/ste` user-facing output style.
///
/// `frozen_style` is baked into `[system]` strictly at epoch start or compaction/reset.
/// Mid-window toggles update `active_style` and emit trailing user-message notices so
/// `[tools][system][frozen_memory_view]` bytes remain 100% byte-identical inside an epoch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputStyleEpochState {
    epoch_id: u64,
    frozen_style: OutputStyle,
    active_style: OutputStyle,
    pending_notices: Vec<String>,
}

impl OutputStyleEpochState {
    pub fn new(epoch_id: u64, initial_style: OutputStyle) -> Self {
        Self {
            epoch_id,
            frozen_style: initial_style,
            active_style: initial_style,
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

    /// Renders the epoch-frozen `[system]` prompt. Never changes on mid-window `/ste` toggles.
    pub fn frozen_system_prompt(&self) -> String {
        match self.frozen_style {
            OutputStyle::Default => BUILTIN_SYSTEM_PROMPT.to_owned(),
            OutputStyle::Ste80 => format!("{BUILTIN_SYSTEM_PROMPT}\n\n{USER_STE80_STYLE_NOTICE}"),
        }
    }

    /// Sets user-facing output style mid-window without mutating `[system]` bytes.
    /// Returns the emitted trailing user-message notice when the active style changed.
    pub fn set_mid_window(&mut self, next: OutputStyle) -> Option<String> {
        if self.active_style == next {
            return None;
        }
        self.active_style = next;
        let notice = match next {
            OutputStyle::Ste80 => USER_STE80_STYLE_NOTICE.to_owned(),
            OutputStyle::Default => USER_DEFAULT_STYLE_NOTICE.to_owned(),
        };
        self.pending_notices.push(notice.clone());
        Some(notice)
    }

    /// Toggles `Default <-> Ste80` mid-window and queues its trailing user-message notice.
    pub fn toggle_mid_window(&mut self) -> (OutputStyle, String) {
        let next = match self.active_style {
            OutputStyle::Default => OutputStyle::Ste80,
            OutputStyle::Ste80 => OutputStyle::Default,
        };
        self.active_style = next;
        let notice = match next {
            OutputStyle::Ste80 => USER_STE80_STYLE_NOTICE.to_owned(),
            OutputStyle::Default => USER_DEFAULT_STYLE_NOTICE.to_owned(),
        };
        self.pending_notices.push(notice.clone());
        (next, notice)
    }

    /// Drains queued mid-window style notices to append strictly as trailing user-message blocks.
    pub fn drain_trailing_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_notices)
    }

    /// Folds `active_style` into `frozen_style` strictly at an epoch boundary (compaction/reset).
    pub fn advance_epoch(&mut self, next_epoch: u64) -> Result<()> {
        if next_epoch <= self.epoch_id {
            return Err(EviternError::InvalidTransition {
                machine: "OutputStyleEpochState",
                from: format!("epoch {}", self.epoch_id),
                to: format!("epoch {next_epoch}"),
            });
        }
        self.epoch_id = next_epoch;
        self.frozen_style = self.active_style;
        self.pending_notices.clear();
        Ok(())
    }
}

/// Builds the internal prompt for `tools.spawn_subagents` workers (both `read_only` and `write`).
pub fn build_subagent_worker_prompt(req: &SubagentRequest) -> String {
    let access = if req.read_only {
        "Read-only worker. Do not modify files.".to_owned()
    } else {
        format!(
            "Scoped write worker. Edit only paths inside: {}.",
            req.write_paths.join(", ")
        )
    };
    format!(
        "Worker `{}`.\nMode: {access}\nGoal: {}\nDone when: {}\n{INTERNAL_STE80_HANDOFF_RULE}",
        req.worker_id, req.goal, req.done_when
    )
}

/// Builds the internal system prompt for the clean-context Stage-B independent diff reviewer.
pub fn build_stage_b_reviewer_system_prompt() -> String {
    format!(
        "You are an independent Stage-B code reviewer. Review only the stored git diff, working_ledger, and Stage-A test output. Approve only when the diff solves the problem with zero regressions.\n{INTERNAL_STE80_HANDOFF_RULE}"
    )
}

/// Internal schema guidance for append-only `working_ledger` constraint updates.
pub fn working_ledger_update_guidance() -> String {
    format!(
        "Record each active constraint, decision, or open failure in `working_ledger` (<= 500 total tokens; supersede rather than delete).\n{INTERNAL_STE80_HANDOFF_RULE}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kv_cache::{PrefixBlock, PromptEnvelope, StickyKeyPool};

    #[test]
    fn builtin_system_prompt_is_lean_and_model_agnostic() {
        let word_count = BUILTIN_SYSTEM_PROMPT.split_whitespace().count();
        assert!(
            word_count <= 300,
            "builtin system prompt has {word_count} words (> 300)"
        );
        let est_tokens = BUILTIN_SYSTEM_PROMPT.len().div_ceil(4);
        assert!(
            est_tokens <= 450,
            "builtin system prompt has {est_tokens} est tokens (> 450)"
        );

        let lower = BUILTIN_SYSTEM_PROMPT.to_ascii_lowercase();
        for forbidden in [
            "openai",
            "anthropic",
            "claude",
            "gpt-",
            "gemini",
            "deepseek",
            "minimax",
            "subq",
            "savant",
            "opencode",
            "llama",
            "qwen",
            "mistral",
            "sonnet",
            "opus",
            "haiku",
        ] {
            assert!(
                !lower.contains(forbidden),
                "builtin system prompt leaked provider/model token '{forbidden}'"
            );
        }

        // Exact live codebase symbols (no synonym drift)
        for sym in [
            "codemode",
            "tools.search_tools",
            "tools.run_cmd",
            "tools.zoom({ id, n })",
            "tools.compact_now({ note })",
            "tools.spawn_subagents({ read_only: true })",
            "working_ledger",
        ] {
            assert!(
                BUILTIN_SYSTEM_PROMPT.contains(sym),
                "builtin system prompt missing live symbol '{sym}'"
            );
        }
    }

    #[test]
    fn default_user_prompt_omits_ste_while_internal_templates_enforce_it() {
        assert!(!BUILTIN_SYSTEM_PROMPT.contains("ASD-STE100"));
        assert!(!BUILTIN_SYSTEM_PROMPT.contains(INTERNAL_STE80_HANDOFF_RULE));

        let ro_req = SubagentRequest {
            worker_id: "w-ro".to_owned(),
            goal: "Map parser call sites".to_owned(),
            done_when: "List file paths and line numbers".to_owned(),
            read_only: true,
            write_paths: Vec::new(),
        };
        let wr_req = SubagentRequest {
            worker_id: "w-wr".to_owned(),
            goal: "Fix path normalization".to_owned(),
            done_when: "Tests pass".to_owned(),
            read_only: false,
            write_paths: vec!["crates/evitern-core/src/ledger.rs".to_owned()],
        };
        assert!(build_subagent_worker_prompt(&ro_req).contains(INTERNAL_STE80_HANDOFF_RULE));
        assert!(build_subagent_worker_prompt(&wr_req).contains(INTERNAL_STE80_HANDOFF_RULE));
        assert!(build_stage_b_reviewer_system_prompt().contains(INTERNAL_STE80_HANDOFF_RULE));
        assert!(working_ledger_update_guidance().contains(INTERNAL_STE80_HANDOFF_RULE));
    }

    #[test]
    fn toggling_ste_mid_session_preserves_wire_prefix_bytes_100_percent() -> Result<()> {
        let mut style_state = OutputStyleEpochState::new(1, OutputStyle::Default);
        let env0 = PromptEnvelope {
            session_id: "ste-prefix-test".to_owned(),
            epoch_id: 1,
            tools_json: "[]".to_owned(),
            system_prompt: style_state.frozen_system_prompt(),
            frozen_memory_view: "<memory>stable</memory>".to_owned(),
            sealed_optchat_blocks: vec![PrefixBlock {
                label: "b0".to_owned(),
                content: "0+1|user: inspect crate".to_owned(),
            }],
            raw_followup: vec![],
        };
        let prefix_bytes_0 = env0.canonical_prefix_bytes();
        let prefix_hash_0 = env0.prefix_sha256();
        let epoch_hash_0 = env0.epoch_header_sha256();
        let pool = StickyKeyPool::new("ste-prefix-test".to_owned(), 1, epoch_hash_0.clone(), 2)?;
        let cache_key_0 = pool.prompt_cache_key().to_owned();

        // Toggle /ste ON mid-window -> emits trailing notice, MUST NOT mutate [system] bytes.
        let (mode_on, notice_on) = style_state.toggle_mid_window();
        assert_eq!(mode_on, OutputStyle::Ste80);
        assert_eq!(notice_on, USER_STE80_STYLE_NOTICE);

        let notices = style_state.drain_trailing_notices();
        assert_eq!(notices, vec![USER_STE80_STYLE_NOTICE.to_owned()]);

        let env1 = PromptEnvelope {
            system_prompt: style_state.frozen_system_prompt(),
            raw_followup: notices
                .into_iter()
                .map(|content| PrefixBlock {
                    label: "style_notice".to_owned(),
                    content,
                })
                .collect(),
            ..env0.clone()
        };
        assert_eq!(env1.canonical_prefix_bytes(), prefix_bytes_0);
        assert_eq!(env1.prefix_sha256(), prefix_hash_0);
        assert_eq!(env1.epoch_header_sha256(), epoch_hash_0);
        assert!(env1.canonical_full_bytes().starts_with(&prefix_bytes_0));
        assert_eq!(pool.prompt_cache_key(), cache_key_0);

        // Toggle /ste OFF mid-window -> still byte-identical prefix prior to trailing notice.
        let (mode_off, notice_off) = style_state.toggle_mid_window();
        assert_eq!(mode_off, OutputStyle::Default);
        assert_eq!(notice_off, USER_DEFAULT_STYLE_NOTICE);
        let env2 = PromptEnvelope {
            system_prompt: style_state.frozen_system_prompt(),
            raw_followup: style_state
                .drain_trailing_notices()
                .into_iter()
                .map(|content| PrefixBlock {
                    label: "style_notice".to_owned(),
                    content,
                })
                .collect(),
            ..env0
        };
        assert_eq!(env2.canonical_prefix_bytes(), prefix_bytes_0);
        assert_eq!(env2.prefix_sha256(), prefix_hash_0);

        // Turn ON and advance epoch (compaction/reset): NOW folds into [system].
        let _ = style_state.set_mid_window(OutputStyle::Ste80);
        style_state.advance_epoch(2)?;
        assert_eq!(style_state.frozen_style(), OutputStyle::Ste80);
        assert!(
            style_state
                .frozen_system_prompt()
                .contains(USER_STE80_STYLE_NOTICE)
        );
        assert!(style_state.drain_trailing_notices().is_empty());
        Ok(())
    }
}
