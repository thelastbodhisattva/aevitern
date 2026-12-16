use crate::config::{ReasoningEffort, RoleBinding};
use crate::error::{EviternError, Result};
use serde::{Deserialize, Serialize};

macro_rules! decl_thinking_types {
    () => {
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub struct ReasoningBlock { pub provider: String, pub model: String, pub plaintext: Option<String>, pub opaque_signature: Option<String>, pub redacted: bool }
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub struct ProviderProtocolGuard { pub temperature: Option<String>, pub top_p: Option<String>, pub reasoning_effort: Option<ReasoningEffort>, pub max_completion_tokens: usize }
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum ThinkingRole { Search, Verify, Write, Decide, Plan }
        impl ThinkingRole { pub fn icon(self) -> &'static str { match self { Self::Search => "[?]", Self::Verify => "[v]", Self::Write => "[w]", Self::Decide => "[!]", Self::Plan => "[>]" } } }
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum ThinkingMode { Collapsed, Summary, Expanded }
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub struct ThinkingStep { pub role: ThinkingRole, pub summary: String }
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub enum ThinkingViewState { WaitingForThinking, NoThinkingSupplied, Steps(Vec<ThinkingStep>) }
    };
}
decl_thinking_types!();

pub fn filter_reasoning_for_wire(blocks: &[ReasoningBlock], provider: &str, model: &str) -> Vec<ReasoningBlock> {
    blocks.iter().filter(|b| b.provider == provider && b.model == model).cloned().collect()
}

impl ProviderProtocolGuard {
    pub fn build(role: &RoleBinding, temp: Option<f64>, top_p: Option<f64>, req_max: usize, retry_bump: bool) -> Result<Self> {
        let (temperature, top_p) = if role.forbids_sampling_params { (None, None) } else { (temp.filter(|v| v.is_finite()).map(|v| format!("{v:.4}")), top_p.filter(|v| v.is_finite()).map(|v| format!("{v:.4}"))) };
        let reasoning_effort = if role.omits_effort_defaults_max { Some(role.effort.unwrap_or(ReasoningEffort::Medium)) } else { role.effort };
        let cap = role.max_output_tokens.unwrap_or(usize::MAX);
        let max_completion_tokens = if retry_bump { req_max.saturating_mul(2).max(req_max.saturating_add(4_096)).min(cap.max(req_max)) } else { req_max.min(cap).max(1) };
        Ok(Self { temperature, top_p, reasoning_effort, max_completion_tokens })
    }

    pub fn validate_wire_payload(role: &RoleBinding, p: &serde_json::Value) -> Result<()> {
        let err = |msg: &str| Err(EviternError::ProtocolGuard(format!("model '{}' {msg}", role.model)));
        if role.forbids_sampling_params && (p.get("temperature").is_some() || p.get("top_p").is_some()) { return err("forbids sampling params"); }
        if role.always_on_adaptive_thinking {
            if p.get("reasoning_effort").and_then(serde_json::Value::as_str).is_some_and(|e| e.eq_ignore_ascii_case("none")) { return err("forbids reasoning_effort='none'"); }
            if let Some(th) = p.get("thinking") && (th.get("type").and_then(serde_json::Value::as_str).is_some_and(|t| t.eq_ignore_ascii_case("disabled")) || th.get("budget_tokens").and_then(serde_json::Value::as_u64) == Some(0)) {
                return err("forbids disabled/zero thinking");
            }
        }
        if role.omits_effort_defaults_max && p.get("reasoning_effort").is_none() && p.get("thinking").is_none() { return err("requires explicit reasoning_effort"); }
        Ok(())
    }
}

pub fn parse_thinking_steps(raw: Option<&str>, finished: bool) -> ThinkingViewState {
    let empty = || if finished { ThinkingViewState::NoThinkingSupplied } else { ThinkingViewState::WaitingForThinking };
    let Some(text) = raw else { return empty() };
    let steps: Vec<ThinkingStep> = sanitize_terminal_text(text).lines().map(str::trim).filter(|l| !l.is_empty()).take(16).map(|l| {
        let low = l.to_ascii_lowercase();
        let has = |ks: &[&str]| ks.iter().any(|k| low.contains(k));
        let role = if has(&["search", "read", "inspect"]) { ThinkingRole::Search }
            else if has(&["test", "verify", "check"]) { ThinkingRole::Verify }
            else if has(&["write", "edit", "patch"]) { ThinkingRole::Write }
            else if has(&["decide", "choose", "reject"]) { ThinkingRole::Decide }
            else { ThinkingRole::Plan };
        ThinkingStep { role, summary: l.chars().take(120).collect() }
    }).collect();
    if steps.is_empty() { empty() } else { ThinkingViewState::Steps(steps) }
}

pub fn sanitize_terminal_text(raw: &str) -> String {
    let (mut out, mut it) = (String::with_capacity(raw.len()), raw.chars().peekable());
    while let Some(c) = it.next() {
        match c {
            '\x1b' => match it.peek().copied() {
                Some('[') => { it.next(); for n in it.by_ref() { if ('@'..='~').contains(&n) { break; } } }
                Some(']') => { it.next(); while let Some(n) = it.next() { if n == '\x07' || (n == '\x1b' && it.peek() == Some(&'\\') && it.next().is_some()) { break; } } }
                Some(_) => { it.next(); }
                None => {}
            },
            '\u{9b}' => { for n in it.by_ref() { if ('@'..='~').contains(&n) { break; } } }
            '\u{9d}' => { for n in it.by_ref() { if n == '\x07' || n == '\u{9c}' { break; } } }
            _ if c == '\n' || c == '\t' || (!c.is_control() && !('\u{80}'..='\u{9f}').contains(&c)) => out.push(c),
            _ => {}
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
            ReasoningBlock { provider: "a".into(), model: "m1".into(), plaintext: Some("ok".into()), opaque_signature: Some("s1".into()), redacted: false },
            ReasoningBlock { provider: "b".into(), model: "m2".into(), plaintext: Some("no".into()), opaque_signature: Some("s2".into()), redacted: false },
        ];
        let kept = filter_reasoning_for_wire(&blks, "a", "m1");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].opaque_signature.as_deref(), Some("s1"));
    }
    #[test]
    fn protocol_guard_rejects_disallowed_sampling_and_disabled_adaptive_thinking() -> Result<()> {
        let mut r = RoleBinding::new("p".into(), "m".into(), None);
        (r.forbids_sampling_params, r.always_on_adaptive_thinking, r.omits_effort_defaults_max) = (true, true, true);
        let g = ProviderProtocolGuard::build(&r, Some(0.7), Some(0.9), 20_000, true)?;
        assert!(g.temperature.is_none() && g.max_completion_tokens >= 20_000);
        assert!(ProviderProtocolGuard::validate_wire_payload(&r, &serde_json::json!({"temperature": 0.5})).is_err());
        assert!(ProviderProtocolGuard::validate_wire_payload(&r, &serde_json::json!({"thinking": {"type": "enabled", "budget_tokens": 0}})).is_err());
        Ok(())
    }
    #[test]
    fn thinking_parser_sanitizes_ansi_and_surfaces_honest_states() {
        assert_eq!(parse_thinking_steps(None, false), ThinkingViewState::WaitingForThinking);
        assert_eq!(parse_thinking_steps(None, true), ThinkingViewState::NoThinkingSupplied);
        assert_eq!(sanitize_terminal_text("\x1b[31mred\x1b[0m \x1bcreset \u{9b}2Jclear"), "red reset clear");
    }
}
