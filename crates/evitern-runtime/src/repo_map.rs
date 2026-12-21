use crate::verifier::escape_xml;
use evitern_core::{
    DurableStepLedger, IndexedCallEdge, IndexedSymbol, RepoGraphFileEntry, Result, floor_utf8,
    glob_match, hex_lower,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, UNIX_EPOCH};

const MAX_FILE_BYTES: u64 = 512 * 1024;
const MAX_SOURCE_FILES: usize = 100_000;
const MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".evitern",
    "vendor",
    "dist",
    "build",
    "__pycache__",
];

#[derive(Debug, Clone)]
pub struct CachedSkeleton {
    pub symbols: Vec<RepoSymbol>,
    pub imports: Vec<String>,
    pub edges: Vec<IndexedCallEdge>,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    size: u64,
    mtime_ns: u128,
    text: Arc<str>,
    skeleton: Option<Arc<CachedSkeleton>>,
}

#[derive(Debug, Default)]
pub struct WorkspaceCache {
    entries: HashMap<String, CacheEntry>,
    total_bytes: usize,
    dir_entries: Option<(Instant, Vec<String>)>,
    dirty_paths: HashSet<String>,
}

impl WorkspaceCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn upsert_text_and_skeleton(&mut self, rel: &str, size: u64, mtime_ns: u128, text: String) {
        if let Some(e) = self.entries.get_mut(rel)
            && e.text.as_ref() == text.as_str()
            && e.skeleton.is_some()
        {
            e.size = size;
            e.mtime_ns = mtime_ns;
            return;
        }
        let text_arc: Arc<str> = Arc::from(text);
        let sk = Arc::new(build_cached_skeleton(rel, &text_arc));
        self.put_text(rel.to_owned(), size, mtime_ns, text_arc);
        if let Some(e) = self.entries.get_mut(rel) {
            e.skeleton = Some(sk);
        }
    }

    pub fn put_text(&mut self, rel: String, size: u64, mtime_ns: u128, text: Arc<str>) {
        let sz = text.len();
        if sz > MAX_CACHE_BYTES / 4 {
            return;
        }
        if let Some(old) = self.entries.remove(&rel) {
            self.total_bytes = self.total_bytes.saturating_sub(old.text.len());
        }
        while self.total_bytes.saturating_add(sz) > MAX_CACHE_BYTES {
            let Some(k) = self.entries.keys().next().cloned() else {
                break;
            };
            if let Some(ev) = self.entries.remove(&k) {
                self.total_bytes = self.total_bytes.saturating_sub(ev.text.len());
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(sz);
        self.entries.insert(
            rel,
            CacheEntry {
                size,
                mtime_ns,
                text,
                skeleton: None,
            },
        );
    }

    pub fn get_or_build_skeleton(
        &mut self,
        rel: &str,
        size: u64,
        mtime_ns: u128,
        loader: impl FnOnce() -> Option<String>,
    ) -> Option<Arc<CachedSkeleton>> {
        if let Some(e) = self.entries.get_mut(rel)
            && e.size == size
            && e.mtime_ns == mtime_ns
        {
            if let Some(ref sk) = e.skeleton {
                return Some(Arc::clone(sk));
            }
            let sk = Arc::new(build_cached_skeleton(rel, &e.text));
            e.skeleton = Some(Arc::clone(&sk));
            return Some(sk);
        }
        let text: Arc<str> = Arc::from(loader()?);
        let sk = Arc::new(build_cached_skeleton(rel, &text));
        self.put_text(rel.to_owned(), size, mtime_ns, text);
        if let Some(e) = self.entries.get_mut(rel) {
            e.skeleton = Some(Arc::clone(&sk));
        }
        Some(sk)
    }

    pub fn warm_skeletons(&self) -> Option<Vec<(String, Arc<CachedSkeleton>)>> {
        let (ts, rels) = self.dir_entries.as_ref()?;
        if ts.elapsed() >= std::time::Duration::from_secs(2) {
            return None;
        }
        let mut out = Vec::with_capacity(rels.len());
        for rel in rels {
            let sk = self.entries.get(rel).and_then(|e| e.skeleton.as_ref())?;
            out.push((rel.clone(), Arc::clone(sk)));
        }
        Some(out)
    }

    pub fn invalidate(&mut self, rel: &str) {
        self.dir_entries = None;
        if let Some(old) = self.entries.remove(rel) {
            self.total_bytes = self.total_bytes.saturating_sub(old.text.len());
        }
    }
}

fn build_cached_skeleton(rel_path: &str, content: &str) -> CachedSkeleton {
    let (idx_syms, edges, imports) = extract_graph_with_imports(rel_path, content);
    let symbols = idx_syms.into_iter().map(indexed_to_repo_sym).collect();
    CachedSkeleton {
        symbols,
        imports,
        edges,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RepoSymbol {
    pub file: String,
    pub line: usize,
    pub kind: String,
    pub name: String,
    pub signature: String,
    pub score: f64,
    pub hop: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RepoMapResult {
    pub query: String,
    pub symbols: Vec<RepoSymbol>,
    pub files_scanned: usize,
    pub total_symbols_indexed: usize,
    pub wall_ms: u64,
}

fn is_supported_ext(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some(
            "rs" | "go"
                | "ts"
                | "tsx"
                | "js"
                | "jsx"
                | "py"
                | "c"
                | "cc"
                | "cpp"
                | "h"
                | "hpp"
                | "java"
                | "kt"
                | "cs"
                | "zig"
        )
    )
}

fn take_ident(s: &str) -> Option<String> {
    let s = s.trim_start();
    let end = s
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    (end > 0).then(|| s[..end].to_owned())
}

fn clip_sig(line: &str) -> String {
    let t = line.trim();
    if t.len() <= 160 {
        return t.to_owned();
    }
    let end = floor_utf8(t, 160);
    format!("{}...", &t[..end])
}

pub fn extract_file_skeleton(rel_path: &str, content: &str) -> (Vec<RepoSymbol>, Vec<String>) {
    let sk = build_cached_skeleton(rel_path, content);
    (sk.symbols, sk.imports)
}

fn push_camel_parts(chunk: &str, out: &mut Vec<String>) {
    let b = chunk.as_bytes();
    let mut start = 0usize;
    for i in 1..b.len() {
        let prev = b[i - 1];
        let cur = b[i];
        let next_lower = b.get(i + 1).is_some_and(u8::is_ascii_lowercase);
        let split = cur.is_ascii_uppercase()
            && (prev.is_ascii_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_ascii_uppercase() && next_lower));
        if split {
            let part = chunk[start..i].to_ascii_lowercase();
            if part.len() >= 2 && out.last().map(String::as_str) != Some(part.as_str()) {
                out.push(part);
            }
            start = i;
        }
    }
    if start > 0 {
        let tail = chunk[start..].to_ascii_lowercase();
        if tail.len() >= 2 && out.last().map(String::as_str) != Some(tail.as_str()) {
            out.push(tail);
        }
    }
}

fn tokenize(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    for chunk in s.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        if chunk.is_empty() {
            continue;
        }
        let low = chunk.to_ascii_lowercase();
        out.push(low.clone());
        if chunk.contains('_') {
            for part in chunk.split('_') {
                let pl = part.to_ascii_lowercase();
                if pl.len() >= 2 {
                    out.push(pl);
                }
                push_camel_parts(part, &mut out);
            }
        } else {
            push_camel_parts(chunk, &mut out);
        }
    }
    out
}

pub(crate) fn has_word_boundary(haystack: &str, needle: &str) -> bool {
    let (hb, nb) = (haystack.as_bytes(), needle.as_bytes());
    if nb.is_empty() || nb.len() > hb.len() {
        return false;
    }
    let is_id = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut off = 0;
    while let Some(pos) = haystack[off..].find(needle) {
        let s = off + pos;
        let e = s + nb.len();
        let ok_l = s == 0 || !is_id(hb[s - 1]);
        let ok_r = e == hb.len() || !is_id(hb[e]);
        if ok_l && ok_r {
            return true;
        }
        off = s + needle.chars().next().map_or(1, char::len_utf8);
    }
    false
}

pub fn query_repo_map(workspace_root: &Path, query: &str, top_k: usize) -> Result<RepoMapResult> {
    query_repo_map_with_callers(workspace_root, query, top_k, None, |_| vec![], |_| vec![])
}

pub fn query_repo_map_with_callers(
    workspace_root: &Path,
    query: &str,
    top_k: usize,
    cache: Option<&mut WorkspaceCache>,
    coedit_lookup: impl Fn(&str) -> Vec<(String, i64)>,
    caller_lookup: impl Fn(&str) -> Vec<IndexedCallEdge>,
) -> Result<RepoMapResult> {
    query_repo_map_ranked(
        workspace_root,
        query,
        top_k,
        cache,
        coedit_lookup,
        caller_lookup,
    )
}

fn query_repo_map_ranked(
    workspace_root: &Path,
    query: &str,
    top_k: usize,
    mut cache: Option<&mut WorkspaceCache>,
    coedit_lookup: impl Fn(&str) -> Vec<(String, i64)>,
    caller_lookup: impl Fn(&str) -> Vec<IndexedCallEdge>,
) -> Result<RepoMapResult> {
    let (t0, cap) = (Instant::now(), top_k.clamp(1, 20));
    let skeletons: Vec<(String, Arc<CachedSkeleton>)> =
        if let Some(warm) = cache.as_deref().and_then(WorkspaceCache::warm_skeletons) {
            warm
        } else {
            let root_canon = std::fs::canonicalize(workspace_root)?;
            let mut scanned = Vec::new();
            walk_confined_files(
                &root_canon,
                &root_canon,
                MAX_SOURCE_FILES,
                true,
                |canon, meta| {
                    if meta.len() > MAX_FILE_BYTES || !is_supported_ext(canon) {
                        return false;
                    }
                    let Ok(rel_p) = canon.strip_prefix(&root_canon) else {
                        return false;
                    };
                    let rel = rel_p.to_string_lossy().replace('\\', "/");
                    let mtime_ns = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_nanos());
                    let sk = if let Some(c) = cache.as_deref_mut() {
                        c.get_or_build_skeleton(&rel, meta.len(), mtime_ns, || {
                            std::fs::read_to_string(canon).ok()
                        })
                    } else {
                        std::fs::read_to_string(canon)
                            .ok()
                            .map(|text| Arc::new(build_cached_skeleton(&rel, &text)))
                    };
                    if let Some(sk) = sk {
                        scanned.push((rel, sk));
                        true
                    } else {
                        false
                    }
                },
            );
            if let Some(c) = cache {
                c.dir_entries = Some((
                    Instant::now(),
                    scanned.iter().map(|(r, _)| r.clone()).collect(),
                ));
            }
            scanned
        };

    let files_scanned = skeletons.len();
    let mut all_syms: Vec<RepoSymbol> = Vec::new();
    let mut file_imports: HashMap<String, Vec<String>> = HashMap::new();
    let mut file_idents: HashMap<String, Arc<CachedSkeleton>> = HashMap::new();
    for (rel, sk) in skeletons {
        all_syms.extend(sk.symbols.iter().cloned());
        file_imports.insert(rel.clone(), sk.imports.clone());
        file_idents.insert(rel, sk);
    }
    let total_symbols_indexed = all_syms.len();
    if all_syms.is_empty() {
        return Ok(RepoMapResult {
            query: query.to_owned(),
            symbols: Vec::new(),
            files_scanned,
            total_symbols_indexed,
            wall_ms: t0.elapsed().as_millis() as u64,
        });
    }

    let q_toks: Vec<String> = tokenize(query);
    let docs: Vec<(Vec<String>, Vec<String>, usize)> = all_syms
        .iter()
        .map(|s| {
            let name_toks = tokenize(&s.name);
            let mut other = tokenize(&s.signature);
            other.extend(tokenize(&s.file));
            let dl = name_toks.len() * 3 + other.len();
            (name_toks, other, dl)
        })
        .collect();
    let n = docs.len() as f64;
    let avg_dl = (docs.iter().map(|(_, _, dl)| *dl).sum::<usize>() as f64 / n).max(1.0);
    let mut df: HashMap<&str, usize> = HashMap::new();
    for (nt, ot, _) in &docs {
        let uniq: HashSet<&str> = nt.iter().chain(ot.iter()).map(String::as_str).collect();
        for t in uniq {
            *df.entry(t).or_insert(0) += 1;
        }
    }
    for (sym, (nt, ot, dl_u)) in all_syms.iter_mut().zip(&docs) {
        let dl = *dl_u as f64;
        let mut tf: HashMap<&str, usize> = HashMap::new();
        for t in nt {
            *tf.entry(t.as_str()).or_insert(0) += 3;
        }
        for t in ot {
            *tf.entry(t.as_str()).or_insert(0) += 1;
        }
        let mut sc = 0.0;
        for qt in &q_toks {
            let f = *tf.get(qt.as_str()).unwrap_or(&0) as f64;
            if f == 0.0 {
                continue;
            }
            let d = *df.get(qt.as_str()).unwrap_or(&0) as f64;
            let idf = ((n - d + 0.5) / (d + 0.5) + 1.0).ln();
            sc += idf * (f * 2.5) / (f + 1.5 * (0.25 + 0.75 * dl / avg_dl));
        }
        sym.score = sc;
    }

    let mut ranked = all_syms.clone();
    ranked.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
    });
    let seed_limit = (cap / 2).max(3).min(cap);
    let seeds: Vec<RepoSymbol> = ranked
        .iter()
        .filter(|s| s.score > 0.0)
        .take(seed_limit)
        .cloned()
        .collect();
    let seeds = if seeds.is_empty() {
        ranked.into_iter().take(cap).collect()
    } else {
        seeds
    };

    let mut best: HashMap<(String, usize, String), RepoSymbol> = HashMap::new();
    let mut insert_best = |s: RepoSymbol| {
        let key = (s.file.clone(), s.line, s.name.clone());
        best.entry(key)
            .and_modify(|e| {
                if s.hop < e.hop || (s.hop == e.hop && s.score > e.score) {
                    *e = s.clone();
                }
            })
            .or_insert(s);
    };
    for s in &seeds {
        insert_best(s.clone());
    }

    let mut callee_edges: HashMap<&str, Vec<&IndexedCallEdge>> = HashMap::new();
    for sk in file_idents.values() {
        for e in &sk.edges {
            callee_edges
                .entry(e.callee_name.as_str())
                .or_default()
                .push(e);
        }
    }
    for seed in &seeds {
        if let Some(imps) = file_imports.get(&seed.file) {
            let imp_blob = imps.join(" ");
            for cand in &all_syms {
                if cand.file == seed.file {
                    continue;
                }
                let stem = Path::new(&cand.file)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("");
                if (stem.len() >= 3 && has_word_boundary(&imp_blob, stem))
                    || (cand.name.len() >= 4 && has_word_boundary(&imp_blob, &cand.name))
                {
                    let mut c = cand.clone();
                    c.hop = 1;
                    c.score = (seed.score * 0.5).max(0.01);
                    insert_best(c);
                }
            }
        }
        let ext_edges = caller_lookup(&seed.name);
        let mem_edges = callee_edges
            .get(seed.name.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for sym in resolve_1hop_callers(seed, (mem_edges, &ext_edges, &file_idents)) {
            insert_best(sym);
        }
        for (partner, count) in coedit_lookup(&seed.file) {
            if partner == seed.file || count <= 0 {
                continue;
            }
            for cand in all_syms.iter().filter(|s| s.file == partner).take(2) {
                let mut c = cand.clone();
                c.hop = 1;
                c.score = (seed.score * 0.5 * 1.35).max(0.015);
                insert_best(c);
            }
        }
    }

    let mut out: Vec<RepoSymbol> = best.into_values().collect();
    out.sort_by(|a, b| {
        a.hop
            .cmp(&b.hop)
            .then_with(|| b.score.total_cmp(&a.score))
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
    });
    out.truncate(cap);
    Ok(RepoMapResult {
        query: query.to_owned(),
        symbols: out,
        files_scanned,
        total_symbols_indexed,
        wall_ms: t0.elapsed().as_millis() as u64,
    })
}

