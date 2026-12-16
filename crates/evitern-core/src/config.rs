use crate::error::{EviternError, Result};
use crate::prompt::OutputStyle;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

macro_rules! decl_config_types {
    () => {
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum OrchestrationMode { #[default] Solo, Asymmetric }
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum ProtocolFormat { #[default] OpenAiCompatible, AnthropicCompatible, SystemOne }
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum AuthMode { #[default] ApiKey, OAuth, None }
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum ReasoningEffort { Low, Medium, High, XHigh, Max }
        impl ReasoningEffort {
            pub fn as_wire_str(self) -> &'static str { match self { Self::Low => "low", Self::Medium => "medium", Self::High => "high", Self::XHigh => "xhigh", Self::Max => "max" } }
            pub fn parse(raw: &str) -> Result<Self> {
                match raw.trim().to_ascii_lowercase().as_str() {
                    "low" => Ok(Self::Low), "medium" => Ok(Self::Medium), "high" => Ok(Self::High),
                    "xhigh" | "extra_high" => Ok(Self::XHigh), "max" => Ok(Self::Max),
                    o => Err(EviternError::Config(format!("invalid reasoning effort '{o}'"))),
                }
            }
        }
        #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct ProviderConfig {
            pub protocol: ProtocolFormat, pub base_url: String, pub auth_mode: AuthMode,
            pub api_key_env: Option<String>, pub api_key: Option<String>, pub headers: BTreeMap<String, String>,
            pub usage_endpoint: Option<String>, pub gzip_requests: bool, pub session_header: Option<String>,
        }
        #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct RoleBinding {
            pub provider: String, pub model: String, pub effort: Option<ReasoningEffort>,
            pub context_window: Option<usize>, pub max_output_tokens: Option<usize>,
            pub input_cost_per_million: Option<f64>, pub cached_input_cost_per_million: Option<f64>,
            pub output_cost_per_million: Option<f64>, pub always_on_adaptive_thinking: bool,
            pub forbids_sampling_params: bool, pub omits_effort_defaults_max: bool,
        }
        impl RoleBinding { pub fn new(provider: String, model: String, effort: Option<ReasoningEffort>) -> Self { Self { provider, model, effort, ..Self::default() } } }
        #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct RolesConfig { pub coordinator: Option<RoleBinding>, pub reviewer: Option<RoleBinding>, pub worker: Option<RoleBinding>, pub system1: Option<RoleBinding> }
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct OrchestrationConfig {
            pub mode: OrchestrationMode, pub min_parallel_tasks_for_swarm: usize, pub max_concurrent_workers: usize,
            pub max_subagent_depth: u8, pub soft_water_ratio: f64, pub host_cmd_timeout_cap_s: u64,
            #[serde(default)]
            pub kv_keepalive_interval_s: Option<u64>,
        }
        impl Default for OrchestrationConfig {
            fn default() -> Self { Self { mode: OrchestrationMode::Solo, min_parallel_tasks_for_swarm: 2, max_concurrent_workers: 4, max_subagent_depth: 1, soft_water_ratio: 0.60, host_cmd_timeout_cap_s: 86_400, kv_keepalive_interval_s: None } }
        }
        #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct McpServerConfig { pub command: String, pub args: Vec<String>, pub env: BTreeMap<String, String>, pub allowed_tools: Vec<String> }
        #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct Config {
            pub orchestration: OrchestrationConfig, pub output_style: OutputStyle,
            pub providers: BTreeMap<String, ProviderConfig>, pub roles: RolesConfig, pub mcp_servers: BTreeMap<String, McpServerConfig>,
        }
        impl Config {
            pub fn load_file(path: &Path) -> Result<Self> { let cfg: Self = toml::from_str(&std::fs::read_to_string(path)?)?; cfg.validate_structure()?; Ok(cfg) }
            pub fn save_file(&self, path: &Path) -> Result<()> {
                if let Some(p) = path.parent() && !p.as_os_str().is_empty() { std::fs::create_dir_all(p)?; }
                let body = toml::to_string_pretty(self)?;
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create(true).truncate(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600);
                }
                let mut file = opts.open(path)?;
                std::io::Write::write_all(&mut file, body.as_bytes())?;
                Ok(())
            }
            pub fn coordinator_binding(&self) -> Result<&RoleBinding> { self.roles.coordinator.as_ref().ok_or_else(|| EviternError::Config("no coordinator; run `evitern init`".into())) }
            pub fn reviewer_binding(&self) -> Result<&RoleBinding> { self.roles.reviewer.as_ref().or(self.roles.coordinator.as_ref()).ok_or_else(|| EviternError::Config("no reviewer".into())) }
        }
    };
}
decl_config_types!();

