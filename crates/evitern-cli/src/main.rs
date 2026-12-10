mod chaos;
mod tui;
mod wizard;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};

use evitern_core::{
    AuthMode, BUILTIN_SYSTEM_PROMPT, DurableStepLedger, EviternError, GcdDetector, McpRegistry,
    OrchestrationMode, OutputStyle, PrefixBlock, PromptEnvelope, ProtocolFormat, ProviderConfig,
    ReasoningEffort, Result, RoleBinding, StickyKeyPool, WarmupState, compute_kv_metrics,
    unique_id,
};
use evitern_runtime::{
    ChatMessage, CodemodeConfig, CodemodeEngine, DeadlineWatch, LlmRequest, LlmTransport,
    System1Client, verifier::run_two_stage_verifier,
};

pub(crate) fn parse_mode(s: &str) -> Result<OrchestrationMode> {
    match s.to_ascii_lowercase().as_str() {
        "solo" => Ok(OrchestrationMode::Solo),
        "asymmetric" => Ok(OrchestrationMode::Asymmetric),
        o => Err(EviternError::Config(format!("invalid mode '{o}'"))),
    }
}

pub(crate) fn parse_style(s: &str) -> Result<OutputStyle> {
    match s.to_ascii_lowercase().as_str() {
        "default" => Ok(OutputStyle::Default),
        "ste80" => Ok(OutputStyle::Ste80),
        o => Err(EviternError::Config(format!("invalid output_style '{o}'"))),
    }
}