fn build_workspace_manifest_body(workspace_root: &Path, max_entries: usize) -> String {
    let mut entries: Vec<String> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(workspace_root) {
        for ent in rd.filter_map(std::result::Result::ok) {
            let name = ent.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            let is_dir = ent.file_type().is_ok_and(|t| t.is_dir());
            entries.push(if is_dir { format!("{name}/") } else { name });
        }
    }
    entries.sort();
    entries.truncate(max_entries);

    let mut tools = Vec::new();
    for (marker, label) in [
        ("Cargo.toml", "rust/cargo"),
        ("package.json", "node/npm"),
        ("pyproject.toml", "python"),
        ("go.mod", "go"),
        ("CMakeLists.txt", "cpp/cmake"),
        ("pom.xml", "java/maven"),
        ("build.gradle", "java/gradle"),
        ("Makefile", "make"),
    ] {
        if workspace_root.join(marker).exists() {
            tools.push(label);
        }
    }
    let tc = if tools.is_empty() {
        "unknown".to_owned()
    } else {
        tools.join(", ")
    };
    let git_line = std::fs::read_to_string(workspace_root.join(".git/HEAD"))
        .ok()
        .map(|h| {
            let t = h.trim();
            let br = t.strip_prefix("ref: refs/heads/").unwrap_or(t);
            let dirty =
                crate::tools::git_status_changed_paths(workspace_root).map_or(0, |v| v.len());
            format!("git: {br} (dirty={dirty})\n")
        })
        .unwrap_or_default();

    format!(
        "<workspace_manifest>\ntoolchain: {tc}\n{git_line}top_level: {}\n",
        escape_xml(&entries.join(", "))
    )
}

