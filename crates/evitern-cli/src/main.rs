mod acp;
mod daemon;
mod tui;
mod wizard;

use evitern_core::*;
use evitern_runtime::*;
use std::collections::BTreeMap;
use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const HELP_MAIN: &str = "\
aevitern: minimalist, KV-cache-optimal, crash-durable Rust TUI coding-agent harness

Usage: evitern [OPTIONS] <COMMAND>

Commands:
  init      Initialize provider and role configuration (alias: setup)
  roles     Inspect configured roles or print routing guide
  tui       Launch interactive terminal HUD
  codemode  Evaluate a codemode script against a workspace
  verify    Run two-stage patch verifier
  run       Run headless coding-agent session (alias: solve)
  sessions  List recorded durable sessions
  audit     Audit ledger integrity (subcommands: verify, gc)
  bundle    Export scrubbed flight-recorder bundle
  daemon    Run or control local detachable daemon supervisor
  attach    Attach to a detached daemon session event stream
  serve     Run stdio Agent Client Protocol (ACP) server

Options:
      --config <CONFIG>                     Path to config file [default: evitern.toml]
      --json                                Emit machine-readable JSON output
      --orchestration-mode <solo|asymmetric>
      --output-style <default|ste80>
      --{coordinator,reviewer,worker,system1}-{provider,model,effort} <VAL>
  -h, --help                                Print help
  -V, --version                             Print version
";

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
        "openai" | "openai_compatible" => Ok(ProtocolFormat::OpenAiCompatible),
        "openai_responses" | "responses" => Ok(ProtocolFormat::OpenAiResponses),
        "anthropic" | "anthropic_compatible" => Ok(ProtocolFormat::AnthropicCompatible),
        "gemini" => Ok(ProtocolFormat::Gemini),
        o => Err(EviternError::Config(format!("invalid protocol '{o}'"))),
    }
}

fn help_sub(cmd: &str) -> &'static str {
    match cmd {
        "init" => {
            "Usage: evitern init [--non-interactive] [--mode solo|asymmetric] [--provider P] [--protocol openai|openai_responses|anthropic|gemini] [--base-url URL] [--auth-mode api_key|none] [--api-key-env E] [--api-key K] [--usage-endpoint URL] [--session-header H] [--coordinator-model M] [--coordinator-effort E] [--reviewer-model M] [--worker-model M] [--system1-model M] [--verify] [--discover-models]\n"
        }
        "roles" => "Usage: evitern roles [--guide]\n",
        "tui" => {
            "Usage: evitern tui [--db PATH] [--resume <ID|latest>] [--attach <ID>] [--repo DIR] [--no-sandbox]\n"
        }
        "daemon" => "Usage: evitern daemon [--repo DIR] [--db PATH] [--status | --stop]\n",
        "attach" => "Usage: evitern attach <SESSION_ID> [--repo DIR] [--since-seq N]\n",
        "serve" => "Usage: evitern serve --acp [--repo DIR] [--db PATH] [--no-sandbox]\n",
        "codemode" => {
            "Usage: evitern codemode --code <SCRIPT> [--workspace DIR] [--db PATH] [--no-sandbox]\n"
        }
        "verify" => {
            "Usage: evitern verify --test-cmd <CMD> [--repo DIR] [--problem TEXT] [--timeout-s N] [--db PATH] [--stage-b]\n"
        }
        "run" => {
            "Usage: evitern run <PROMPT|-> [--repo DIR] [--db PATH] [--max-turns N] [--timeout-s N] [--resume <ID|latest>] [--test-cmd CMD] [--stage-b] [--no-sandbox] [--hermetic] [--trace-jsonl PATH] [--verify-reserve-s N] [--reasoning-effort E] [--frontier-model M]\n"
        }
        "sessions" => "Usage: evitern sessions [--db PATH] [--limit N]\n",
        "audit" => "Usage: evitern audit <verify|gc> [--db PATH] [--keep-sessions N]\n",
        "bundle" => "Usage: evitern bundle <SESSION_ID> --out <PATH> [--db PATH]\n",
        _ => HELP_MAIN,
    }
}

#[derive(Debug)]
struct Cli {
    config: PathBuf,
    json: bool,
    ov: OverrideArgs,
    command: Commands,
}

#[derive(Debug, Default)]
pub(crate) struct OverrideArgs {
    pub(crate) orchestration_mode: Option<String>,
    pub(crate) output_style: Option<String>,
    pub(crate) roles: BTreeMap<String, [Option<String>; 3]>,
}

#[derive(Debug, Default)]
pub(crate) struct InitArgs {
    pub(crate) non_interactive: bool,
    pub(crate) mode: String,
    pub(crate) verify: bool,
    pub(crate) discover_models: bool,
    pub(crate) provider: Option<String>,
    pub(crate) protocol: Option<String>,
    pub(crate) base_url: Option<String>,
    pub(crate) auth_mode: Option<String>,
    pub(crate) api_key_env: Option<String>,
    pub(crate) api_key: Option<String>,
    pub(crate) usage_endpoint: Option<String>,
    pub(crate) session_header: Option<String>,
    pub(crate) coordinator_model: Option<String>,
    pub(crate) coordinator_effort: Option<String>,
    pub(crate) reviewer_model: Option<String>,
    pub(crate) worker_model: Option<String>,
    pub(crate) worker_provider: Option<String>,
    pub(crate) worker_base_url: Option<String>,
    pub(crate) worker_api_key_env: Option<String>,
    pub(crate) system1_model: Option<String>,
    pub(crate) system1_base_url: Option<String>,
    pub(crate) system1_api_key_env: Option<String>,
    pub(crate) system1_protocol: Option<String>,
}

#[derive(Debug)]
enum Commands {
    Init(Box<InitArgs>),
    Roles {
        guide: bool,
    },
    Tui {
        db: PathBuf,
        resume: Option<String>,
        attach: Option<String>,
        repo: PathBuf,
        no_sandbox: bool,
    },
    Daemon {
        repo: PathBuf,
        db: PathBuf,
        status: bool,
        stop: bool,
    },
    Attach {
        session_id: String,
        repo: PathBuf,
        since_seq: u64,
    },
    Serve {
        acp: bool,
        repo: PathBuf,
        db: PathBuf,
        no_sandbox: bool,
    },
    Codemode {
        code: String,
        workspace: PathBuf,
        db: Option<PathBuf>,
        no_sandbox: bool,
    },
    Verify {
        repo: PathBuf,
        test_cmd: String,
        problem: String,
        timeout_s: u64,
        db: PathBuf,
        stage_b: bool,
    },
    Run(Box<HeadlessOpts>),
    Sessions {
        db: PathBuf,
        limit: usize,
    },
    Audit {
        kind: AuditCommands,
    },
    Bundle {
        session_id: String,
        out: PathBuf,
        db: PathBuf,
    },
}

