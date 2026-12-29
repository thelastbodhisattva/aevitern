#![allow(dead_code, unused_imports)]
//! Wave 5 (`v1.0.0` Gold Seal) Historical Bug Regression Suite (`v0.1–v0.8` + Waves 1–4).
//!
//! Black-box CLI (`env!("CARGO_BIN_EXE_evitern")`) + core/runtime end-to-end regressions
//! guaranteeing every historical defect remains permanently sealed on Windows x64 & Linux x64.

use evitern_core::*;
use evitern_runtime::*;
use serde_json::{Value, json};
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

const EVITERN_BIN: &str = env!("CARGO_BIN_EXE_evitern");

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn find_python_bin() -> &'static str {
    for bin in ["python", "python3"] {
        if Command::new(bin)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            return bin;
        }
    }
    "python3"
}

fn init_git_repo(dir: &Path) -> Result<()> {
    let run = |args: &[&str]| -> Result<()> {
        let out = Command::new("git").args(args).current_dir(dir).output()?;
        if !out.status.success() {
            return Err(EviternError::Runtime(format!(
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(())
    };
    run(&["init", "-q"])?;
    run(&["config", "user.email", "wave5@evitern.local"])?;
    run(&["config", "user.name", "Wave5"])?;
    run(&["add", "."])?;
    run(&["commit", "-q", "-m", "init"])?;
    Ok(())
}

fn write_local_config(dir: &Path, addr: SocketAddr, model: &str) -> Result<PathBuf> {
    let cfg_path = dir.join(".evitern/config.toml");
    if let Some(p) = cfg_path.parent() {
        std::fs::create_dir_all(p)?;
    }
    let toml = format!(
        "[orchestration]\nmode = \"solo\"\nhost_cmd_timeout_cap_s = 30\nmax_concurrent_workers = 4\n\n\
         [providers.local]\nprotocol = \"open_ai_compatible\"\nbase_url = \"http://{addr}/v1\"\nauth_mode = \"none\"\n\n\
         [roles.coordinator]\nprovider = \"local\"\nmodel = \"{model}\"\n"
    );
    std::fs::write(&cfg_path, toml)?;
    Ok(cfg_path)
}

fn read_http_method_and_json(stream: &mut TcpStream) -> Option<(String, Option<Value>)> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let (mut hdr_end, mut clen, mut method) = (None::<usize>, 0usize, String::new());
    loop {
        let n = match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        buf.extend_from_slice(&tmp[..n]);
        if hdr_end.is_none()
            && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
        {
            hdr_end = Some(pos + 4);
            let hdrs = String::from_utf8_lossy(&buf[..pos]);
            let mut lines = hdrs.lines();
            if let Some(rl) = lines.next() {
                method = rl.split_whitespace().next().unwrap_or_default().to_owned();
            }
            for line in lines {
                if let Some((k, v)) = line.split_once(':')
                    && k.trim().eq_ignore_ascii_case("content-length")
                    && let Ok(len) = v.trim().parse::<usize>()
                {
                    clen = len;
                }
            }
        }
        if let Some(he) = hdr_end
            && buf.len() >= he + clen
        {
            let body = (clen > 0)
                .then(|| serde_json::from_slice(&buf[he..he + clen]).ok())
                .flatten();
            return Some((method, body));
        }
    }
    None
}

enum MockReply {
    Text(String),
    RawSse(String),
}

struct MockLlmGuard {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    recorded: Arc<std::sync::Mutex<Vec<Value>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MockLlmGuard {
    fn start(mut handler: impl FnMut(&Value) -> MockReply + Send + 'static) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = Arc::clone(&stop);
        let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec_c = Arc::clone(&recorded);
        let thread = std::thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                let Ok((mut s, _)) = listener.accept() else {
                    break;
                };
                if stop_c.load(Ordering::Relaxed) {
                    break;
                }
                let Some((method, body_opt)) = read_http_method_and_json(&mut s) else {
                    continue;
                };
                if !method.eq_ignore_ascii_case("POST") {
                    let _ = s.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    let _ = s.flush();
                    continue;
                }
                let Some(body) = body_opt else {
                    continue;
                };
                if let Ok(mut g) = rec_c.lock() {
                    g.push(body.clone());
                }
                match handler(&body) {
                    MockReply::Text(reply) => {
                        if body["stream"].as_bool() == Some(false) {
                            let pay = json!({
                                "choices": [{"message": {"role": "assistant", "content": reply}, "finish_reason": "stop"}],
                                "usage": {"prompt_tokens": 256, "completion_tokens": 8}
                            })
                            .to_string();
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{pay}",
                                pay.len()
                            );
                            let _ = s.write_all(resp.as_bytes());
                            let _ = s.flush();
                        } else {
                            let sse = format!(
                                "data: {}\n\ndata: [DONE]\n\n",
                                json!({
                                    "choices": [{"delta": {"content": reply}, "finish_reason": "stop"}],
                                    "usage": {"prompt_tokens": 256, "prompt_tokens_details": {"cached_tokens": 200}, "completion_tokens": 8}
                                })
                            );
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                                sse.len()
                            );
                            let _ = s.write_all(resp.as_bytes());
                            let _ = s.flush();
                        }
                    }
                    MockReply::RawSse(sse) => {
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                            sse.len()
                        );
                        let _ = s.write_all(resp.as_bytes());
                        let _ = s.flush();
                    }
                }
            }
        });
        Ok(Self {
            addr,
            stop,
            recorded,
            thread: Some(thread),
        })
    }

    fn reqs(&self) -> Vec<Value> {
        self.recorded.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl Drop for MockLlmGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.addr);
        if let Some(th) = self.thread.take() {
            let _ = th.join();
        }
    }
}