fn close_workspace_manifest(body: &str, max_bytes: usize) -> String {
    const CLOSE: &str = "</workspace_manifest>";
    let mut out = String::with_capacity(body.len() + CLOSE.len());
    out.push_str(body);
    out.push_str(CLOSE);
    if out.len() > max_bytes {
        let cap = max_bytes.saturating_sub(CLOSE.len() + 1);
        let end = floor_utf8(body, cap);
        format!("{}\n{CLOSE}", &body[..end])
    } else {
        out
    }
}

pub fn build_turn0_workspace_manifest(
    workspace_root: &Path,
    ledger: Option<&DurableStepLedger>,
    prompt: &str,
) -> String {
    let mut out = build_workspace_manifest_body(workspace_root, 24);
    if let Some(l) = ledger
        && let Ok(paged) = l.query_repo_memory_paged(prompt, None, 0, 3)
        && !paged.items.is_empty()
    {
        out.push_str("memories:\n");
        for m in paged.items.iter().take(3) {
            let line = format!(
                "- [{}] {}: {}\n",
                escape_xml(&m.kind),
                escape_xml(&m.scope),
                escape_xml(&m.summary)
            );
            if out.len().saturating_add(line.len()) + 24 > 1_000 {
                break;
            }
            out.push_str(&line);
        }
    }
    close_workspace_manifest(&out, 1_000)
}

pub fn build_turn0_workspace_manifest_with_query(
    repo_root: &Path,
    _ledger: &DurableStepLedger,
    _query: &str,
) -> String {
    let body = build_workspace_manifest_body(repo_root, 24);
    close_workspace_manifest(&body, 1_000)
}