#[derive(Debug)]
enum AuditCommands {
    Verify { db: PathBuf },
    Gc { db: PathBuf, keep_sessions: usize },
}

#[derive(Debug)]
enum ParseExit {
    Help(&'static str),
    Version,
    Err(String),
}

#[inline(never)]
fn parse_err(msg: impl Into<String>) -> ParseExit {
    ParseExit::Err(msg.into())
}

struct ArgCursor {
    args: Vec<String>,
    pos: usize,
}

impl ArgCursor {
    fn peek(&self) -> Option<&str> {
        self.args.get(self.pos).map(String::as_str)
    }
    fn next(&mut self) -> Option<String> {
        if self.pos < self.args.len() {
            let s = std::mem::take(&mut self.args[self.pos]);
            self.pos += 1;
            Some(s)
        } else {
            None
        }
    }
    fn val(&mut self, flag: &str, inline: Option<&str>) -> std::result::Result<String, ParseExit> {
        if let Some(v) = inline {
            return Ok(v.to_owned());
        }
        self.next()
            .ok_or_else(|| parse_err(format!("missing value for '{flag}'")))
    }
    fn opt_val_or(&mut self, inline: Option<&str>, default: &str) -> String {
        if let Some(v) = inline {
            return v.to_owned();
        }
        if self.peek().is_some_and(|s| !s.starts_with('-')) {
            self.next().unwrap_or_else(|| default.to_owned())
        } else {
            default.to_owned()
        }
    }
    fn parse_num<T: std::str::FromStr>(
        &mut self,
        flag: &str,
        inline: Option<&str>,
    ) -> std::result::Result<T, ParseExit> {
        let s = self.val(flag, inline)?;
        s.parse::<T>()
            .map_err(|_| parse_err(format!("invalid value '{s}' for '{flag}'")))
    }
}

fn split_flag(arg: &str) -> (&str, Option<&str>) {
    arg.split_once('=')
        .map_or((arg, None), |(k, v)| (k, Some(v)))
}

fn parse_bool_flag(flag: &str, v: Option<&str>) -> std::result::Result<bool, ParseExit> {
    match v.map(str::to_ascii_lowercase).as_deref() {
        None | Some("true" | "1" | "yes") => Ok(true),
        Some("false" | "0" | "no") => Ok(false),
        Some(o) => Err(parse_err(format!("invalid boolean '{o}' for '{flag}'"))),
    }
}

fn req_arg<T>(v: Option<T>, name: &str) -> std::result::Result<T, ParseExit> {
    v.ok_or_else(|| parse_err(format!("missing required argument '{name}'")))
}

impl Cli {
    fn try_parse_from<I, T>(iter: I) -> std::result::Result<Self, ParseExit>
    where
        I: IntoIterator<Item = T>,
        T: Into<String>,
    {
        let mut c = ArgCursor {
            args: iter.into_iter().skip(1).map(Into::into).collect(),
            pos: 0,
        };
        let (mut cfg, mut json, mut ov) = (
            PathBuf::from("evitern.toml"),
            false,
            OverrideArgs::default(),
        );
        let mut sub: Option<String> = None;
        while let Some(arg) = c.next() {
            if arg.len() > 1 && arg.starts_with('-') {
                let (f, v) = split_flag(&arg);
                match f {
                    "-h" | "--help" => return Err(ParseExit::Help(HELP_MAIN)),
                    "-V" | "--version" => return Err(ParseExit::Version),
                    _ if Self::try_global(f, v, &mut c, &mut cfg, &mut json, &mut ov)? => {}
                    _ => return Err(parse_err(format!("unexpected option '{f}'"))),
                }
            } else {
                sub = Some(arg);
                break;
            }
        }
        let cmd_name = sub.ok_or(ParseExit::Help(HELP_MAIN))?;
        let command = match cmd_name.as_str() {
            "init" | "setup" => Self::parse_init(&mut c, &mut cfg, &mut json, &mut ov)?,
            "roles" => {
                let mut guide = false;
                while let Some(arg) = c.next() {
                    let (f, v) = split_flag(&arg);
                    match f {
                        "-h" | "--help" => return Err(ParseExit::Help(help_sub("roles"))),
                        "--guide" => guide = parse_bool_flag(f, v)?,
                        _ if Self::try_global(f, v, &mut c, &mut cfg, &mut json, &mut ov)? => {}
                        _ => return Err(parse_err(format!("unexpected option '{f}' for `roles`"))),
                    }
                }
                Commands::Roles { guide }
            }
            "tui" => {
                let (mut db, mut resume, mut attach, mut repo, mut no_sandbox) = (
                    PathBuf::from(".evitern/ledger.sqlite"),
                    None,
                    None,
                    PathBuf::from("."),
                    false,
                );
                while let Some(arg) = c.next() {
                    let (f, v) = split_flag(&arg);
                    match f {
                        "-h" | "--help" => return Err(ParseExit::Help(help_sub("tui"))),
                        "--db" => db = PathBuf::from(c.val(f, v)?),
                        "-c" | "--resume" => resume = Some(c.opt_val_or(v, "latest")),
                        "--attach" => attach = Some(c.val(f, v)?),
                        "--repo" => repo = PathBuf::from(c.val(f, v)?),
                        "--no-sandbox" => no_sandbox = parse_bool_flag(f, v)?,
                        _ if Self::try_global(f, v, &mut c, &mut cfg, &mut json, &mut ov)? => {}
                        _ => return Err(parse_err(format!("unexpected option '{f}' for `tui`"))),
                    }
                }
                Commands::Tui {
                    db,
                    resume,
                    attach,
                    repo,
                    no_sandbox,
                }
            }
            "daemon" => {
                let (mut repo, mut db, mut status, mut stop) = (
                    PathBuf::from("."),
                    PathBuf::from(".evitern/ledger.sqlite"),
                    false,
                    false,
                );
                while let Some(arg) = c.next() {
                    let (f, v) = split_flag(&arg);
                    match f {
                        "-h" | "--help" => return Err(ParseExit::Help(help_sub("daemon"))),
                        "--repo" => repo = PathBuf::from(c.val(f, v)?),
                        "--db" => db = PathBuf::from(c.val(f, v)?),
                        "--status" => status = parse_bool_flag(f, v)?,
                        "--stop" => stop = parse_bool_flag(f, v)?,
                        _ if Self::try_global(f, v, &mut c, &mut cfg, &mut json, &mut ov)? => {}
                        _ => {
                            return Err(parse_err(format!("unexpected option '{f}' for `daemon`")));
                        }
                    }
                }
                Commands::Daemon {
                    repo,
                    db,
                    status,
                    stop,
                }
            }
            "attach" => {
                let (mut sid, mut repo, mut since_seq) = (None, PathBuf::from("."), 0u64);
                while let Some(arg) = c.next() {
                    if arg.len() > 1 && arg.starts_with('-') {
                        let (f, v) = split_flag(&arg);
                        match f {
                            "-h" | "--help" => return Err(ParseExit::Help(help_sub("attach"))),
                            "--repo" => repo = PathBuf::from(c.val(f, v)?),
                            "--since-seq" => since_seq = c.parse_num(f, v)?,
                            _ if Self::try_global(f, v, &mut c, &mut cfg, &mut json, &mut ov)? => {}
                            _ => {
                                return Err(parse_err(format!(
                                    "unexpected option '{f}' for `attach`"
                                )));
                            }
                        }
                    } else if sid.is_none() {
                        sid = Some(arg);
                    } else {
                        return Err(parse_err(format!(
                            "unexpected positional argument '{arg}' for `attach`"
                        )));
                    }
                }
                Commands::Attach {
                    session_id: req_arg(sid, "<SESSION_ID>")?,
                    repo,
                    since_seq,
                }
            }
            "serve" => {
                let (mut acp, mut repo, mut db, mut no_sandbox) = (
                    false,
                    PathBuf::from("."),
                    PathBuf::from(".evitern/ledger.sqlite"),
                    false,
                );
                while let Some(arg) = c.next() {
                    let (f, v) = split_flag(&arg);
                    match f {
                        "-h" | "--help" => return Err(ParseExit::Help(help_sub("serve"))),
                        "--acp" => acp = parse_bool_flag(f, v)?,
                        "--repo" => repo = PathBuf::from(c.val(f, v)?),
                        "--db" => db = PathBuf::from(c.val(f, v)?),
                        "--no-sandbox" => no_sandbox = parse_bool_flag(f, v)?,
                        _ if Self::try_global(f, v, &mut c, &mut cfg, &mut json, &mut ov)? => {}
                        _ => return Err(parse_err(format!("unexpected option '{f}' for `serve`"))),
                    }
                }
                Commands::Serve {
                    acp,
                    repo,
                    db,
                    no_sandbox,
                }
            }
            "codemode" => {
                let (mut code, mut workspace, mut db, mut no_sandbox) =
                    (None, PathBuf::from("."), None, false);
                while let Some(arg) = c.next() {
                    let (f, v) = split_flag(&arg);
                    match f {
                        "-h" | "--help" => return Err(ParseExit::Help(help_sub("codemode"))),
                        "--code" => code = Some(c.val(f, v)?),
                        "--workspace" => workspace = PathBuf::from(c.val(f, v)?),
                        "--db" => db = Some(PathBuf::from(c.val(f, v)?)),
                        "--no-sandbox" => no_sandbox = parse_bool_flag(f, v)?,
                        _ if Self::try_global(f, v, &mut c, &mut cfg, &mut json, &mut ov)? => {}
                        _ => {
                            return Err(parse_err(format!(
                                "unexpected option '{f}' for `codemode`"
                            )));
                        }
                    }
                }
                Commands::Codemode {
                    code: req_arg(code, "--code")?,
                    workspace,
                    db,
                    no_sandbox,
                }
            }
            "verify" => {
                let (mut repo, mut test_cmd, mut problem, mut timeout_s, mut db, mut stage_b) = (
                    PathBuf::from("."),
                    None,
                    String::new(),
                    180u64,
                    PathBuf::from(".evitern/ledger.sqlite"),
                    false,
                );
                while let Some(arg) = c.next() {
                    let (f, v) = split_flag(&arg);
                    match f {
                        "-h" | "--help" => return Err(ParseExit::Help(help_sub("verify"))),
                        "--repo" => repo = PathBuf::from(c.val(f, v)?),
                        "--test-cmd" => test_cmd = Some(c.val(f, v)?),
                        "--problem" => problem = c.val(f, v)?,
                        "--timeout-s" => timeout_s = c.parse_num(f, v)?,
                        "--db" => db = PathBuf::from(c.val(f, v)?),
                        "--stage-b" => stage_b = parse_bool_flag(f, v)?,
                        _ if Self::try_global(f, v, &mut c, &mut cfg, &mut json, &mut ov)? => {}
                        _ => {
                            return Err(parse_err(format!("unexpected option '{f}' for `verify`")));
                        }
                    }
                }
                Commands::Verify {
                    repo,
                    test_cmd: req_arg(test_cmd, "--test-cmd")?,
                    problem,
                    timeout_s,
                    db,
                    stage_b,
                }
            }
            "run" | "solve" => Self::parse_run(&mut c, &mut cfg, &mut json, &mut ov)?,
            "sessions" => {
                let (mut db, mut limit) = (PathBuf::from(".evitern/ledger.sqlite"), 20usize);
                while let Some(arg) = c.next() {
                    let (f, v) = split_flag(&arg);
                    match f {
                        "-h" | "--help" => return Err(ParseExit::Help(help_sub("sessions"))),
                        "--db" => db = PathBuf::from(c.val(f, v)?),
                        "--limit" => limit = c.parse_num(f, v)?,
                        _ if Self::try_global(f, v, &mut c, &mut cfg, &mut json, &mut ov)? => {}
                        _ => {
                            return Err(parse_err(format!(
                                "unexpected option '{f}' for `sessions`"
                            )));
                        }
                    }
                }
                Commands::Sessions { db, limit }
            }
            "audit" => {
                let sub_a = c.next().ok_or(ParseExit::Help(help_sub("audit")))?;
                let (mut db, mut keep_sessions) =
                    (PathBuf::from(".evitern/ledger.sqlite"), 20usize);
                while let Some(arg) = c.next() {
                    let (f, v) = split_flag(&arg);
                    match f {
                        "-h" | "--help" => return Err(ParseExit::Help(help_sub("audit"))),
                        "--db" => db = PathBuf::from(c.val(f, v)?),
                        "--keep-sessions" => keep_sessions = c.parse_num(f, v)?,
                        _ if Self::try_global(f, v, &mut c, &mut cfg, &mut json, &mut ov)? => {}
                        _ => return Err(parse_err(format!("unexpected option '{f}' for `audit`"))),
                    }
                }
                let kind = match sub_a.as_str() {
                    "verify" => AuditCommands::Verify { db },
                    "gc" => AuditCommands::Gc { db, keep_sessions },
                    o => return Err(parse_err(format!("unknown audit subcommand '{o}'"))),
                };
                Commands::Audit { kind }
            }
            "bundle" => {
                let (mut sid, mut out, mut db) =
                    (None, None, PathBuf::from(".evitern/ledger.sqlite"));
                while let Some(arg) = c.next() {
                    if arg.len() > 1 && arg.starts_with('-') {
                        let (f, v) = split_flag(&arg);
                        match f {
                            "-h" | "--help" => return Err(ParseExit::Help(help_sub("bundle"))),
                            "--out" => out = Some(PathBuf::from(c.val(f, v)?)),
                            "--db" => db = PathBuf::from(c.val(f, v)?),
                            _ if Self::try_global(f, v, &mut c, &mut cfg, &mut json, &mut ov)? => {}
                            _ => {
                                return Err(parse_err(format!(
                                    "unexpected option '{f}' for `bundle`"
                                )));
                            }
                        }
                    } else if sid.is_none() {
                        sid = Some(arg);
                    } else {
                        return Err(parse_err(format!(
                            "unexpected positional argument '{arg}' for `bundle`"
                        )));
                    }
                }
                Commands::Bundle {
                    session_id: req_arg(sid, "<SESSION_ID>")?,
                    out: req_arg(out, "--out")?,
                    db,
                }
            }
            other => return Err(parse_err(format!("unknown command '{other}'"))),
        };
        Ok(Self {
            config: cfg,
            json,
            ov,
            command,
        })
    }

