use crate::{InitArgs, parse_mode, parse_proto};
use evitern_core::*;
use evitern_runtime::{ChatMessage, LlmRequest, LlmTransport};
use std::io::{self, BufRead, Write};
use std::path::Path;

pub(crate) const ROLES_GUIDE_TEXT: &str = "\
aevitern Asymmetric 90/10 Role Routing Guide
============================================
Default mode: `solo` (single writer, single SQLite WAL timeline, 96-99.5% warm KV reuse).
Opt-in mode:  `asymmetric` (90/10 Frontier Coordinator/Reviewer + Fast Flash Worker).
ANTI-INVERSION RULE: NEVER pair a flash/mini coordinator over expensive frontier workers.
Configure zero-hardcoded bindings via `evitern init`, `evitern.toml`, CLI flags, or `/roles`.";

pub(crate) async fn run_init_wizard(path: &Path, a: InitArgs, as_json: bool) -> Result<Config> {
    if a.api_key.is_some() {
        eprintln!(
            "WARNING: --api-key exposes secrets in process listings and shell history; prefer --api-key-env."
        );
    }
    let mut cfg = load_or_default_config(path)?;
    if a.non_interactive {
        cfg.orchestration.mode = parse_mode(&a.mode)?;
        let req = |v: Option<String>, f: &str| {
            v.ok_or_else(|| EviternError::Config(format!("{f} required")))
        };
        let (prov, url, coord) = (
            req(a.provider, "--provider")?,
            req(a.base_url, "--base-url")?,
            req(a.coordinator_model, "--coordinator-model")?,
        );
        let eff = a
            .coordinator_effort
            .as_deref()
            .map(ReasoningEffort::parse)
            .transpose()?;
        let proto = a
            .protocol
            .as_deref()
            .map(parse_proto)
            .transpose()?
            .unwrap_or(ProtocolFormat::OpenAiCompatible);
        cfg.providers.insert(
            prov.clone(),
            ProviderConfig {
                protocol: proto,
                base_url: url,
                auth_mode: AuthMode::ApiKey,
                api_key_env: a.api_key_env,
                api_key: a.api_key,
                usage_endpoint: a.usage_endpoint,
                session_header: a.session_header,
                ..ProviderConfig::default()
            },
        );
        cfg.roles.coordinator = Some(RoleBinding::new(prov.clone(), coord, eff));
        if let Some(rm) = a.reviewer_model {
            cfg.roles.reviewer = Some(RoleBinding::new(prov.clone(), rm, eff));
        }
        if let Some(wm) = a.worker_model {
            let wp = if let Some(wu) = a.worker_base_url {
                let n = a
                    .worker_provider
                    .unwrap_or_else(|| format!("{prov}-worker"));
                cfg.providers.insert(
                    n.clone(),
                    ProviderConfig {
                        base_url: wu,
                        api_key_env: a.worker_api_key_env,
                        ..ProviderConfig::default()
                    },
                );
                n
            } else {
                a.worker_provider.unwrap_or(prov)
            };
            cfg.roles.worker = Some(RoleBinding::new(wp, wm, Some(ReasoningEffort::Medium)));
        }
        if let (Some(sm), Some(su)) = (a.system1_model, a.system1_base_url) {
            let s1_proto = a
                .system1_protocol
                .as_deref()
                .map(parse_proto)
                .transpose()?
                .unwrap_or(ProtocolFormat::OpenAiCompatible);
            cfg.providers.insert(
                "system1".into(),
                ProviderConfig {
                    protocol: s1_proto,
                    base_url: su,
                    api_key_env: a.system1_api_key_env,
                    ..ProviderConfig::default()
                },
            );
            cfg.roles.system1 = Some(RoleBinding::new("system1".into(), sm, None));
        }
    } else {
        interactive_prompts(&mut cfg, a.api_key, a.session_header)?;
    }
    cfg.validate_structure()?;
    for w in cfg.anti_inversion_warnings() {
        eprintln!("{w}");
    }
    cfg.save_file(path)?;
    if !as_json {
        println!("Saved configuration to {}", path.display());
    }
    let vj = if a.verify {
        Some(run_verify_diagnostic(&cfg, as_json).await?)
    } else {
        None
    };
    if as_json {
        crate::print_json(&serde_json::json!({"saved": path.display().to_string(), "verify": vj}))?;
    }
    Ok(cfg)
}

