use crate::{InitArgs, OverrideArgs, apply_overrides, parse_mode, parse_proto};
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

pub(crate) fn prepare_init_config(
    path: &Path,
    a: InitArgs,
    ov: &OverrideArgs,
) -> Result<(Config, bool, bool)> {
    if a.api_key.is_some() {
        eprintln!(
            "WARNING: --api-key exposes secrets in process listings and shell history; prefer --api-key-env."
        );
    }
    let (verify, discover_models) = (a.verify, a.discover_models);
    let mut cfg = load_or_default_config(path)?;
    if a.non_interactive {
        cfg.orchestration.mode = parse_mode(&a.mode)?;
        let req = |v: Option<String>, f: &str| {
            v.ok_or_else(|| EviternError::Config(format!("{f} required")))
        };
        let prov = req(a.provider, "--provider")?;
        let url = req(a.base_url, "--base-url")?;
        let coord = req(a.coordinator_model, "--coordinator-model")?;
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
        let auth_mode = match a
            .auth_mode
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            None | Some("api_key" | "apikey") => AuthMode::ApiKey,
            Some("none") => AuthMode::None,
            Some(o) => return Err(EviternError::Config(format!("invalid auth_mode '{o}'"))),
        };
        let (p_env, p_key, p_hdr) = (a.api_key_env, a.api_key, a.session_header);
        cfg.providers.insert(
            prov.clone(),
            ProviderConfig {
                protocol: proto,
                base_url: url,
                auth_mode,
                api_key_env: p_env.clone(),
                api_key: p_key.clone(),
                usage_endpoint: a.usage_endpoint,
                session_header: p_hdr.clone(),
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
                        protocol: proto,
                        base_url: wu,
                        auth_mode,
                        api_key_env: a.worker_api_key_env.or_else(|| p_env.clone()),
                        api_key: p_key.clone(),
                        session_header: p_hdr.clone(),
                        ..ProviderConfig::default()
                    },
                );
                n
            } else {
                a.worker_provider.unwrap_or_else(|| prov.clone())
            };
            cfg.roles.worker = Some(RoleBinding::new(wp, wm, Some(ReasoningEffort::Medium)));
        }
        if let Some(sm) = a.system1_model {
            let sp = if let Some(su) = a.system1_base_url {
                let s1_proto = a
                    .system1_protocol
                    .as_deref()
                    .map(parse_proto)
                    .transpose()?
                    .unwrap_or(proto);
                cfg.providers.insert(
                    "system1".into(),
                    ProviderConfig {
                        protocol: s1_proto,
                        base_url: su,
                        auth_mode,
                        api_key_env: a.system1_api_key_env.or(p_env),
                        api_key: p_key,
                        session_header: p_hdr,
                        ..ProviderConfig::default()
                    },
                );
                "system1".into()
            } else {
                prov
            };
            cfg.roles.system1 = Some(RoleBinding::new(sp, sm, None));
        }
    } else {
        interactive_prompts(&mut cfg, a.api_key, a.session_header)?;
    }
    apply_overrides(&mut cfg, ov)?;
    cfg.validate_structure()?;
    for w in cfg.anti_inversion_warnings() {
        eprintln!("{w}");
    }
    Ok((cfg, verify, discover_models))
}

pub(crate) fn finish_init_sync(path: &Path, cfg: &Config, as_json: bool) -> Result<()> {
    cfg.save_file(path)?;
    if !as_json {
        println!("Saved configuration to {}", path.display());
    } else {
        crate::print_json(&serde_json::json!({
            "saved": path.display().to_string(),
            "verify": serde_json::Value::Null,
        }))?;
    }
    Ok(())
}

pub(crate) async fn finish_init_async(
    path: &Path,
    mut cfg: Config,
    verify: bool,
    discover_models: bool,
    as_json: bool,
) -> Result<()> {
    if (discover_models || verify)
        && let Ok(tr) = LlmTransport::new()
    {
        discover_missing_role_limits(&tr, &mut cfg).await;
    }
    cfg.save_file(path)?;
    if !as_json {
        println!("Saved configuration to {}", path.display());
    }
    let vj = if verify {
        Some(run_verify_diagnostic(&cfg, as_json).await?)
    } else {
        None
    };
    if as_json {
        crate::print_json(&serde_json::json!({
            "saved": path.display().to_string(),
            "verify": vj,
        }))?;
    }
    Ok(())
}

async fn discover_missing_role_limits(tr: &LlmTransport, cfg: &mut Config) {
    let provs = cfg.providers.clone();
    let slots = [
        &mut cfg.roles.coordinator,
        &mut cfg.roles.reviewer,
        &mut cfg.roles.worker,
        &mut cfg.roles.system1,
    ];
    for s in slots.into_iter().flatten() {
        if s.context_window.is_some() && s.max_output_tokens.is_some() {
            continue;
        }
        let Some(p) = provs.get(&s.provider) else {
            continue;
        };
        let k = p
            .api_key
            .clone()
            .or_else(|| p.api_key_env.as_deref().and_then(|e| std::env::var(e).ok()));
        if let Some((ctx, out)) = tr.discover_model_limits(p, k.as_deref(), &s.model).await {
            s.context_window = s.context_window.or(ctx);
            s.max_output_tokens = s.max_output_tokens.or(out);
        }
    }
}

