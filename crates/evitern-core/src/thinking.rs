use crate::config::{MaxOutputResolveCtx, ReasoningEffort, RoleBinding, resolve_max_output_tokens};
use crate::error::{EviternError, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningBlock {
    pub provider: String,
    pub model: String,
    pub plaintext: Option<String>,
    pub opaque_signature: Option<String>,
    pub redacted: bool,
    #[serde(default)]
    pub encrypted_content: Option<String>,
    #[serde(default)]
    pub thought_signature: Option<String>,
}

impl ReasoningBlock {
    pub fn openai_encrypted(provider: String, model: String, encrypted_content: String) -> Self {
        Self {
            provider,
            model,
            plaintext: None,
            opaque_signature: None,
            redacted: true,
            encrypted_content: Some(encrypted_content),
            thought_signature: None,
        }
    }

    pub fn gemini_thought(
        provider: String,
        model: String,
        plaintext: Option<String>,
        thought_signature: String,
    ) -> Self {
        Self {
            provider,
            model,
            plaintext,
            opaque_signature: None,
            redacted: false,
            encrypted_content: None,
            thought_signature: Some(thought_signature),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnthropicThinkingMode {
    #[default]
    Budget,
    Adaptive,
}

impl AnthropicThinkingMode {
    pub fn wire_json(self, budget_tokens: usize) -> serde_json::Value {
        match self {
            Self::Adaptive => serde_json::json!({ "type": "adaptive" }),
            Self::Budget => {
                serde_json::json!({ "type": "enabled", "budget_tokens": budget_tokens })
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderProtocolGuard {
    pub temperature: Option<String>,
    pub top_p: Option<String>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub max_completion_tokens: Option<usize>,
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

impl ProviderProtocolGuard {
    pub fn build_with_ctx(
        role: &RoleBinding,
        temp: Option<f64>,
        top_p: Option<f64>,
        ctx: MaxOutputResolveCtx,
    ) -> Result<Self> {
        let (temperature, top_p) = if role.forbids_sampling_params {
            (None, None)
        } else {
            (
                temp.filter(|v| v.is_finite()).map(|v| format!("{v:.4}")),
                top_p.filter(|v| v.is_finite()).map(|v| format!("{v:.4}")),
            )
        };
        Ok(Self {
            temperature,
            top_p,
            reasoning_effort: role.effective_reasoning_effort(),
            max_completion_tokens: resolve_max_output_tokens(role, ctx),
        })
    }

    pub fn build(
        role: &RoleBinding,
        temp: Option<f64>,
        top_p: Option<f64>,
        req_max: usize,
        retry_bump: bool,
    ) -> Result<Self> {
        Self::build_with_ctx(
            role,
            temp,
            top_p,
            MaxOutputResolveCtx {
                request_max_tokens: Some(req_max),
                retry_bump,
                ..Default::default()
            },
        )
    }

    pub fn validate_wire_payload(role: &RoleBinding, p: &serde_json::Value) -> Result<()> {
        let err = |msg: &str| {
            Err(EviternError::ProtocolGuard(format!(
                "model '{}' {msg}",
                role.model
            )))
        };
        if role.forbids_sampling_params
            && (p.get("temperature").is_some() || p.get("top_p").is_some())
        {
            return err("forbids sampling params");
        }
        if role.always_on_adaptive_thinking {
            if p.get("reasoning_effort")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|e| e.eq_ignore_ascii_case("none"))
            {
                return err("forbids reasoning_effort='none'");
            }
            if let Some(th) = p.get("thinking")
                && (th
                    .get("type")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|t| t.eq_ignore_ascii_case("disabled"))
                    || th.get("budget_tokens").and_then(serde_json::Value::as_u64) == Some(0))
            {
                return err("forbids disabled/zero thinking");
            }
        }
        let small_anthropic = p
            .get("max_tokens")
            .and_then(serde_json::Value::as_u64)
            .is_some_and(|m| m <= 1_024);
        if role.omits_effort_defaults_max
            && p.get("reasoning_effort").is_none()
            && p.get("thinking").is_none()
            && !small_anthropic
        {
            return err("requires explicit reasoning_effort");
        }
        Ok(())
    }
}

pub fn parse_thinking_steps(raw: Option<&str>, finished: bool) -> ThinkingViewState {
    let empty = || {
        if finished {
            ThinkingViewState::NoThinkingSupplied
        } else {
            ThinkingViewState::WaitingForThinking
        }
    };
    let Some(text) = raw else {
        return empty();
    };
    let steps: Vec<ThinkingStep> = sanitize_terminal_text(text)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(16)
        .map(|l| {
            let low = l.to_ascii_lowercase();
            let has = |ks: &[&str]| ks.iter().any(|k| low.contains(k));
            let role = if has(&["search", "read", "inspect"]) {
                ThinkingRole::Search
            } else if has(&["test", "verify", "check"]) {
                ThinkingRole::Verify
            } else if has(&["write", "edit", "patch"]) {
                ThinkingRole::Write
            } else if has(&["decide", "choose", "reject"]) {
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
        empty()
    } else {
        ThinkingViewState::Steps(steps)
    }
}

fn skip_st(it: &mut std::iter::Peekable<std::str::Chars<'_>>, allow_bel: bool) {
    while let Some(n) = it.next() {
        if (allow_bel && n == '\x07')
            || n == '\u{9c}'
            || (n == '\x1b' && it.peek() == Some(&'\\') && it.next().is_some())
        {
            break;
        }
    }
}

pub fn sanitize_terminal_text_opts(raw: &str, collapse_cr: bool) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut it = raw.chars().peekable();
    let (mut line_start, mut pending_cr) = (0usize, false);
    while let Some(c) = it.next() {
        match c {
            '\x1b' => match it.peek().copied() {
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
                    skip_st(&mut it, true);
                }
                Some('P' | '_' | '^' | 'X') => {
                    it.next();
                    skip_st(&mut it, false);
                }
                Some(ch) if (' '..='/').contains(&ch) => {
                    it.next();
                    for n in it.by_ref() {
                        if ('0'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                Some(_) => {
                    it.next();
                }
                None => {}
            },
            '\u{9b}' => {
                for n in it.by_ref() {
                    if ('@'..='~').contains(&n) {
                        break;
                    }
                }
            }
            '\u{9d}' => skip_st(&mut it, true),
            '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => skip_st(&mut it, false),
            '\n' => {
                pending_cr = false;
                out.push('\n');
                line_start = out.len();
            }
            '\r' if collapse_cr => {
                if it.peek() == Some(&'\n') {
                    it.next();
                    pending_cr = false;
                    out.push('\n');
                    line_start = out.len();
                } else {
                    pending_cr = true;
                }
            }
            _ if c == '\t' || (!c.is_control() && !('\u{80}'..='\u{9f}').contains(&c)) => {
                if pending_cr {
                    out.truncate(line_start);
                    pending_cr = false;
                }
                out.push(c);
            }
            _ => {}
        }
    }
    out
}

pub fn sanitize_terminal_text(raw: &str) -> String {
    sanitize_terminal_text_opts(raw, false)
}

impl ReasoningBlock {
    pub fn matches_origin(&self, provider: &str, model: &str) -> bool {
        !self.provider.is_empty()
            && self.provider == provider
            && !self.model.is_empty()
            && self.model == model
    }

    pub fn wire_plaintext_for(&self, provider: &str, model: &str) -> Option<&str> {
        (!self.redacted && self.matches_origin(provider, model))
            .then(|| self.plaintext.as_deref().filter(|s| !s.is_empty()))
            .flatten()
    }

    pub fn scrub_in_place(&mut self, scrubber: &crate::scrubber::SecretScrubber) {
        if let Some(pt) = self.plaintext.as_mut()
            && let std::borrow::Cow::Owned(cleaned) = scrubber.scrub_cow(pt)
        {
            *pt = cleaned;
        }
    }

    pub fn merge_for_origin(
        blocks: &[ReasoningBlock],
        provider: &str,
        model: &str,
    ) -> Option<Self> {
        let (
            mut combined,
            mut first_sig,
            mut first_enc,
            mut first_thought_sig,
            mut any_redacted,
            mut matched,
        ) = (String::new(), None, None, None, false, false);
        for b in blocks.iter().filter(|b| b.matches_origin(provider, model)) {
            matched = true;
            if b.redacted {
                any_redacted = true;
            } else if let Some(pt) = b.plaintext.as_deref().filter(|s| !s.is_empty()) {
                if !combined.is_empty() {
                    combined.push('\n');
                }
                combined.push_str(pt);
            }
            if first_sig.is_none() {
                first_sig = b.opaque_signature.clone();
            }
            if first_enc.is_none() {
                first_enc = b.encrypted_content.clone();
            }
            if first_thought_sig.is_none() {
                first_thought_sig = b.thought_signature.clone();
            }
        }
        if !matched
            || (combined.is_empty()
                && first_sig.is_none()
                && first_enc.is_none()
                && first_thought_sig.is_none())
        {
            return None;
        }
        let plaintext = (!combined.is_empty()).then_some(combined);
        let redacted = any_redacted && plaintext.is_none();
        Some(Self {
            provider: provider.to_owned(),
            model: model.to_owned(),
            plaintext,
            opaque_signature: first_sig,
            redacted,
            encrypted_content: first_enc,
            thought_signature: first_thought_sig,
        })
    }
}

pub fn filter_reasoning_for_wire(
    blocks: &[ReasoningBlock],
    provider: &str,
    model: &str,
) -> Vec<ReasoningBlock> {
    blocks
        .iter()
        .filter(|b| b.matches_origin(provider, model))
        .cloned()
        .collect()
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
                encrypted_content: None,
                thought_signature: None,
            },
            ReasoningBlock {
                provider: "b".into(),
                model: "m2".into(),
                plaintext: Some("no".into()),
                opaque_signature: Some("s2".into()),
                redacted: false,
                encrypted_content: None,
                thought_signature: None,
            },
        ];
        let kept = filter_reasoning_for_wire(&blks, "a", "m1");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].opaque_signature.as_deref(), Some("s1"));
    }

    #[test]
    fn protocol_guard_rejects_disallowed_sampling_and_disabled_adaptive_thinking() -> Result<()> {
        let mut r = RoleBinding::new("p".into(), "m".into(), None);
        (
            r.forbids_sampling_params,
            r.always_on_adaptive_thinking,
            r.omits_effort_defaults_max,
        ) = (true, true, true);
        let g = ProviderProtocolGuard::build(&r, Some(0.7), Some(0.9), 20_000, true)?;
        assert!(g.temperature.is_none() && g.max_completion_tokens.is_some_and(|m| m >= 20_000));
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
        assert_eq!(
            sanitize_terminal_text("\x1b[31mred\x1b[0m \x1bcreset \u{9b}2Jclear"),
            "red reset clear"
        );
    }

    #[test]
    fn reasoning_block_origin_matching_wire_plaintext_scrub_and_merge() -> Result<()> {
        let scrubber = crate::scrubber::SecretScrubber::new()?;
        let mut same = ReasoningBlock {
            provider: "subq".into(),
            model: "savant".into(),
            plaintext: Some("check key sk-test-ABCDEFGHIJKLMNOPQRSTUVWX".into()),
            opaque_signature: Some("sig-raw-ABCDEFGHIJKLMNOPQRSTUVWX".into()),
            redacted: false,
            encrypted_content: None,
            thought_signature: None,
        };
        assert!(same.matches_origin("subq", "savant"));
        assert!(!same.matches_origin("subq", "other"));
        assert!(!same.matches_origin("other", "savant"));
        let untagged = ReasoningBlock {
            provider: String::new(),
            model: String::new(),
            plaintext: Some("x".into()),
            opaque_signature: None,
            redacted: false,
            encrypted_content: None,
            thought_signature: None,
        };
        assert!(!untagged.matches_origin("", ""));
        assert!(same.wire_plaintext_for("subq", "savant").is_some());
        assert!(same.wire_plaintext_for("other", "savant").is_none());

        same.scrub_in_place(&scrubber);
        assert!(
            same.plaintext
                .as_deref()
                .is_some_and(|p| !p.contains("sk-test-") && p.contains("[REDACTED_SECRET]"))
        );
        assert_eq!(
            same.opaque_signature.as_deref(),
            Some("sig-raw-ABCDEFGHIJKLMNOPQRSTUVWX")
        );

        let redacted = ReasoningBlock {
            provider: "subq".into(),
            model: "savant".into(),
            plaintext: Some("hidden".into()),
            opaque_signature: Some("opaque-1".into()),
            redacted: true,
            encrypted_content: None,
            thought_signature: None,
        };
        assert_eq!(redacted.wire_plaintext_for("subq", "savant"), None);

        let empty_pt = ReasoningBlock {
            provider: "subq".into(),
            model: "savant".into(),
            plaintext: Some(String::new()),
            opaque_signature: None,
            redacted: false,
            encrypted_content: None,
            thought_signature: None,
        };
        assert_eq!(empty_pt.wire_plaintext_for("subq", "savant"), None);

        let merged = ReasoningBlock::merge_for_origin(
            &[
                ReasoningBlock {
                    provider: "other".into(),
                    model: "savant".into(),
                    plaintext: Some("foreign".into()),
                    opaque_signature: Some("bad-sig".into()),
                    redacted: false,
                    encrypted_content: None,
                    thought_signature: None,
                },
                ReasoningBlock {
                    provider: "subq".into(),
                    model: "savant".into(),
                    plaintext: Some("step 1".into()),
                    opaque_signature: Some("sig-1".into()),
                    redacted: false,
                    encrypted_content: None,
                    thought_signature: None,
                },
                ReasoningBlock {
                    provider: "subq".into(),
                    model: "savant".into(),
                    plaintext: Some("step 2".into()),
                    opaque_signature: Some("sig-2".into()),
                    redacted: false,
                    encrypted_content: None,
                    thought_signature: None,
                },
            ],
            "subq",
            "savant",
        );
        assert_eq!(
            merged,
            Some(ReasoningBlock {
                provider: "subq".into(),
                model: "savant".into(),
                plaintext: Some("step 1\nstep 2".into()),
                opaque_signature: Some("sig-1".into()),
                redacted: false,
                encrypted_content: None,
                thought_signature: None,
            })
        );
        let merged_redacted = ReasoningBlock::merge_for_origin(&[redacted], "subq", "savant");
        assert_eq!(
            merged_redacted,
            Some(ReasoningBlock {
                provider: "subq".into(),
                model: "savant".into(),
                plaintext: None,
                opaque_signature: Some("opaque-1".into()),
                redacted: true,
                encrypted_content: None,
                thought_signature: None,
            })
        );
        assert_eq!(
            ReasoningBlock::merge_for_origin(&[empty_pt], "subq", "savant"),
            None
        );

        let encoded = serde_json::to_string(&same)?;
        let decoded: ReasoningBlock = serde_json::from_str(&encoded)?;
        assert_eq!(decoded, same);
        Ok(())
    }

    #[test]
    fn thinking_supports_adaptive_encrypted_and_gemini_signature() -> Result<()> {
        assert_eq!(
            AnthropicThinkingMode::Adaptive.wire_json(4096),
            serde_json::json!({"type": "adaptive"})
        );
        assert_eq!(
            AnthropicThinkingMode::Budget.wire_json(4096),
            serde_json::json!({"type": "enabled", "budget_tokens": 4096})
        );
        let enc = ReasoningBlock::openai_encrypted("oai".into(), "m".into(), "enc_blob".into());
        assert_eq!(enc.encrypted_content.as_deref(), Some("enc_blob"));
        assert!(enc.redacted);
        let gem = ReasoningBlock::gemini_thought(
            "gem".into(),
            "m".into(),
            Some("plan".into()),
            "sig_123".into(),
        );
        assert_eq!(gem.thought_signature.as_deref(), Some("sig_123"));
        let rt: ReasoningBlock = serde_json::from_str(&serde_json::to_string(&gem)?)?;
        assert_eq!(rt, gem);
        let merged_enc = ReasoningBlock::merge_for_origin(std::slice::from_ref(&enc), "oai", "m");
        assert_eq!(merged_enc, Some(enc));
        let merged_gem = ReasoningBlock::merge_for_origin(std::slice::from_ref(&gem), "gem", "m");
        assert_eq!(merged_gem, Some(gem));
        Ok(())
    }
}
