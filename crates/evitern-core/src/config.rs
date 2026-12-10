use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{EviternError, Result};
use crate::prompt::OutputStyle;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestrationMode {
    Solo,
    Asymmetric,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolFormat {
    OpenAiCompatible,
    AnthropicCompatible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    ApiKey,
    OAuth,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
            "xhigh" => Ok(Self::XHigh),
            "max" => Ok(Self::Max),
            other => Err(EviternError::Config(format!(
                "invalid reasoning effort '{other}'; expected low|medium|high|xhigh|max"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub protocol: ProtocolFormat,
    pub base_url: String,
    pub auth_mode: AuthMode,
    /// Environment variable holding the API key or OAuth bearer token.
    pub api_key_env: Option<String>,
    /// Optional literal token supplied strictly by user config/CLI at runtime (never hardcoded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_endpoint: Option<String>,
    #[serde(default = "default_gzip_requests")]
    pub gzip_requests: bool,
}

fn default_gzip_requests() -> bool {
    false
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoleBinding {
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_cost_per_million: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_cost_per_million: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_cost_per_million: Option<f64>,
    #[serde(default)]
    pub always_on_adaptive_thinking: bool,
    #[serde(default)]
    pub forbids_sampling_params: bool,
    #[serde(default)]
    pub omits_effort_defaults_max: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RolesConfig {
    pub coordinator: Option<RoleBinding>,
    pub reviewer: Option<RoleBinding>,
    pub worker: Option<RoleBinding>,
    pub system1: Option<RoleBinding>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OrchestrationConfig {
    pub mode: OrchestrationMode,
    pub soft_water_ratio: f64,
    pub working_ledger_max_tokens: usize,
    pub max_host_cmd_timeout_s: u64,
    pub allow_disjoint_write_swarm: bool,
}

impl Default for OrchestrationConfig {
    fn default() -> Self {
        Self {
            mode: OrchestrationMode::Solo,
            soft_water_ratio: 0.6,
            working_ledger_max_tokens: 500,
            max_host_cmd_timeout_s: 86_400,
            allow_disjoint_write_swarm: false,
        }
    }
}

/// Top-level user configuration. Zero hardcoded default models or providers exist.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub output_style: OutputStyle,
    #[serde(default)]
    pub orchestration: OrchestrationConfig,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
    #[serde(default)]
    pub roles: RolesConfig,
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
}

impl Config {
    pub fn load_file(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)?;
        let cfg: Self = toml::from_str(&raw)?;
        cfg.validate_structure()?;
        Ok(cfg)
    }

    pub fn save_file(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let encoded = toml::to_string_pretty(self)?;
        std::fs::write(path, encoded)?;
        Ok(())
    }

    pub fn validate_structure(&self) -> Result<()> {
        if !(0.1..=0.95).contains(&self.orchestration.soft_water_ratio) {
            return Err(EviternError::Config(format!(
                "soft_water_ratio {} must be within [0.1, 0.95]",
                self.orchestration.soft_water_ratio
            )));
        }
        if self.orchestration.working_ledger_max_tokens == 0
            || self.orchestration.working_ledger_max_tokens > 500
        {
            return Err(EviternError::Config(format!(
                "working_ledger_max_tokens {} must be in 1..=500",
                self.orchestration.working_ledger_max_tokens
            )));
        }
        if self.orchestration.max_host_cmd_timeout_s == 0
            || self.orchestration.max_host_cmd_timeout_s > 86_400
        {
            return Err(EviternError::Config(format!(
                "max_host_cmd_timeout_s {} must be in 1..=86400",
                self.orchestration.max_host_cmd_timeout_s
            )));
        }
        for role in [
            self.roles.coordinator.as_ref(),
            self.roles.reviewer.as_ref(),
            self.roles.worker.as_ref(),
            self.roles.system1.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if role.model.trim().is_empty() {
                return Err(EviternError::Config(
                    "role binding model must not be empty".to_owned(),
                ));
            }
            if !self.providers.contains_key(&role.provider) {
                return Err(EviternError::UnknownProvider(role.provider.clone()));
            }
        }
        Ok(())
    }

    pub fn coordinator_binding(&self) -> Result<&RoleBinding> {
        self.roles
            .coordinator
            .as_ref()
            .ok_or_else(|| EviternError::MissingRoleBinding {
                role: "coordinator".to_owned(),
            })
    }

    /// Reviewer defaults strictly to the user-configured coordinator binding when omitted.
    pub fn reviewer_binding(&self) -> Result<&RoleBinding> {
        self.roles
            .reviewer
            .as_ref()
            .or(self.roles.coordinator.as_ref())
            .ok_or_else(|| EviternError::MissingRoleBinding {
                role: "reviewer".to_owned(),
            })
    }

    pub fn worker_binding(&self) -> Result<&RoleBinding> {
        match self.orchestration.mode {
            OrchestrationMode::Solo => self.coordinator_binding(),
            OrchestrationMode::Asymmetric => {
                self.roles
                    .worker
                    .as_ref()
                    .ok_or_else(|| EviternError::MissingRoleBinding {
                        role: "worker".to_owned(),
                    })
            }
        }
    }

    pub fn resolve_api_key(&self, provider_name: &str) -> Result<Option<String>> {
        let provider = self
            .providers
            .get(provider_name)
            .ok_or_else(|| EviternError::UnknownProvider(provider_name.to_owned()))?;
        if let Some(key) = provider.api_key.as_ref()
            && !key.trim().is_empty()
        {
            return Ok(Some(key.clone()));
        }
        if let Some(env_name) = provider.api_key_env.as_ref() {
            return match std::env::var(env_name) {
                Ok(val) if !val.trim().is_empty() => Ok(Some(val)),
                Ok(_) | Err(std::env::VarError::NotPresent) => Ok(None),
                Err(std::env::VarError::NotUnicode(_)) => Err(EviternError::Config(format!(
                    "environment variable '{env_name}' is not valid UTF-8"
                ))),
            };
        }
        Ok(None)
    }

    /// Anti-inversion detector: warns if asymmetric mode pairs a cheaper/weaker coordinator
    /// with a more expensive worker (MiniMax Section 4.4 inversion hazard).
    pub fn anti_inversion_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if self.orchestration.mode != OrchestrationMode::Asymmetric {
            return warnings;
        }
        let (Some(coord), Some(worker)) =
            (self.roles.coordinator.as_ref(), self.roles.worker.as_ref())
        else {
            return warnings;
        };
        if let (Some(c_in), Some(w_in)) =
            (coord.input_cost_per_million, worker.input_cost_per_million)
            && w_in > c_in
        {
            warnings.push(format!(
                "ANTI-INVERSION WARNING: worker '{}' (${w_in:.2}/1M in) is more expensive than coordinator '{}' (${c_in:.2}/1M in); workers consume ~90% of tokens.",
                worker.model, coord.model
            ));
        }
        let c_lower = coord.model.to_ascii_lowercase();
        let w_lower = worker.model.to_ascii_lowercase();
        if (c_lower.contains("flash") || c_lower.contains("mini") || c_lower.contains("haiku"))
            && !(w_lower.contains("flash") || w_lower.contains("mini") || w_lower.contains("haiku"))
        {
            warnings.push(format!(
                "ANTI-INVERSION WARNING: coordinator '{}' appears to be a flash/mini tier paired over heavier worker '{}'. Pair a frontier coordinator with flash workers.",
                coord.model, worker.model
            ));
        }
        warnings
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_has_zero_hardcoded_models_or_providers() {
        let cfg = Config::default();
        assert_eq!(cfg.orchestration.mode, OrchestrationMode::Solo);
        assert!(cfg.providers.is_empty());
        assert!(cfg.roles.coordinator.is_none());
        assert!(cfg.roles.reviewer.is_none());
        assert!(cfg.roles.worker.is_none());
        assert!(cfg.roles.system1.is_none());
        assert!(cfg.coordinator_binding().is_err());
    }

    #[test]
    fn anti_inversion_catches_weak_coordinator_over_expensive_worker() {
        let mut cfg = Config::default();
        cfg.orchestration.mode = OrchestrationMode::Asymmetric;
        cfg.providers.insert(
            "p".to_owned(),
            ProviderConfig {
                protocol: ProtocolFormat::OpenAiCompatible,
                base_url: "https://example.invalid/v1".to_owned(),
                auth_mode: AuthMode::ApiKey,
                api_key_env: None,
                api_key: None,
                headers: BTreeMap::new(),
                usage_endpoint: None,
                gzip_requests: false,
            },
        );
        cfg.roles.coordinator = Some(RoleBinding {
            provider: "p".to_owned(),
            model: "small-flash".to_owned(),
            effort: Some(ReasoningEffort::Medium),
            context_window: Some(128_000),
            max_output_tokens: Some(8_192),
            input_cost_per_million: Some(0.20),
            cached_input_cost_per_million: Some(0.04),
            output_cost_per_million: Some(0.80),
            always_on_adaptive_thinking: false,
            forbids_sampling_params: false,
            omits_effort_defaults_max: false,
        });
        cfg.roles.worker = Some(RoleBinding {
            provider: "p".to_owned(),
            model: "frontier-pro".to_owned(),
            effort: Some(ReasoningEffort::High),
            context_window: Some(128_000),
            max_output_tokens: Some(8_192),
            input_cost_per_million: Some(5.00),
            cached_input_cost_per_million: Some(1.00),
            output_cost_per_million: Some(15.00),
            always_on_adaptive_thinking: false,
            forbids_sampling_params: false,
            omits_effort_defaults_max: false,
        });
        let warnings = cfg.anti_inversion_warnings();
        assert_eq!(warnings.len(), 2);
    }

    #[test]
    fn config_parses_output_style_and_defaults_to_default() -> Result<()> {
        let omitted: Config = toml::from_str("")?;
        assert_eq!(omitted.output_style, OutputStyle::Default);

        let ste: Config = toml::from_str("output_style = \"ste80\"\n")?;
        assert_eq!(ste.output_style, OutputStyle::Ste80);

        let explicit_default: Config = toml::from_str("output_style = \"default\"\n")?;
        assert_eq!(explicit_default.output_style, OutputStyle::Default);
        Ok(())
    }
}
