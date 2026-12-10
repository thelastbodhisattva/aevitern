use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::path::Path;

use evitern_core::{
    AuthMode, Config, EviternError, OrchestrationMode, ProtocolFormat, ProviderConfig,
    ReasoningEffort, Result, RoleBinding,
};
use evitern_runtime::{ChatMessage, LlmRequest, LlmTransport};

pub const ROLES_GUIDE_TEXT: &str = r#"aevitern Asymmetric 90/10 Role Routing Guide
============================================
Default mode: `solo` (single primary writer, single SQLite WAL timeline, 96-99.5% warm KV reuse).
Opt-in mode:  `asymmetric` (90/10 Frontier Coordinator/Reviewer + Fast Flash Worker).

Why 90/10 works:
  - Workers consume ~90% of tokens on multi-file exploration/execution.
  - Coordinator & Stage-B Reviewer consume ~10% of tokens yet govern constraint fidelity & acceptance.
  - Pairing a frontier coordinator + flash worker cuts cost 55-77% at matched quality.

ANTI-INVERSION RULE:
  NEVER pair a weak/flash coordinator over expensive frontier workers.
  That routes >94% of tokens to the expensive model while lowering quality.

Configure zero-hardcoded bindings via:
  evitern init [--non-interactive ...] [--verify]
  evitern.toml ([providers.<name>], [roles.coordinator|reviewer|worker|system1])
  CLI flags: --coordinator-{provider,model,effort} --reviewer-{provider,model,effort}
             --worker-{provider,model,effort} --system1-{provider,model}
  TUI slash command: /roles
"#;

#[derive(Debug, Clone)]
pub struct InitParams {
    pub config_path: std::path::PathBuf,
    pub non_interactive: bool,
    pub mode: OrchestrationMode,
    pub provider_name: Option<String>,
    pub protocol: Option<ProtocolFormat>,
    pub base_url: Option<String>,
    pub auth_mode: Option<AuthMode>,
    pub api_key_env: Option<String>,
    pub api_key: Option<String>,
    pub usage_endpoint: Option<String>,
    pub coordinator_model: Option<String>,
    pub coordinator_effort: Option<ReasoningEffort>,
    pub reviewer_model: Option<String>,
    pub worker_model: Option<String>,
    pub worker_provider: Option<String>,
    pub worker_base_url: Option<String>,
    pub worker_api_key_env: Option<String>,
    pub system1_model: Option<String>,
    pub system1_base_url: Option<String>,
    pub system1_api_key_env: Option<String>,
    pub verify: bool,
}

pub async fn run_init_wizard(params: InitParams) -> Result<Config> {
    let mut cfg = if params.config_path.exists() {
        Config::load_file(&params.config_path)?
    } else {
        Config::default()
    };

    if params.non_interactive {
        apply_scripted_init(&mut cfg, &params)?;
    } else {
        run_interactive_prompts(&mut cfg, &params)?;
    }

    cfg.validate_structure()?;
    for w in cfg.anti_inversion_warnings() {
        eprintln!("{w}");
    }
    cfg.save_file(&params.config_path)?;
    println!("Saved configuration to {}", params.config_path.display());

    if params.verify {
        verify_coordinator_ping(&cfg).await?;
    }
    Ok(cfg)
}

