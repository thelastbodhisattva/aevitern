use crate::error::{EviternError, Result};
use crate::prompt::OutputStyle;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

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
    AnthropicCompatible,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    #[default]
    ApiKey,
    OAuth,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    Low,
    Medium,
    High,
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
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" | "extra_high" => Ok(Self::XHigh),
            "max" => Ok(Self::Max),
            o => Err(EviternError::Config(format!(
                "invalid reasoning effort '{o}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderConfig {
    pub protocol: ProtocolFormat,
    pub base_url: String,
    pub auth_mode: AuthMode,
    pub api_key_env: Option<String>,
    pub api_key: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub usage_endpoint: Option<String>,
    pub gzip_requests: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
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
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RolesConfig {
    pub coordinator: Option<RoleBinding>,
    pub reviewer: Option<RoleBinding>,
    pub worker: Option<RoleBinding>,
    pub system1: Option<RoleBinding>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OrchestrationConfig {
    pub mode: OrchestrationMode,
    pub min_parallel_tasks_for_swarm: usize,
    pub max_concurrent_workers: usize,
    pub max_subagent_depth: u8,
    pub soft_water_ratio: f64,
    pub host_cmd_timeout_cap_s: u64,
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
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerConfig {
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub allowed_tools: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub orchestration: OrchestrationConfig,
    pub output_style: OutputStyle,
    pub providers: BTreeMap<String, ProviderConfig>,
    pub roles: RolesConfig,
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
}

impl Config {
    pub fn load_file(path: &Path) -> Result<Self> {
        let cfg: Self = toml::from_str(&std::fs::read_to_string(path)?)?;
        cfg.validate_structure()?;
        Ok(cfg)
    }

    pub fn save_file(&self, path: &Path) -> Result<()> {
        if let Some(p) = path.parent()
            && !p.as_os_str().is_empty()
        {
            std::fs::create_dir_all(p)?;
        }
        std::fs::write(path, toml::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn validate_structure(&self) -> Result<()> {
        let o = &self.orchestration;
        if o.max_subagent_depth != 1
            || o.max_concurrent_workers == 0
            || !(0.2..=0.95).contains(&o.soft_water_ratio)
            || !o.soft_water_ratio.is_finite()
        {
            return Err(EviternError::Config("invalid orchestration limits".into()));
        }
        for (n, p) in &self.providers {
            if !(p.base_url.starts_with("http://") || p.base_url.starts_with("https://")) {
                return Err(EviternError::Config(format!(
                    "provider '{n}' base_url must be http(s)"
                )));
            }
        }
        for (rn, b) in [
            ("coordinator", &self.roles.coordinator),
            ("reviewer", &self.roles.reviewer),
            ("worker", &self.roles.worker),
            ("system1", &self.roles.system1),
        ] {
            if let Some(b) = b {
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
            toml::from_str::<Config>("")?.output_style,
            OutputStyle::Default
        );
        assert_eq!(
            toml::from_str::<Config>("output_style = \"ste80\"\n")?.output_style,
            OutputStyle::Ste80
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
}