const RESERVED_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "authorization",
    "x-api-key",
];

pub fn validate_provider_url(url: &str, auth_mode: AuthMode) -> Result<()> {
    let rest = if let Some(r) = url.strip_prefix("https://") {
        r
    } else if let Some(r) = url.strip_prefix("http://") {
        r
    } else {
        return Err(EviternError::Config(format!("url '{url}' must be http(s)")));
    };
    if url.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace()) {
        return Err(EviternError::Config("url contains whitespace or control chars".into()));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('\\') || authority.contains('@') {
        return Err(EviternError::Config(format!("url '{url}' contains forbidden authority char")));
    }
    let host = if authority.starts_with('[') {
        let Some((bracketed, tail)) = authority.split_once(']') else {
            return Err(EviternError::Config(format!("url '{url}' has unclosed IPv6 bracket")));
        };
        if bracketed.len() <= 1 {
            return Err(EviternError::Config(format!("url '{url}' has empty IPv6 host")));
        }
        if !tail.is_empty() {
            let Some(port) = tail.strip_prefix(':') else {
                return Err(EviternError::Config(format!("url '{url}' has invalid IPv6 authority")));
            };
            if port.is_empty() || port.parse::<u16>().is_err() {
                return Err(EviternError::Config(format!("url '{url}' has invalid IPv6 port")));
            }
        }
        &authority[..=bracketed.len()]
    } else if let Some((h, port)) = authority.split_once(':') {
        if port.is_empty() || port.parse::<u16>().is_err() {
            return Err(EviternError::Config(format!("url '{url}' has invalid port")));
        }
        h
    } else {
        authority
    };
    if host.is_empty() {
        return Err(EviternError::Config(format!("url '{url}' missing host")));
    }
    let is_loopback = host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]";
    if url.starts_with("http://") && auth_mode != AuthMode::None && !is_loopback {
        return Err(EviternError::Config(format!(
            "refusing plaintext http:// with credentials for non-loopback host '{host}'"
        )));
    }
    Ok(())
}

pub fn validate_custom_header(name: &str, value: Option<&str>) -> Result<()> {
    if name.is_empty()
        || !name.bytes().all(|b| {
            b > 0x20
                && b < 0x7f
                && !matches!(
                    b,
                    b':' | b'(' | b')' | b'<' | b'>' | b'@' | b',' | b';' | b'\\' | b'"' | b'/' | b'[' | b']' | b'?' | b'=' | b'{' | b'}'
                )
        })
    {
        return Err(EviternError::Config(format!("invalid header name '{name}'")));
    }
    if RESERVED_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
        return Err(EviternError::Config(format!("reserved header '{name}' cannot be overridden")));
    }
    if let Some(val) = value
        && val.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f)
    {
        return Err(EviternError::Config(format!("invalid control char in header '{name}' value")));
    }
    Ok(())
}