fn apply_scripted_init(cfg: &mut Config, p: &InitParams) -> Result<()> {
    cfg.orchestration.mode = p.mode;
    let prov_name = p.provider_name.clone().ok_or_else(|| {
        EviternError::Config("--provider is required for non-interactive init".to_owned())
    })?;
    let base_url = p.base_url.clone().ok_or_else(|| {
        EviternError::Config("--base-url is required for non-interactive init".to_owned())
    })?;
    let coord_model = p.coordinator_model.clone().ok_or_else(|| {
        EviternError::Config("--coordinator-model is required for non-interactive init".to_owned())
    })?;

    cfg.providers.insert(
        prov_name.clone(),
        ProviderConfig {
            protocol: p.protocol.unwrap_or(ProtocolFormat::OpenAiCompatible),
            base_url,
            auth_mode: p.auth_mode.unwrap_or(AuthMode::ApiKey),
            api_key_env: p.api_key_env.clone(),
            api_key: p.api_key.clone(),
            headers: BTreeMap::new(),
            usage_endpoint: p.usage_endpoint.clone(),
            gzip_requests: false,
        },
    );
    cfg.roles.coordinator = Some(make_role(
        prov_name.clone(),
        coord_model,
        p.coordinator_effort,
    ));
    if let Some(ref rev_m) = p.reviewer_model {
        cfg.roles.reviewer = Some(make_role(
            prov_name.clone(),
            rev_m.clone(),
            p.coordinator_effort,
        ));
    }
    if let Some(ref wm) = p.worker_model {
        let w_prov = if let Some(ref wurl) = p.worker_base_url {
            let name = p
                .worker_provider
                .clone()
                .unwrap_or_else(|| format!("{prov_name}-worker"));
            cfg.providers.insert(
                name.clone(),
                ProviderConfig {
                    protocol: ProtocolFormat::OpenAiCompatible,
                    base_url: wurl.clone(),
                    auth_mode: AuthMode::ApiKey,
                    api_key_env: p.worker_api_key_env.clone(),
                    api_key: None,
                    headers: BTreeMap::new(),
                    usage_endpoint: None,
                    gzip_requests: false,
                },
            );
            name
        } else {
            p.worker_provider
                .clone()
                .unwrap_or_else(|| prov_name.clone())
        };
        cfg.roles.worker = Some(make_role(w_prov, wm.clone(), Some(ReasoningEffort::Medium)));
    }
    if let (Some(s1_m), Some(s1_url)) = (&p.system1_model, &p.system1_base_url) {
        let name = "system1".to_owned();
        cfg.providers.insert(
            name.clone(),
            ProviderConfig {
                protocol: ProtocolFormat::OpenAiCompatible,
                base_url: s1_url.clone(),
                auth_mode: AuthMode::ApiKey,
                api_key_env: p.system1_api_key_env.clone(),
                api_key: None,
                headers: BTreeMap::new(),
                usage_endpoint: None,
                gzip_requests: false,
            },
        );
        cfg.roles.system1 = Some(make_role(name, s1_m.clone(), None));
    }
    Ok(())
}

fn run_interactive_prompts(cfg: &mut Config, p: &InitParams) -> Result<()> {
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut stdout = io::stdout();

    writeln!(
        stdout,
        "evitern setup — provider-agnostic configuration (zero hardcoded models)"
    )?;
    let mode_raw = prompt_line(
        &mut reader,
        &mut stdout,
        "Orchestration mode [solo/asymmetric] (default: solo): ",
    )?;
    cfg.orchestration.mode = if mode_raw.eq_ignore_ascii_case("asymmetric") {
        OrchestrationMode::Asymmetric
    } else {
        OrchestrationMode::Solo
    };

    let prov_name = prompt_required(
        &mut reader,
        &mut stdout,
        "Primary provider name (e.g. openai, anthropic, custom): ",
    )?;
    let proto_raw = prompt_line(
        &mut reader,
        &mut stdout,
        "Protocol [openai/anthropic] (default: openai): ",
    )?;
    let protocol = if proto_raw.eq_ignore_ascii_case("anthropic") {
        ProtocolFormat::AnthropicCompatible
    } else {
        ProtocolFormat::OpenAiCompatible
    };
    let base_url = prompt_required(
        &mut reader,
        &mut stdout,
        "Base URL (e.g. https://api.provider.example/v1): ",
    )?;
    let auth_raw = prompt_line(
        &mut reader,
        &mut stdout,
        "Auth mode [api_key/oauth/none] (default: api_key): ",
    )?;
    let auth_mode = match auth_raw.to_ascii_lowercase().as_str() {
        "oauth" => AuthMode::OAuth,
        "none" => AuthMode::None,
        _ => AuthMode::ApiKey,
    };
    let api_key_env = if auth_mode != AuthMode::None {
        let env_in = prompt_line(
            &mut reader,
            &mut stdout,
            "Env var holding API key / OAuth token: ",
        )?;
        if env_in.is_empty() {
            None
        } else {
            Some(env_in)
        }
    } else {
        None
    };
    let usage_in = prompt_line(
        &mut reader,
        &mut stdout,
        "Optional usage quota endpoint (e.g. /v1/usage, blank to skip): ",
    )?;
    let usage_endpoint = if usage_in.is_empty() {
        None
    } else {
        Some(usage_in)
    };

    cfg.providers.insert(
        prov_name.clone(),
        ProviderConfig {
            protocol,
            base_url,
            auth_mode,
            api_key_env,
            api_key: p.api_key.clone(),
            headers: BTreeMap::new(),
            usage_endpoint,
            gzip_requests: false,
        },
    );

    let coord_model = prompt_required(&mut reader, &mut stdout, "Coordinator model ID: ")?;
    let eff_raw = prompt_line(
        &mut reader,
        &mut stdout,
        "Coordinator effort [low/medium/high/xhigh/max] (blank=none): ",
    )?;
    let coord_eff = if eff_raw.is_empty() {
        None
    } else {
        Some(ReasoningEffort::parse(&eff_raw)?)
    };
    cfg.roles.coordinator = Some(make_role(prov_name.clone(), coord_model, coord_eff));

    if cfg.orchestration.mode == OrchestrationMode::Asymmetric {
        writeln!(
            stdout,
            "Asymmetric 90/10 tip: pair a frontier coordinator/reviewer with a fast flash worker (never invert)."
        )?;
        let worker_model =
            prompt_required(&mut reader, &mut stdout, "Worker model ID (flash tier): ")?;
        cfg.roles.worker = Some(make_role(
            prov_name,
            worker_model,
            Some(ReasoningEffort::Medium),
        ));
    }
    Ok(())
}