async fn run_verify_diagnostic(cfg: &Config, as_json: bool) -> Result<serde_json::Value> {
    let role = cfg.coordinator_binding()?;
    let prov = cfg
        .providers
        .get(&role.provider)
        .ok_or_else(|| EviternError::UnknownProvider(role.provider.clone()))?;
    let (key, tr, ck) = (
        cfg.resolve_api_key(&role.provider)?,
        LlmTransport::new()?,
        format!("verify-{}", unique_id()),
    );
    let mut msgs = vec![
        ChatMessage {
            role: "system".into(),
            content: "aevitern connectivity and KV-cache diagnostic probe. ".repeat(48),
        },
        ChatMessage {
            role: "user".into(),
            content: "Reply with the single word: pong".into(),
        },
    ];
    let mut r1 = LlmRequest::simple(msgs.clone(), 32, false);
    r1.prompt_cache_key = Some(ck.clone());
    let resp1 = tr.send(prov, role, key.as_deref(), &r1, None).await?;
    msgs.extend([
        ChatMessage {
            role: "assistant".into(),
            content: resp1.text.clone(),
        },
        ChatMessage {
            role: "user".into(),
            content: "Reply with the single word: warm".into(),
        },
    ]);
    let mut r2 = LlmRequest::simple(msgs, 32, false);
    r2.prompt_cache_key = Some(ck);
    let resp2 = tr.send(prov, role, key.as_deref(), &r2, None).await?;
    let kv = compute_kv_metrics(&[resp1.usage, resp2.usage]);
    if !as_json {
        let wall = resp1.throughput.total_wall_s + resp2.throughput.total_wall_s;
        println!(
            "Live verify OK (HTTP {}): model='{}', reply='{}', warm_kv_hit={:.1}%, wall={wall:.2}s",
            resp2.raw_status,
            role.model,
            resp1.text.trim(),
            kv.raw_warm_kv_hit_ratio * 100.0
        );
    }
    Ok(
        serde_json::json!({"status": resp2.raw_status, "model": role.model, "reply": resp1.text.trim(), "warm_kv_hit_pct": kv.raw_warm_kv_hit_ratio * 100.0, "turn1_usage": resp1.usage, "turn2_usage": resp2.usage}),
    )
}

fn interactive_prompts(
    cfg: &mut Config,
    api_key: Option<String>,
    session_header: Option<String>,
) -> Result<()> {
    let stdin = io::stdin();
    let (mut r, mut w) = (stdin.lock(), io::stdout());
    writeln!(
        w,
        "evitern setup — provider-agnostic configuration (zero hardcoded models)"
    )?;
    cfg.orchestration.mode = if ask(&mut r, &mut w, "Mode [solo/asymmetric] (solo): ")?
        .eq_ignore_ascii_case("asymmetric")
    {
        OrchestrationMode::Asymmetric
    } else {
        OrchestrationMode::Solo
    };
    let prov = ask_req(&mut r, &mut w, "Primary provider name: ")?;
    let proto_raw = ask(
        &mut r,
        &mut w,
        "Protocol [openai/anthropic/system_one] (openai): ",
    )?;
    let proto = if proto_raw.is_empty() {
        ProtocolFormat::OpenAiCompatible
    } else {
        parse_proto(&proto_raw)?
    };
    let url = ask_req(&mut r, &mut w, "Base URL: ")?;
    let auth = match ask(&mut r, &mut w, "Auth [api_key/oauth/none] (api_key): ")?
        .to_ascii_lowercase()
        .as_str()
    {
        "oauth" => AuthMode::OAuth,
        "none" => AuthMode::None,
        _ => AuthMode::ApiKey,
    };
    let api_key_env = (auth != AuthMode::None)
        .then(|| ask(&mut r, &mut w, "Env var holding key/token: "))
        .transpose()?
        .filter(|s| !s.is_empty());
    let usage_endpoint = Some(ask(
        &mut r,
        &mut w,
        "Optional usage endpoint (blank to skip): ",
    )?)
    .filter(|s| !s.is_empty());
    let session_header = session_header.or_else(|| {
        ask(&mut r, &mut w, "Optional session header (blank to skip): ")
            .ok()
            .filter(|s| !s.is_empty())
    });
    cfg.providers.insert(
        prov.clone(),
        ProviderConfig {
            protocol: proto,
            base_url: url,
            auth_mode: auth,
            api_key_env,
            api_key,
            usage_endpoint,
            session_header,
            ..ProviderConfig::default()
        },
    );
    let coord = ask_req(&mut r, &mut w, "Coordinator model ID: ")?;
    let e = ask(
        &mut r,
        &mut w,
        "Coordinator effort [low/medium/high/xhigh/max] (blank=none): ",
    )?;
    let eff = (!e.is_empty())
        .then(|| ReasoningEffort::parse(&e))
        .transpose()?;
    cfg.roles.coordinator = Some(RoleBinding::new(prov.clone(), coord, eff));
    if cfg.orchestration.mode == OrchestrationMode::Asymmetric {
        cfg.roles.worker = Some(RoleBinding::new(
            prov,
            ask_req(&mut r, &mut w, "Worker model ID (flash tier): ")?,
            Some(ReasoningEffort::Medium),
        ));
    }
    Ok(())
}

fn ask<R: BufRead, W: Write>(r: &mut R, w: &mut W, label: &str) -> Result<String> {
    write!(w, "{label}")?;
    w.flush()?;
    let mut b = String::new();
    let _ = r.read_line(&mut b)?;
    Ok(b.trim().to_owned())
}
fn ask_req<R: BufRead, W: Write>(r: &mut R, w: &mut W, label: &str) -> Result<String> {
    let v = ask(r, w, label)?;
    if v.is_empty() {
        Err(EviternError::Config(format!("missing '{label}'")))
    } else {
        Ok(v)
    }
}
pub(crate) fn load_or_default_config(path: &Path) -> Result<Config> {
    if path.exists() {
        Config::load_file(path)
    } else {
        Ok(Config::default())
    }
}