pub fn complete_paths_and_symbols(
    cache: &WorkspaceCache,
    prefix: &str,
    limit: usize,
) -> Vec<String> {
    if limit == 0 || cache.entries.is_empty() {
        return Vec::new();
    }
    let raw = prefix.trim().trim_start_matches('@');
    let hash = raw.split_once('#');
    let (fp_l, sp_raw, sp_l) = match hash {
        Some((f, s)) => (f.to_ascii_lowercase(), s, s.to_ascii_lowercase()),
        None => (raw.to_ascii_lowercase(), raw, raw.to_ascii_lowercase()),
    };
    let mut scored: Vec<(usize, String)> = Vec::new();
    for (rel, ent) in &cache.entries {
        let rel_l = rel.to_ascii_lowercase();
        let base_l = rel_l.rsplit('/').next().unwrap_or(&rel_l);
        let fsc = match () {
            _ if fp_l.is_empty() => {
                if hash.is_some() {
                    10
                } else {
                    30
                }
            }
            _ if rel_l == fp_l => 115,
            _ if base_l == fp_l => 100,
            _ if base_l.starts_with(&fp_l) => 85,
            _ if rel_l.starts_with(&fp_l) => 75,
            _ if rel_l.contains(&fp_l) => 55,
            _ => 0,
        };
        if hash.is_none() && fsc > 0 {
            scored.push((fsc, rel.clone()));
        }
        if hash.is_some() && fsc == 0 {
            continue;
        }
        for sym in ent.skeleton.as_ref().map_or(&[][..], |sk| &sk.symbols) {
            let sl = sym.name.to_ascii_lowercase();
            let ssc = match () {
                _ if sp_l.is_empty() => {
                    if hash.is_some() {
                        60
                    } else {
                        15
                    }
                }
                _ if sym.name == sp_raw => 110,
                _ if sl == sp_l => 98,
                _ if sl.starts_with(&sp_l) => 82,
                _ if sl.contains(&sp_l) => 50,
                _ => 0,
            };
            if ssc > 0 {
                let sc = if hash.is_some() { (fsc / 4) + ssc } else { ssc };
                scored.push((sc, format!("{rel}#{}", sym.name)));
            }
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut seen = HashSet::new();
    scored
        .into_iter()
        .filter_map(|(_, item)| seen.insert(item.clone()).then_some(item))
        .take(limit)
        .collect()
}

fn load_cache_entry(
    cache: &mut WorkspaceCache,
    rel: &str,
    canon: &Path,
    meta: &std::fs::Metadata,
    force_read: bool,
) -> bool {
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let recent = meta
        .modified()
        .ok()
        .and_then(|t| std::time::SystemTime::now().duration_since(t).ok())
        .is_some_and(|d| d < std::time::Duration::from_secs(2));
    if force_read || recent {
        if let Ok(text) = std::fs::read_to_string(canon) {
            cache.upsert_text_and_skeleton(rel, meta.len(), mtime_ns, text);
        }
    } else {
        let _ = cache.get_or_build_skeleton(rel, meta.len(), mtime_ns, || {
            std::fs::read_to_string(canon).ok()
        });
    }
    cache.entries.contains_key(rel)
}

fn git_dirty_paths(repo_root: &Path) -> Option<HashSet<String>> {
    if !repo_root.join(".git").exists() {
        return None;
    }
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let (mut dirty, mut toks) = (HashSet::new(), out.stdout.split(|&b| b == 0));
    let mut add = |raw: &[u8]| {
        if let Ok(s) = std::str::from_utf8(raw)
            && !s.is_empty()
        {
            dirty.insert(s.replace('\\', "/"));
        }
    };
    while let Some(raw) = toks.next() {
        if raw.len() < 4 {
            continue;
        }
        add(&raw[3..]);
        if (matches!(raw[0], b'R' | b'C') || matches!(raw[1], b'R' | b'C'))
            && let Some(orig) = toks.next()
        {
            add(orig);
        }
    }
    Some(dirty)
}

fn evict_cache_entry(cache: &mut WorkspaceCache, rel: &str) {
    if let Some(old) = cache.entries.remove(rel) {
        cache.total_bytes = cache.total_bytes.saturating_sub(old.text.len());
    }
    if let Some((_, rels)) = cache.dir_entries.as_mut() {
        rels.retain(|r| r != rel);
    }
}

fn refresh_single_cache_file(
    cache: &mut WorkspaceCache,
    root_canon: &Path,
    rel: &str,
    force_read: bool,
) {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel
            .split('/')
            .any(|seg| seg.is_empty() || seg == ".." || SKIP_DIRS.contains(&seg))
    {
        return;
    }
    let Some((canon, meta)) = resolve_confined_entry(root_canon, &root_canon.join(rel))
        .filter(|(c, m)| m.is_file() && m.len() <= MAX_FILE_BYTES && is_supported_ext(c))
    else {
        evict_cache_entry(cache, rel);
        return;
    };
    if load_cache_entry(cache, rel, &canon, &meta, force_read)
        && let Some((_, rels)) = cache.dir_entries.as_mut()
        && !rels.iter().any(|r| r == rel)
    {
        rels.push(rel.to_owned());
    }
}

fn walk_refresh_cache(cache: &mut WorkspaceCache, root_canon: &Path, prune: bool) {
    let (mut live, mut scanned) = (HashSet::new(), Vec::new());
    walk_confined_files(
        root_canon,
        root_canon,
        MAX_SOURCE_FILES,
        true,
        |canon, meta| {
            if meta.len() > MAX_FILE_BYTES || !is_supported_ext(canon) {
                return false;
            }
            let Ok(rel_p) = canon.strip_prefix(root_canon) else {
                return false;
            };
            let rel = rel_p.to_string_lossy().replace('\\', "/");
            if load_cache_entry(cache, &rel, canon, meta, false) {
                live.insert(rel.clone());
                scanned.push(rel);
                true
            } else {
                false
            }
        },
    );
    if prune {
        let stale: Vec<String> = cache
            .entries
            .keys()
            .filter(|k| !live.contains(*k))
            .cloned()
            .collect();
        for k in stale {
            evict_cache_entry(cache, &k);
        }
    }
    cache.dir_entries = Some((Instant::now(), scanned));
}

pub fn refresh_dirty_files_incremental(cache: &mut WorkspaceCache, repo_root: &Path) {
    let Ok(root_canon) = std::fs::canonicalize(repo_root) else {
        return;
    };
    if cache.entries.is_empty() {
        walk_refresh_cache(cache, &root_canon, false);
        if let Some(dp) = git_dirty_paths(repo_root) {
            cache.dirty_paths = dp;
        }
        return;
    }
    let Some(cur_dirty) = git_dirty_paths(repo_root) else {
        walk_refresh_cache(cache, &root_canon, true);
        return;
    };
    let mut to_check: Vec<String> = cur_dirty.iter().cloned().collect();
    for prev in &cache.dirty_paths {
        if !cur_dirty.contains(prev) {
            to_check.push(prev.clone());
        }
    }
    for rel in &to_check {
        refresh_single_cache_file(cache, &root_canon, rel, true);
    }
    if cache.entries.len() <= 512 {
        let checked: HashSet<&str> = to_check.iter().map(String::as_str).collect();
        let existing: Vec<String> = cache
            .entries
            .keys()
            .filter(|k| !checked.contains(k.as_str()))
            .cloned()
            .collect();
        for rel in existing {
            refresh_single_cache_file(cache, &root_canon, &rel, false);
        }
    }
    cache.dirty_paths = cur_dirty;
    if let Some((ts, _)) = cache.dir_entries.as_mut() {
        *ts = Instant::now();
    }
}

const MAX_GITIGNORE_BYTES: u64 = 256 * 1024;
const MAX_WALK_DEPTH: usize = 128;
type GiRule = (String, String, Vec<String>, bool, bool);

#[derive(Debug, Default, Clone)]
pub struct GitIgnoreMatcher {
    rules: Vec<GiRule>,
}

fn resolve_confined_entry(root: &Path, path: &Path) -> Option<(PathBuf, std::fs::Metadata)> {
    let lm = std::fs::symlink_metadata(path).ok()?;
    if !lm.file_type().is_symlink() {
        return Some((path.to_path_buf(), lm));
    }
    let c = std::fs::canonicalize(path).ok()?;
    c.starts_with(root)
        .then(|| std::fs::metadata(&c).ok())
        .flatten()
        .map(|m| (c, m))
}

impl GitIgnoreMatcher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_gitignore_str(&mut self, base_rel: &str, content: &str) {
        let norm = base_rel.replace('\\', "/");
        let base = norm.trim_matches('/');
        for line in content.lines() {
            self.rules.extend(parse_gitignore_line(base, line));
        }
    }

    pub fn load_gitignore_file(&mut self, root_canon: &Path, base_rel: &str, dir: &Path) {
        let Some((p, m)) = resolve_confined_entry(root_canon, &dir.join(".gitignore")) else {
            return;
        };
        if !m.is_file() || m.len() > MAX_GITIGNORE_BYTES {
            return;
        }
        let Ok(f) = std::fs::File::open(p) else {
            return;
        };
        let mut buf = Vec::new();
        if f.take(MAX_GITIGNORE_BYTES + 1)
            .read_to_end(&mut buf)
            .is_ok()
            && buf.len() as u64 <= MAX_GITIGNORE_BYTES
        {
            self.add_gitignore_str(base_rel, &String::from_utf8_lossy(&buf));
        }
    }

    pub fn is_ignored(&self, rel_path: &str, is_dir: bool) -> bool {
        let norm = rel_path.replace('\\', "/");
        let rel = norm.trim_matches('/');
        let mut ign = false;
        if rel.is_empty() {
            return false;
        }
        for (base, pat, segs, neg, dir) in &self.rules {
            if *dir && !is_dir {
                continue;
            }
            let sub = match base.as_str() {
                "" => Some(rel),
                b => rel.strip_prefix(b).and_then(|s| s.strip_prefix('/')),
            };
            let Some(s) = sub else { continue };
            let hit = match segs.as_slice() {
                [] => glob_match(pat, s.rsplit('/').next().unwrap_or(s)),
                xs => match_path_segments(xs, s),
            };
            if hit {
                ign = !*neg;
            }
        }
        ign
    }

    pub fn is_path_ignored(&self, rel_path: &str, is_dir: bool) -> bool {
        let norm = rel_path.replace('\\', "/");
        let rel = norm.trim_matches('/');
        if self.rules.is_empty() || rel.is_empty() {
            return false;
        }
        let mut anc = rel.match_indices('/');
        self.is_ignored(rel, is_dir) || anc.any(|(i, _)| self.is_ignored(&rel[..i], true))
    }
}

fn parse_gitignore_line(base_rel: &str, raw: &str) -> Option<GiRule> {
    let line = raw.strip_suffix('\r').unwrap_or(raw);
    let (b, mut end) = (line.as_bytes(), line.len());
    while end > 0 && b[end - 1] == b' ' {
        let bs = end - 1 - line[..end - 1].trim_end_matches('\\').len();
        if !bs.is_multiple_of(2) {
            break;
        }
        end -= 1;
    }
    let t = &line[..end];
    if t.is_empty() || t.starts_with('#') {
        return None;
    }
    let (neg, pat) = t.strip_prefix('!').map_or((false, t), |r| (true, r));
    let (dir, pat) = (pat.ends_with('/'), pat.trim_end_matches('/'));
    let (anch, pat) = (pat.contains('/'), pat.strip_prefix('/').unwrap_or(pat));
    let mut segs = Vec::new();
    if anch {
        for s in pat.split('/').filter(|s| !s.is_empty()) {
            if s != "**" || segs.last().is_none_or(|p| p != "**") {
                segs.push(s.to_owned());
            }
        }
    }
    (!pat.is_empty() && (!anch || !segs.is_empty()))
        .then(|| (base_rel.into(), pat.into(), segs, neg, dir))
}

fn match_path_segments(p: &[String], rel_path: &str) -> bool {
    let t: Vec<&str> = rel_path.split('/').filter(|s| !s.is_empty()).collect();
    let trail = p.len() >= 2 && p.last().is_some_and(|s| s == "**");
    let (mut pi, mut ti, mut sp, mut st) = (0, 0, None, 0);
    while ti < t.len() {
        if p.get(pi).is_some_and(|s| s == "**") {
            (sp, st, pi) = (Some(pi), ti, pi + 1);
        } else if p.get(pi).is_some_and(|s| glob_match(s, t[ti])) {
            (pi, ti) = (pi + 1, ti + 1);
        } else if let Some(s) = sp {
            (pi, st, ti) = (s + 1, st + 1, st + 1);
        } else {
            return false;
        }
    }
    let rest = p.get(pi..).is_some_and(|r| r.iter().all(|s| s == "**"));
    !t.is_empty() && (pi == p.len() || (!trail && rest))
}

pub(crate) fn walk_confined_files(
    root: &Path,
    start: &Path,
    cap: usize,
    sort: bool,
    mut on_file: impl FnMut(&Path, &std::fs::Metadata) -> bool,
) {
    let join = |a: &str, b: &str| format!("{a}{}{b}", if a.is_empty() { "" } else { "/" });
    let sc = std::fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    let srel = sc
        .strip_prefix(root)
        .map_or(String::new(), |p| p.to_string_lossy().replace('\\', "/"));
    let (mut gi, mut cd, mut cr) = (GitIgnoreMatcher::new(), root.to_path_buf(), String::new());
    let mut parts = srel.split('/').filter(|s| !s.is_empty()).peekable();
    if parts.peek().is_some() {
        gi.load_gitignore_file(root, "", root);
    }
    while let Some(part) = parts.next() {
        cr = join(&cr, part);
        if SKIP_DIRS.contains(&part) || gi.is_ignored(&cr, true) {
            return;
        }
        cd.push(part);
        if parts.peek().is_some() {
            gi.load_gitignore_file(root, &cr, &cd);
        }
    }
    let (mut seen, mut count) = (HashSet::from([sc.clone()]), 0);
    let mut stack = vec![(sc, srel, 0usize, None::<usize>)];
    while let Some((dir, drel, depth, restore)) = stack.pop() {
        if let Some(saved) = restore {
            gi.rules.truncate(saved);
            continue;
        }
        if count >= cap || depth > MAX_WALK_DEPTH {
            continue;
        }
        stack.push((PathBuf::new(), String::new(), 0, Some(gi.rules.len())));
        gi.load_gitignore_file(root, &drel, &dir);
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut ents: Vec<_> = rd.filter_map(std::result::Result::ok).collect();
        if sort {
            ents.sort_by_key(std::fs::DirEntry::file_name);
        }
        let mut subs = Vec::new();
        for ent in ents {
            if count >= cap {
                break;
            }
            let (name, path) = (ent.file_name(), ent.path());
            let ft = ent.file_type().ok();
            let plain = ft.is_some_and(|t| !t.is_dir() && !t.is_symlink());
            if sort && plain && !is_supported_ext(&path) {
                continue;
            }
            let Some((canon, meta)) = resolve_confined_entry(root, &path) else {
                continue;
            };
            let ns = name.to_string_lossy();
            let rel = join(&drel, &ns);
            if meta.is_dir() {
                if !SKIP_DIRS.contains(&ns.as_ref())
                    && !gi.is_ignored(&rel, true)
                    && seen.insert(canon.clone())
                {
                    subs.push((canon, rel, depth + 1, None));
                }
            } else if meta.is_file() && !gi.is_ignored(&rel, false) && on_file(&canon, &meta) {
                count += 1;
            }
        }
        stack.extend(subs.into_iter().rev());
    }
}

const SKIP_KW: &str = "if for while match switch return catch fn def func fun sizeof typeof else loop where class struct enum type const async await yield in not and or case throw try with from import package pub mut let var val extern unsafe impl trait interface namespace new delete";
const MODS: &str = "pub async unsafe default export declare abstract public private protected internal static final virtual override suspend inline extern sealed data open partial readonly comptime";
const DECL_KW: &str =
    "fn def function fun struct enum trait interface class type mod namespace record object";
const SCOPE_KW: &str = "class interface namespace trait mod struct record object";
type Decl = (&'static str, String, Option<String>, Option<String>, bool);
type GraphOut = (Vec<IndexedSymbol>, Vec<IndexedCallEdge>, Vec<String>);
type Sks = HashMap<String, Arc<CachedSkeleton>>;
type CallerCtx<'a> = (&'a [&'a IndexedCallEdge], &'a [IndexedCallEdge], &'a Sks);
type UpKey<'a> = (&'a str, i64, Option<&'a str>);

fn is_kw(s: &str) -> bool {
    SKIP_KW.split(' ').any(|k| k == s)
}

fn indexed_to_repo_sym(s: IndexedSymbol) -> RepoSymbol {
    RepoSymbol {
        file: s.path,
        line: s.start_line,
        kind: s.kind,
        name: s.name,
        signature: s.sig,
        score: 0.0,
        hop: 0,
    }
}

fn scan_line(raw: &str, py: bool, blk: &mut bool, mode: u8) -> (i32, i32, u8, Vec<String>) {
    let (b, mut i, mut op, mut cl, mut last, mut body, mut calls) =
        (raw.as_bytes(), 0, 0, 0, 0u8, mode == 1, Vec::new());
    while i < b.len() {
        let (c, nx) = (b[i], b.get(i + 1).copied());
        let is_q = matches!(c, b'"' | b'`')
            || (c == b'\'' && (py || nx == Some(b'\\') || b.get(i + 2) == Some(&b'\'')));
        if *blk {
            let e = c == b'*' && nx == Some(b'/');
            (*blk, i) = (!e, i + 1 + usize::from(e));
        } else if (py && c == b'#') || (!py && c == b'/' && nx == Some(b'/')) {
            break;
        } else if !py && c == b'/' && nx == Some(b'*') {
            (*blk, i) = (true, i + 2);
        } else if is_q {
            (last, i) = (c, i + 1);
            while i < b.len() && b[i] != c {
                i += 1 + usize::from(b[i] == b'\\' && i + 1 < b.len());
            }
            i = (i + 1).min(b.len());
        } else {
            if !c.is_ascii_whitespace() {
                last = c;
            }
            (op, cl) = (op + i32::from(c == b'{'), cl + i32::from(c == b'}'));
            body |= if py { c == b':' } else { c == b'{' };
            if mode > 0 && body && (c.is_ascii_alphabetic() || c == b'_') {
                let s = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                let mut j = i;
                while b.get(j).is_some_and(u8::is_ascii_whitespace) {
                    j += 1;
                }
                let id = std::str::from_utf8(&b[s..i]).unwrap_or("");
                let hit = b.get(j) == Some(&b'(') || b.get(j..j + 3) == Some(b"::<");
                if hit && !id.is_empty() && !is_kw(id) && !calls.iter().any(|x| x == id) {
                    calls.push(id.into());
                }
                last = b[i - 1];
                continue;
            }
            i += 1;
        }
    }
    (op, cl, last, calls)
}

fn parse_decl(ext: &str, t: &str, in_sc: bool) -> Option<Decl> {
    let (rs, ts, mut s) = (ext == "rs", matches!(ext, "ts" | "tsx" | "js" | "jsx"), t);
    if rs && let Some((_, r)) = s.strip_prefix("pub(").and_then(|x| x.split_once(')')) {
        s = r.trim_start();
    }
    while let Some((w, r)) = s.split_once(' ') {
        let cf = rs && w == "const" && (r.starts_with("fn ") || r.starts_with("unsafe "));
        if !cf && !MODS.split(' ').any(|m| m == w) {
            break;
        }
        s = r.trim_start();
    }
    let w0 = t.split_whitespace().next().unwrap_or("");
    let is_imp = w0 == "import" || t.starts_with("#include") || (rs && s.starts_with("use "));
    if is_imp || (ext == "py" && w0 == "from") || (ext == "cs" && w0 == "using") {
        return Some(("imp", String::new(), None, None, false));
    }
    if rs && let Some(r) = s.strip_prefix("impl").filter(|r| r.starts_with([' ', '<'])) {
        let h = r.split('{').next().unwrap_or(r);
        let (mut d, mut raw) = (0usize, String::new());
        for c in h.split(" where ").next().unwrap_or(h).chars() {
            d += usize::from(c == '<');
            if d == 0 && c != '>' {
                raw.push(c);
            }
            d = d.saturating_sub(usize::from(c == '>'));
        }
        let sc = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        return (!sc.is_empty()).then_some(("", String::new(), None, Some(sc), false));
    }
    if ext == "go"
        && let Some(r) = t.strip_prefix("func ")
    {
        let r = r.trim_start();
        let (mut sc, mut rest) = (None, r);
        if let Some((h, tail)) = r.strip_prefix('(').and_then(|x| x.split_once(')')) {
            let last = h.split_whitespace().last().unwrap_or("");
            let ty = last.trim_start_matches('*');
            (sc, rest) = ((!ty.is_empty()).then(|| ty.into()), tail);
        }
        return take_ident(rest).map(|n| ("func", n, sc, None, true));
    }
    if let Some((w, rest)) = s.split_once(' ')
        && let Some(n) = take_ident(rest)
    {
        if w == "const" && (rs || (ts && t.starts_with("export "))) {
            return Some(("const", n, None, None, ts && t.contains("=>")));
        }
        if ext == "go" && matches!(w, "const" | "var") && !rest.trim_start().starts_with('(') {
            let kind = if w == "const" { "const" } else { "var" };
            return Some((kind, n, None, None, false));
        }
        let zig = w == "const" && ext == "zig";
        if zig && (s.contains("= struct") || s.contains("= enum") || s.contains("= union")) {
            return Some(("struct", n.clone(), None, Some(n), false));
        }
        if let Some(k) = DECL_KW.split(' ').find(|&k| k == w) {
            let is_fn = matches!(k, "fn" | "def" | "function" | "fun");
            let go_sc = ext == "go"
                && k == "type"
                && (rest.contains("struct") || rest.contains("interface"));
            let sc = go_sc || SCOPE_KW.split(' ').any(|x| x == k);
            let ps = (sc && !t.ends_with(';') && !(rs && k == "struct")).then(|| n.clone());
            return Some((k, n, None, ps, is_fn));
        }
    }
    let (pre, _) = s.split_once('(')?;
    if matches!(ext, "rs" | "go" | "py" | "zig") || t.ends_with(';') || pre.contains('=') {
        return None;
    }
    let toks: Vec<_> = pre
        .split([' ', '\t', '*', '&'])
        .filter(|x| !x.is_empty())
        .collect();
    let ok = toks.first().is_some_and(|w| !is_kw(w))
        && ((ts && in_sc && s.contains('{')) || (!ts && (toks.len() >= 2 || in_sc)));
    let &last = ok.then(|| toks.last()).flatten()?;
    let (sc, nm) = last
        .rsplit_once("::")
        .map_or((None, last), |(a, b)| (Some(a.into()), b));
    let id =
        !nm.is_empty() && !is_kw(nm) && nm.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    id.then(|| ("fn", nm.into(), sc, None, true))
}

fn go_paren_delta(raw: &str) -> (i32, i32) {
    let (b, mut i, mut op, mut cl) = (raw.as_bytes(), 0usize, 0i32, 0i32);
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            break;
        }
        if matches!(c, b'"' | b'`' | b'\'') {
            i += 1;
            while i < b.len() && b[i] != c {
                i += 1 + usize::from(c != b'`' && b[i] == b'\\' && i + 1 < b.len());
            }
            i = (i + 1).min(b.len());
            continue;
        }
        op += i32::from(c == b'(');
        cl += i32::from(c == b')');
        i += 1;
    }
    (op, cl)
}

fn parse_go_group_or_field(
    t: &str,
    go_group: Option<(&'static str, i32)>,
    go_struct: Option<i32>,
    depth: i32,
    pdepth: i32,
) -> Option<Decl> {
    if t.starts_with(['/', ')', '}', '{', '*']) || t.is_empty() {
        return None;
    }
    if let Some(sd) = go_struct
        && depth == sd + 1
    {
        let n = take_ident(t)?;
        let rest = t[n.len()..].trim_start();
        if !is_kw(&n) && !rest.starts_with(['(', '=']) && !rest.starts_with(":=") {
            return Some(("field", n, None, None, false));
        }
        return None;
    }
    if let Some((kind, gd)) = go_group
        && depth == 0
        && pdepth == gd + 1
    {
        let n = take_ident(t)?;
        if n == "_" || is_kw(&n) {
            return None;
        }
        let rest = t[n.len()..].trim_start();
        let ps = (kind == "type" && (rest.contains("struct") || rest.contains("interface")))
            .then(|| n.clone());
        return Some((kind, n, None, ps, false));
    }
    None
}

fn extract_graph_with_imports(rel: &str, text: &str) -> GraphOut {
    let ext = rel.rsplit('.').next().unwrap_or("");
    let (py, is_go) = (ext == "py", ext == "go");
    let (mut syms, mut edges, mut imps): GraphOut = Default::default();
    let (mut scopes, mut pend) = (Vec::<(String, i32)>::new(), None::<String>);
    let (mut act, mut depth, mut pdepth, mut blk, mut last_ln) =
        (None::<(usize, String, i32, bool)>, 0i32, 0i32, false, 1);
    let (mut go_group, mut go_struct) = (None::<(&'static str, i32)>, None::<i32>);
    let join = |a: &str, b: &str| format!("{a}{}{b}", if a.is_empty() { "" } else { "::" });
    for (idx, raw) in text.lines().enumerate() {
        let (ln, t) = (idx + 1, raw.trim());
        let ind = (raw.len() - raw.trim_start().len()) as i32;
        let was_blk = blk;
        let decl = if !was_blk && !t.is_empty() {
            parse_decl(ext, t, !scopes.is_empty()).or_else(|| {
                (is_go && act.is_none())
                    .then(|| parse_go_group_or_field(t, go_group, go_struct, depth, pdepth))
                    .flatten()
            })
        } else {
            None
        };
        let wait = decl.as_ref().is_some_and(|d| d.4) || act.as_ref().is_some_and(|a| !a.3);
        let mode = if wait { 2 } else { u8::from(act.is_some()) };
        let (opens, closes, last_ch, calls) = scan_line(raw, py, &mut blk, mode);
        if last_ch == 0 {
            continue;
        }
        let (pop, pcl) = if is_go && !was_blk {
            go_paren_delta(raw)
        } else {
            (0, 0)
        };
        if is_go && !was_blk && depth == 0 && go_group.is_none() && pop > pcl {
            for kw in ["type", "var", "const"] {
                if t.strip_prefix(kw)
                    .is_some_and(|r| r.trim_start().starts_with('('))
                {
                    go_group = Some((kw, pdepth));
                    break;
                }
            }
        }
        if py {
            while scopes.last().is_some_and(|x| x.1 >= ind) {
                scopes.pop();
            }
            if let Some((si, ..)) = act.take_if(|x| x.2 >= ind) {
                syms[si].end_line = last_ln;
            }
        }
        let prev_d = depth;
        if let Some((kind, name, inl, push_sc, is_fn)) = decl {
            if kind == "imp" {
                imps.push(t.into());
            }
            let base: Vec<&str> = scopes.iter().map(|x| x.0.as_str()).collect();
            let base = base.join("::");
            let scope = inl.map_or(base.clone(), |sc| join(&base, &sc));
            if !name.is_empty() {
                let (qual, si) = (join(&scope, &name), syms.len());
                syms.push(IndexedSymbol {
                    path: rel.into(),
                    name,
                    kind: kind.into(),
                    scope,
                    start_line: ln,
                    end_line: ln,
                    sig: clip_sig(raw),
                });
                if is_fn {
                    act = Some((si, qual, if py { ind } else { prev_d }, py || opens > 0));
                }
            }
            if let Some(sc) = push_sc {
                if is_go && kind == "type" && t.contains("struct") && opens > closes {
                    go_struct = Some(prev_d);
                }
                if py || opens > 0 {
                    scopes.push((sc, if py { ind } else { prev_d }));
                } else {
                    pend = Some(sc);
                }
            }
        } else if opens > 0
            && let Some(sc) = pend.take()
        {
            scopes.push((sc, prev_d));
        }
        if let Some((_, ref caller, _, ref mut saw)) = act {
            *saw |= !py && opens > 0;
            for callee_name in calls {
                edges.push(IndexedCallEdge {
                    caller_path: rel.into(),
                    caller_symbol: caller.clone(),
                    caller_line: ln,
                    callee_name,
                });
            }
        }
        if !py {
            depth = (depth + opens - closes).max(0);
            if let Some((si, ..)) =
                act.take_if(|x| (x.3 && depth <= x.2) || (!x.3 && last_ch == b';'))
            {
                syms[si].end_line = ln;
            }
            while scopes.last().is_some_and(|x| depth <= x.1) {
                scopes.pop();
            }
            if go_struct.is_some_and(|sd| depth <= sd) {
                go_struct = None;
            }
            if is_go {
                pdepth = (pdepth + pop - pcl).max(0);
                if go_group.is_some_and(|(_, gd)| pdepth <= gd) {
                    go_group = None;
                }
            }
        }
        last_ln = ln;
    }
    if let Some((si, ..)) = act {
        syms[si].end_line = last_ln;
    }
    (syms, edges, imps)
}

pub fn extract_indexed_graph(rel: &str, text: &str) -> (Vec<IndexedSymbol>, Vec<IndexedCallEdge>) {
    let (syms, edges, _) = extract_graph_with_imports(rel, text);
    (syms, edges)
}

fn mtime(m: &std::fs::Metadata) -> i64 {
    let ok = m.modified().ok();
    ok.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as i64)
}

fn upsert_graph(l: &mut DurableStepLedger, key: UpKey<'_>, text: &str) -> Result<bool> {
    let hash = hex_lower(blake3::hash(text.as_bytes()).as_bytes());
    if key.2.is_some_and(|h| h == hash) {
        return Ok(false);
    }
    let (syms, edges) = extract_indexed_graph(key.0, text);
    l.upsert_repo_file_graph(key.0, key.1, &hash, &syms, &edges)?;
    Ok(true)
}

pub fn sync_repo_graph_to_ledger(repo: &Path, l: &mut DurableStepLedger) -> Result<(usize, usize)> {
    let (root, idx) = (std::fs::canonicalize(repo)?, l.load_repo_file_index()?);
    let (mut live, mut batch) = (HashSet::new(), Vec::new());
    walk_confined_files(&root, &root, MAX_SOURCE_FILES, false, |canon, meta| {
        if meta.len() > MAX_FILE_BYTES || !is_supported_ext(canon) {
            return false;
        }
        let Ok(rp) = canon.strip_prefix(&root) else {
            return false;
        };
        let rel = rp.to_string_lossy().replace('\\', "/");
        live.insert(rel.clone());
        let (mt, prev) = (mtime(meta), idx.get(&rel));
        if mt != 0 && prev.is_some_and(|x| x.0 == mt) {
            return true;
        }
        if let Ok(text) = std::fs::read_to_string(canon) {
            let blake3 = hex_lower(blake3::hash(text.as_bytes()).as_bytes());
            if prev.is_some_and(|x| x.1 == blake3) {
                return true;
            }
            let (symbols, edges) = extract_indexed_graph(&rel, &text);
            batch.push(RepoGraphFileEntry {
                path: rel,
                mtime_ns: mt,
                blake3,
                symbols,
                edges,
            });
        }
        true
    });
    let up = if batch.is_empty() {
        0
    } else {
        l.upsert_repo_file_graph_batch(&batch)?
    };
    Ok((up, l.prune_repo_file_graph(&live)?))
}

pub(crate) fn sync_file(root: &Path, rel: &str, text: &str, l: &mut DurableStepLedger) -> bool {
    if !is_supported_ext(Path::new(rel)) || text.len() as u64 > MAX_FILE_BYTES {
        return false;
    }
    let mt = std::fs::metadata(root.join(rel))
        .ok()
        .map_or(0, |m| mtime(&m));
    upsert_graph(l, (rel, mt, None), text).is_ok()
}

fn resolve_1hop_callers(seed: &RepoSymbol, (mem, ext, sks): CallerCtx<'_>) -> Vec<RepoSymbol> {
    let (mut seen, mut out, sc) = (HashSet::new(), Vec::new(), (seed.score * 0.55).max(0.02));
    for e in mem.iter().copied().chain(ext.iter()) {
        let leaf = e.caller_symbol.rsplit("::").next().unwrap_or("");
        let skip = (e.caller_path == seed.file && leaf == seed.name)
            || !seen.insert((&e.caller_path, &e.caller_symbol));
        if skip {
            continue;
        }
        let syms = sks.get(&e.caller_path).map_or(&[][..], |sk| &sk.symbols);
        let hit = syms
            .iter()
            .filter(|s| s.name == leaf && s.line <= e.caller_line)
            .max_by_key(|s| s.line);
        let (sn, cl) = (&seed.name, e.caller_line);
        let (line, kind, signature) = match hit {
            Some(s) => (
                s.line,
                s.kind.clone(),
                format!("{} [calls {sn}@L{cl}]", s.signature),
            ),
            None => (cl, "caller".into(), format!("calls {sn} @L{cl}")),
        };
        out.push(RepoSymbol {
            file: e.caller_path.clone(),
            line,
            kind,
            name: e.caller_symbol.clone(),
            signature,
            score: sc,
            hop: 1,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use evitern_core::unique_id;

    #[test]
    fn extract_file_skeleton_handles_rs_go_ts_py() {
        let (rs_s, rs_i) = extract_file_skeleton(
            "src/lib.rs",
            "use crate::foo;\npub async fn handle_req() {}\npub(crate) struct State {}\n",
        );
        assert_eq!(rs_i.len(), 1);
        assert_eq!(rs_s.len(), 2);
        assert_eq!(rs_s[0].name, "handle_req");
        assert_eq!(rs_s[1].name, "State");

        let (go_s, go_i) = extract_file_skeleton(
            "main.go",
            "import \"fmt\"\nfunc (s *Srv) Serve() {}\ntype Cfg struct {}\n",
        );
        assert_eq!(go_i.len(), 1);
        assert_eq!(go_s.len(), 2);
        assert_eq!(go_s[0].name, "Serve");

        let (ts_s, ts_i) = extract_file_skeleton(
            "app.ts",
            "import { x } from './x';\nexport const API_URL = 'a';\nexport async function runApp() {}\n",
        );
        assert_eq!(ts_i.len(), 1);
        assert_eq!(ts_s.len(), 2);
        assert_eq!(ts_s[0].name, "API_URL");
        assert_eq!(ts_s[1].name, "runApp");

        let (py_s, py_i) = extract_file_skeleton(
            "mod.py",
            "from os import path\nasync def fetch_data():\n    pass\nclass Worker:\n    pass\n",
        );
        assert_eq!(py_i.len(), 1);
        assert_eq!(py_s.len(), 2);
        assert_eq!(py_s[0].name, "fetch_data");
        assert_eq!(py_s[1].name, "Worker");
    }

    #[test]
    fn query_repo_map_ranks_seeds_and_expands_1hop_callers() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("ev_rmap_{}", unique_id()));
        std::fs::create_dir_all(tmp.join("src"))?;
        std::fs::create_dir_all(tmp.join("target"))?;
        std::fs::write(
            tmp.join("src/auth.rs"),
            "pub fn verify_session_token(tok: &str) -> bool { !tok.is_empty() }\n",
        )?;
        std::fs::write(
            tmp.join("src/handler.rs"),
            "use crate::auth;\npub fn route_request() {\n    let _ = verify_session_token(\"x\");\n}\n",
        )?;
        std::fs::write(
            tmp.join("target/ignored.rs"),
            "pub fn verify_session_token() {}\n",
        )?;
        let res = query_repo_map(&tmp, "verify_session_token", 10)?;
        assert_eq!(res.files_scanned, 2);
        assert!(
            res.symbols
                .iter()
                .any(|s| s.name == "verify_session_token" && s.hop == 0)
        );
        assert!(
            res.symbols
                .iter()
                .any(|s| s.name == "route_request" && s.hop == 1)
        );
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn gitignore_matcher_handles_comments_negation_globs_anchored_and_nested() {
        let mut m = GitIgnoreMatcher::new();
        m.add_gitignore_str(
            "",
            concat!(
                "# comment line\n",
                "\n",
                "*.log\n",
                "!important.log\n",
                "gen_out/\n",
                "/root_only.txt\n",
                "docs/**/*.tmp\n",
                "single/?.rs\n",
                "arr/[a-c].txt\n",
                "\\#literal_hash.txt\n",
            ),
        );
        m.add_gitignore_str("pkg", "*.bak\n!pkg_keep.log\n/local_root.go\n");

        assert!(m.is_ignored("debug.log", false));
        assert!(m.is_ignored("sub/app.log", false));
        assert!(!m.is_ignored("important.log", false));
        assert!(!m.is_ignored("sub/important.log", false));
        assert!(m.is_ignored("gen_out", true));
        assert!(!m.is_ignored("gen_out", false));
        assert!(m.is_path_ignored("gen_out/foo.rs", false));
        assert!(m.is_ignored("root_only.txt", false));
        assert!(!m.is_ignored("sub/root_only.txt", false));
        assert!(m.is_ignored("docs/a.tmp", false));
        assert!(m.is_ignored("docs/a/b/c.tmp", false));
        assert!(!m.is_ignored("other/docs/a.tmp", false));
        assert!(m.is_ignored("single/x.rs", false));
        assert!(!m.is_ignored("single/xy.rs", false));
        assert!(m.is_ignored("arr/b.txt", false));
        assert!(!m.is_ignored("arr/z.txt", false));
        assert!(m.is_ignored("#literal_hash.txt", false));
        assert!(m.is_ignored("pkg/a.bak", false));
        assert!(!m.is_ignored("other/a.bak", false));
        assert!(!m.is_ignored("pkg/pkg_keep.log", false));
        assert!(m.is_ignored("pkg/local_root.go", false));
        assert!(!m.is_ignored("pkg/sub/local_root.go", false));
    }

    #[test]
    fn extract_indexed_graph_scopes_spans_and_call_edges_multilang() {
        let rs_src = concat!(
            "struct AuthService;\n",
            "impl AuthService {\n",
            "    pub fn check(&self) {\n",
            "        // fake_comment_call()\n",
            "        let _s = \"fake_string_call()\";\n",
            "        verify_token();\n",
            "    }\n",
            "}\n",
            "impl<T> Handler<T> for AuthService where T: Clone {\n",
            "    fn handle(&self) {\n",
            "        self.check();\n",
            "    }\n",
            "}\n",
        );
        let (rs_syms, rs_edges) = extract_indexed_graph("src/auth.rs", rs_src);
        assert!(rs_syms.iter().any(|s| {
            s.name == "check" && s.scope == "AuthService" && s.start_line == 3 && s.end_line == 7
        }));
        assert!(rs_syms.iter().any(|s| {
            s.name == "handle"
                && s.scope == "Handler for AuthService"
                && s.start_line == 10
                && s.end_line == 12
        }));
        assert!(rs_edges.iter().any(|e| {
            e.caller_symbol == "AuthService::check"
                && e.callee_name == "verify_token"
                && e.caller_line == 6
        }));
        assert!(rs_edges.iter().any(|e| {
            e.caller_symbol == "Handler for AuthService::handle"
                && e.callee_name == "check"
                && e.caller_line == 11
        }));
        assert!(
            !rs_edges.iter().any(
                |e| e.callee_name == "fake_comment_call" || e.callee_name == "fake_string_call"
            )
        );

        let py_src = concat!(
            "class Worker:\n",
            "    def run(self):\n",
            "        helper_fn()\n",
            "        return 1\n",
            "\n",
            "def top_fn():\n",
            "    Worker()\n",
        );
        let (py_syms, py_edges) = extract_indexed_graph("mod.py", py_src);
        assert!(py_syms.iter().any(|s| {
            s.name == "run" && s.scope == "Worker" && s.start_line == 2 && s.end_line == 4
        }));
        assert!(py_syms.iter().any(|s| {
            s.name == "top_fn" && s.scope.is_empty() && s.start_line == 6 && s.end_line == 7
        }));
        assert!(
            py_edges
                .iter()
                .any(|e| e.caller_symbol == "Worker::run" && e.callee_name == "helper_fn")
        );
        assert!(
            py_edges
                .iter()
                .any(|e| e.caller_symbol == "top_fn" && e.callee_name == "Worker")
        );

        let (go_syms, go_edges) = extract_indexed_graph(
            "srv.go",
            "func (s *Server) Serve() {\n    handleConn()\n}\n",
        );
        assert!(
            go_syms
                .iter()
                .any(|s| s.name == "Serve" && s.scope == "Server" && s.kind == "func")
        );
        assert!(
            go_edges
                .iter()
                .any(|e| e.caller_symbol == "Server::Serve" && e.callee_name == "handleConn")
        );

        let (ts_syms, ts_edges) = extract_indexed_graph(
            "api.ts",
            "class Api {\n    fetch() {\n        callNet();\n    }\n}\n",
        );
        assert!(
            ts_syms
                .iter()
                .any(|s| s.name == "fetch" && s.scope == "Api")
        );
        assert!(
            ts_edges
                .iter()
                .any(|e| e.caller_symbol == "Api::fetch" && e.callee_name == "callNet")
        );

        let (cpp_syms, cpp_edges) = extract_indexed_graph(
            "eng.cpp",
            "int Engine::tick(int dt) {\n    stepWorld(dt);\n}\n",
        );
        assert!(
            cpp_syms
                .iter()
                .any(|s| s.name == "tick" && s.scope == "Engine")
        );
        assert!(
            cpp_edges
                .iter()
                .any(|e| e.caller_symbol == "Engine::tick" && e.callee_name == "stepWorld")
        );

        let (zig_syms, zig_edges) = extract_indexed_graph(
            "vec.zig",
            "const Vec2 = struct {\n    pub fn dot() void {\n        mulAdd();\n    }\n};\n",
        );
        assert!(
            zig_syms
                .iter()
                .any(|s| s.name == "dot" && s.scope == "Vec2")
        );
        assert!(
            zig_edges
                .iter()
                .any(|e| e.caller_symbol == "Vec2::dot" && e.callee_name == "mulAdd")
        );
    }

    #[test]
    fn query_repo_map_reports_exact_1hop_caller_not_top2_symbols() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("ev_rmap_1hop_{}", unique_id()));
        std::fs::create_dir_all(tmp.join("src"))?;
        std::fs::write(
            tmp.join("src/auth.rs"),
            "pub fn verify_session_token(tok: &str) -> bool { !tok.is_empty() }\n",
        )?;
        std::fs::write(
            tmp.join("src/router.rs"),
            concat!(
                "pub fn decoy_one() {}\n",
                "pub fn decoy_two() {}\n",
                "pub fn decoy_three() {}\n",
                "pub fn decoy_four() {}\n",
                "impl AuthRouter {\n",
                "    pub fn actual_caller(&self) {\n",
                "        let _ = verify_session_token(\"tok\");\n",
                "    }\n",
                "}\n",
            ),
        )?;
        let res = query_repo_map(&tmp, "verify_session_token", 10)?;
        assert!(
            res.symbols
                .iter()
                .any(|s| s.name == "verify_session_token" && s.hop == 0)
        );
        assert!(res.symbols.iter().any(|s| {
            s.name == "AuthRouter::actual_caller"
                && s.hop == 1
                && s.signature.contains("[calls verify_session_token@L7]")
        }));
        for decoy in ["decoy_one", "decoy_two", "decoy_three", "decoy_four"] {
            assert!(
                !res.symbols.iter().any(|s| s.name == decoy),
                "unexpected decoy symbol in 1-hop results: {decoy}"
            );
        }
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn curaloc_v2_camelcase_go_grouped_test_boost_and_idiom_contracts() -> Result<()> {
        let t1 = tokenize("InstallLocal NewServiceConfig BaseRefOid HTTPError");
        for want in [
            "installlocal",
            "install",
            "local",
            "newserviceconfig",
            "new",
            "service",
            "config",
            "baserefoid",
            "base",
            "ref",
            "oid",
            "httperror",
            "http",
            "error",
        ] {
            assert!(
                t1.iter().any(|x| x == want),
                "missing token {want} in {t1:?}"
            );
        }

        let go_src = concat!(
            "package view\n",
            "type (\n",
            "    PullRequest struct {\n",
            "        BaseRefName string `json:\"baseRefName\"`\n",
            "        BaseRefOid  string `json:\"baseRefOid\"`\n",
            "    }\n",
            ")\n",
            "const (\n",
            "    DefaultTimeout = 30\n",
            ")\n",
            "var (\n",
            "    ErrMissing = \"missing\"\n",
            ")\n",
            "func viewRun(opts *PullRequest) error { return nil }\n",
        );
        let (syms, _) = extract_file_skeleton("pkg/cmd/pr/view/view.go", go_src);
        for want in [
            "PullRequest",
            "BaseRefName",
            "BaseRefOid",
            "DefaultTimeout",
            "ErrMissing",
            "viewRun",
        ] {
            assert!(
                syms.iter().any(|s| s.name == want),
                "missing Go symbol {want} in {syms:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn complete_paths_and_symbols_incremental_refresh_and_turn0_mastery_manifest() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("ev_w4_map_{}", unique_id()));
        std::fs::create_dir_all(tmp.join("pkg/auth"))?;
        std::fs::write(tmp.join("go.mod"), "module example.com/app\n")?;
        std::fs::write(
            tmp.join("pkg/auth/token.go"),
            "package auth\nfunc VerifyToken(tok string) bool { return tok != \"\" }\n",
        )?;
        let mut cache = WorkspaceCache::new();
        assert!(cache.is_empty());
        refresh_dirty_files_incremental(&mut cache, &tmp);
        assert_eq!(cache.len(), 1);

        let all_hits = complete_paths_and_symbols(&cache, "Verify", 8);
        assert!(
            all_hits
                .iter()
                .any(|s| s == "pkg/auth/token.go#VerifyToken"),
            "got {all_hits:?}"
        );
        let scoped = complete_paths_and_symbols(&cache, "@pkg/auth/token.go#Ver", 8);
        assert_eq!(scoped, vec!["pkg/auth/token.go#VerifyToken".to_owned()]);
        let path_hits = complete_paths_and_symbols(&cache, "token", 8);
        assert_eq!(
            path_hits.first().map(String::as_str),
            Some("pkg/auth/token.go")
        );

        std::fs::write(
            tmp.join("pkg/auth/token.go"),
            "package auth\nfunc RotateToken(tok string) bool { return tok != \"\" }\n",
        )?;
        std::fs::write(
            tmp.join("pkg/auth/new_guard.go"),
            "package auth\nfunc GuardSession() {}\n",
        )?;
        refresh_dirty_files_incremental(&mut cache, &tmp);
        assert_eq!(cache.len(), 2);
        let after_edit = complete_paths_and_symbols(&cache, "pkg/auth/token.go#", 8);
        assert_eq!(after_edit, vec!["pkg/auth/token.go#RotateToken".to_owned()]);
        let new_hits = complete_paths_and_symbols(&cache, "Guard", 8);
        assert!(
            new_hits
                .iter()
                .any(|s| s == "pkg/auth/new_guard.go#GuardSession")
        );

        std::fs::remove_file(tmp.join("pkg/auth/new_guard.go"))?;
        refresh_dirty_files_incremental(&mut cache, &tmp);
        assert_eq!(cache.len(), 1);
        assert!(complete_paths_and_symbols(&cache, "GuardSession", 8).is_empty());

        let db = tmp.join("ledger.db");
        let mut ledger = DurableStepLedger::open(&db)?;
        let repo_s = tmp.to_string_lossy().into_owned();
        ledger.record_toolchain_recipe(
            &repo_s,
            "go test -count=1 ./pkg/auth",
            "fast unit suite for auth",
        )?;
        for i in 0..16 {
            ledger.record_repo_memory(
                "verified_fix",
                &repo_s,
                &format!("RotateToken fix #{i}"),
                &format!("Ensure RotateToken validates bearer token #{i} with strict checks"),
                &["pkg/auth/token.go".into()],
                "sess-1",
            )?;
        }
        let manifest =
            build_turn0_workspace_manifest_with_query(&tmp, &ledger, "RotateToken auth test");
        assert!(
            manifest.len() <= 1_024,
            "manifest exceeded 1024 B: {}",
            manifest.len()
        );
        assert!(manifest.contains("<workspace_manifest>"));
        assert!(manifest.contains("</workspace_manifest>"));

        drop(ledger);
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }
}