pub(crate) fn parse_proto(s: &str) -> Result<ProtocolFormat> {
    match s.to_ascii_lowercase().as_str() {
        "openai" => Ok(ProtocolFormat::OpenAiCompatible),
        "anthropic" => Ok(ProtocolFormat::AnthropicCompatible),
        o => Err(EviternError::Config(format!("invalid protocol '{o}'"))),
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
    #[arg(long)]
    orchestration_mode: Option<String>,
    #[arg(long)]
    output_style: Option<String>,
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
pub(crate) struct InitArgs {
    #[arg(long)]
    pub(crate) non_interactive: bool,
    #[arg(long, default_value = "solo")]
    pub(crate) mode: String,
    #[arg(long)]
    pub(crate) provider: Option<String>,
    #[arg(long)]
    pub(crate) protocol: Option<String>,
    #[arg(long)]
    pub(crate) base_url: Option<String>,
    #[arg(long)]
    pub(crate) api_key_env: Option<String>,
    #[arg(long)]
    pub(crate) api_key: Option<String>,
    #[arg(long)]
    pub(crate) usage_endpoint: Option<String>,
    #[arg(long)]
    pub(crate) coordinator_model: Option<String>,
    #[arg(long)]
    pub(crate) coordinator_effort: Option<String>,
    #[arg(long)]
    pub(crate) reviewer_model: Option<String>,
    #[arg(long)]
    pub(crate) worker_model: Option<String>,
    #[arg(long)]
    pub(crate) worker_provider: Option<String>,
    #[arg(long)]
    pub(crate) worker_base_url: Option<String>,
    #[arg(long)]
    pub(crate) worker_api_key_env: Option<String>,
    #[arg(long)]
    pub(crate) system1_model: Option<String>,
    #[arg(long)]
    pub(crate) system1_base_url: Option<String>,
    #[arg(long)]
    pub(crate) system1_api_key_env: Option<String>,
    #[arg(long)]
    pub(crate) verify: bool,
}

#[derive(Debug, clap::Args)]
struct ProbeArgs {
    #[arg(long)]
    base_url: String,
    #[arg(long)]
    model: String,
    #[arg(long)]
    api_key_env: String,
    #[arg(long, default_value = "openai")]
    protocol: String,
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
}

#[derive(Debug, Subcommand)]
enum Commands {
    #[command(alias = "setup")]
    Init(Box<InitArgs>),
    Roles {
        #[arg(long)]
        guide: bool,
    },
    Tui {
        #[arg(long, default_value = ".evitern/ledger.sqlite")]
        db: PathBuf,
    },
    Codemode {
        #[arg(long)]
        code: String,
        #[arg(long, default_value = ".")]
        workspace: PathBuf,
    },
    Verify {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        test_cmd: String,
        #[arg(long, default_value = "Verify patch")]
        problem: String,
        #[arg(long, default_value_t = 120)]
        timeout_s: u64,
    },
    Probe(Box<ProbeArgs>),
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
    if let Some(m) = &cli.orchestration_mode {
        cfg.orchestration.mode = parse_mode(m)?;
    }
    if let Some(s) = &cli.output_style {
        cfg.output_style = parse_style(s)?;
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
    match cli.command {
        Commands::Init(args) => {
            let _ = wizard::run_init_wizard(&cli.config, *args).await?;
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
        Commands::Tui { db } => tui::run_tui_loop(&cfg, &mut DurableStepLedger::open(&db)?)?,
        Commands::Codemode { code, workspace } => {
            let s1 = cfg
                .roles
                .system1
                .clone()
                .map(|r| -> Result<_> {
                    let p = cfg
                        .providers
                        .get(&r.provider)
                        .ok_or_else(|| EviternError::UnknownProvider(r.provider.clone()))?
                        .clone();
                    Ok(System1Client::new(
                        LlmTransport::new()?,
                        p,
                        r.clone(),
                        cfg.resolve_api_key(&r.provider)?,
                        4,
                    ))
                })
                .transpose()?;
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &CodemodeEngine::new(
                        CodemodeConfig::for_workspace(workspace),
                        McpRegistry::new(200_000)?,
                        s1
                    )?
                    .eval_script(&code)?
                )?
            );
        }
        Commands::Verify {
            repo,
            test_cmd,
            problem,
            timeout_s,
        } => {
            let mut l = DurableStepLedger::open_in_memory()?;
            l.admit_session("verify", "verify-req", "h0")?;
            let out = run_two_stage_verifier(
                &repo,
                &l,
                "verify",
                &problem,
                &test_cmd,
                timeout_s,
                None,
                Some(&DeadlineWatch::with_timeout(Duration::from_secs(timeout_s))),
            )
            .await?;
            println!("{}", serde_json::to_string_pretty(&out)?);
            if !out.approved {
                return Err(EviternError::VerifierRejected(
                    "verifier rejected patch".into(),
                ));
            }
        }
        Commands::Probe(args) => run_live_probe(*args).await?,
        Commands::Chaos { kind } => match kind {
            ChaosCommands::Sigkill { iterations } => {
                let r = chaos::run_sigkill_chaos(iterations)?;
                println!("{}", serde_json::to_string_pretty(&r)?);
                if r.duplicate_non_idempotent_effects > 0
                    || r.sqlite_integrity_failures > 0
                    || r.prefix_sha256_mismatches > 0
                {
                    return Err(EviternError::Runtime("SIGKILL chaos failed".into()));
                }
            }
            ChaosCommands::SigkillWorker {
                db,
                log,
                call_id,
                crash_point,
            } => chaos::run_sigkill_child_worker(&db, &log, &call_id, &crash_point)?,
            ChaosCommands::Deadline => {
                let r = chaos::run_deadline_chaos().await?;
                println!("{}", serde_json::to_string_pretty(&r)?);
                if !r.passed {
                    return Err(EviternError::Runtime("deadline chaos failed".into()));
                }
            }
            ChaosCommands::WindowFreeze => {
                let r = chaos::run_window_freeze_chaos()?;
                println!("{}", serde_json::to_string_pretty(&r)?);
                if !r.passed {
                    return Err(EviternError::Runtime("window-freeze chaos failed".into()));
                }
            }
        },
    }
    Ok(())
}

fn override_role(
    slot: &mut Option<RoleBinding>,
    prov: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<()> {
    if prov.is_none() && model.is_none() && effort.is_none() {
        return Ok(());
    }
    let eff = effort.map(ReasoningEffort::parse).transpose()?;
    match slot {
        Some(ex) => {
            if let Some(p) = prov {
                ex.provider = p.into();
            }
            if let Some(m) = model {
                ex.model = m.into();
            }
            if eff.is_some() {
                ex.effort = eff;
            }
        }
        None => {
            *slot = Some(RoleBinding::new(
                prov.ok_or_else(|| EviternError::Config("need provider".into()))?
                    .into(),
                model
                    .ok_or_else(|| EviternError::Config("need model".into()))?
                    .into(),
                eff,
            ))
        }
    }
    Ok(())
}

async fn run_live_probe(a: ProbeArgs) -> Result<()> {
    let key = std::env::var(&a.api_key_env)
        .map_err(|_| EviternError::Config(format!("env '{}' unset", a.api_key_env)))?;
    let mut headers = BTreeMap::new();
    for h in &a.headers {
        let (k, v) = h
            .split_once('=')
            .ok_or_else(|| EviternError::Config(format!("bad header '{h}'")))?;
        headers.insert(k.trim().into(), v.trim().into());
    }
    let prov = ProviderConfig {
        protocol: parse_proto(&a.protocol)?,
        base_url: a.base_url,
        auth_mode: AuthMode::ApiKey,
        api_key_env: Some(a.api_key_env),
        headers,
        ..ProviderConfig::default()
    };
    let mut role = RoleBinding::new(
        "probe".into(),
        a.model.clone(),
        a.effort
            .as_deref()
            .map(ReasoningEffort::parse)
            .transpose()?,
    );
    role.context_window = Some(1_000_000);
    role.max_output_tokens = Some(128_000);
    role.forbids_sampling_params = a.forbids_sampling_params;
    let tr = LlmTransport::new()?;
    let sid = format!("probe-{}", unique_id());
    let mut corpus = String::with_capacity(a.seed_tokens * 4);
    for i in 0..(a.seed_tokens / 16).max(1) {
        use std::fmt::Write as _;
        let _ = writeln!(
            &mut corpus,
            "module_entry_{i:05}: invariant_check(epoch={i}, wal_sync=FULL, cas_blake3=verified, status=stable)"
        );
    }
    let env = PromptEnvelope {
        session_id: sid.clone(),
        epoch_id: 1,
        tools_json: "[]".into(),
        system_prompt: format!("{BUILTIN_SYSTEM_PROMPT}\n\nReference corpus:\n{corpus}"),
        frozen_memory_view: String::new(),
        sealed_optchat_blocks: vec![PrefixBlock {
            label: "seed".into(),
            content: "seed_ready".into(),
        }],
        raw_followup: vec![],
    };
    let ck = StickyKeyPool::new(sid, 1, env.epoch_header_sha256(), 4)?
        .prompt_cache_key()
        .to_owned();
    let out = match a.kind.as_str() {
        "seeded-kv" | "cold-kv" => {
            let (mut msgs, mut us, mut gcd) = (
                vec![ChatMessage {
                    role: "system".into(),
                    content: env.system_prompt.clone(),
                }],
                Vec::new(),
                GcdDetector::new(1),
            );
            for t in 0..a.turns {
                msgs.push(ChatMessage {
                    role: "user".into(),
                    content: format!("Turn {t}: Reply with exactly 'ACK-{t}' and nothing else."),
                });
                let mut req = LlmRequest::simple(msgs.clone(), 32, true);
                req.prompt_cache_key = Some(ck.clone());
                let r = tr.send(&prov, &role, Some(&key), &req, None).await?;
                gcd.observe(r.usage.cached_tokens);
                us.push(r.usage);
                msgs.push(ChatMessage {
                    role: "assistant".into(),
                    content: r.text,
                });
                if t == 0 {
                    tokio::time::sleep(Duration::from_millis(1_500)).await;
                }
            }
            let m = compute_kv_metrics(&us);
            serde_json::json!({"probe": a.kind, "model": a.model, "turns": us, "raw_warm_kv_hit_pct": m.raw_warm_kv_hit_ratio * 100.0, "discrete_ceiling_pct": m.discrete_ceiling_ratio * 100.0, "kv_efficiency_pct": m.kv_efficiency_ratio * 100.0, "gcd_state": gcd.state(), "gcd_page_size": gcd.detected_page_size(), "prompt_cache_key": ck})
        }
        "swarm-fanout" => {
            let w0 = WarmupState::Cold.start_single_flight("warmup-0".into())?;
            let mut wr = LlmRequest::simple(
                vec![
                    ChatMessage {
                        role: "system".into(),
                        content: env.system_prompt.clone(),
                    },
                    ChatMessage {
                        role: "user".into(),
                        content: "Warmup ping. Reply: WARM".into(),
                    },
                ],
                16,
                false,
            );
            wr.prompt_cache_key = Some(ck.clone());
            let wu = tr.send(&prov, &role, Some(&key), &wr, None).await?.usage;
            let ws = w0.complete_warmup(env.prefix_sha256())?;
            let mut hs = Vec::new();
            for idx in 0..a.workers {
                let (t, p, r, k, sys, key_c) = (
                    tr.clone(),
                    prov.clone(),
                    role.clone(),
                    key.clone(),
                    env.system_prompt.clone(),
                    ck.clone(),
                );
                hs.push(tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(WarmupState::propagation_stagger_ms(
                        idx,
                    )))
                    .await;
                    let mut req = LlmRequest::simple(
                        vec![
                            ChatMessage {
                                role: "system".into(),
                                content: sys,
                            },
                            ChatMessage {
                                role: "user".into(),
                                content: format!(
                                    "Read-only worker {idx}: confirm entry_{idx:05} with 3 words."
                                ),
                            },
                        ],
                        32,
                        false,
                    );
                    req.prompt_cache_key = Some(key_c);
                    t.send(&p, &r, Some(&k), &req, None).await
                }));
            }
            let mut wus = Vec::new();
            for h in hs {
                wus.push(
                    h.await
                        .map_err(|e| EviternError::Runtime(format!("join: {e}")))??
                        .usage,
                );
            }
            let (tp, tc): (u64, u64) = (
                wus.iter().map(|u| u.prompt_tokens).sum(),
                wus.iter().map(|u| u.cached_tokens).sum(),
            );
            serde_json::json!({"probe": "swarm-fanout", "warmup_state": ws, "warmup_usage": wu, "worker_usages": wus, "swarm_warm_kv_hit_pct": if tp > 0 { (tc as f64 / tp as f64) * 100.0 } else { 0.0 }, "cold_prefill_calls": 1})
        }
        "sustained-decode" => {
            let t0 = Instant::now();
            let req = LlmRequest::simple(vec![ChatMessage { role: "user".into(), content: "Write a thorough, numbered 1,600-word Rust systems engineering checklist covering SQLite WAL durability, BLAKE3 CAS, HTTP keep-alive, and TLA+ invariants.".into() }], 3_072, true);
            let r = tr.send(&prov, &role, Some(&key), &req, None).await?;
            serde_json::json!({"probe": "sustained-decode", "model": a.model, "usage": r.usage, "throughput": r.throughput, "wall_ms": t0.elapsed().as_millis() as u64, "finish_reason": r.finish_reason})
        }
        "system1" => {
            let s1 = System1Client::new(tr, prov, role, Some(key), 4);
            let items: Vec<String> = (0..24)
                .map(|i| {
                    if i == 7 || i == 19 {
                        format!("src/ledger.rs:{i}: ERROR duplicate tool effect")
                    } else {
                        format!("docs/notes_{i}.md:{i}: ordinary comment")
                    }
                })
                .collect();
            serde_json::json!({"probe": "system1", "result": s1.classify("Locate SQLite crash durability errors", &items, None).await?})
        }
        other => return Err(EviternError::Config(format!("unknown probe '{other}'"))),
    };
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}