impl Config {
    pub fn validate_structure(&self) -> Result<()> {
        let o = &self.orchestration;
        if o.max_subagent_depth != 1 || o.max_concurrent_workers == 0 || !(0.2..=0.95).contains(&o.soft_water_ratio) || !o.soft_water_ratio.is_finite() {
            return Err(EviternError::Config("invalid orchestration limits".into()));
        }
        for (n, p) in &self.providers {
            validate_provider_url(&p.base_url, p.auth_mode)
                .map_err(|e| EviternError::Config(format!("provider '{n}': {e}")))?;
            if let Some(ue) = p.usage_endpoint.as_deref().filter(|s| !s.is_empty()) {
                validate_provider_url(ue, p.auth_mode)
                    .map_err(|e| EviternError::Config(format!("provider '{n}' usage_endpoint: {e}")))?;
            }
            if let Some(sh) = p.session_header.as_deref().filter(|s| !s.is_empty()) {
                validate_custom_header(sh, None)
                    .map_err(|e| EviternError::Config(format!("provider '{n}' session_header: {e}")))?;
            }
            for (k, v) in &p.headers {
                validate_custom_header(k, Some(v))
                    .map_err(|e| EviternError::Config(format!("provider '{n}' header: {e}")))?;
            }
        }
        for (rn, b) in [("coordinator", &self.roles.coordinator), ("reviewer", &self.roles.reviewer), ("worker", &self.roles.worker), ("system1", &self.roles.system1)] {
            let Some(b) = b else { continue };
            if !self.providers.contains_key(&b.provider) { return Err(EviternError::UnknownProvider(format!("{rn}->{}", b.provider))); }
            if b.model.trim().is_empty() || b.context_window == Some(0) || b.max_output_tokens == Some(0) {
                return Err(EviternError::Config(format!("invalid role '{rn}'")));
            }
        }
        Ok(())
    }
    pub fn resolve_api_key(&self, name: &str) -> Result<Option<String>> {
        let p = self.providers.get(name).ok_or_else(|| EviternError::UnknownProvider(name.into()))?;
        if p.auth_mode == AuthMode::None { return Ok(None); }
        if let Some(k) = p.api_key.as_deref().filter(|s| !s.trim().is_empty()) { return Ok(Some(k.into())); }
        if let Some(env) = &p.api_key_env {
            let v = std::env::var(env).map_err(|_| EviternError::Config(format!("env '{env}' unset")))?;
            if !v.trim().is_empty() { return Ok(Some(v)); }
        }
        Err(EviternError::Config(format!("provider '{name}' missing key")))
    }
    pub fn anti_inversion_warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        let (Some(c), Some(w)) = (&self.roles.coordinator, &self.roles.worker) else { return out };
        let weak = |m: &str| ["flash", "mini", "haiku", "nano"].iter().any(|k| m.to_ascii_lowercase().contains(k));
        if weak(&c.model) && !weak(&w.model) {
            out.push(format!("ANTI-INVERSION WARNING: coordinator '{}' cheaper than worker '{}'", c.model, w.model));
        }
        for (lbl, ca, wb) in [("input", c.input_cost_per_million, w.input_cost_per_million), ("output", c.output_cost_per_million, w.output_cost_per_million), ("cached_input", c.cached_input_cost_per_million, w.cached_input_cost_per_million)] {
            if let (Some(cc), Some(wc)) = (ca, wb) && wc > cc * 1.05 {
                out.push(format!("ANTI-INVERSION WARNING: worker {lbl} ${wc:.2}/M > coordinator ${cc:.2}/M"));
            }
        }
        out
    }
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
        assert_eq!(toml::from_str::<Config>("")?.output_style, OutputStyle::Default);
        assert_eq!(toml::from_str::<Config>("output_style = \"ste80\"\n")?.output_style, OutputStyle::Ste80);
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
        assert_eq!(Config::default().orchestration.kv_keepalive_interval_s, None);
        let parsed: Config = toml::from_str("[orchestration]\nkv_keepalive_interval_s = 120\n")?;
        assert_eq!(parsed.orchestration.kv_keepalive_interval_s, Some(120));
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
}