    fn try_global(
        f: &str,
        v: Option<&str>,
        c: &mut ArgCursor,
        cfg: &mut PathBuf,
        json: &mut bool,
        ov: &mut OverrideArgs,
    ) -> std::result::Result<bool, ParseExit> {
        match f {
            "--config" => *cfg = PathBuf::from(c.val(f, v)?),
            "--json" => *json = parse_bool_flag(f, v)?,
            "--orchestration-mode" => ov.orchestration_mode = Some(c.val(f, v)?),
            "--output-style" => ov.output_style = Some(c.val(f, v)?),
            _ => {
                for r in ["coordinator", "reviewer", "worker", "system1"] {
                    for (idx, suf) in [(0, "provider"), (1, "model"), (2, "effort")] {
                        if f == format!("--{r}-{suf}") {
                            ov.roles.entry(r.into()).or_default()[idx] = Some(c.val(f, v)?);
                            return Ok(true);
                        }
                    }
                }
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn parse_init(
        c: &mut ArgCursor,
        cfg: &mut PathBuf,
        json: &mut bool,
        ov: &mut OverrideArgs,
    ) -> std::result::Result<Commands, ParseExit> {
        let mut a = InitArgs {
            mode: "solo".into(),
            ..InitArgs::default()
        };
        while let Some(arg) = c.next() {
            let (f, v) = split_flag(&arg);
            match f {
                "-h" | "--help" => return Err(ParseExit::Help(help_sub("init"))),
                "--non-interactive" => a.non_interactive = parse_bool_flag(f, v)?,
                "--mode" => a.mode = c.val(f, v)?,
                "--verify" => a.verify = parse_bool_flag(f, v)?,
                "--discover-models" => a.discover_models = parse_bool_flag(f, v)?,
                "--provider" => a.provider = Some(c.val(f, v)?),
                "--protocol" => a.protocol = Some(c.val(f, v)?),
                "--base-url" => a.base_url = Some(c.val(f, v)?),
                "--auth-mode" => a.auth_mode = Some(c.val(f, v)?),
                "--api-key-env" => a.api_key_env = Some(c.val(f, v)?),
                "--api-key" => a.api_key = Some(c.val(f, v)?),
                "--usage-endpoint" => a.usage_endpoint = Some(c.val(f, v)?),
                "--session-header" => a.session_header = Some(c.val(f, v)?),
                "--coordinator-model" => a.coordinator_model = Some(c.val(f, v)?),
                "--coordinator-effort" => a.coordinator_effort = Some(c.val(f, v)?),
                "--reviewer-model" => a.reviewer_model = Some(c.val(f, v)?),
                "--worker-model" => a.worker_model = Some(c.val(f, v)?),
                "--worker-provider" => a.worker_provider = Some(c.val(f, v)?),
                "--worker-base-url" => a.worker_base_url = Some(c.val(f, v)?),
                "--worker-api-key-env" => a.worker_api_key_env = Some(c.val(f, v)?),
                "--system1-model" => a.system1_model = Some(c.val(f, v)?),
                "--system1-base-url" => a.system1_base_url = Some(c.val(f, v)?),
                "--system1-api-key-env" => a.system1_api_key_env = Some(c.val(f, v)?),
                "--system1-protocol" => a.system1_protocol = Some(c.val(f, v)?),
                _ if Self::try_global(f, v, c, cfg, json, ov)? => {}
                _ => return Err(parse_err(format!("unexpected option '{f}' for `init`"))),
            }
        }
        Ok(Commands::Init(Box::new(a)))
    }

    fn parse_run(
        c: &mut ArgCursor,
        cfg: &mut PathBuf,
        json: &mut bool,
        ov: &mut OverrideArgs,
    ) -> std::result::Result<Commands, ParseExit> {
        let mut o = HeadlessOpts::default();
        let (mut prompt, mut positional_only) = (None, false);
        while let Some(arg) = c.next() {
            if !positional_only && arg == "--" {
                positional_only = true;
                continue;
            }
            if !positional_only && arg.len() > 1 && arg.starts_with('-') {
                let (f, v) = split_flag(&arg);
                match f {
                    "-h" | "--help" => return Err(ParseExit::Help(help_sub("run"))),
                    "--repo" => o.repo = PathBuf::from(c.val(f, v)?),
                    "--db" => o.db = PathBuf::from(c.val(f, v)?),
                    "--max-turns" => o.max_turns = c.parse_num(f, v)?,
                    "--timeout-s" => o.timeout_s = c.parse_num(f, v)?,
                    "-c" | "--resume" => o.resume = Some(c.opt_val_or(v, "latest")),
                    "--test-cmd" => o.test_cmd = Some(c.val(f, v)?),
                    "--stage-b" => o.stage_b = parse_bool_flag(f, v)?,
                    "--trace-jsonl" => o.trace_jsonl = Some(PathBuf::from(c.val(f, v)?)),
                    "--verify-reserve-s" => o.verify_reserve_s = c.parse_num(f, v)?,
                    "--reasoning-effort" => o.reasoning_effort = Some(c.val(f, v)?),
                    "--frontier-model" => o.frontier_model = Some(c.val(f, v)?),
                    "--no-sandbox" => o.no_sandbox = parse_bool_flag(f, v)?,
                    "--hermetic" => o.hermetic = parse_bool_flag(f, v)?,
                    _ if Self::try_global(f, v, c, cfg, json, ov)? => {}
                    _ => return Err(parse_err(format!("unexpected option '{f}' for `run`"))),
                }
            } else if prompt.is_none() {
                prompt = Some(arg);
            } else {
                return Err(parse_err(format!(
                    "unexpected positional argument '{arg}' for `run`"
                )));
            }
        }
        o.raw_prompt = req_arg(prompt, "<PROMPT>")?;
        Ok(Commands::Run(Box::new(o)))
    }
}

fn build_rt() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| EviternError::Runtime(format!("tokio runtime init: {e}")))
}

fn main() {
    let mut raw = std::env::args();
    let _bin = raw.next();
    let first = raw.next();
    let second = raw.next();
    if second.is_none() {
        match first.as_deref() {
            Some("-V" | "--version") => {
                println!("evitern {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            Some("-h" | "--help") | None => {
                print!("{HELP_MAIN}");
                return;
            }
            _ => {}
        }
    }
    let argv: Vec<String> = std::env::args().collect();
    match Cli::try_parse_from(argv) {
        Ok(cli) => {
            if let Err(e) = run(cli) {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
        Err(ParseExit::Version) => println!("evitern {}", env!("CARGO_PKG_VERSION")),
        Err(ParseExit::Help(h)) => print!("{h}"),
        Err(ParseExit::Err(e)) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
    }
}

pub(crate) fn apply_overrides(cfg: &mut Config, ov: &OverrideArgs) -> Result<()> {
    if let Some(m) = ov.orchestration_mode.as_deref() {
        cfg.orchestration.mode = parse_mode(m)?;
    }
    if let Some(s) = ov.output_style.as_deref() {
        cfg.output_style = parse_style(s)?;
    }
    for (r, [p, m, e]) in &ov.roles {
        let slot = match r.as_str() {
            "coordinator" => &mut cfg.roles.coordinator,
            "reviewer" => &mut cfg.roles.reviewer,
            "worker" => &mut cfg.roles.worker,
            "system1" => &mut cfg.roles.system1,
            _ => continue,
        };
        if let Some(rb) = slot.as_mut() {
            if let Some(pv) = p {
                rb.provider = pv.clone();
            }
            if let Some(mv) = m {
                rb.model = mv.clone();
            }
            if let Some(ev) = e {
                rb.effort = Some(ReasoningEffort::parse(ev)?);
            }
        }
    }
    Ok(())
}

fn load_cfg(path: &Path, ov: &OverrideArgs) -> Result<Config> {
    let mut cfg = if path.exists() {
        Config::from_toml_str(&std::fs::read_to_string(path)?)?
    } else {
        Config::default()
    };
    apply_overrides(&mut cfg, ov)?;
    cfg.validate_structure()?;
    Ok(cfg)
}

pub(crate) fn print_json<T: serde::Serialize>(v: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

type StageBCtx = (LlmTransport, ProviderConfig, RoleBinding, Option<String>);

fn build_stage_b_ctx(
    cfg: &Config,
    stage_b: bool,
    _override_role: Option<&RoleBinding>,
) -> Result<Option<StageBCtx>> {
    if !stage_b {
        return Ok(None);
    }
    let role = cfg
        .roles
        .reviewer
        .clone()
        .or_else(|| cfg.roles.coordinator.clone())
        .ok_or_else(|| {
            EviternError::Config("stage-b requires reviewer or coordinator role".into())
        })?;
    let prov = cfg
        .providers
        .get(&role.provider)
        .ok_or_else(|| EviternError::UnknownProvider(role.provider.clone()))?
        .clone();
    let key = cfg.resolve_api_key(&role.provider)?;
    Ok(Some((LlmTransport::new()?, prov, role, key)))
}

#[derive(Debug)]
struct HeadlessOpts {
    raw_prompt: String,
    repo: PathBuf,
    db: PathBuf,
    max_turns: usize,
    timeout_s: u64,
    resume: Option<String>,
    test_cmd: Option<String>,
    stage_b: bool,
    trace_jsonl: Option<PathBuf>,
    verify_reserve_s: u64,
    reasoning_effort: Option<String>,
    frontier_model: Option<String>,
    no_sandbox: bool,
    hermetic: bool,
    json_out: bool,
}

impl Default for HeadlessOpts {
    fn default() -> Self {
        Self {
            raw_prompt: String::new(),
            repo: PathBuf::from("."),
            db: PathBuf::from(".evitern/ledger.sqlite"),
            max_turns: DEFAULT_SESSION_MAX_TURNS,
            timeout_s: 300,
            resume: None,
            test_cmd: None,
            stage_b: false,
            trace_jsonl: None,
            verify_reserve_s: 30,
            reasoning_effort: None,
            frontier_model: None,
            no_sandbox: false,
            hermetic: false,
            json_out: false,
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    if let Commands::Init(args) = cli.command {
        let (cfg, verify, discover) = wizard::prepare_init_config(&cli.config, *args, &cli.ov)?;
        return if verify || discover {
            build_rt()?.block_on(wizard::finish_init_async(
                &cli.config,
                cfg,
                verify,
                discover,
                cli.json,
            ))
        } else {
            wizard::finish_init_sync(&cli.config, &cfg, cli.json)
        };
    }
    let cfg = load_cfg(&cli.config, &cli.ov)?;
    match cli.command {
        Commands::Init(_) => Ok(()),
        Commands::Roles { guide } => {
            if guide {
                print!("{}", wizard::ROLES_GUIDE_TEXT);
            } else if cli.json {
                print_json(&cfg.roles)?;
            } else {
                println!("{:#?}", cfg.roles);
            }
            Ok(())
        }
        Commands::Tui {
            db,
            resume,
            attach,
            repo,
            no_sandbox,
        } => {
            if let Some(sid) = attach {
                return build_rt()?.block_on(run_attach_stream(&repo, &sid, 0, cli.json));
            }
            if !std::io::stdout().is_terminal() {
                return Err(EviternError::Config(
                    "tui requires an interactive TTY".into(),
                ));
            }
            let mut ledger = DurableStepLedger::open(&db)?;
            build_rt()?.block_on(tui::run_tui_loop(
                &cfg,
                &mut ledger,
                repo,
                resume,
                Some(db),
                no_sandbox,
            ))
        }
        Commands::Daemon {
            repo,
            db,
            status,
            stop,
        } => build_rt()?.block_on(run_daemon_cmd(cfg, repo, db, (status, stop, cli.json))),
        Commands::Attach {
            session_id,
            repo,
            since_seq,
        } => build_rt()?.block_on(run_attach_stream(&repo, &session_id, since_seq, cli.json)),
        Commands::Serve {
            acp,
            repo,
            db,
            no_sandbox,
        } => {
            if !acp {
                return Err(EviternError::Config(
                    "pass --acp to run stdio ACP server".into(),
                ));
            }
            build_rt()?.block_on(acp::run_acp_stdio(cfg, repo, db, no_sandbox))
        }
        Commands::Codemode {
            code,
            workspace,
            db,
            no_sandbox,
        } => {
            #[cfg(feature = "codemode")]
            {
                let ctx_w = cfg
                    .roles
                    .coordinator
                    .as_ref()
                    .and_then(|r| r.context_window)
                    .unwrap_or(DEFAULT_CONTEXT_WINDOW_TOKENS);
                let mut mcp = McpRegistry::new(ctx_w)?;
                let inv = if cfg.mcp_servers.is_empty() {
                    None
                } else {
                    build_rt()?.block_on(tui::connect_mcp_invoker(&cfg, &mut mcp))
                };
                mcp.seal_initial_catalog()?;
                let mut ccfg = CodemodeConfig::for_workspace(workspace);
                ccfg.host_cmd_timeout_cap_s = cfg.orchestration.host_cmd_timeout_cap_s;
                let mut eng = CodemodeEngine::new(ccfg, mcp)?.with_sandbox(!no_sandbox);
                if let Some(i) = inv {
                    eng = eng.with_mcp_invoker(i);
                }
                if let Some(lp) = db {
                    eng = eng.with_ledger_path(lp);
                }
                print_json(&eng.eval_script(&code)?)
            }
            #[cfg(not(feature = "codemode"))]
            {
                let _ = (code, workspace, db, no_sandbox);
                Err(EviternError::Config(
                    "codemode feature is disabled in this build".into(),
                ))
            }
        }
        Commands::Verify {
            repo,
            test_cmd,
            problem,
            timeout_s,
            db,
            stage_b,
            ..
        } => {
            let rt = build_rt()?;
            let mut l = DurableStepLedger::open(&db)?;
            let sid = format!("verify-{}", unique_id());
            let sb = build_stage_b_ctx(&cfg, stage_b, None)?;
            let dl = DeadlineWatch::with_timeout(Duration::from_secs(timeout_s));
            l.admit_session(&sid, &format!("req-{sid}"), "h0")?;
            let rev = sb.as_ref().map(|(tr, p, r, k)| (tr, p, r, k.as_deref()));
            let out = rt.block_on(run_two_stage_verifier(
                &repo,
                &l,
                &sid,
                &problem,
                &test_cmd,
                timeout_s,
                rev,
                Some(&dl),
            ))?;
            let _ = l.update_session_phase(
                &sid,
                if out.approved {
                    TaskPhase::Completed
                } else {
                    TaskPhase::Interrupted
                },
            );
            print_json(&out)?;
            if !out.approved {
                return Err(EviternError::VerifierRejected("verifier rejected".into()));
            }
            Ok(())
        }
        Commands::Run(mut o) => {
            o.json_out = cli.json;
            build_rt()?.block_on(run_headless(&cfg, *o))
        }
        Commands::Sessions { db, limit } => {
            let l = DurableStepLedger::open(&db)?;
            let rows = l.list_sessions(limit)?;
            if cli.json {
                print_json(&rows)?;
            } else {
                for r in rows {
                    println!("{} | {:?} | epoch={}", r.session_id, r.phase, r.epoch_id);
                }
            }
            Ok(())
        }
        Commands::Audit {
            kind: AuditCommands::Verify { db },
        } => {
            let l = DurableStepLedger::open(&db)?;
            let rep = l.verify_audit_chain()?;
            if cli.json {
                print_json(&serde_json::json!({ "audit_chain": rep, "valid": rep.valid }))?;
            } else {
                println!(
                    "audit_chain: valid={} entries={} broken_at={:?}",
                    rep.valid, rep.entries_checked, rep.broken_at_seq
                );
            }
            if !rep.valid {
                return Err(EviternError::Runtime(
                    "audit chain verification failed".into(),
                ));
            }
            Ok(())
        }
        Commands::Audit {
            kind: AuditCommands::Gc { db, keep_sessions },
        } => {
            let rep = DurableStepLedger::open(&db)?.gc_cas_and_checkpoint(keep_sessions)?;
            if cli.json {
                print_json(&rep)?;
            } else {
                println!("gc complete: {rep:?}");
            }
            Ok(())
        }
        Commands::Bundle {
            session_id,
            out,
            db,
        } => {
            let l = DurableStepLedger::open(&db)?;
            let scrubber = SecretScrubber::new()?;
            let bytes = l.export_flight_bundle(&session_id, &scrubber)?;
            atomic_write_bytes(&out, &bytes, false)?;
            if cli.json {
                print_json(&serde_json::json!({"ok": true, "out": out, "bytes": bytes.len()}))?;
            } else {
                println!("exported {} bytes -> {}", bytes.len(), out.display());
            }
            Ok(())
        }
    }
}

async fn run_daemon_cmd(cfg: Config, r: PathBuf, db: PathBuf, f: (bool, bool, bool)) -> Result<()> {
    if f.0 {
        let v = daemon::daemon_ping(&r).await?;
        return if f.2 {
            print_json(&v)
        } else {
            println!("{v}");
            Ok(())
        };
    }
    if f.1 {
        let v = daemon::daemon_stop(&r).await?;
        return if f.2 {
            print_json(&v)
        } else {
            println!("{v}");
            Ok(())
        };
    }
    let (info, handle) = daemon::start_daemon(cfg, r, db).await?;
    if f.2 {
        print_json(&info)?;
    } else {
        println!("daemon listening on {} (pid={})", info.addr, info.pid);
    }
    handle
        .await
        .map_err(|e| EviternError::Runtime(format!("daemon task: {e}")))?
}

async fn run_attach_stream(repo: &Path, sid: &str, seq: u64, json: bool) -> Result<()> {
    let mut cb = |ev: &serde_json::Value| {
        if json {
            println!("{ev}");
        } else {
            println!(
                "[{}] {}",
                ev["kind"].as_str().unwrap_or(""),
                ev["body"].as_str().unwrap_or("")
            );
        }
    };
    let _ = daemon::daemon_attach(repo, sid, seq, &mut cb).await?;
    Ok(())
}

async fn run_headless(cfg: &Config, o: HeadlessOpts) -> Result<()> {
    let prompt = if o.raw_prompt == "-" {
        let mut buf = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)?;
        buf
    } else {
        o.raw_prompt.clone()
    };
    let mut cfg = cfg.clone();
    if let Some(ref eff) = o.reasoning_effort {
        let parsed = ReasoningEffort::parse(eff)?;
        if let Some(r) = cfg.roles.coordinator.as_mut() {
            r.effort = Some(parsed);
        }
    }
    if let Some(ref m) = o.frontier_model
        && let Some(r) = cfg.roles.coordinator.as_mut()
    {
        r.model = m.clone();
    }
    let role = cfg.coordinator_binding()?.clone();
    let prov = cfg
        .providers
        .get(&role.provider)
        .ok_or_else(|| EviternError::UnknownProvider(role.provider.clone()))?
        .clone();
    let api_key = cfg.resolve_api_key(&role.provider)?;

    let mut ledger = DurableStepLedger::open(&o.db)?;
    let resuming = o.resume.is_some();
    let sid = match o.resume.as_deref() {
        Some("latest") => ledger
            .list_sessions(1)
            .ok()
            .and_then(|v| v.into_iter().next())
            .map(|s| s.session_id)
            .unwrap_or_else(|| format!("run-{}", unique_id())),
        Some(s) => s.to_owned(),
        None => format!("run-{}", unique_id()),
    };
    let _ = ledger.admit_session(&sid, &format!("req-{sid}"), "h0");
    let (_, raw_mem) = ledger.materialize_memory_snapshot()?;
    let mem_view = render_frozen_memory_with_docs(&raw_mem, &o.repo, tui::FROZEN_DOC_MAX_BYTES);

    let mut mcp = McpRegistry::new(role.context_window.unwrap_or(DEFAULT_CONTEXT_WINDOW_TOKENS))?;
    let inv = if cfg.mcp_servers.is_empty() {
        None
    } else {
        tui::connect_mcp_invoker(&cfg, &mut mcp).await
    };
    mcp.seal_initial_catalog()?;

    let mut ccfg = CodemodeConfig::for_solver(o.repo.clone(), o.hermetic);
    ccfg.host_cmd_timeout_cap_s = cfg.orchestration.host_cmd_timeout_cap_s;
    let mut cm = CodemodeEngine::new(ccfg, mcp.clone())?
        .with_session_id(sid.clone())
        .with_ledger_path(o.db.clone())
        .with_sandbox(!o.no_sandbox);
    if let Some(i) = inv.clone() {
        cm = cm.with_mcp_invoker(i);
    }

    let dl = DeadlineWatch::with_timeout(Duration::from_secs(o.timeout_s.max(15)));
    let tr = LlmTransport::new()?;
    let swarm_parent = SwarmParentContext {
        repo: o.repo.clone(),
        session_id: sid.clone(),
        epoch_id: 1,
        epoch_header_sha256: String::new(),
        system_prompt: BUILTIN_SYSTEM_PROMPT.into(),
        mcp: mcp.clone(),
        mcp_invoker: inv.clone(),
        transport: tr.clone(),
        provider: prov.clone(),
        role: role.clone(),
        api_key: api_key.clone(),
        scout_binding: tui::resolve_scout_binding(&cfg),
        ledger_path: Some(o.db.clone()),
        no_sandbox: o.no_sandbox,
        host_cmd_timeout_cap_s: cfg.orchestration.host_cmd_timeout_cap_s,
        max_concurrent_workers: cfg.orchestration.max_concurrent_workers,
        current_depth: 0,
    };
    let cm = cm.set_swarm_invoker(Some(tui::build_swarm_invoker(
        swarm_parent,
        tokio::runtime::Handle::current(),
        Some(dl.clone()),
        o.hermetic,
    )));

    let s_cfg = SessionConfig {
        session_id: sid.clone(),
        max_turns: o.max_turns.max(1),
        verify_reserve_secs: o.verify_reserve_s.max(POST_LOOP_VERIFY_GRACE_SECS),
        include_mcp: !cfg.mcp_servers.is_empty(),
        include_codemode: cfg!(feature = "codemode"),
        prompt_cache_key: Some(format!("run:{sid}")),
        ..SessionConfig::default()
    };
    let sc = evitern_core::SecretScrubber::new()?;
    let mut restored = Vec::new();
    if resuming && let Ok(rows) = ledger.load_session_transcript(&sid) {
        tui::restore_transcript_messages(rows, &sc, &mut restored, None);
        let r = "[interrupted before tool result]";
        tui::repair_restored_tail(&mut ledger, &sid, &mut restored, &sc, r);
        tr.seed_tool_call_seq_from_messages(1, &restored);
    }

    let mut engine = SessionEngine::new(tr, prov, role, api_key, Arc::new(cm), s_cfg);
    engine.push_message(ChatMessage::new(
        "system",
        format!("{BUILTIN_SYSTEM_PROMPT}\n\n{mem_view}"),
    ));
    restored.into_iter().for_each(|m| engine.push_message(m));
    let base = engine.messages().len();
    let user_msg = if base == 1 {
        let mf = build_turn0_workspace_manifest_with_query(&o.repo, &ledger, &prompt);
        format!("{mf}\n\n{prompt}")
    } else {
        prompt.clone()
    };
    engine.push_message(ChatMessage::new("user", user_msg));

    let trace_path = o.trace_jsonl.clone();
    let outcome = engine
        .run_until_done(Some(&dl), |ev| {
            if let Some(ref tp) = trace_path
                && let Ok(line) = serde_json::to_string(&ev)
                && let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(tp)
            {
                let clean = sc.scrub_cow(&line);
                let _ = std::io::Write::write_all(&mut f, format!("{clean}\n").as_bytes());
            }
        })
        .await?;

    let _ = tui::persist_session_messages(&mut ledger, &sid, &engine.messages()[base..], &sc);

    // Independent 15s grace deadline for post-loop verification + summary flush.
    let grace_dl = post_loop_verify_deadline(Some(&dl));
    let mut verified: Option<bool> = None;
    if let Some(ref tcmd) = o.test_cmd {
        let sb = build_stage_b_ctx(&cfg, o.stage_b, None)?;
        let rev = sb.as_ref().map(|(tr, p, r, k)| (tr, p, r, k.as_deref()));
        let v_res = run_two_stage_verifier(
            &o.repo,
            &ledger,
            &sid,
            &prompt,
            tcmd,
            grace_dl.remaining().as_secs().max(1),
            rev,
            Some(&grace_dl),
        )
        .await;
        verified = Some(v_res.is_ok_and(|v| v.approved));
    }

    let summary = serde_json::json!({
        "kind": "summary",
        "session_id": sid,
        "stop_reason": outcome.reason,
        "turns": outcome.turns,
        "usage": outcome.total_usage,
        "verified": verified,
        "final_text": outcome.final_text,
    });
    if let Some(ref tp) = o.trace_jsonl
        && let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(tp)
    {
        let _ = std::io::Write::write_all(&mut f, format!("{summary}\n").as_bytes());
    }
    let _ = ledger.update_session_phase(&sid, TaskPhase::Completed);
    let _ = ledger.checkpoint_passive();

    if o.json_out {
        print_json(&summary)?;
    } else {
        println!("{}", outcome.final_text);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_init_probe_help_version_and_equals_flags() {
        assert!(matches!(
            Cli::try_parse_from(["evitern", "--version"]),
            Err(ParseExit::Version)
        ));
        assert!(matches!(
            Cli::try_parse_from(["evitern", "-V"]),
            Err(ParseExit::Version)
        ));
        assert!(matches!(
            Cli::try_parse_from(["evitern", "--help"]),
            Err(ParseExit::Help(_))
        ));
        assert!(matches!(
            Cli::try_parse_from(["evitern", "-h"]),
            Err(ParseExit::Help(_))
        ));
        let c = Cli::try_parse_from([
            "evitern",
            "--config=custom.toml",
            "setup",
            "--non-interactive",
            "--mode=asymmetric",
            "--provider",
            "p1",
            "--base-url=https://api.example/v1",
            "--coordinator-model",
            "m1",
            "--verify",
            "--discover-models",
        ]);
        assert!(matches!(
            c,
            Ok(Cli {
                config,
                command: Commands::Init(a),
                ..
            }) if config == std::path::Path::new("custom.toml")
                && a.non_interactive
                && a.mode == "asymmetric"
                && a.verify
                && a.discover_models
                && a.provider.as_deref() == Some("p1")
        ));
    }

    #[test]
    fn cli_parses_daemon_and_attach_subcommands() {
        let d = Cli::try_parse_from(["evitern", "daemon", "--repo", "r1", "--db", "d1.sqlite"]);
        assert!(matches!(
            d,
            Ok(Cli {
                command: Commands::Daemon {
                    ref repo,
                    ref db,
                    status: false,
                    stop: false,
                },
                ..
            }) if repo == &PathBuf::from("r1") && db == &PathBuf::from("d1.sqlite")
        ));
        let st = Cli::try_parse_from(["evitern", "daemon", "--status"]);
        assert!(matches!(
            st,
            Ok(Cli {
                command: Commands::Daemon {
                    status: true,
                    stop: false,
                    ..
                },
                ..
            })
        ));
        let sp = Cli::try_parse_from(["evitern", "daemon", "--stop"]);
        assert!(matches!(
            sp,
            Ok(Cli {
                command: Commands::Daemon {
                    status: false,
                    stop: true,
                    ..
                },
                ..
            })
        ));
        let ta = Cli::try_parse_from(["evitern", "tui", "--attach", "sess-42", "--repo", "r2"]);
        assert!(matches!(
            ta,
            Ok(Cli {
                command: Commands::Tui { attach: Some(ref s), ref repo, .. },
                ..
            }) if s == "sess-42" && repo == &PathBuf::from("r2")
        ));
        let at = Cli::try_parse_from([
            "evitern",
            "attach",
            "sess-99",
            "--repo",
            "r3",
            "--since-seq",
            "5",
        ]);
        assert!(matches!(
            at,
            Ok(Cli {
                command: Commands::Attach { ref session_id, ref repo, since_seq: 5 },
                ..
            }) if session_id == "sess-99" && repo == &PathBuf::from("r3")
        ));
    }

    #[test]
    fn headless_resume_roundtrip_preserves_manifest_tool_calls_and_results_without_duplication()
    -> Result<()> {
        let mut ledger = DurableStepLedger::open_in_memory()?;
        let _ = ledger.admit_session("run-rt-1", "req-1", "h0");
        let scrubber = evitern_core::SecretScrubber::new()?;
        let tcs = vec![evitern_runtime::WireToolCall {
            id: "call_1".into(),
            name: "read_file".into(),
            arguments: r#"{"path":"docs/SPEC.md"}"#.into(),
        }];
        let turn1 = vec![
            ChatMessage::new("user", "<workspace_manifest/>\n\nPhase 1 prompt"),
            ChatMessage::assistant_tool_calls("reading spec", tcs.clone()),
            ChatMessage::tool_result("call_1", "SPEC_CONTENT_20K"),
            ChatMessage::new("assistant", "Phase 1 complete"),
        ];
        assert!(tui::persist_session_messages(&mut ledger, "run-rt-1", &turn1, &scrubber).is_ok());

        let rows = ledger
            .load_session_transcript("run-rt-1")
            .unwrap_or_default();
        let mut restored = Vec::new();
        tui::restore_transcript_messages(rows, &scrubber, &mut restored, None);
        assert_eq!(restored.len(), 4);
        assert_eq!(restored[0].role, "user");
        assert_eq!(
            restored[0].content,
            "<workspace_manifest/>\n\nPhase 1 prompt"
        );
        assert_eq!(restored[1].role, "assistant");
        assert_eq!(restored[1].content, "reading spec");
        assert_eq!(restored[1].tool_calls, tcs);
        assert_eq!(restored[2].role, "tool");
        assert_eq!(restored[2].tool_call_id.as_deref(), Some("call_1"));
        assert_eq!(restored[2].content, "SPEC_CONTENT_20K");
        assert_eq!(restored[3].role, "assistant");
        assert_eq!(restored[3].content, "Phase 1 complete");

        let turn2 = vec![
            ChatMessage::new("user", "Phase 2 prompt"),
            ChatMessage::new("assistant", "Phase 2 complete"),
        ];
        assert!(tui::persist_session_messages(&mut ledger, "run-rt-1", &turn2, &scrubber).is_ok());
        let rows2 = ledger
            .load_session_transcript("run-rt-1")
            .unwrap_or_default();
        let mut restored2 = Vec::new();
        tui::restore_transcript_messages(rows2, &scrubber, &mut restored2, None);
        assert_eq!(restored2.len(), 6);
        assert_eq!(restored2[4].content, "Phase 2 prompt");
        assert_eq!(restored2[5].content, "Phase 2 complete");
        Ok(())
    }
}
