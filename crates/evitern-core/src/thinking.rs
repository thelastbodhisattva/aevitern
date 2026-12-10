use serde::{Deserialize, Serialize};

use crate::config::{ReasoningEffort, RoleBinding};
use crate::error::{EviternError, Result};

/// Wire-plane opaque/encrypted reasoning block strictly scoped to `(provider, model)`.
/// Stripped automatically across model boundaries and NEVER included in OptChat `<chat>` views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningBlock {
    pub provider: String,
    pub model: String,
    pub plaintext: Option<String>,
    pub opaque_signature: Option<String>,
    pub redacted: bool,
}

impl ReasoningBlock {
    pub fn same_model(&self, provider: &str, model: &str) -> bool {
        self.provider == provider && self.model == model
    }
}

/// Filters reasoning blocks strictly for wire pass-through: keeps blocks matching `(provider, model)`,
/// strips all cross-model opaque/encrypted reasoning payloads.
pub fn filter_reasoning_for_wire(
    blocks: &[ReasoningBlock],
    target_provider: &str,
    target_model: &str,
) -> Vec<ReasoningBlock> {
    blocks
        .iter()
        .filter(|b| b.same_model(target_provider, target_model))
        .cloned()
        .collect()
}

/// Provider protocol guard parameters computed deterministically before wire serialization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderProtocolGuard {
    pub reasoning_effort: Option<ReasoningEffort>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub max_completion_tokens: usize,
    pub use_structured_step_fallback: bool,
}

impl ProviderProtocolGuard {
    pub fn build(
        role: &RoleBinding,
        requested_temp: Option<f64>,
        requested_top_p: Option<f64>,
        requested_max_tokens: usize,
        retry_bump: bool,
    ) -> Result<Self> {
        let model_cap = role.max_output_tokens.unwrap_or(16_384);
        let mut max_tokens = requested_max_tokens.min(model_cap);
        if retry_bump {
            // Cap completion auto-bump retries strictly at min(max_output_tokens, 16_384).
            max_tokens = max_tokens.saturating_mul(2).min(model_cap.min(16_384));
        }

        // Never omit explicit reasoning_effort when omission defaults to `max`.
        let effort = match role.effort {
            Some(e) => Some(e),
            None if role.omits_effort_defaults_max => Some(ReasoningEffort::Medium),
            None if role.always_on_adaptive_thinking => Some(ReasoningEffort::High),
            None => None,
        };

        // Never allow sampling params on models/gateways that forbid them.
        let (temperature, top_p) = if role.forbids_sampling_params {
            (None, None)
        } else {
            (requested_temp, requested_top_p)
        };

        // Structured step fallback only for non-reasoning models (never duplicate native reasoning).
        let use_structured_step_fallback = effort.is_none() && !role.always_on_adaptive_thinking;

        Ok(Self {
            reasoning_effort: effort,
            temperature,
            top_p,
            max_completion_tokens: max_tokens,
            use_structured_step_fallback,
        })
    }

    /// Guard check preventing accidental `thinking: disabled` or `reasoning_effort: none`
    /// on always-on adaptive-thinking models.
    pub fn validate_wire_payload(role: &RoleBinding, payload: &serde_json::Value) -> Result<()> {
        if role.forbids_sampling_params
            && (payload.get("temperature").is_some() || payload.get("top_p").is_some())
        {
            return Err(EviternError::ProtocolGuard(format!(
                "model '{}' forbids temperature/top_p on wire payload",
                role.model
            )));
        }
        if role.always_on_adaptive_thinking {
            if let Some(eff) = payload.get("reasoning_effort").and_then(|v| v.as_str())
                && eff.eq_ignore_ascii_case("none")
            {
                return Err(EviternError::ProtocolGuard(format!(
                    "model '{}' uses always-on adaptive thinking; reasoning_effort='none' is forbidden",
                    role.model
                )));
            }
            if let Some(thinking_type) = payload
                .get("thinking")
                .and_then(|v| v.get("type"))
                .and_then(|v| v.as_str())
                && thinking_type.eq_ignore_ascii_case("disabled")
            {
                return Err(EviternError::ProtocolGuard(format!(
                    "model '{}' uses always-on adaptive thinking; thinking.type='disabled' is forbidden",
                    role.model
                )));
            }
        }
        if role.omits_effort_defaults_max
            && payload.get("reasoning_effort").is_none()
            && payload.get("thinking").is_none()
        {
            return Err(EviternError::ProtocolGuard(format!(
                "model '{}' defaults to max effort when omitted; explicit reasoning_effort is required",
                role.model
            )));
        }
        Ok(())
    }
}

