use crate::process::is_sensitive_env_key;
use evitern_core::{EviternError, Result, canonical_rel_path};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, atomic::*, mpsc};
use std::time::{Duration, Instant};

pub const DEFAULT_LSP_TIMEOUT_MS: u64 = 8_000;
const MAX_FRAME: usize = 8 * 1024 * 1024;
type Stdin = Arc<Mutex<ChildStdin>>;
type Rx = mpsc::Receiver<Value>;
type DiagMap = Arc<Mutex<HashMap<String, Vec<LspDiagnostic>>>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspDiagnostic {
    pub file: String,
    pub line: u32,
    pub col: u32,
    pub severity: u32,
    pub code: String,
    pub message: String,
}

#[derive(Debug)]
struct Proc(Child, Stdin, Rx, u64, HashMap<String, i64>);

#[derive(Debug, Default)]
pub struct LspMux {
    root: PathBuf,
    tmo: u64,
    overrides: HashMap<String, Vec<String>>,
    servers: HashMap<String, Option<Proc>>,
    diags: DiagMap,
    seq: Arc<AtomicU64>,
    dirty: Option<u64>,
}

fn rt(m: impl std::fmt::Display) -> EviternError {
    EviternError::Runtime(m.to_string())
}

fn norm_p(p: &Path) -> String {
    let raw = p.to_string_lossy();
    raw.strip_prefix(r"\\?\").unwrap_or(&raw).replace('\\', "/")
}

pub(crate) fn path_to_file_uri(p: &Path) -> String {
    let s = norm_p(p).replace(' ', "%20");
    format!("file://{}{s}", if s.starts_with('/') { "" } else { "/" })
}

pub(crate) fn file_uri_to_rel(root: &Path, uri: &str) -> String {
    let u = uri.strip_prefix("file://").unwrap_or(uri);
    let u = u.replace("%20", " ").replace('\\', "/");
    let u = u.replace("%3A", ":").replace("%3a", ":");
    let win = u.starts_with('/') && u.as_bytes().get(2) == Some(&b':');
    let p = &u[usize::from(win)..];
    let r = norm_p(root);
    let r = r.trim_end_matches('/');
    let eq = |h: &str| h == r || (cfg!(windows) && h.eq_ignore_ascii_case(r));
    let ok = p.get(..r.len()).is_some_and(eq) && p.as_bytes().get(r.len()) == Some(&b'/');
    p.get(r.len() + 1..).filter(|_| ok).unwrap_or(p).into()
}

fn lang_spec(ext: &str) -> Option<(&'static str, &'static str)> {
    const PY: &str = "basedpyright-langserver --stdio|pyright-langserver --stdio";
    const TS: &str = "vtsls --stdio|typescript-language-server --stdio";
    Some(match ext {
        "rs" => ("rust", "rust-analyzer"),
        "go" => ("go", "gopls"),
        "py" => ("python", PY),
        "ts" | "tsx" | "js" | "jsx" => ("typescript", TS),
        "c" | "cc" | "cpp" | "h" | "hpp" => ("cpp", "clangd"),
        "java" => ("java", "jdtls"),
        "blood" => ("blood", "blood lsp"),
        _ => return None,
    })
}

/// Converts a 0-based UTF-8 byte column into an LSP UTF-16 code-unit column offset.
pub fn utf16_col_offset(line: &str, byte_col: u32) -> u32 {
    let clamped = (byte_col as usize).min(line.len());
    let mut boundary = clamped;
    while boundary > 0 && !line.is_char_boundary(boundary) {
        boundary -= 1;
    }
    line[..boundary].encode_utf16().count() as u32
}

/// Computes `(added, resolved)` LSP diagnostic deltas between pre-edit and post-edit snapshots.
pub fn diagnostic_delta(
    before: &[LspDiagnostic],
    after: &[LspDiagnostic],
) -> (Vec<LspDiagnostic>, Vec<LspDiagnostic>) {
    let added = after
        .iter()
        .filter(|d| !before.contains(d))
        .cloned()
        .collect();
    let resolved = before
        .iter()
        .filter(|d| !after.contains(d))
        .cloned()
        .collect();
    (added, resolved)
}

fn send_msg(stdin: &Stdin, msg: &Value) -> Result<()> {
    let body = serde_json::to_vec(msg)?;
    let mut g = stdin.lock().map_err(|_| rt("lsp stdin"))?;
    write!(g, "Content-Length: {}\r\n\r\n", body.len())?;
    g.write_all(&body)?;
    Ok(g.flush()?)
}

fn read_frame<R: BufRead>(r: &mut R) -> Option<Value> {
    let (mut line, mut len) = (String::new(), None::<usize>);
    while r.read_line(&mut line).ok()? > 0 {
        let t = line.trim();
        if t.is_empty() {
            break;
        }
        if t.len() > 15 && t[..15].eq_ignore_ascii_case("content-length:") {
            len = t[15..].trim().parse().ok();
        }
        line.clear();
    }
    let mut buf = vec![0u8; len.filter(|&n| n > 0 && n <= MAX_FRAME)?];
    r.read_exact(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}

fn store_diags(diags: &DiagMap, root: &Path, p: &Value) -> bool {
    let (Some(u), Some(arr)) = (p["uri"].as_str(), p["diagnostics"].as_array()) else {
        return false;
    };
    let file = file_uri_to_rel(root, u);
    let mut list = Vec::with_capacity(arr.len());
    for d in arr {
        let (s, cv) = (&d["range"]["start"], &d["code"]);
        let ci = cv.as_i64().map(|n| n.to_string());
        let code = cv.as_str().map(str::to_owned).or(ci).unwrap_or_default();
        list.push(LspDiagnostic {
            file: file.clone(),
            line: s["line"].as_u64().unwrap_or(0) as u32 + 1,
            col: s["character"].as_u64().unwrap_or(0) as u32,
            severity: d["severity"].as_u64().unwrap_or(1) as u32,
            code,
            message: d["message"].as_str().unwrap_or("").into(),
        });
    }
    if let Ok(mut g) = diags.lock() {
        g.insert(file, list);
    }
    true
}

fn read_diags(diags: &DiagMap, filter: Option<&str>) -> Vec<LspDiagnostic> {
    let Ok(g) = diags.lock() else {
        return Vec::new();
    };
    let mut out = match filter {
        Some(f) => g.get(f).cloned().unwrap_or_default(),
        None => g.values().flatten().cloned().collect(),
    };
    out.sort_by(|a, b| (&a.file, a.line, a.col, &a.code).cmp(&(&b.file, b.line, b.col, &b.code)));
    out
}

impl Proc {
    fn req(&mut self, m: &str, params: Value, tmo: u64) -> Result<Value> {
        let id = self.3;
        self.3 += 1;
        let msg = json!({"jsonrpc":"2.0","id":id,"method":m,"params":params});
        send_msg(&self.1, &msg)?;
        let dl = Instant::now() + Duration::from_millis(tmo.max(1));
        while let Some(rem) = dl.checked_duration_since(Instant::now()) {
            match self.2.recv_timeout(rem) {
                Ok(v) if v["id"].as_u64() != Some(id) => {}
                Ok(v) if v["error"].is_null() => return Ok(v["result"].clone()),
                Ok(v) => return Err(rt(format!("lsp {m}: {}", v["error"]))),
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(_) => return Err(rt(format!("lsp {m} closed"))),
            }
        }
        Err(EviternError::DeadlineExceeded(format!("lsp {m}")))
    }

    fn sync_doc(&mut self, r: &Path, d: (&str, &str), t: Option<&str>) -> Result<(String, bool)> {
        let (rel, lang) = d;
        let uri = path_to_file_uri(&r.join(rel));
        if t.is_none() && self.4.contains_key(rel) {
            return Ok((uri, false));
        }
        let body = t.map_or_else(|| std::fs::read_to_string(r.join(rel)), |s| Ok(s.into()))?;
        let v = self.4.entry(rel.into()).or_insert(0);
        *v += 1;
        let msg = if *v == 1 {
            json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":lang,"version":1,"text":body}}})
        } else {
            json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":*v},"contentChanges":[{"text":body}]}})
        };
        send_msg(&self.1, &msg)?;
        Ok((uri, true))
    }

    fn shutdown(&mut self) {
        let _ = self.req("shutdown", Value::Null, 150);
        let exit = json!({"jsonrpc":"2.0","method":"exit","params":null});
        let _ = send_msg(&self.1, &exit);
        std::thread::sleep(Duration::from_millis(40));
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            crate::process::kill_pgid(self.0.id());
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn norm_locs(root: &Path, val: &Value) -> Vec<Value> {
    let one = if val.is_object() {
        std::slice::from_ref(val)
    } else {
        &[]
    };
    let xs = val.as_array().map_or(one, Vec::as_slice);
    let u = |v: &Value, k| v[k].as_u64().unwrap_or(0);
    let mut rows = Vec::new();
    for it in xs {
        let Some(uri) = it["uri"].as_str().or_else(|| it["targetUri"].as_str()) else {
            continue;
        };
        let ks = ["range", "targetSelectionRange", "targetRange"];
        let Some(r) = ks
            .into_iter()
            .find_map(|k| it[k].is_object().then_some(&it[k]))
        else {
            continue;
        };
        let (s, e) = (&r["start"], &r["end"]);
        let (sl, sc) = (u(s, "line") + 1, u(s, "character"));
        let (el, ec) = (u(e, "line") + 1, u(e, "character"));
        rows.push((file_uri_to_rel(root, uri), sl, sc, el, ec));
    }
    rows.sort();
    rows.dedup();
    rows.into_iter().map(|(file, line, col, end_line, end_col)| json!({"file":file,"line":line,"col":col,"end_line":end_line,"end_col":end_col})).collect()
}

impl LspMux {
    pub fn new(workspace_root: PathBuf) -> Self {
        let mut s = Self::default();
        s.root = std::fs::canonicalize(&workspace_root).unwrap_or(workspace_root);
        s.tmo = DEFAULT_LSP_TIMEOUT_MS;
        s
    }

    pub fn with_timeout_ms(mut self, ms: u64) -> Self {
        self.tmo = ms.max(1);
        self
    }

    pub fn register_server_override(&mut self, ext: &str, cmd: String, mut args: Vec<String>) {
        let k = ext.trim_start_matches('.').to_ascii_lowercase();
        if let Some(Some(mut old)) = self.servers.remove(&format!("ext:{k}")) {
            old.shutdown();
        }
        args.insert(0, cmd);
        self.overrides.insert(k, args);
    }

    fn spawn(&self, argv: &[String]) -> Result<Proc> {
        let cmd = argv.first().map(String::as_str).unwrap_or("");
        let run = |bin: &str| {
            let mut c = Command::new(bin);
            for (k, _) in std::env::vars_os() {
                if k.to_str().is_some_and(is_sensitive_env_key) {
                    c.env_remove(k);
                }
            }
            #[cfg(unix)]
            std::os::unix::process::CommandExt::process_group(&mut c, 0);
            c.args(&argv[1..]).current_dir(&self.root);
            c.stdin(Stdio::piped()).stdout(Stdio::piped());
            c.stderr(Stdio::null()).spawn()
        };
        let cmd2 = format!("{cmd}.cmd");
        let sp = run(cmd).or_else(|e| if cfg!(windows) { run(&cmd2) } else { Err(e) });
        let mut child = sp.map_err(|e| rt(format!("lsp {cmd}: {e}")))?;
        let sin = child.stdin.take().ok_or_else(|| rt("no stdin"))?;
        let sout = child.stdout.take().ok_or_else(|| rt("no stdout"))?;
        let (stdin, (tx, rx)) = (Arc::new(Mutex::new(sin)), mpsc::channel());
        let (rr, rs) = (self.root.clone(), Arc::clone(&stdin));
        let (rd, rq) = (Arc::clone(&self.diags), Arc::clone(&self.seq));
        std::thread::spawn(move || {
            let mut rdr = BufReader::new(sout);
            while let Some(m) = read_frame(&mut rdr) {
                let (meth, id) = (m["method"].as_str(), &m["id"]);
                if meth == Some("textDocument/publishDiagnostics")
                    && store_diags(&rd, &rr, &m["params"])
                {
                    rq.fetch_add(1, Ordering::Release);
                } else if !id.is_null() && meth.is_some() {
                    let _ = send_msg(&rs, &json!({"jsonrpc":"2.0","id":id,"result":null}));
                } else if !id.is_null() {
                    let _ = tx.send(m);
                }
            }
        });
        let mut p = Proc(child, stdin, rx, 1, HashMap::new());
        let uri = path_to_file_uri(&self.root);
        let init = json!({"processId":std::process::id(),"rootUri":uri,"workspaceFolders":[{"uri":uri,"name":"ws"}],"capabilities":{"textDocument":{"hover":{"contentFormat":["markdown","plaintext"]},"definition":{"linkSupport":true},"publishDiagnostics":{}}}});
        if let Err(e) = p.req("initialize", init, self.tmo) {
            p.shutdown();
            return Err(e);
        }
        let _ = send_msg(
            &p.1,
            &json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
        );
        Ok(p)
    }

    fn resolve(&mut self, rel: &str, auto: bool) -> Result<(String, String, String)> {
        let norm = canonical_rel_path(rel)?;
        let ext = Path::new(&norm).extension().and_then(|e| e.to_str());
        let ext = ext.unwrap_or("").to_ascii_lowercase();
        let (key, lang, cands) = if let Some(argv) = self.overrides.get(&ext) {
            let l = lang_spec(&ext).map_or(ext.clone(), |s| s.0.into());
            (format!("ext:{ext}"), l, vec![argv.clone()])
        } else if let Some((l, cs)) = lang_spec(&ext) {
            let split = |s: &str| s.split_whitespace().map(str::to_owned).collect();
            (l.into(), l.into(), cs.split('|').map(split).collect())
        } else {
            return Err(rt(format!("no lsp .{ext}")));
        };
        match self.servers.get(&key) {
            Some(Some(_)) => return Ok((key, norm, lang)),
            Some(None) => return Err(rt("lsp off")),
            None if !auto => return Err(rt("lsp idle")),
            None => {}
        }
        let mut last = None;
        for argv in &cands {
            match self.spawn(argv) {
                Ok(p) => {
                    self.servers.insert(key.clone(), Some(p));
                    return Ok((key, norm, lang));
                }
                Err(e) => last = Some(e),
            }
        }
        self.servers.insert(key, None);
        Err(last.unwrap_or_else(|| rt("lsp unavailable")))
    }

    fn pos_req(&mut self, rel: &str, pos: (u32, u32), m: &str, ctx: bool) -> Result<Value> {
        let (key, norm, lang) = self.resolve(rel, true)?;
        let (root, tmo) = (self.root.clone(), self.tmo);
        let prev = self.seq.load(Ordering::Acquire);
        let p = self.servers.get_mut(&key).and_then(Option::as_mut);
        let p = p.ok_or_else(|| rt("lsp missing"))?;
        let (uri, opened) = p.sync_doc(&root, (&norm, &lang), None)?;
        self.dirty = opened.then_some(prev).or(self.dirty);
        let char_col = std::fs::read_to_string(root.join(&norm))
            .ok()
            .and_then(|txt| {
                txt.lines()
                    .nth(pos.0.saturating_sub(1) as usize)
                    .map(|l| utf16_col_offset(l, pos.1))
            })
            .unwrap_or(pos.1);
        let mut params = json!({"textDocument":{"uri":uri},"position":{"line":pos.0.saturating_sub(1),"character":char_col}});
        if ctx && let Some(o) = params.as_object_mut() {
            o.insert("context".into(), json!({"includeDeclaration":true}));
        }
        p.req(m, params, tmo)
    }

    pub fn definition(&mut self, rel_path: &str, line: u32, col: u32) -> Result<Value> {
        let r = self.pos_req(rel_path, (line, col), "textDocument/definition", false)?;
        Ok(json!({"locations": norm_locs(&self.root, &r)}))
    }

    pub fn references(&mut self, rel: &str, line: u32, col: u32, limit: usize) -> Result<Value> {
        let r = self.pos_req(rel, (line, col), "textDocument/references", true)?;
        let mut locs = norm_locs(&self.root, &r);
        locs.truncate(limit.clamp(1, 200));
        Ok(json!({"locations": locs}))
    }

    pub fn hover_type(&mut self, rel_path: &str, line: u32, col: u32) -> Result<Value> {
        let r = self.pos_req(rel_path, (line, col), "textDocument/hover", false)?;
        let c = &r["contents"];
        let mut h = Vec::new();
        for v in c.as_array().map_or(std::slice::from_ref(c), Vec::as_slice) {
            h.extend(v.as_str().or(v["value"].as_str()));
        }
        Ok(json!({"hover": h.join("\n")}))
    }

    pub fn diagnostics(&mut self, rel_path: Option<&str>) -> Vec<LspDiagnostic> {
        let filter = rel_path.and_then(|r| canonical_rel_path(r).ok());
        if let Some(ref rel) = filter
            && let Ok((k, n, l)) = self.resolve(rel, true)
            && let Some(Some(p)) = self.servers.get_mut(&k)
        {
            let prev = self.seq.load(Ordering::Acquire);
            if let Ok((uri, opened)) = p.sync_doc(&self.root, (&n, &l), None) {
                self.dirty = opened.then_some(prev).or(self.dirty);
                if let Ok(pulled) = p.req(
                    "textDocument/diagnostic",
                    json!({"textDocument": {"uri": uri}}),
                    self.tmo.min(1_500),
                ) && let Some(items) = pulled.get("items").and_then(Value::as_array)
                {
                    let mut out = Vec::with_capacity(items.len());
                    for d in items {
                        let st = &d["range"]["start"];
                        out.push(LspDiagnostic {
                            file: n.clone(),
                            line: st["line"].as_u64().unwrap_or(0) as u32 + 1,
                            col: st["character"].as_u64().unwrap_or(0) as u32,
                            severity: d["severity"].as_u64().unwrap_or(1) as u32,
                            code: d["code"]
                                .as_str()
                                .map(str::to_owned)
                                .or_else(|| d["code"].as_i64().map(|v| v.to_string()))
                                .unwrap_or_default(),
                            message: d["message"].as_str().unwrap_or_default().to_owned(),
                        });
                    }
                    self.dirty = None;
                    return out;
                }
            }
        }
        if let Some(prev) = self.dirty.take() {
            let dl = Instant::now() + Duration::from_millis(self.tmo.min(1_500));
            while self.seq.load(Ordering::Acquire) == prev && Instant::now() < dl {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        read_diags(&self.diags, filter.as_deref())
    }

    pub fn has_active_server_for(&self, rel_path: &str) -> bool {
        let ext = Path::new(rel_path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        lang_spec(ext)
            .and_then(|(k, _)| self.servers.get(k))
            .is_some_and(Option::is_some)
    }

    pub fn notify_file_changed(&mut self, rel_path: &str, text: &str) {
        if let Ok((k, n, l)) = self.resolve(rel_path, false)
            && let Some(Some(p)) = self.servers.get_mut(&k)
        {
            self.dirty = Some(self.seq.load(Ordering::Acquire));
            let _ = p.sync_doc(&self.root, (&n, &l), Some(text));
        }
    }

    pub fn shutdown_all(&mut self) {
        for (_, slot) in self.servers.drain() {
            if let Some(mut p) = slot {
                p.shutdown();
            }
        }
    }
}

impl Drop for LspMux {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsp_uri_roundtrip_and_deterministic_diag_sort() {
        let root = if cfg!(windows) {
            PathBuf::from(r"\\?\D:\work\my repo")
        } else {
            PathBuf::from("/tmp/work/my repo")
        };
        let uri = path_to_file_uri(&root.join("src/lib.rs"));
        assert!(uri.starts_with("file:///") && uri.contains("my%20repo"));
        assert_eq!(file_uri_to_rel(&root, &uri), "src/lib.rs");
        let diags = Arc::new(Mutex::new(HashMap::new()));
        let p = json!({
            "uri": path_to_file_uri(&root.join("src/b.rs")),
            "diagnostics": [
                {"range":{"start":{"line":4,"character":1}},"severity":1,"code":"E2","message":"m2"},
                {"range":{"start":{"line":1,"character":4}},"severity":1,"code":"E1","message":"m1"},
                {"range":{"start":{"line":1,"character":4}},"severity":1,"code":"E0","message":"m0"}
            ]
        });
        assert!(store_diags(&diags, &root, &p));
        let sorted = read_diags(&diags, Some("src/b.rs"));
        assert_eq!(
            sorted.iter().map(|d| d.code.as_str()).collect::<Vec<_>>(),
            vec!["E0", "E1", "E2"]
        );
        assert_eq!(lang_spec("blood"), Some(("blood", "blood lsp")));
    }
}
