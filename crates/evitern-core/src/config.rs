use crate::error::{EviternError, Result};
use crate::prompt::OutputStyle;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

pub const DEFAULT_ANTHROPIC_MIN_OUTPUT_TOKENS: usize = 16_384;
pub const DEFAULT_ANTHROPIC_THINKING_HEADROOM: usize = 8_192;
pub const DEFAULT_ANTHROPIC_MAX_AUTO_OUTPUT_TOKENS: usize = 64_000;
pub const DEFAULT_RETRY_STICKY_FLOOR_TOKENS: usize = 16_384;
pub const MIN_CLAMPED_OUTPUT_TOKENS: usize = 1_024;
pub const DEFAULT_CONTEXT_WINDOW_TOKENS: usize = 200_000;
pub const MAX_SANE_DISCOVERED_OUTPUT_TOKENS: usize = 262_144;
const RESERVED_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "authorization",
    "x-api-key",
    "x-goog-api-key",
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestrationMode {
    #[default]
    Solo,
    Asymmetric,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolFormat {
    #[default]
    OpenAiCompatible,
    OpenAiResponses,
    AnthropicCompatible,
    Gemini,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    #[default]
    ApiKey,
    #[serde(alias = "oauth")]
    OAuth,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    Low,
    Medium,
    High,
    #[serde(alias = "xhigh", alias = "extra_high")]
    XHigh,
    Max,
}

impl ReasoningEffort {
    pub fn as_wire_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
        }
    }

    pub fn default_thinking_budget_tokens(self) -> usize {
        match self {
            Self::Low => 1_024,
            Self::Medium => 4_096,
            Self::High => 8_192,
            Self::XHigh => 16_384,
            Self::Max => 32_768,
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" | "extra_high" => Ok(Self::XHigh),
            "max" => Ok(Self::Max),
            other => Err(EviternError::Config(format!(
                "invalid reasoning effort '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderConfig {
    pub protocol: ProtocolFormat,
    pub base_url: String,
    pub auth_mode: AuthMode,
    pub api_key_env: Option<String>,
    pub api_key: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub usage_endpoint: Option<String>,
    pub gzip_requests: bool,
    pub session_header: Option<String>,
    #[serde(default)]
    pub cache_ttl_1h: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoleBinding {
    pub provider: String,
    pub model: String,
    pub effort: Option<ReasoningEffort>,
    pub context_window: Option<usize>,
    pub max_output_tokens: Option<usize>,
    pub input_cost_per_million: Option<f64>,
    pub cached_input_cost_per_million: Option<f64>,
    pub output_cost_per_million: Option<f64>,
    pub always_on_adaptive_thinking: bool,
    pub forbids_sampling_params: bool,
    pub omits_effort_defaults_max: bool,
}

impl RoleBinding {
    pub fn new(provider: String, model: String, effort: Option<ReasoningEffort>) -> Self {
        Self {
            provider,
            model,
            effort,
            ..Self::default()
        }
    }

    pub fn effective_reasoning_effort(&self) -> Option<ReasoningEffort> {
        if self.omits_effort_defaults_max {
            Some(self.effort.unwrap_or(ReasoningEffort::Medium))
        } else {
            self.effort
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RolesConfig {
    pub coordinator: Option<RoleBinding>,
    pub reviewer: Option<RoleBinding>,
    pub worker: Option<RoleBinding>,
    pub system1: Option<RoleBinding>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OrchestrationConfig {
    pub mode: OrchestrationMode,
    pub min_parallel_tasks_for_swarm: usize,
    pub max_concurrent_workers: usize,
    pub max_subagent_depth: u8,
    pub soft_water_ratio: f64,
    pub host_cmd_timeout_cap_s: u64,
    #[serde(default)]
    pub kv_keepalive_interval_s: Option<u64>,
}

impl Default for OrchestrationConfig {
    fn default() -> Self {
        Self {
            mode: OrchestrationMode::Solo,
            min_parallel_tasks_for_swarm: 2,
            max_concurrent_workers: 4,
            max_subagent_depth: 1,
            soft_water_ratio: 0.60,
            host_cmd_timeout_cap_s: 86_400,
            kv_keepalive_interval_s: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpServerConfig {
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub orchestration: OrchestrationConfig,
    pub output_style: OutputStyle,
    pub providers: BTreeMap<String, ProviderConfig>,
    pub roles: RolesConfig,
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MaxOutputResolveCtx {
    pub protocol: ProtocolFormat,
    pub request_max_tokens: Option<usize>,
    pub session_sticky_floor: Option<usize>,
    pub est_prompt_tokens: usize,
    pub thinking_budget_tokens: Option<usize>,
    pub retry_bump: bool,
}

impl Config {
    pub fn from_toml_str(src: &str) -> Result<Self> {
        parse_config_toml(src)
    }

    pub fn to_toml_string(&self) -> String {
        serialize_config_toml(self)
    }

    pub fn load_file(path: &Path) -> Result<Self> {
        let cfg = Self::from_toml_str(&std::fs::read_to_string(path)?)?;
        cfg.validate_structure()?;
        Ok(cfg)
    }

    pub fn save_file(&self, path: &Path) -> Result<()> {
        crate::atomic_write_bytes(path, self.to_toml_string().as_bytes(), true)
    }

    pub fn coordinator_binding(&self) -> Result<&RoleBinding> {
        self.roles
            .coordinator
            .as_ref()
            .ok_or_else(|| EviternError::Config("no coordinator; run `evitern init`".into()))
    }

    pub fn reviewer_binding(&self) -> Result<&RoleBinding> {
        self.roles
            .reviewer
            .as_ref()
            .or(self.roles.coordinator.as_ref())
            .ok_or_else(|| EviternError::Config("no reviewer".into()))
    }

    pub fn validate_structure(&self) -> Result<()> {
        let o = &self.orchestration;
        if o.max_subagent_depth != 1
            || o.min_parallel_tasks_for_swarm == 0
            || !(1..=16).contains(&o.max_concurrent_workers)
            || !(0.2..=0.95).contains(&o.soft_water_ratio)
            || !o.soft_water_ratio.is_finite()
        {
            return Err(EviternError::Config("invalid orchestration limits".into()));
        }
        for (n, p) in &self.providers {
            validate_provider_url(&p.base_url, p.auth_mode)
                .map_err(|e| EviternError::Config(format!("provider '{n}': {e}")))?;
            if let Some(ue) = p.usage_endpoint.as_deref().filter(|s| !s.is_empty()) {
                validate_provider_url(ue, p.auth_mode).map_err(|e| {
                    EviternError::Config(format!("provider '{n}' usage_endpoint: {e}"))
                })?;
            }
            if let Some(sh) = p.session_header.as_deref().filter(|s| !s.is_empty()) {
                validate_custom_header(sh, None).map_err(|e| {
                    EviternError::Config(format!("provider '{n}' session_header: {e}"))
                })?;
            }
            for (k, v) in &p.headers {
                validate_custom_header(k, Some(v))
                    .map_err(|e| EviternError::Config(format!("provider '{n}' header: {e}")))?;
            }
        }
        for (rn, b) in [
            ("coordinator", &self.roles.coordinator),
            ("reviewer", &self.roles.reviewer),
            ("worker", &self.roles.worker),
            ("system1", &self.roles.system1),
        ] {
            let Some(b) = b else { continue };
            if !self.providers.contains_key(&b.provider) {
                return Err(EviternError::UnknownProvider(format!(
                    "{rn}->{}",
                    b.provider
                )));
            }
            if b.model.trim().is_empty()
                || b.context_window == Some(0)
                || b.max_output_tokens == Some(0)
            {
                return Err(EviternError::Config(format!("invalid role '{rn}'")));
            }
            for c in [
                b.input_cost_per_million,
                b.cached_input_cost_per_million,
                b.output_cost_per_million,
            ]
            .into_iter()
            .flatten()
            {
                if !c.is_finite() || c < 0.0 {
                    return Err(EviternError::Config(format!("invalid cost in role '{rn}'")));
                }
            }
        }
        for (n, s) in &self.mcp_servers {
            let has_cmd = !s.command.trim().is_empty();
            let has_url = s.url.as_deref().is_some_and(|u| !u.trim().is_empty());
            if n.trim().is_empty() || n.contains(':') || (!has_cmd && !has_url) {
                return Err(EviternError::Config(format!("invalid mcp_server '{n}'")));
            }
            if let Some(u) = s.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
                let has_auth = s.headers.keys().any(|k| {
                    k.eq_ignore_ascii_case("authorization") || k.eq_ignore_ascii_case("x-api-key")
                });
                validate_provider_url(
                    u,
                    if has_auth {
                        AuthMode::ApiKey
                    } else {
                        AuthMode::None
                    },
                )?;
            }
            for (hk, hv) in &s.headers {
                let k = hk.trim();
                let ok_k = !k.is_empty()
                    && k.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
                let ok_v = !hv.bytes().any(|b| b < 0x20 || b == 0x7f);
                if !ok_k || !ok_v {
                    return Err(EviternError::Config(format!(
                        "invalid header '{hk}' in mcp_server '{n}'"
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn resolve_api_key(&self, name: &str) -> Result<Option<String>> {
        let p = self
            .providers
            .get(name)
            .ok_or_else(|| EviternError::UnknownProvider(name.into()))?;
        if p.auth_mode == AuthMode::None {
            return Ok(None);
        }
        if let Some(k) = p.api_key.as_deref().filter(|s| !s.trim().is_empty()) {
            return Ok(Some(k.into()));
        }
        if let Some(env) = &p.api_key_env {
            let v = std::env::var(env)
                .map_err(|_| EviternError::Config(format!("env '{env}' unset")))?;
            if !v.trim().is_empty() {
                return Ok(Some(v));
            }
        }
        Err(EviternError::Config(format!(
            "provider '{name}' missing key"
        )))
    }

    pub fn anti_inversion_warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        let (Some(c), Some(w)) = (&self.roles.coordinator, &self.roles.worker) else {
            return out;
        };
        let weak = |m: &str| {
            ["flash", "mini", "haiku", "nano"]
                .iter()
                .any(|k| m.to_ascii_lowercase().contains(k))
        };
        if weak(&c.model) && !weak(&w.model) {
            out.push(format!(
                "ANTI-INVERSION WARNING: coordinator '{}' cheaper than worker '{}'",
                c.model, w.model
            ));
        }
        for (lbl, ca, wb) in [
            ("input", c.input_cost_per_million, w.input_cost_per_million),
            (
                "output",
                c.output_cost_per_million,
                w.output_cost_per_million,
            ),
            (
                "cached_input",
                c.cached_input_cost_per_million,
                w.cached_input_cost_per_million,
            ),
        ] {
            if let (Some(cc), Some(wc)) = (ca, wb)
                && wc > cc * 1.05
            {
                out.push(format!(
                    "ANTI-INVERSION WARNING: worker {lbl} ${wc:.2}/M > coordinator ${cc:.2}/M"
                ));
            }
        }
        out
    }
}

pub fn is_output_truncated(finish_reason: Option<&str>) -> bool {
    matches!(finish_reason, Some("length" | "max_tokens"))
}

pub fn sanitize_discovered_limits(
    raw_ctx: Option<usize>,
    raw_out: Option<usize>,
) -> (Option<usize>, Option<usize>) {
    let ctx = raw_ctx.filter(|c| (1_024..=10_000_000).contains(c));
    let out = raw_out.filter(|&o| {
        o > 0 && o <= MAX_SANE_DISCOVERED_OUTPUT_TOKENS && !ctx.is_some_and(|c| o >= c)
    });
    (ctx, out)
}

pub fn promote_output_token_floor(current_floor: Option<usize>, last_output_tokens: u64) -> usize {
    DEFAULT_RETRY_STICKY_FLOOR_TOKENS
        .max(
            usize::try_from(last_output_tokens)
                .unwrap_or(usize::MAX)
                .saturating_mul(2),
        )
        .max(current_floor.unwrap_or(0))
}

pub fn resolve_max_output_tokens(role: &RoleBinding, ctx: MaxOutputResolveCtx) -> Option<usize> {
    let resolved = if let Some(req_n) = ctx.request_max_tokens {
        let bumped = req_n.saturating_mul(2).max(req_n.saturating_add(4_096));
        match (role.max_output_tokens, ctx.retry_bump) {
            (Some(cap), true) => Some(bumped.min(cap.max(req_n))),
            (Some(cap), false) => Some(req_n.min(cap).max(1)),
            (None, true) => Some(bumped.max(ctx.session_sticky_floor.unwrap_or(0))),
            (None, false) => Some(req_n.max(1)),
        }
    } else if let Some(n) = role.max_output_tokens {
        Some(n.max(1))
    } else {
        match ctx.protocol {
            ProtocolFormat::OpenAiCompatible
            | ProtocolFormat::OpenAiResponses
            | ProtocolFormat::Gemini => match (ctx.session_sticky_floor, ctx.retry_bump) {
                (Some(f), true) => Some(
                    f.saturating_mul(2)
                        .max(DEFAULT_RETRY_STICKY_FLOOR_TOKENS)
                        .max(1),
                ),
                (Some(f), false) => Some(f.max(1)),
                (None, true) => Some(DEFAULT_RETRY_STICKY_FLOOR_TOKENS),
                (None, false) => None,
            },
            ProtocolFormat::AnthropicCompatible => {
                let budget = ctx.thinking_budget_tokens.unwrap_or_else(|| {
                    role.effective_reasoning_effort()
                        .map_or(0, ReasoningEffort::default_thinking_budget_tokens)
                });
                let mut base = DEFAULT_ANTHROPIC_MIN_OUTPUT_TOKENS
                    .max(budget.saturating_add(DEFAULT_ANTHROPIC_THINKING_HEADROOM))
                    .min(DEFAULT_ANTHROPIC_MAX_AUTO_OUTPUT_TOKENS);
                if let Some(f) = ctx.session_sticky_floor {
                    base = base.max(f).min(DEFAULT_ANTHROPIC_MAX_AUTO_OUTPUT_TOKENS);
                }
                if ctx.retry_bump {
                    base = base
                        .saturating_mul(2)
                        .min(DEFAULT_ANTHROPIC_MAX_AUTO_OUTPUT_TOKENS);
                }
                Some(base)
            }
        }
    };
    resolved.map(|val| match role.context_window {
        Some(cw) => val
            .min(
                cw.saturating_sub(ctx.est_prompt_tokens)
                    .max(MIN_CLAMPED_OUTPUT_TOKENS.min(cw)),
            )
            .max(1),
        None => val.max(1),
    })
}

pub fn validate_provider_url(url: &str, auth_mode: AuthMode) -> Result<()> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or_else(|| EviternError::Config(format!("url '{url}' must be http(s)")))?;
    if url
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(EviternError::Config(
            "url contains whitespace or control chars".into(),
        ));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('\\') || authority.contains('@') {
        return Err(EviternError::Config(format!(
            "url '{url}' contains forbidden authority char"
        )));
    }
    let host = if authority.starts_with('[') {
        let (bracketed, tail) = authority.split_once(']').ok_or_else(|| {
            EviternError::Config(format!("url '{url}' has unclosed IPv6 bracket"))
        })?;
        if bracketed.len() <= 1 {
            return Err(EviternError::Config(format!(
                "url '{url}' has empty IPv6 host"
            )));
        }
        if !tail.is_empty() {
            let port = tail.strip_prefix(':').ok_or_else(|| {
                EviternError::Config(format!("url '{url}' has invalid IPv6 authority"))
            })?;
            if port.is_empty() || port.parse::<u16>().is_err() {
                return Err(EviternError::Config(format!(
                    "url '{url}' has invalid IPv6 port"
                )));
            }
        }
        &authority[..=bracketed.len()]
    } else if let Some((h, port)) = authority.split_once(':') {
        if port.is_empty() || port.parse::<u16>().is_err() {
            return Err(EviternError::Config(format!(
                "url '{url}' has invalid port"
            )));
        }
        h
    } else {
        authority
    };
    if host.is_empty() {
        return Err(EviternError::Config(format!("url '{url}' missing host")));
    }
    let is_loopback =
        host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]";
    if url.starts_with("http://") && auth_mode != AuthMode::None && !is_loopback {
        return Err(EviternError::Config(format!(
            "refusing plaintext http:// with credentials for non-loopback host '{host}'"
        )));
    }
    Ok(())
}

pub fn validate_custom_header(name: &str, value: Option<&str>) -> Result<()> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b > 0x20 && b < 0x7f && !b":()<>@,;\\\"/[]?={}".contains(&b))
    {
        return Err(EviternError::Config(format!(
            "invalid header name '{name}'"
        )));
    }
    if RESERVED_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
        return Err(EviternError::Config(format!(
            "reserved header '{name}' cannot be overridden"
        )));
    }
    if let Some(val) = value
        && val.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f)
    {
        return Err(EviternError::Config(format!(
            "invalid control char in header '{name}' value"
        )));
    }
    Ok(())
}

fn parse_config_toml(src: &str) -> Result<Config> {
    let clean = src.strip_prefix('\u{feff}').unwrap_or(src);
    toml::from_str(clean).map_err(|e| EviternError::Config(e.to_string()))
}

fn push_toml_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = std::fmt::Write::write_fmt(out, format_args!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_toml_key(out: &mut String, k: &str) {
    if !k.is_empty()
        && k.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        out.push_str(k);
    } else {
        push_toml_str(out, k);
    }
}

fn write_toml_val(out: &mut String, v: &serde_json::Value) {
    match v {
        serde_json::Value::String(s) => push_toml_str(out, s),
        serde_json::Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        serde_json::Value::Number(n) => out.push_str(&n.to_string()),
        serde_json::Value::Array(arr) => {
            out.push('[');
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_toml_val(out, item);
            }
            out.push(']');
        }
        _ => {}
    }
}

fn write_toml_table(
    out: &mut String,
    prefix: &[&str],
    map: &serde_json::Map<String, serde_json::Value>,
) {
    let has_scalars = map
        .values()
        .any(|v| !matches!(v, serde_json::Value::Null | serde_json::Value::Object(_)));
    if !prefix.is_empty() && has_scalars {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push('[');
        for (i, seg) in prefix.iter().enumerate() {
            if i > 0 {
                out.push('.');
            }
            push_toml_key(out, seg);
        }
        out.push_str("]\n");
    }
    for (k, v) in map {
        if !matches!(v, serde_json::Value::Null | serde_json::Value::Object(_)) {
            push_toml_key(out, k);
            out.push_str(" = ");
            write_toml_val(out, v);
            out.push('\n');
        }
    }
    for (k, v) in map {
        if let serde_json::Value::Object(sub) = v
            && !sub.is_empty()
        {
            let mut next = prefix.to_vec();
            next.push(k.as_str());
            write_toml_table(out, &next, sub);
        }
    }
}

fn serialize_config_toml(cfg: &Config) -> String {
    let mut out = String::with_capacity(512);
    if let Ok(serde_json::Value::Object(map)) = serde_json::to_value(cfg) {
        write_toml_table(&mut out, &[], &map);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_has_zero_hardcoded_models_or_providers() {
        let c = Config::default();
        assert_eq!(c.orchestration.mode, OrchestrationMode::Solo);
        assert!(c.providers.is_empty() && c.roles.coordinator.is_none());
    }

    #[test]
    fn config_parses_output_style_and_defaults_to_default() -> Result<()> {
        assert_eq!(
            Config::from_toml_str("")?.output_style,
            OutputStyle::Default
        );
        assert_eq!(
            Config::from_toml_str("output_style = \"ste80\"\n")?.output_style,
            OutputStyle::Ste80
        );
        Ok(())
    }

    #[test]
    fn config_parses_openai_responses_gemini_and_cache_ttl_1h() -> Result<()> {
        let raw = r#"
[providers.oai_resp]
protocol = "open_ai_responses"
base_url = "https://api.example.com/v1"

[providers.gem]
protocol = "gemini"
base_url = "https://generativelanguage.example.com/v1beta"

[providers.anth]
protocol = "anthropic_compatible"
base_url = "https://anthropic.example.com/v1"
cache_ttl_1h = true
"#;
        let cfg = Config::from_toml_str(raw)?;
        assert_eq!(
            cfg.providers.get("oai_resp").map(|p| p.protocol),
            Some(ProtocolFormat::OpenAiResponses)
        );
        assert_eq!(
            cfg.providers.get("gem").map(|p| p.protocol),
            Some(ProtocolFormat::Gemini)
        );
        assert_eq!(
            cfg.providers.get("anth").map(|p| p.cache_ttl_1h),
            Some(true)
        );
        assert_eq!(
            cfg.providers.get("gem").map(|p| p.cache_ttl_1h),
            Some(false)
        );
        Ok(())
    }

    #[test]
    fn mcp_server_config_supports_streamable_http_url_and_headers() -> Result<()> {
        let raw = r#"
[mcp_servers.remote]
url = "https://mcp.example.com/rpc"
headers = { Authorization = "Bearer demo" }
"#;
        let cfg = Config::from_toml_str(raw)?;
        cfg.validate_structure()?;
        let srv = cfg
            .mcp_servers
            .get("remote")
            .ok_or_else(|| EviternError::Config("missing remote mcp server".into()))?;
        assert_eq!(srv.url.as_deref(), Some("https://mcp.example.com/rpc"));
        assert_eq!(
            srv.headers.get("Authorization").map(String::as_str),
            Some("Bearer demo")
        );
        assert!(
            Config::from_toml_str("[mcp_servers.bad]\nurl = \"ftp://x\"\n")?
                .validate_structure()
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn anti_inversion_catches_weak_coordinator_over_expensive_worker() {
        let mut c = Config::default();
        let mut coord = RoleBinding::new("p".into(), "demo-flash-model".into(), None);
        coord.output_cost_per_million = Some(0.5);
        let mut worker = RoleBinding::new("p".into(), "demo-frontier-pro".into(), None);
        worker.output_cost_per_million = Some(15.0);
        c.roles.coordinator = Some(coord);
        c.roles.worker = Some(worker);
        assert!(c.anti_inversion_warnings().len() >= 2);
    }

    #[test]
    fn kv_keepalive_interval_defaults_none_and_deserializes() -> Result<()> {
        assert_eq!(
            Config::default().orchestration.kv_keepalive_interval_s,
            None
        );
        let parsed = Config::from_toml_str("[orchestration]\nkv_keepalive_interval_s = 120\n")?;
        assert_eq!(parsed.orchestration.kv_keepalive_interval_s, Some(120));
        Ok(())
    }

    #[test]
    fn config_toml_roundtrip_all_sections() -> Result<()> {
        let mut cfg = Config {
            output_style: OutputStyle::Ste80,
            ..Default::default()
        };
        cfg.orchestration.mode = OrchestrationMode::Asymmetric;
        cfg.orchestration.max_concurrent_workers = 8;
        cfg.orchestration.soft_water_ratio = 0.75;
        cfg.orchestration.kv_keepalive_interval_s = Some(90);
        let mut prov = ProviderConfig {
            protocol: ProtocolFormat::AnthropicCompatible,
            base_url: "https://api.example.com/v1".into(),
            auth_mode: AuthMode::ApiKey,
            api_key_env: Some("ANTHROPIC_API_KEY".into()),
            api_key: None,
            headers: BTreeMap::from([("X-Custom".into(), "val\"quoted\\n".into())]),
            usage_endpoint: Some("https://api.example.com/usage".into()),
            gzip_requests: true,
            session_header: Some("X-Session-Id".into()),
            cache_ttl_1h: true,
        };
        cfg.providers.insert("my.prov".into(), prov.clone());
        prov.protocol = ProtocolFormat::OpenAiCompatible;
        prov.auth_mode = AuthMode::OAuth;
        prov.headers.clear();
        cfg.providers.insert("openai".into(), prov);
        let mut coord = RoleBinding::new(
            "my.prov".into(),
            "claude-opus".into(),
            Some(ReasoningEffort::XHigh),
        );
        coord.context_window = Some(200_000);
        coord.max_output_tokens = Some(32_768);
        coord.input_cost_per_million = Some(15.0);
        coord.cached_input_cost_per_million = Some(1.5);
        coord.output_cost_per_million = Some(75.0);
        coord.always_on_adaptive_thinking = true;
        coord.forbids_sampling_params = true;
        coord.omits_effort_defaults_max = true;
        cfg.roles.coordinator = Some(coord);
        cfg.roles.worker = Some(RoleBinding::new(
            "openai".into(),
            "gpt-mini".into(),
            Some(ReasoningEffort::Low),
        ));
        cfg.mcp_servers.insert(
            "fs".into(),
            McpServerConfig {
                command: "npx".into(),
                args: vec!["-y".into(), "@mcp/fs".into(), "C:\\work\\dir".into()],
                env: BTreeMap::from([("NODE_ENV".into(), "production".into())]),
                allowed_tools: vec!["read_file".into(), "list_dir".into()],
                url: None,
                headers: BTreeMap::new(),
            },
        );
        let rendered = format!("# leading comment\n{}", cfg.to_toml_string());
        let parsed = Config::from_toml_str(&rendered)?;
        assert_eq!(parsed, cfg);
        parsed.validate_structure()?;
        Ok(())
    }

    #[test]
    fn provider_url_and_header_validation_blocks_plaintext_creds_and_crlf() {
        assert!(validate_provider_url("https://api.example.com/v1", AuthMode::ApiKey).is_ok());
        assert!(validate_provider_url("http://localhost:8080/v1", AuthMode::ApiKey).is_ok());
        assert!(validate_provider_url("http://127.0.0.1:8080/v1", AuthMode::ApiKey).is_ok());
        assert!(validate_provider_url("http://[::1]:8080/v1", AuthMode::ApiKey).is_ok());
        assert!(validate_provider_url("http://api.example.com/v1", AuthMode::None).is_ok());
        assert!(validate_provider_url("http://api.example.com/v1", AuthMode::ApiKey).is_err());
        assert!(validate_custom_header("X-Custom-Header", Some("ok-value")).is_ok());
        assert!(validate_custom_header("X-Bad", Some("foo\r\nEvil: 1")).is_err());
        assert!(validate_custom_header("Authorization", Some("Bearer x")).is_err());
        assert!(validate_custom_header("Host", Some("evil.com")).is_err());
    }

    #[test]
    fn resolve_max_output_tokens_handles_all_four_cases() {
        let mut r = RoleBinding::new("p".into(), "m".into(), None);
        r.max_output_tokens = Some(2_048);
        assert_eq!(
            resolve_max_output_tokens(&r, MaxOutputResolveCtx::default()),
            Some(2_048)
        );
        r.max_output_tokens = Some(100_000);
        assert_eq!(
            resolve_max_output_tokens(&r, MaxOutputResolveCtx::default()),
            Some(100_000)
        );
        let r_none = RoleBinding::new("p".into(), "m".into(), None);
        assert_eq!(
            resolve_max_output_tokens(&r_none, MaxOutputResolveCtx::default()),
            None
        );
        assert_eq!(promote_output_token_floor(None, 4_096), 16_384);
        assert_eq!(promote_output_token_floor(None, 12_000), 24_000);
        assert_eq!(promote_output_token_floor(Some(32_000), 4_096), 32_000);
        assert_eq!(
            resolve_max_output_tokens(
                &r_none,
                MaxOutputResolveCtx {
                    session_sticky_floor: Some(16_384),
                    ..Default::default()
                }
            ),
            Some(16_384)
        );
        let anth_ctx = MaxOutputResolveCtx {
            protocol: ProtocolFormat::AnthropicCompatible,
            ..Default::default()
        };
        assert_eq!(resolve_max_output_tokens(&r_none, anth_ctx), Some(16_384));
        let r_xhigh = RoleBinding::new("p".into(), "m".into(), Some(ReasoningEffort::XHigh));
        assert_eq!(resolve_max_output_tokens(&r_xhigh, anth_ctx), Some(24_576));
        let r_max = RoleBinding::new("p".into(), "m".into(), Some(ReasoningEffort::Max));
        assert_eq!(resolve_max_output_tokens(&r_max, anth_ctx), Some(40_960));
        assert_eq!(
            resolve_max_output_tokens(
                &r_max,
                MaxOutputResolveCtx {
                    retry_bump: true,
                    ..anth_ctx
                }
            ),
            Some(64_000)
        );
        let mut r_anth_explicit = r_max.clone();
        r_anth_explicit.max_output_tokens = Some(96_000);
        assert_eq!(
            resolve_max_output_tokens(&r_anth_explicit, anth_ctx),
            Some(96_000)
        );
        let mut r_cw = RoleBinding::new("p".into(), "m".into(), None);
        r_cw.context_window = Some(10_000);
        assert_eq!(
            resolve_max_output_tokens(
                &r_cw,
                MaxOutputResolveCtx {
                    request_max_tokens: Some(3_072),
                    est_prompt_tokens: 8_500,
                    ..Default::default()
                }
            ),
            Some(1_500)
        );
        assert_eq!(
            resolve_max_output_tokens(
                &r_cw,
                MaxOutputResolveCtx {
                    request_max_tokens: Some(3_072),
                    est_prompt_tokens: 9_800,
                    ..Default::default()
                }
            ),
            Some(1_024)
        );
        assert_eq!(
            resolve_max_output_tokens(
                &r_cw,
                MaxOutputResolveCtx {
                    request_max_tokens: Some(1),
                    est_prompt_tokens: 9_800,
                    ..Default::default()
                }
            ),
            Some(1)
        );
        r_cw.context_window = Some(512);
        assert_eq!(
            resolve_max_output_tokens(
                &r_cw,
                MaxOutputResolveCtx {
                    request_max_tokens: Some(2_048),
                    ..Default::default()
                }
            ),
            Some(512)
        );
    }

    #[test]
    fn truncation_and_discovered_limit_sanitization() {
        assert!(is_output_truncated(Some("length")));
        assert!(is_output_truncated(Some("max_tokens")));
        assert!(!is_output_truncated(Some("stop")));
        assert!(!is_output_truncated(None));
        assert_eq!(
            sanitize_discovered_limits(Some(128_000), Some(16_384)),
            (Some(128_000), Some(16_384))
        );
        assert_eq!(
            sanitize_discovered_limits(Some(4_194_304), Some(4_194_304)),
            (Some(4_194_304), None)
        );
        assert_eq!(sanitize_discovered_limits(Some(512), Some(0)), (None, None));
        assert_eq!(
            sanitize_discovered_limits(Some(20_000_000), Some(300_000)),
            (None, None)
        );
        assert_eq!(
            sanitize_discovered_limits(Some(32_768), Some(32_768)),
            (Some(32_768), None)
        );
    }
}