/// Display-plane `pi-thinking-steps` modes (strictly read-only, never mutates wire prefixes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingMode {
    Collapsed,
    Summary,
    Expanded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingRole {
    Inspect,
    Plan,
    Compare,
    Verify,
    Write,
    Search,
    Error,
    Default,
}

impl ThinkingRole {
    pub fn icon(self) -> &'static str {
        match self {
            Self::Inspect => "[inspect]",
            Self::Plan => "[plan]",
            Self::Compare => "[compare]",
            Self::Verify => "[verify]",
            Self::Write => "[write]",
            Self::Search => "[search]",
            Self::Error => "[error]",
            Self::Default => "[step]",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedThinkingStep {
    pub step_index: usize,
    pub role: ThinkingRole,
    pub summary: String,
    pub body: String,
    pub redacted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThinkingViewState {
    WaitingForThinking,
    NoThinkingSupplied,
    Steps(Vec<DerivedThinkingStep>),
}

/// Deterministic `pi-thinking-steps` parser: sanitizes ANSI/OSC/CSI/control bytes,
/// strips leading filler phrases, classifies into the 8 semantic roles, and surfaces
/// honest availability/redacted states.
pub fn parse_thinking_steps(blocks: &[ReasoningBlock], stream_finished: bool) -> ThinkingViewState {
    if blocks.is_empty() {
        return if stream_finished {
            ThinkingViewState::NoThinkingSupplied
        } else {
            ThinkingViewState::WaitingForThinking
        };
    }
    let mut steps = Vec::new();
    for block in blocks {
        if block.redacted {
            steps.push(DerivedThinkingStep {
                step_index: steps.len(),
                role: ThinkingRole::Default,
                summary: "Redacted reasoning block (provider hidden)".to_owned(),
                body: String::new(),
                redacted: true,
            });
            continue;
        }
        let Some(ref raw) = block.plaintext else {
            continue;
        };
        let clean = sanitize_thinking_text(raw);
        for chunk in split_steps(&clean) {
            let trimmed = chunk.trim();
            if trimmed.is_empty() {
                continue;
            }
            let summary = summarize_step(trimmed);
            let role = classify_role(&summary);
            steps.push(DerivedThinkingStep {
                step_index: steps.len(),
                role,
                summary,
                body: trimmed.to_owned(),
                redacted: false,
            });
        }
    }
    if steps.is_empty() {
        if stream_finished {
            ThinkingViewState::NoThinkingSupplied
        } else {
            ThinkingViewState::WaitingForThinking
        }
    } else {
        ThinkingViewState::Steps(steps)
    }
}

/// Strips ANSI CSI/OSC escape sequences and C0/C1 control bytes (`\x00-\x1F`, `\x7F-\x9F` except `\n`/`\t`).
pub fn sanitize_thinking_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if let Some(&next) = chars.peek() {
                if next == '[' {
                    let _ = chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                    continue;
                } else if next == ']' {
                    let _ = chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' || (ch == '\x1b' && chars.peek() == Some(&'\\')) {
                            if ch == '\x1b' {
                                let _ = chars.next();
                            }
                            break;
                        }
                    }
                    continue;
                }
            }
            continue;
        }
        let code = c as u32;
        if (code <= 0x1F && c != '\n' && c != '\t') || (0x7F..=0x9F).contains(&code) {
            continue;
        }
        out.push(c);
    }
    out
}

fn split_steps(clean: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for line in clean.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !current.trim().is_empty() {
                out.push(std::mem::take(&mut current));
            }
            continue;
        }
        let is_bullet = trimmed.starts_with("- ")
            || trimmed.starts_with("* ")
            || trimmed
                .split_once(". ")
                .is_some_and(|(num, _)| !num.is_empty() && num.chars().all(|d| d.is_ascii_digit()));
        if is_bullet && !current.trim().is_empty() {
            out.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push('\n');
        }
        current.push_str(trimmed);
    }
    if !current.trim().is_empty() {
        out.push(current);
    }
    out
}

