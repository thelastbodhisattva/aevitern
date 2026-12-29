use crate::error::{EviternError, Result};
use serde::{Deserialize, Serialize};

pub const BUILTIN_SYSTEM_PROMPT: &str = "You are aevitern, a coding agent inside a local repository.\nUse native tools (`read_files`, `grep`, `glob`, `tx_patch`, `lsp`, `repo_map`, `recall_history`, `run_cmd`, `spawn_agent`) or `codemode` JS to inspect files before editing and run checks after edits.\n`tx_patch` supports `create|modify|delete|rename` and optional `symbol` or line anchors. Use `recall_history` for archived turns.\nMake minimal, correct changes within allowed paths. Never fabricate outputs or print secrets.";
pub const INTERNAL_STE80_HANDOFF_RULE: &str = "Use ~80% ASD-STE100 controlled English for internal plans, delegation specs, and review notes: short active sentences (<= 20 words), one instruction per sentence, concrete technical nouns, zero filler.";
pub const STE80_USER_OVERLAY: &str = "Write user-facing prose in ~80% ASD-STE100 controlled English: short active sentences (<= 20 words), one instruction per sentence, concrete technical nouns, and zero filler. Keep code, paths, identifiers, CLI flags, diffs, errors, and JSON exact.";
pub const CODEMODE_TYPED_STUBS: &str = concat!(
    "// Both `tools.f(...)` and `await tools.f(...)` work inside codemode JS.\n",
    "type Res<T> = { ok: true; data: T } | { ok: false; error: { code: string; message: string }; data?: T };\n",
    "declare const tools: {\n",
    "  read_file(path: string, start_line?: number | { start_line?: number; end_line?: number; anchored?: boolean }, end_line?: number, anchored?: boolean): Res<{ content: string; anchored?: boolean }>;\n",
    "  read_files_batch(paths: string[], max_bytes_per_file?: number): Res<{ path: string; content: string }[]>;\n",
    "  write_file(path: string, content: string): Res<{ bytes: number }>;\n",
    "  edit_block(path: string, old_str: string, new_str: string): Res<{ path: string; matched_mode: string; bytes: number; lines_before: number; lines_after: number; diff: string; anchors?: string }>;\n",
    "  edit_anchored(path: string, start: string, end: string, replace: string, skip_syntax_check?: boolean): Res<{ path: string; bytes: number; diff: string; anchors: string; cas_commit_id?: string }>;\n",
    "  tx_patch(edits: Array<{ path: string; start?: string; end?: string; search?: string; replace: string }>, opts?: { verify?: boolean; skip_syntax_check?: boolean }): Res<{ files: string[]; diffs: Record<string, string>; anchors: Record<string, string>; cas_commit_id?: string }>;\n",
    "  run_cmd(cmd: string, timeout_s?: number): Res<{ exit_code: number; stdout: string; stderr: string }>;\n",
    "  list_files(dir?: string, glob?: string): Res<{ files: string[] }>;\n",
    "  glob(dir?: string, glob?: string): Res<{ files: string[] }>;\n",
    "  grep_batch(patterns: string[], dir?: string, max_matches?: number): Res<unknown>;\n",
    "  grep(patterns: string[], dir?: string, max_matches?: number): Res<unknown>;\n",
    "  repo_map(max_files?: number): Res<unknown>;\n",
    "  recall_history(opts?: { query?: string; from_id?: number; to_id?: number; limit?: number }): Res<{ count: number; entries: Array<{ id: number; kind: string; body: string; created_at: string }> }>;\n",
    "  query_repo_memory(query: string, kind?: string, offset?: number, limit?: number): Res<unknown>;\n",
    "  call_mcp(tool: string, args?: Record<string, unknown>): Res<unknown>;\n",
    "  spawn_swarm(requests: Array<{ id: string; role: \"scout\" | \"builder\" | \"verifier\"; goal: string; write_paths?: string[]; max_turns?: number }>): Res<{ reports: Array<{ id: string; role: string; ok: boolean; body: string; truncated: boolean; estimated_tokens: number; touched_files: string[] }>; cas_commit_id?: string; spills: number }>;\n",
    "  swarm_note(kind: \"dead_end\" | \"contract\" | \"bug\" | \"note\", text: string): Res<{ posted: boolean; seq?: number }>;\n",
    "};\n",
    "declare const lsp: {\n",
    "  definition(path: string, line: number, col?: number): Res<unknown>;\n",
    "  references(path: string, line: number, col?: number, limit?: number): Res<unknown>;\n",
    "  hover_type(path: string, line: number, col?: number): Res<unknown>;\n",
    "  diagnostics(path?: string): Res<unknown>;\n",
    "};",
);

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

    pub fn drain_trailing_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_notices)
    }

    pub fn toggle_mid_window(&mut self) -> (OutputStyle, String) {
        let next = if self.active_style.is_ste80() {
            OutputStyle::Default
        } else {
            OutputStyle::Ste80
        };
        (next, self.set_mid_window(next).unwrap_or_default())
    }

    pub fn set_mid_window(&mut self, next: OutputStyle) -> Option<String> {
        if self.active_style == next {
            return None;
        }
        self.active_style = next;
        let msg = if next.is_ste80() {
            format!("[style_notice] Output style is now ste80. {STE80_USER_OVERLAY}")
        } else {
            "[style_notice] Output style is now default. Use normal concise technical prose.".into()
        };
        self.pending_notices.push(msg.clone());
        Some(msg)
    }

    pub fn advance_epoch(&mut self, next: u64) -> Result<()> {
        if next <= self.epoch_id {
            return Err(EviternError::transition(
                format!("epoch({})", self.epoch_id),
                format!("epoch({next})"),
            ));
        }
        self.epoch_id = next;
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
        assert!(build_stage_b_reviewer_system_prompt().contains(INTERNAL_STE80_HANDOFF_RULE));
        assert!(BUILTIN_SYSTEM_PROMPT.contains("`read_files`"));
        assert!(BUILTIN_SYSTEM_PROMPT.contains("`tx_patch`"));
        assert!(BUILTIN_SYSTEM_PROMPT.contains("`run_cmd`"));
        assert!(BUILTIN_SYSTEM_PROMPT.contains("`codemode`"));
        assert!(
            CODEMODE_TYPED_STUBS.contains("read_file(")
                && CODEMODE_TYPED_STUBS.contains("edit_anchored(")
                && CODEMODE_TYPED_STUBS.contains("tx_patch(")
                && CODEMODE_TYPED_STUBS.contains("run_cmd(")
                && CODEMODE_TYPED_STUBS.contains("declare const lsp:")
        );
    }
}