async fn run_verify_diagnostic(cfg: &Config, as_json: bool) -> Result<serde_json::Value> {
    let role = cfg.coordinator_binding()?;
    let prov = cfg
        .providers
        .get(&role.provider)
        .ok_or_else(|| EviternError::UnknownProvider(role.provider.clone()))?;
    let key = cfg.resolve_api_key(&role.provider)?;
    let tr = LlmTransport::new()?;
    let ck = format!("verify-{}", unique_id());
    let mut msgs = vec![
        ChatMessage::new(
            "system",
            "aevitern connectivity and KV-cache diagnostic probe. ".repeat(48),
        ),
        ChatMessage::new("user", "Reply with the single word: pong"),
    ];
    let mut r1 = LlmRequest::simple(msgs.clone(), 32, false);
    r1.prompt_cache_key = Some(ck.clone());
    let resp1 = tr.send(prov, role, key.as_deref(), &r1, None).await?;
    msgs.extend([
        ChatMessage::new("assistant", resp1.text.clone())
            .with_reasoning(resp1.primary_reasoning(&role.provider, &role.model)),
        ChatMessage::new("user", "Reply with the single word: warm"),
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
    Ok(serde_json::json!({
        "status": resp2.raw_status,
        "model": role.model,
        "reply": resp1.text.trim(),
        "warm_kv_hit_pct": kv.raw_warm_kv_hit_ratio * 100.0,
        "turn1_usage": resp1.usage,
        "turn2_usage": resp2.usage,
    }))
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
    let mode_raw = ask(&mut r, &mut w, "Mode [solo/asymmetric] (solo): ")?;
    cfg.orchestration.mode = if mode_raw.eq_ignore_ascii_case("asymmetric") {
        OrchestrationMode::Asymmetric
    } else {
        OrchestrationMode::Solo
    };
    let preset = ask(
        &mut r,
        &mut w,
        "Provider preset [1=openai, 2=anthropic, 3=gemini, 4=local, blank=custom]: ",
    )?;
    let (prov, proto, url, auth, api_key_env) = match preset.as_str() {
        "1" => (
            "openai".into(),
            ProtocolFormat::OpenAiResponses,
            "https://api.openai.com/v1".into(),
            AuthMode::ApiKey,
            Some("OPENAI_API_KEY".into()),
        ),
        "2" => (
            "anthropic".into(),
            parse_proto("anthropic")?,
            "https://api.anthropic.com".into(),
            AuthMode::ApiKey,
            Some("ANTHROPIC_API_KEY".into()),
        ),
        "3" => (
            "gemini".into(),
            ProtocolFormat::Gemini,
            "https://generativelanguage.googleapis.com".into(),
            AuthMode::ApiKey,
            Some("GEMINI_API_KEY".into()),
        ),
        "4" => (
            "local".into(),
            ProtocolFormat::OpenAiCompatible,
            "http://127.0.0.1:8080/v1".into(),
            AuthMode::None,
            None,
        ),
        _ => {
            let prov = ask_req(&mut r, &mut w, "Primary provider name: ")?;
            let proto_raw = ask(
                &mut r,
                &mut w,
                "Protocol [openai/responses/anthropic/gemini] (openai): ",
            )?;
            let proto = if proto_raw.is_empty() {
                ProtocolFormat::OpenAiCompatible
            } else {
                parse_proto(&proto_raw)?
            };
            let url = ask_req(&mut r, &mut w, "Base URL: ")?;
            let auth_raw = ask(&mut r, &mut w, "Auth [api_key/oauth/none] (api_key): ")?;
            let auth = match auth_raw.to_ascii_lowercase().as_str() {
                "oauth" => AuthMode::OAuth,
                "none" => AuthMode::None,
                _ => AuthMode::ApiKey,
            };
            let api_key_env = (auth != AuthMode::None)
                .then(|| ask(&mut r, &mut w, "Env var holding key/token: "))
                .transpose()?
                .filter(|s| !s.is_empty());
            (prov, proto, url, auth, api_key_env)
        }
    };
    if let Some(ref env_name) = api_key_env
        && std::env::var(env_name)
            .ok()
            .filter(|v| !v.is_empty())
            .is_none()
    {
        writeln!(
            w,
            "WARNING: environment variable '{env_name}' is not currently set."
        )?;
    }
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
        let wm = ask_req(&mut r, &mut w, "Worker model ID (flash tier): ")?;
        cfg.roles.worker = Some(RoleBinding::new(prov, wm, Some(ReasoningEffort::Medium)));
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
    if !path.exists() {
        return Ok(Config::default());
    }
    Ok(Config::load_file(path).unwrap_or_else(|e| {
        eprintln!("WARNING: existing config invalid ({e}); using defaults");
        Config::default()
    }))
}