fn summarize_step(step: &str) -> String {
    let first_line = step.lines().next().unwrap_or(step).trim();
    let stripped_bullet = first_line
        .trim_start_matches("- ")
        .trim_start_matches("* ")
        .trim_start_matches("# ")
        .trim_start_matches("## ");
    let fillers = ["I need to ", "Let me ", "First, ", "Next, ", "Now let's "];
    let mut s = stripped_bullet;
    for filler in fillers {
        if let Some(rest) = s.strip_prefix(filler) {
            s = rest;
            break;
        }
    }
    if s.len() > 100 {
        let mut end = 100;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &s[..end])
    } else {
        s.to_owned()
    }
}

fn classify_role(summary: &str) -> ThinkingRole {
    let lower = summary.to_ascii_lowercase();
    if lower.contains("error") || lower.contains("fail") || lower.contains("bug") {
        ThinkingRole::Error
    } else if lower.contains("verify") || lower.contains("test") || lower.contains("check") {
        ThinkingRole::Verify
    } else if lower.contains("search") || lower.contains("grep") || lower.contains("find") {
        ThinkingRole::Search
    } else if lower.contains("compare") || lower.contains("diff") || lower.contains("versus") {
        ThinkingRole::Compare
    } else if lower.contains("write") || lower.contains("edit") || lower.contains("patch") {
        ThinkingRole::Write
    } else if lower.contains("plan") || lower.contains("design") || lower.contains("architect") {
        ThinkingRole::Plan
    } else if lower.contains("read") || lower.contains("inspect") || lower.contains("look") {
        ThinkingRole::Inspect
    } else {
        ThinkingRole::Default
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_model_reasoning_is_stripped_and_same_model_preserved() {
        let blocks = vec![
            ReasoningBlock {
                provider: "subq".to_owned(),
                model: "savant".to_owned(),
                plaintext: Some("Inspect ledger".to_owned()),
                opaque_signature: Some("sig-1".to_owned()),
                redacted: false,
            },
            ReasoningBlock {
                provider: "opencode".to_owned(),
                model: "flash".to_owned(),
                plaintext: None,
                opaque_signature: Some("sig-2".to_owned()),
                redacted: true,
            },
        ];
        let kept = filter_reasoning_for_wire(&blocks, "subq", "savant");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].opaque_signature.as_deref(), Some("sig-1"));
    }

    #[test]
    fn protocol_guard_rejects_disallowed_sampling_and_disabled_adaptive_thinking() -> Result<()> {
        let role = RoleBinding {
            provider: "p".to_owned(),
            model: "adaptive-model".to_owned(),
            effort: None,
            context_window: Some(200_000),
            max_output_tokens: Some(32_000),
            input_cost_per_million: None,
            cached_input_cost_per_million: None,
            output_cost_per_million: None,
            always_on_adaptive_thinking: true,
            forbids_sampling_params: true,
            omits_effort_defaults_max: true,
        };
        let guard = ProviderProtocolGuard::build(&role, Some(0.7), Some(0.9), 10_000, true)?;
        assert!(guard.temperature.is_none());
        assert!(guard.top_p.is_none());
        assert_eq!(guard.max_completion_tokens, 16_384);
        assert!(guard.reasoning_effort.is_some());
        assert!(!guard.use_structured_step_fallback);

        assert!(
            ProviderProtocolGuard::validate_wire_payload(
                &role,
                &serde_json::json!({"reasoning_effort": "none"})
            )
            .is_err()
        );
        assert!(
            ProviderProtocolGuard::validate_wire_payload(
                &role,
                &serde_json::json!({"temperature": 0.5})
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn thinking_parser_sanitizes_ansi_and_surfaces_honest_states() -> Result<()> {
        assert_eq!(
            parse_thinking_steps(&[], false),
            ThinkingViewState::WaitingForThinking
        );
        assert_eq!(
            parse_thinking_steps(&[], true),
            ThinkingViewState::NoThinkingSupplied
        );

        let blocks = vec![ReasoningBlock {
            provider: "p".to_owned(),
            model: "m".to_owned(),
            plaintext: Some(
                "\x1b[31mLet me verify the WAL checksum\x1b[0m\n- Edit src/lib.rs".to_owned(),
            ),
            opaque_signature: None,
            redacted: false,
        }];
        match parse_thinking_steps(&blocks, true) {
            ThinkingViewState::Steps(steps) => {
                assert_eq!(steps.len(), 2);
                assert_eq!(steps[0].role, ThinkingRole::Verify);
                assert!(!steps[0].summary.contains('\x1b'));
                assert_eq!(steps[1].role, ThinkingRole::Write);
                Ok(())
            }
            other => Err(EviternError::Runtime(format!(
                "expected steps, got {other:?}"
            ))),
        }
    }
}
