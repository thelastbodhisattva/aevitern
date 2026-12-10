use crate::config::{ReasoningEffort, RoleBinding};
use crate::error::{EviternError, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningBlock {
    pub provider: String,
    pub model: String,
    pub plaintext: Option<String>,
    pub opaque_signature: Option<String>,
    pub redacted: bool,
}

pub fn filter_reasoning_for_wire(
    blocks: &[ReasoningBlock],
    provider: &str,
    model: &str,
) -> Vec<ReasoningBlock> {
    blocks
        .iter()
        .filter(|b| b.provider == provider && b.model == model)
        .cloned()
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderProtocolGuard {
    pub temperature: Option<String>,
    pub top_p: Option<String>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub max_completion_tokens: usize,
}

impl ProviderProtocolGuard {
    pub fn build(
        role: &RoleBinding,
        temperature: Option<f64>,
        top_p: Option<f64>,
        requested_max_tokens: usize,
        retry_bump: bool,
    ) -> Result<Self> {
        let (t, tp) = if role.forbids_sampling_params {
            (None, None)
        } else {
            (
                temperature.map(|v| format!("{v:.4}")),
                top_p.map(|v| format!("{v:.4}")),
            )
        };
        let eff = if role.omits_effort_defaults_max {
            Some(role.effort.unwrap_or(ReasoningEffort::Medium))
        } else {
            role.effort
        };
        let cap = role.max_output_tokens.unwrap_or(usize::MAX);
        // Monotonic retry bump bounded by role.max_output_tokens (fixes INV-12)
        let max_tok = if retry_bump {
            requested_max_tokens
                .saturating_mul(2)
                .max(requested_max_tokens.saturating_add(4_096))
                .min(cap.max(requested_max_tokens))
        } else {
            requested_max_tokens.min(cap).max(1)
        };
        Ok(Self {
            temperature: t,
            top_p: tp,
            reasoning_effort: eff,
            max_completion_tokens: max_tok,
        })
    }

    pub fn validate_wire_payload(role: &RoleBinding, payload: &serde_json::Value) -> Result<()> {
        if role.forbids_sampling_params
            && (payload.get("temperature").is_some() || payload.get("top_p").is_some())
        {
            return Err(EviternError::ProtocolGuard(format!(
                "model '{}' forbids sampling params",
                role.model
            )));
        }
        if role.always_on_adaptive_thinking {
            if payload
                .get("reasoning_effort")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|e| e.eq_ignore_ascii_case("none"))
            {
                return Err(EviternError::ProtocolGuard(format!(
                    "model '{}' forbids reasoning_effort='none'",
                    role.model
                )));
            }
            if let Some(th) = payload.get("thinking")
                && (th
                    .get("type")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|t| t.eq_ignore_ascii_case("disabled"))
                    || th.get("budget_tokens").and_then(serde_json::Value::as_u64) == Some(0))
            {
                return Err(EviternError::ProtocolGuard(format!(
                    "model '{}' forbids disabled/zero thinking",
                    role.model
                )));
            }
        }
        if role.omits_effort_defaults_max
            && payload.get("reasoning_effort").is_none()
            && payload.get("thinking").is_none()
        {
            return Err(EviternError::ProtocolGuard(format!(
                "model '{}' requires explicit reasoning_effort",
                role.model
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThinkingRole {
    Search,
    Verify,
    Write,
    Decide,
    Plan,
}
impl ThinkingRole {
    pub fn icon(self) -> &'static str {
        match self {
            Self::Search => "[?]",
            Self::Verify => "[v]",
            Self::Write => "[w]",
            Self::Decide => "[!]",
            Self::Plan => "[>]",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThinkingMode {
    Collapsed,
    Summary,
    Expanded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkingStep {
    pub role: ThinkingRole,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThinkingViewState {
    WaitingForThinking,
    NoThinkingSupplied,
    Steps(Vec<ThinkingStep>),
}

pub fn parse_thinking_steps(raw: Option<&str>, finished: bool) -> ThinkingViewState {
    let Some(text) = raw else {
        return if finished {
            ThinkingViewState::NoThinkingSupplied
        } else {
            ThinkingViewState::WaitingForThinking
        };
    };
    let clean = sanitize_terminal_text(text);
    let steps: Vec<ThinkingStep> = clean
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(16)
        .map(|l| {
            let low = l.to_ascii_lowercase();
            let role = if low.contains("search") || low.contains("read") || low.contains("inspect")
            {
                ThinkingRole::Search
            } else if low.contains("test") || low.contains("verify") || low.contains("check") {
                ThinkingRole::Verify
            } else if low.contains("write") || low.contains("edit") || low.contains("patch") {
                ThinkingRole::Write
            } else if low.contains("decide") || low.contains("choose") || low.contains("reject") {
                ThinkingRole::Decide
            } else {
                ThinkingRole::Plan
            };
            ThinkingStep {
                role,
                summary: l.chars().take(120).collect(),
            }
        })
        .collect();
    if steps.is_empty() {
        if finished {
            ThinkingViewState::NoThinkingSupplied
        } else {
            ThinkingViewState::WaitingForThinking
        }
    } else {
        ThinkingViewState::Steps(steps)
    }
}

/// Strips CSI, OSC, 2-byte ESC, C1 (0x80..=0x9F), and raw control chars (fixes INV-12).
pub fn sanitize_terminal_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut it = raw.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' {
            match it.peek().copied() {
                Some('[') => {
                    it.next();
                    for n in it.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    it.next();
                    while let Some(n) = it.next() {
                        if n == '\x07'
                            || (n == '\x1b' && it.peek() == Some(&'\\') && it.next().is_some())
                        {
                            break;
                        }
                    }
                }
                Some(_) => {
                    it.next();
                }
                None => {}
            }
            continue;
        }
        if c == '\u{9b}' {
            for n in it.by_ref() {
                if ('@'..='~').contains(&n) {
                    break;
                }
            }
            continue;
        }
        if c == '\u{9d}' {
            for n in it.by_ref() {
                if n == '\x07' || n == '\u{9c}' {
                    break;
                }
            }
            continue;
        }
        if c == '\n' || c == '\t' || (!c.is_control() && !('\u{80}'..='\u{9f}').contains(&c)) {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cross_model_reasoning_is_stripped_and_same_model_preserved() {
        let blks = vec![
            ReasoningBlock {
                provider: "a".into(),
                model: "m1".into(),
                plaintext: Some("ok".into()),
                opaque_signature: Some("s1".into()),
                redacted: false,
            },
            ReasoningBlock {
                provider: "b".into(),
                model: "m2".into(),
                plaintext: Some("no".into()),
                opaque_signature: Some("s2".into()),
                redacted: false,
            },
        ];
        let kept = filter_reasoning_for_wire(&blks, "a", "m1");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].opaque_signature.as_deref(), Some("s1"));
    }
    #[test]
    fn protocol_guard_rejects_disallowed_sampling_and_disabled_adaptive_thinking() -> Result<()> {
        let mut r = RoleBinding::new("p".into(), "m".into(), None);
        r.forbids_sampling_params = true;
        r.always_on_adaptive_thinking = true;
        r.omits_effort_defaults_max = true;
        let g = ProviderProtocolGuard::build(&r, Some(0.7), Some(0.9), 20_000, true)?;
        assert!(g.temperature.is_none() && g.max_completion_tokens >= 20_000);
        assert!(
            ProviderProtocolGuard::validate_wire_payload(
                &r,
                &serde_json::json!({"temperature": 0.5})
            )
            .is_err()
        );
        assert!(
            ProviderProtocolGuard::validate_wire_payload(
                &r,
                &serde_json::json!({"thinking": {"type": "enabled", "budget_tokens": 0}})
            )
            .is_err()
        );
        Ok(())
    }
    #[test]
    fn thinking_parser_sanitizes_ansi_and_surfaces_honest_states() {
        assert_eq!(
            parse_thinking_steps(None, false),
            ThinkingViewState::WaitingForThinking
        );
        assert_eq!(
            parse_thinking_steps(None, true),
            ThinkingViewState::NoThinkingSupplied
        );
        let clean = sanitize_terminal_text("\x1b[31mred\x1b[0m \x1bcreset \u{9b}2Jclear");
        assert_eq!(clean, "red reset clear");
    }
}