fn prompt_line<R: BufRead, W: Write>(reader: &mut R, out: &mut W, label: &str) -> Result<String> {
    write!(out, "{label}")?;
    out.flush()?;
    let mut buf = String::new();
    let _ = reader.read_line(&mut buf)?;
    Ok(buf.trim().to_owned())
}

fn prompt_required<R: BufRead, W: Write>(
    reader: &mut R,
    out: &mut W,
    label: &str,
) -> Result<String> {
    let val = prompt_line(reader, out, label)?;
    if val.is_empty() {
        return Err(EviternError::Config(format!(
            "missing required value for '{label}'"
        )));
    }
    Ok(val)
}

fn make_role(provider: String, model: String, effort: Option<ReasoningEffort>) -> RoleBinding {
    RoleBinding {
        provider,
        model,
        effort,
        context_window: None,
        max_output_tokens: None,
        input_cost_per_million: None,
        cached_input_cost_per_million: None,
        output_cost_per_million: None,
        always_on_adaptive_thinking: false,
        forbids_sampling_params: false,
        omits_effort_defaults_max: false,
    }
}

/// Minimal `--verify` live ping (`max_tokens: 64`) confirming wire reachability.
pub async fn verify_coordinator_ping(cfg: &Config) -> Result<()> {
    let role = cfg.coordinator_binding()?;
    let provider = cfg
        .providers
        .get(&role.provider)
        .ok_or_else(|| EviternError::UnknownProvider(role.provider.clone()))?;
    let key = cfg.resolve_api_key(&role.provider)?;
    let transport = LlmTransport::new()?;
    let req = LlmRequest {
        messages: vec![ChatMessage {
            role: "user".to_owned(),
            content: "Reply with the single word: pong".to_owned(),
        }],
        tools: None,
        prompt_cache_key: None,
        max_tokens: 64,
        temperature: None,
        top_p: None,
        stream: false,
        prior_reasoning: Vec::new(),
        retry_bump: false,
    };
    let resp = transport
        .send(provider, role, key.as_deref(), &req, None)
        .await?;
    println!(
        "Live verify OK (HTTP {}): model='{}', reply='{}', in={} tok, out={} tok, wall={:.2}s",
        resp.raw_status,
        role.model,
        resp.text.trim(),
        resp.usage.prompt_tokens,
        resp.usage.output_tokens,
        resp.throughput.total_wall_s
    );
    Ok(())
}

pub fn load_or_default_config(path: &Path) -> Result<Config> {
    if path.exists() {
        Config::load_file(path)
    } else {
        Ok(Config::default())
    }
}