fn parse_last_json_object(stdout: &str) -> Result<Value> {
    if let Ok(v) = serde_json::from_str::<Value>(stdout.trim()) {
        return Ok(v);
    }
    for line in stdout.lines().rev() {
        let t = line.trim();
        if t.starts_with('{')
            && let Ok(v) = serde_json::from_str::<Value>(t)
        {
            return Ok(v);
        }
    }
    Err(EviternError::Runtime(format!(
        "no JSON object found in stdout: {stdout}"
    )))
}

#[test]
fn reg_version_1_0_0_and_help_flags_contract() -> Result<()> {
    let ver = Command::new(EVITERN_BIN).arg("--version").output()?;
    assert!(ver.status.success());
    let ver_s = String::from_utf8_lossy(&ver.stdout);
    assert_eq!(
        ver_s.trim(),
        concat!("evitern ", env!("CARGO_PKG_VERSION")),
        "v1.0.0 gold seal requires `evitern --version` == `evitern 1.0.0`"
    );

    let short_v = Command::new(EVITERN_BIN).arg("-V").output()?;
    assert!(short_v.status.success());
    assert_eq!(
        String::from_utf8_lossy(&short_v.stdout).trim(),
        concat!("evitern ", env!("CARGO_PKG_VERSION"))
    );

    let help = Command::new(EVITERN_BIN).arg("--help").output()?;
    assert!(help.status.success());
    let h = String::from_utf8_lossy(&help.stdout);
    for expected in ["solve", "bundle", "daemon", "attach", "serve", "tui"] {
        assert!(h.contains(expected), "--help missing `{expected}`: {h}");
    }
    let solve_help = Command::new(EVITERN_BIN)
        .args(["solve", "--help"])
        .output()?;
    assert!(solve_help.status.success());
    let sh = String::from_utf8_lossy(&solve_help.stdout);
    assert!(
        sh.contains("--hermetic"),
        "solve --help missing `--hermetic`: {sh}"
    );
    assert!(
        !h.contains("--route-v040") && !sh.contains("--route-v040"),
        "subtracted A1 flag --route-v040 must not exist in help output"
    );
    Ok(())
}

