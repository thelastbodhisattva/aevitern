mod chaos;
mod tui;
mod wizard;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand, ValueEnum};

use evitern_core::{
    AuthMode, BUILTIN_SYSTEM_PROMPT, Config, DurableStepLedger, EviternError, GcdDetector,
    McpRegistry, OrchestrationMode, OutputStyle, PrefixBlock, PromptEnvelope, ProtocolFormat,
    ProviderConfig, ReasoningEffort, Result, RoleBinding, StickyKeyPool, TurnUsage, WarmupState,
    compute_kv_metrics,
};
use evitern_runtime::{
    ChatMessage, CodemodeConfig, CodemodeEngine, DeadlineWatch, LlmRequest, LlmTransport,
    System1Client, verifier::run_two_stage_verifier,
};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliMode {
    Solo,
    Asymmetric,
}

impl From<CliMode> for OrchestrationMode {
    fn from(m: CliMode) -> Self {
        match m {
            CliMode::Solo => Self::Solo,
            CliMode::Asymmetric => Self::Asymmetric,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliOutputStyle {
    Default,
    Ste80,
}

impl From<CliOutputStyle> for OutputStyle {
    fn from(s: CliOutputStyle) -> Self {
        match s {
            CliOutputStyle::Default => Self::Default,
            CliOutputStyle::Ste80 => Self::Ste80,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliProtocol {
    Openai,
    Anthropic,
}

impl From<CliProtocol> for ProtocolFormat {
    fn from(p: CliProtocol) -> Self {
        match p {
            CliProtocol::Openai => Self::OpenAiCompatible,
            CliProtocol::Anthropic => Self::AnthropicCompatible,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "evitern",
    version,
    about = "aevitern: minimalist, KV-cache-optimal, crash-durable Rust TUI coding-agent harness"
)]
struct Cli {
    #[arg(long, default_value = "evitern.toml")]
    config: PathBuf,

    #[arg(long, value_enum)]
    orchestration_mode: Option<CliMode>,

    #[arg(long, value_enum)]
    output_style: Option<CliOutputStyle>,

    #[arg(long)]
    coordinator_provider: Option<String>,
    #[arg(long)]
    coordinator_model: Option<String>,
    #[arg(long)]
    coordinator_effort: Option<String>,

    #[arg(long)]
    reviewer_provider: Option<String>,
    #[arg(long)]
    reviewer_model: Option<String>,
    #[arg(long)]
    reviewer_effort: Option<String>,

    #[arg(long)]
    worker_provider: Option<String>,
    #[arg(long)]
    worker_model: Option<String>,
    #[arg(long)]
    worker_effort: Option<String>,

    #[arg(long)]
    system1_provider: Option<String>,
    #[arg(long)]
    system1_model: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, clap::Args)]
struct InitArgs {
    #[arg(long)]
    non_interactive: bool,
    #[arg(long, value_enum, default_value = "solo")]
    mode: CliMode,
    #[arg(long)]
    provider: Option<String>,
    #[arg(long, value_enum)]
    protocol: Option<CliProtocol>,
    #[arg(long)]
    base_url: Option<String>,
    #[arg(long)]
    api_key_env: Option<String>,
    #[arg(long)]
    api_key: Option<String>,
    #[arg(long)]
    usage_endpoint: Option<String>,
    #[arg(long)]
    coordinator_model: Option<String>,
    #[arg(long)]
    coordinator_effort: Option<String>,
    #[arg(long)]
    reviewer_model: Option<String>,
    #[arg(long)]
    worker_model: Option<String>,
    #[arg(long)]
    worker_provider: Option<String>,
    #[arg(long)]
    worker_base_url: Option<String>,
    #[arg(long)]
    worker_api_key_env: Option<String>,
    #[arg(long)]
    system1_model: Option<String>,
    #[arg(long)]
    system1_base_url: Option<String>,
    #[arg(long)]
    system1_api_key_env: Option<String>,
    #[arg(long)]
    verify: bool,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Interactive or scripted provider-agnostic setup wizard
    #[command(alias = "setup")]
    Init(Box<InitArgs>),
    /// Show configured roles or print the 90/10 asymmetric routing guide
    Roles {
        #[arg(long)]
        guide: bool,
    },
    /// Launch the minimalist Ratatui TUI HUD
    Tui {
        #[arg(long, default_value = ".evitern/ledger.sqlite")]
        db: PathBuf,
    },
    /// Execute a single QuickJS codemode script directly against the host workspace
    Codemode {
        #[arg(long)]
        code: String,
        #[arg(long, default_value = ".")]
        workspace: PathBuf,
    },
    /// Run Stage-A / Stage-B verification gate on a workspace repository
    Verify {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        test_cmd: String,
        #[arg(long, default_value = "Verify repository patch")]
        problem: String,
        #[arg(long, default_value_t = 120)]
        timeout_s: u64,
    },
    /// Run live wire KV-cache, GCD, swarm fan-out, sustained decode, and System-1 probes
    Probe {
        #[arg(long)]
        base_url: String,
        #[arg(long)]
        model: String,
        #[arg(long)]
        api_key_env: String,
        #[arg(long, value_enum, default_value = "openai")]
        protocol: CliProtocol,
        #[arg(long)]
        kind: String,
        #[arg(long, default_value_t = 55_000)]
        seed_tokens: usize,
        #[arg(long, default_value_t = 5)]
        turns: usize,
        #[arg(long, default_value_t = 3)]
        workers: usize,
        #[arg(long)]
        effort: Option<String>,
        #[arg(long)]
        forbids_sampling_params: bool,
        #[arg(long = "header")]
        headers: Vec<String>,
    },
    /// Run Phase 2 real OS chaos harnesses
    Chaos {
        #[command(subcommand)]
        kind: ChaosCommands,
    },
}

#[derive(Debug, Subcommand)]
enum ChaosCommands {
    Sigkill {
        #[arg(long, default_value_t = 500)]
        iterations: usize,
    },
    #[command(hide = true)]
    SigkillWorker {
        #[arg(long)]
        db: PathBuf,
        #[arg(long)]
        log: PathBuf,
        #[arg(long)]
        call_id: String,
        #[arg(long)]
        crash_point: String,
    },
    Deadline,
    WindowFreeze,
}

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let cli = Cli::parse();
    let mut cfg = wizard::load_or_default_config(&cli.config)?;
    apply_cli_overrides(&mut cfg, &cli)?;

    match cli.command {
        Commands::Init(args) => {
            let InitArgs {
                non_interactive,
                mode,
                provider,
                protocol,
                base_url,
                api_key_env,
                api_key,
                usage_endpoint,
                coordinator_model,
                coordinator_effort,
                reviewer_model,
                worker_model,
                worker_provider,
                worker_base_url,
                worker_api_key_env,
                system1_model,
                system1_base_url,
                system1_api_key_env,
                verify,
            } = *args;
            let eff = match coordinator_effort {
                Some(ref raw) => Some(ReasoningEffort::parse(raw)?),
                None => None,
            };
            let _ = wizard::run_init_wizard(wizard::InitParams {
                config_path: cli.config,
                non_interactive,
                mode: mode.into(),
                provider_name: provider,
                protocol: protocol.map(Into::into),
                base_url,
                auth_mode: Some(AuthMode::ApiKey),
                api_key_env,
                api_key,
                usage_endpoint,
                coordinator_model,
                coordinator_effort: eff,
                reviewer_model,
                worker_model,
                worker_provider,
                worker_base_url,
                worker_api_key_env,
                system1_model,
                system1_base_url,
                system1_api_key_env,
                verify,
            })
            .await?;
        }
        Commands::Roles { guide } => {
            if guide {
                println!("{}", wizard::ROLES_GUIDE_TEXT);
            } else {
                println!("{}", serde_json::to_string_pretty(&cfg.roles)?);
                for w in cfg.anti_inversion_warnings() {
                    eprintln!("{w}");
                }
            }
        }
        Commands::Tui { db } => {
            let mut ledger = DurableStepLedger::open(&db)?;
            tui::run_tui_loop(&cfg, &mut ledger)?;
        }
        Commands::Codemode { code, workspace } => {
            let reg = McpRegistry::new(200_000)?;
            let s1 = build_system1_client(&cfg)?;
            let engine = CodemodeEngine::new(CodemodeConfig::for_workspace(workspace), reg, s1)?;
            let res = engine.eval_script(&code)?;
            println!("{}", serde_json::to_string_pretty(&res)?);
        }
        Commands::Verify {
            repo,
            test_cmd,
            problem,
            timeout_s,
        } => {
            let mut ledger = DurableStepLedger::open_in_memory()?;
            ledger.admit_session("verify", "verify-req", "h0")?;
            let dl = DeadlineWatch::with_timeout(Duration::from_secs(timeout_s));
            let outcome = run_two_stage_verifier(
                &repo,
                &ledger,
                "verify",
                &problem,
                &test_cmd,
                timeout_s,
                None,
                Some(&dl),
            )
            .await?;
            println!("{}", serde_json::to_string_pretty(&outcome)?);
            if !outcome.approved {
                return Err(EviternError::VerifierRejected(
                    "two-stage verifier rejected patch".to_owned(),
                ));
            }
        }
        Commands::Probe {
            base_url,
            model,
            api_key_env,
            protocol,
            kind,
            seed_tokens,
            turns,
            workers,
            effort,
            forbids_sampling_params,
            headers,
        } => {
            run_live_probe(
                &base_url,
                &model,
                &api_key_env,
                protocol.into(),
                &kind,
                seed_tokens,
                turns,
                workers,
                effort.as_deref(),
                forbids_sampling_params,
                &headers,
            )
            .await?;
        }
        Commands::Chaos { kind } => match kind {
            ChaosCommands::Sigkill { iterations } => {
                let rep = chaos::run_sigkill_chaos(iterations)?;
                println!("{}", serde_json::to_string_pretty(&rep)?);
                if rep.duplicate_non_idempotent_effects > 0
                    || rep.sqlite_integrity_failures > 0
                    || rep.prefix_sha256_mismatches > 0
                {
                    return Err(EviternError::Runtime(
                        "SIGKILL chaos check failed".to_owned(),
                    ));
                }
            }
            ChaosCommands::SigkillWorker {
                db,
                log,
                call_id,
                crash_point,
            } => {
                chaos::run_sigkill_child_worker(&db, &log, &call_id, &crash_point)?;
            }
            ChaosCommands::Deadline => {
                let rep = chaos::run_deadline_chaos().await?;
                println!("{}", serde_json::to_string_pretty(&rep)?);
                if !rep.passed {
                    return Err(EviternError::Runtime(
                        "deadline chaos check failed".to_owned(),
                    ));
                }
            }
            ChaosCommands::WindowFreeze => {
                let rep = chaos::run_window_freeze_chaos()?;
                println!("{}", serde_json::to_string_pretty(&rep)?);
                if !rep.passed {
                    return Err(EviternError::Runtime(
                        "window-freeze chaos check failed".to_owned(),
                    ));
                }
            }
        },
    }
    Ok(())
}

fn apply_cli_overrides(cfg: &mut Config, cli: &Cli) -> Result<()> {
    if let Some(m) = cli.orchestration_mode {
        cfg.orchestration.mode = m.into();
    }
    if let Some(style) = cli.output_style {
        cfg.output_style = style.into();
    }
    override_role(
        &mut cfg.roles.coordinator,
        cli.coordinator_provider.as_deref(),
        cli.coordinator_model.as_deref(),
        cli.coordinator_effort.as_deref(),
    )?;
    override_role(
        &mut cfg.roles.reviewer,
        cli.reviewer_provider.as_deref(),
        cli.reviewer_model.as_deref(),
        cli.reviewer_effort.as_deref(),
    )?;
    override_role(
        &mut cfg.roles.worker,
        cli.worker_provider.as_deref(),
        cli.worker_model.as_deref(),
        cli.worker_effort.as_deref(),
    )?;
    override_role(
        &mut cfg.roles.system1,
        cli.system1_provider.as_deref(),
        cli.system1_model.as_deref(),
        None,
    )?;
    Ok(())
}

fn override_role(
    slot: &mut Option<RoleBinding>,
    provider: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<()> {
    if provider.is_none() && model.is_none() && effort.is_none() {
        return Ok(());
    }
    let parsed_effort = match effort {
        Some(e) => Some(ReasoningEffort::parse(e)?),
        None => None,
    };
    match slot {
        Some(existing) => {
            if let Some(p) = provider {
                existing.provider = p.to_owned();
            }
            if let Some(m) = model {
                existing.model = m.to_owned();
            }
            if parsed_effort.is_some() {
                existing.effort = parsed_effort;
            }
        }
        None => {
            let p = provider.ok_or_else(|| {
                EviternError::Config(
                    "CLI role override requires both provider and model".to_owned(),
                )
            })?;
            let m = model.ok_or_else(|| {
                EviternError::Config(
                    "CLI role override requires both provider and model".to_owned(),
                )
            })?;
            *slot = Some(RoleBinding {
                provider: p.to_owned(),
                model: m.to_owned(),
                effort: parsed_effort,
                context_window: None,
                max_output_tokens: None,
                input_cost_per_million: None,
                cached_input_cost_per_million: None,
                output_cost_per_million: None,
                always_on_adaptive_thinking: false,
                forbids_sampling_params: false,
                omits_effort_defaults_max: false,
            });
        }
    }
    Ok(())
}

fn build_system1_client(cfg: &Config) -> Result<Option<System1Client>> {
    let Some(role) = cfg.roles.system1.clone() else {
        return Ok(None);
    };
    let provider = cfg
        .providers
        .get(&role.provider)
        .ok_or_else(|| EviternError::UnknownProvider(role.provider.clone()))?
        .clone();
    let key = cfg.resolve_api_key(&role.provider)?;
    Ok(Some(System1Client::new(
        LlmTransport::new()?,
        provider,
        role,
        key,
        4,
    )))
}

#[expect(
    clippy::too_many_arguments,
    reason = "explicit zero-hardcoded live probe CLI params"
)]
async fn run_live_probe(
    base_url: &str,
    model: &str,
    api_key_env: &str,
    protocol: ProtocolFormat,
    kind: &str,
    seed_tokens: usize,
    turns: usize,
    workers: usize,
    effort_raw: Option<&str>,
    forbids_sampling_params: bool,
    raw_headers: &[String],
) -> Result<()> {
    let api_key = std::env::var(api_key_env).map_err(|_| {
        EviternError::Config(format!(
            "environment variable '{api_key_env}' not set for live probe"
        ))
    })?;
    let mut header_map = BTreeMap::new();
    for entry in raw_headers {
        let Some((k, v)) = entry.split_once('=') else {
            return Err(EviternError::Config(format!(
                "invalid --header '{entry}'; expected KEY=VAL"
            )));
        };
        header_map.insert(k.trim().to_owned(), v.trim().to_owned());
    }
    let effort = match effort_raw {
        Some(e) => Some(ReasoningEffort::parse(e)?),
        None => None,
    };
    let provider = ProviderConfig {
        protocol,
        base_url: base_url.to_owned(),
        auth_mode: AuthMode::ApiKey,
        api_key_env: Some(api_key_env.to_owned()),
        api_key: None,
        headers: header_map,
        usage_endpoint: None,
        gzip_requests: false,
    };
    let role = RoleBinding {
        provider: "probe".to_owned(),
        model: model.to_owned(),
        effort,
        context_window: Some(1_000_000),
        max_output_tokens: Some(128_000),
        input_cost_per_million: None,
        cached_input_cost_per_million: None,
        output_cost_per_million: None,
        always_on_adaptive_thinking: false,
        forbids_sampling_params,
        omits_effort_defaults_max: false,
    };
    let transport = LlmTransport::new()?;
    let session_id = format!("probe-{}", uuid::Uuid::now_v7());

    // Build deterministic synthetic technical corpus (~seed_tokens tokens, ~4 chars/token)
    let mut corpus = String::with_capacity(seed_tokens * 4);
    for i in 0..(seed_tokens / 16).max(1) {
        use std::fmt::Write as _;
        let _ = writeln!(
            &mut corpus,
            "module_entry_{i:05}: invariant_check(epoch={i}, wal_sync=FULL, cas_blake3=verified, status=stable)"
        );
    }

    let env = PromptEnvelope {
        session_id: session_id.clone(),
        epoch_id: 1,
        tools_json: "[]".to_owned(),
        system_prompt: format!("{BUILTIN_SYSTEM_PROMPT}\n\nReference corpus:\n{corpus}"),
        frozen_memory_view: String::new(),
        sealed_optchat_blocks: vec![PrefixBlock {
            label: "seed".to_owned(),
            content: "seed_ready".to_owned(),
        }],
        raw_followup: vec![],
    };
    let pool = StickyKeyPool::new(session_id.clone(), 1, env.epoch_header_sha256(), 4)?;
    let cache_key = pool.prompt_cache_key().to_owned();

    match kind {
        "seeded-kv" | "cold-kv" => {
            let mut messages = vec![ChatMessage {
                role: "system".to_owned(),
                content: env.system_prompt.clone(),
            }];
            let mut usages: Vec<TurnUsage> = Vec::new();
            let mut gcd = GcdDetector::new(1);
            for t in 0..turns {
                messages.push(ChatMessage {
                    role: "user".to_owned(),
                    content: format!("Turn {t}: Reply with exactly 'ACK-{t}' and nothing else."),
                });
                let req = LlmRequest {
                    messages: messages.clone(),
                    tools: None,
                    prompt_cache_key: Some(cache_key.clone()),
                    max_tokens: 32,
                    temperature: None,
                    top_p: None,
                    stream: true,
                    prior_reasoning: Vec::new(),
                    retry_bump: false,
                };
                let resp = transport
                    .send(&provider, &role, Some(&api_key), &req, None)
                    .await?;
                gcd.observe(resp.usage.cached_tokens);
                usages.push(resp.usage);
                messages.push(ChatMessage {
                    role: "assistant".to_owned(),
                    content: resp.text,
                });
                if t == 0 {
                    // Wait brief propagation stagger after cold prefill
                    tokio::time::sleep(Duration::from_millis(1_500)).await;
                }
            }
            let metrics = compute_kv_metrics(&usages);
            let out = serde_json::json!({
                "probe": kind,
                "model": model,
                "turns": usages,
                "raw_warm_kv_hit_pct": metrics.raw_warm_kv_hit_ratio * 100.0,
                "discrete_ceiling_pct": metrics.discrete_ceiling_ratio * 100.0,
                "kv_efficiency_pct": metrics.kv_efficiency_ratio * 100.0,
                "closed_form_ceiling_pct": metrics.closed_form_cold_start_ceiling * 100.0,
                "gcd_state": gcd.state(),
                "gcd_page_size": gcd.detected_page_size(),
                "prompt_cache_key": cache_key
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        "swarm-fanout" => {
            // Single-flight prefix warmup (cold_prefill_calls == 1) + propagation stagger
            let warming = WarmupState::Cold.start_single_flight("warmup-0".to_owned())?;
            let warm_req = LlmRequest {
                messages: vec![
                    ChatMessage {
                        role: "system".to_owned(),
                        content: env.system_prompt.clone(),
                    },
                    ChatMessage {
                        role: "user".to_owned(),
                        content: "Warmup ping. Reply: WARM".to_owned(),
                    },
                ],
                tools: None,
                prompt_cache_key: Some(cache_key.clone()),
                max_tokens: 16,
                temperature: None,
                top_p: None,
                stream: false,
                prior_reasoning: Vec::new(),
                retry_bump: false,
            };
            let warm_resp = transport
                .send(&provider, &role, Some(&api_key), &warm_req, None)
                .await?;
            let warm_state = warming.complete_warmup(env.prefix_sha256())?;
            let mut handles = Vec::new();
            for idx in 0..workers {
                let stagger = WarmupState::propagation_stagger_ms(idx);
                let tr = transport.clone();
                let pr = provider.clone();
                let rl = role.clone();
                let ak = api_key.clone();
                let sys = env.system_prompt.clone();
                let ck = cache_key.clone();
                handles.push(tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(stagger)).await;
                    let req = LlmRequest {
                        messages: vec![
                            ChatMessage {
                                role: "system".to_owned(),
                                content: sys,
                            },
                            ChatMessage {
                                role: "user".to_owned(),
                                content: format!(
                                    "Read-only worker {idx}: confirm entry_{idx:05} with 3 words."
                                ),
                            },
                        ],
                        tools: None,
                        prompt_cache_key: Some(ck),
                        max_tokens: 32,
                        temperature: None,
                        top_p: None,
                        stream: false,
                        prior_reasoning: Vec::new(),
                        retry_bump: false,
                    };
                    tr.send(&pr, &rl, Some(&ak), &req, None).await
                }));
            }
            let mut worker_usages = Vec::new();
            for h in handles {
                let r = h
                    .await
                    .map_err(|e| EviternError::Runtime(format!("worker join: {e}")))??;
                worker_usages.push(r.usage);
            }
            let total_p: u64 = worker_usages.iter().map(|u| u.prompt_tokens).sum();
            let total_c: u64 = worker_usages.iter().map(|u| u.cached_tokens).sum();
            let hit_pct = if total_p > 0 {
                (total_c as f64 / total_p as f64) * 100.0
            } else {
                0.0
            };
            let out = serde_json::json!({
                "probe": "swarm-fanout",
                "warmup_state": warm_state,
                "warmup_usage": warm_resp.usage,
                "worker_usages": worker_usages,
                "swarm_warm_kv_hit_pct": hit_pct,
                "cold_prefill_calls": 1
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        "sustained-decode" => {
            let started = Instant::now();
            let req = LlmRequest {
                messages: vec![ChatMessage {
                    role: "user".to_owned(),
                    content: "Write a thorough, numbered 1,600-word Rust systems engineering checklist covering SQLite WAL durability, BLAKE3 content-addressed storage, HTTP/2 keep-alive, and formal TLA+ invariants. Output plain numbered prose with detailed technical explanations and no pauses.".to_owned(),
                }],
                tools: None,
                prompt_cache_key: None,
                max_tokens: 3_072,
                temperature: None,
                top_p: None,
                stream: true,
                prior_reasoning: Vec::new(),
                retry_bump: false,
            };
            let resp = transport
                .send(&provider, &role, Some(&api_key), &req, None)
                .await?;
            let out = serde_json::json!({
                "probe": "sustained-decode",
                "model": model,
                "usage": resp.usage,
                "throughput": resp.throughput,
                "wall_ms": started.elapsed().as_millis() as u64,
                "finish_reason": resp.finish_reason
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        "system1" => {
            let s1 = System1Client::new(transport, provider, role, Some(api_key), 4);
            let items: Vec<String> = (0..24)
                .map(|i| {
                    if i == 7 || i == 19 {
                        format!(
                            "src/ledger.rs:{i}: ERROR duplicate tool effect on SIGKILL recovery"
                        )
                    } else {
                        format!("docs/notes_{i}.md:{i}: ordinary comment line")
                    }
                })
                .collect();
            let res = s1
                .classify(
                    "Filter 24 grep hits to ONLY crash-recovery bug matches",
                    &items,
                    None,
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&res)?);
        }
        other => {
            return Err(EviternError::Config(format!(
                "unknown probe kind '{other}'; expected seeded-kv|cold-kv|swarm-fanout|sustained-decode|system1"
            )));
        }
    }
    Ok(())
}