#[test]
fn reg_daemon_csprng_secret_scrubbing_owner_perms_and_jsonl() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("ev_w5_daemon_{}", unique_id()));
    std::fs::create_dir_all(dir.join("src"))?;
    std::fs::write(dir.join("src/a.py"), "V = 1\n")?;
    let _g = TempDirGuard(dir.clone());

    let secret = format!(
        "{}{}",
        "sk-ant-api03-", "ZYXWVU1234567890zyxwvu1234567890zyxwvu12"
    );
    let secret_srv = secret.clone();
    let mock = MockLlmGuard::start(move |_| {
        MockReply::Text(format!("Daemon saw secret {secret_srv} and completed."))
    })?;
    let cfg = write_local_config(&dir, mock.addr, "m-daemon-w5")?;
    let db = dir.join(".evitern/ledger.sqlite");

    let mut child = Command::new(EVITERN_BIN)
        .args([
            "--config",
            &cfg.to_string_lossy(),
            "--json",
            "daemon",
            "--repo",
            &dir.to_string_lossy(),
            "--db",
            &db.to_string_lossy(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let info_path = dir.join(".evitern/daemon.json");
    let mut info_val = None::<Value>;
    for _ in 0..80 {
        if let Ok(raw) = std::fs::read_to_string(&info_path)
            && let Ok(v) = serde_json::from_str::<Value>(&raw)
        {
            info_val = Some(v);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let info = info_val.ok_or_else(|| EviternError::Runtime("daemon.json not created".into()))?;
    let addr = info["addr"]
        .as_str()
        .ok_or_else(|| EviternError::Runtime("missing addr".into()))?;
    let token = info["token"]
        .as_str()
        .ok_or_else(|| EviternError::Runtime("missing token".into()))?;
    assert_eq!(token.len(), 64);
    assert!(
        token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    );

    let rpc = |req: Value| -> Result<Value> {
        let mut s = TcpStream::connect(addr)?;
        s.write_all(format!("{req}\n").as_bytes())?;
        s.flush()?;
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line)?;
        Ok(serde_json::from_str(&line)?)
    };
    assert_eq!(rpc(json!({"op": "ping", "token": "bad"}))?["ok"], false);
    let sub = rpc(json!({
        "op": "submit",
        "token": token,
        "session_id": "w5-d-1",
        "prompt": format!("Run with {secret}")
    }))?;
    assert_eq!(sub["ok"], true);

    // Attach via CLI binary until completion.
    let att = Command::new(EVITERN_BIN)
        .args([
            "--config",
            &cfg.to_string_lossy(),
            "--json",
            "attach",
            "w5-d-1",
            "--repo",
            &dir.to_string_lossy(),
        ])
        .output()?;
    assert!(att.status.success());
    let att_out = String::from_utf8_lossy(&att.stdout);
    assert!(
        !att_out.contains(&secret) && att_out.contains("[REDACTED_SECRET]"),
        "daemon attach must scrub secrets: {att_out}"
    );

    let jp = dir.join(".evitern/tasks/w5-d-1.jsonl");
    let raw_jsonl = std::fs::read_to_string(&jp)?;
    assert!(
        !raw_jsonl.contains(&secret) && raw_jsonl.contains("[REDACTED_SECRET]"),
        "daemon task jsonl must scrub secrets: {raw_jsonl}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(dir.join(".evitern/tasks"))?
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(std::fs::metadata(&jp)?.permissions().mode() & 0o777, 0o600);
    }

    let stop_out = Command::new(EVITERN_BIN)
        .args([
            "--config",
            &cfg.to_string_lossy(),
            "daemon",
            "--stop",
            "--repo",
            &dir.to_string_lossy(),
        ])
        .output()?;
    assert!(stop_out.status.success());
    let _ = child.wait();
    assert!(!info_path.exists());
    Ok(())
}
