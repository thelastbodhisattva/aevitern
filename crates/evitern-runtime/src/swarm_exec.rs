use crate::{codemode::*, process::*, repo_map::*, session_engine::*, transport::*};
use evitern_core::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::*, fs, path::*, sync::Arc, time::Duration};

const MAX_BYTES: u64 = 4 * 1024 * 1024;
pub const SWARM_BOARD_MAX_NOTES: usize = 32;
pub const SWARM_BOARD_MAX_BODY_BYTES: usize = 240;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmBoardNote {
    pub seq: u32,
    pub author: String,
    pub kind: String,
    pub body: String,
}

#[derive(Debug, Clone, Default)]
pub struct SwarmBoard(Arc<std::sync::Mutex<Vec<SwarmBoardNote>>>);

impl SwarmBoard {
    pub fn post(
        &self,
        author: &str,
        kind: &str,
        body: &str,
        sc: &SecretScrubber,
    ) -> Option<SwarmBoardNote> {
        let k = match kind.trim().to_ascii_lowercase().as_str() {
            "dead_end" | "contract" | "bug" => kind.trim().to_ascii_lowercase(),
            _ => "note".into(),
        };
        let clean = sc.scrub_cow(body);
        let one_line: String = clean.split_whitespace().collect::<Vec<_>>().join(" ");
        if one_line.is_empty() {
            return None;
        }
        let end = floor_utf8(&one_line, SWARM_BOARD_MAX_BODY_BYTES);
        let trimmed = one_line[..end].to_owned();
        let Ok(mut g) = self.0.lock() else {
            return None;
        };
        if g.len() >= SWARM_BOARD_MAX_NOTES {
            return None;
        }
        let note = SwarmBoardNote {
            seq: (g.len() + 1) as u32,
            author: author.to_owned(),
            kind: k,
            body: trimmed,
        };
        g.push(note.clone());
        Some(note)
    }

    pub fn drain_unread(
        &self,
        reader: &str,
        cursor: &std::sync::atomic::AtomicUsize,
    ) -> Vec<SwarmBoardNote> {
        let Ok(g) = self.0.lock() else {
            return Vec::new();
        };
        let prev = cursor.load(std::sync::atomic::Ordering::Acquire);
        if g.len() <= prev {
            return Vec::new();
        }
        cursor.store(g.len(), std::sync::atomic::Ordering::Release);
        g[prev..]
            .iter()
            .filter(|n| n.author != reader)
            .cloned()
            .collect()
    }

    pub fn snapshot(&self) -> Vec<SwarmBoardNote> {
        self.0.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

type FileMap = BTreeMap<String, Vec<u8>>;
type RunOut = (
    usize,
    SubagentReport,
    Vec<TurnUsage>,
    FileMap,
    BTreeSet<String>,
);

#[derive(Debug, Clone)]
pub struct SwarmParentContext {
    pub repo: PathBuf,
    pub session_id: String,
    pub epoch_id: u64,
    pub epoch_header_sha256: String,
    pub base_messages: Vec<ChatMessage>,
    pub wire_tools: Option<Value>,
    pub system_prompt: String,
    pub mcp: McpRegistry,
    pub mcp_invoker: Option<McpInvoker>,
    pub transport: LlmTransport,
    pub provider: ProviderConfig,
    pub role: RoleBinding,
    pub api_key: Option<String>,
    pub scout_binding: Option<(ProviderConfig, RoleBinding, Option<String>)>,
    pub ledger_path: Option<PathBuf>,
    pub no_sandbox: bool,
    pub host_cmd_timeout_cap_s: u64,
    pub max_concurrent_workers: usize,
    pub current_depth: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmExecutionOutcome {
    pub reports: Vec<SubagentReport>,
    pub cas_commit_id: Option<String>,
    pub spills: u64,
    pub merged_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub board_notes: Vec<SwarmBoardNote>,
}

struct TmpDir(PathBuf);
impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn b3(b: &[u8]) -> String {
    hex_lower(blake3::hash(b).as_bytes())
}

fn deny(path: String) -> EviternError {
    EviternError::WritePathDenied { path }
}

fn fail_run(idx: usize, r: &SubagentRequest, m: &str) -> RunOut {
    let rep = SubagentReport::from_raw(r.id.clone(), r.role, false, m, vec![]);
    (idx, rep, vec![], FileMap::new(), BTreeSet::new())
}

fn walk_allowed(root: &Path, allow: &[String], mut f: impl FnMut(String, Vec<u8>)) {
    if !allow.is_empty() {
        walk_confined_files(root, root, 32_768, false, |c, md| {
            let rp = c.strip_prefix(root).ok().filter(|_| md.len() <= MAX_BYTES);
            if let Some(r) = rp.map(|p| p.to_string_lossy().replace('\\', "/"))
                && is_path_allowed(&r, allow)
                && let Some(b) = read_regular_file_bounded(c, MAX_BYTES)
            {
                f(r, b);
            }
            true
        });
    }
}

fn snap_hashes(root: &Path, allow: &[String]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    walk_allowed(root, allow, |r, b| {
        out.insert(r, b3(&b));
    });
    out
}

async fn overlay_dirty(repo: &Path, wt: &Path) {
    let (Ok(pr), Ok(wr)) = (fs::canonicalize(repo), fs::canonicalize(wt)) else {
        return;
    };
    for args in [
        &["ls-files", "-m", "-o", "-d", "--exclude-standard", "-z"][..],
        &["diff", "--cached", "--name-only", "-z"][..],
    ] {
        if let Ok(out) = git_in_scrubbed(repo, args).await
            && out.status.success()
        {
            for raw in out.stdout.split(|&b| b == 0) {
                if let Ok(s) = std::str::from_utf8(raw)
                    && let Ok(n) = canonical_rel_path(s)
                    && !matches!(n.split('/').next(), Some(".evitern" | ".git"))
                {
                    let src = pr.join(&n);
                    if fs::symlink_metadata(&src).is_err() {
                        let _ = fs::remove_file(wr.join(&n));
                    } else if let Some(b) = read_regular_file_bounded(&src, MAX_BYTES) {
                        let _ = write_confined_file(&wr, &wr, &n, &b);
                    }
                }
            }
        }
    }
}

async fn run_worker(
    p: SwarmParentContext,
    req: SubagentRequest,
    meta: (usize, String, usize, bool),
    board: SwarmBoard,
    has_peers: bool,
    dl: Option<DeadlineWatch>,
) -> RunOut {
    let ((idx, key, max_turns, hermetic), wr) = (meta, req.role.is_write_capable());
    let (raw_p, wt, _tmp) = if !wr {
        (p.repo.clone(), None, None)
    } else {
        let ok = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
        let clean: String = req.id.chars().filter(ok).take(24).collect();
        let pfx = format!("ev_sw_{}", if clean.is_empty() { "w" } else { &clean });
        if let Ok(wt) = GitWorktreeGuard::create(&p.repo, "HEAD", &pfx).await {
            overlay_dirty(&p.repo, wt.path()).await;
            (wt.path().to_path_buf(), Some(wt), None)
        } else {
            let tmp = std::env::temp_dir().join(format!("{pfx}_{}", unique_id()));
            let res = fs::canonicalize(&p.repo).and_then(|r| fs::create_dir_all(&tmp).map(|()| r));
            let Ok(root) = res else {
                return fail_run(idx, &req, "temp workspace init failed");
            };
            walk_allowed(&root, &["*".into()], |rel, b| {
                let to = tmp.join(rel);
                let _ = to
                    .parent()
                    .map(fs::create_dir_all)
                    .map(|_| fs::write(to, b));
            });
            (tmp.clone(), None, Some(TmpDir(tmp)))
        }
    };
    let wdir = fs::canonicalize(&raw_p).unwrap_or(raw_p);
    let mut cfg = CodemodeConfig::for_solver(wdir.clone(), hermetic);
    cfg.write_paths.clear();
    if wr {
        cfg.write_paths = req.write_paths.clone();
    }
    cfg.host_cmd_timeout_cap_s = p.host_cmd_timeout_cap_s.max(1);
    let wt_base = snap_hashes(&wdir, &cfg.write_paths);
    let sid = format!("{}:{}", p.session_id, req.id);
    let mut eng = match CodemodeEngine::new(cfg, p.mcp.clone()) {
        Ok(e) => e
            .with_sandbox(!p.no_sandbox)
            .with_hermetic(hermetic)
            .with_session_id(sid),
        Err(e) => {
            if let Some(w) = wt {
                w.cleanup().await;
            }
            return fail_run(idx, &req, &e.to_string());
        }
    };
    if let Some(inv) = &p.mcp_invoker {
        eng = eng.with_mcp_invoker(inv.clone());
    }
    if !wr && let Some(lp) = &p.ledger_path {
        eng = eng.with_ledger_path(lp.clone());
    }
    eng = eng.with_swarm_board(board, req.id.clone());
    let eng = Arc::new(eng);

    // Tier-2 branch_and_fold: fresh isolated context window + brief + explicit file pointers
    // (never clones parent.base_messages, preserving 0 parent prefix-hash mutation).
    let mut msgs = Vec::with_capacity(2);
    if !p.system_prompt.is_empty() {
        msgs.push(ChatMessage::new("system", p.system_prompt.clone()));
    }
    let rl = format!("{:?}", req.role).to_ascii_lowercase();
    let mut wp = req.write_paths.join(", ");
    if wp.is_empty() {
        wp.push_str("none (read-only)");
    }
    let (id, g) = (&req.id, &req.goal);
    let peer_hint = if has_peers {
        " peer_board=swarm_note(dead_end|contract|bug)"
    } else {
        ""
    };
    let hdr = format!("[subagent id={id} role={rl} write_paths={wp}{peer_hint}]\n{g}");
    msgs.push(ChatMessage::new("user", hdr));

    let scfg = SessionConfig {
        session_id: format!("{}:sub:{}", p.session_id, req.id),
        max_turns: max_turns.clamp(1, 32),
        verify_reserve_secs: 0,
        include_mcp: p.mcp_invoker.is_some(),
        include_codemode: cfg!(feature = "codemode"),
        prompt_cache_key: Some(key),
        ..SessionConfig::default()
    };
    let (w_prov, w_role, w_key) = if req.role == SubagentRole::Scout
        && let Some((sp, sr, sk)) = &p.scout_binding
    {
        (sp.clone(), sr.clone(), sk.clone())
    } else {
        (p.provider.clone(), p.role.clone(), p.api_key.clone())
    };
    let mut engine = SessionEngine::new(
        p.transport.clone(),
        w_prov,
        w_role,
        w_key,
        Arc::clone(&eng),
        scfg,
    );
    for m in msgs {
        engine.push_message(m);
    }
    let (ok, text, usages) = match engine.run_until_done(dl.as_ref(), |_| {}).await {
        Ok(o) => {
            let ok = o.reason == SessionStopReason::Completed;
            let txt = if ok {
                o.final_text
            } else {
                format!("{:?}", o.reason)
            };
            (ok, txt, vec![o.total_usage])
        }
        Err(e) => (false, e.to_string(), vec![]),
    };

    let mut writes = FileMap::new();
    let mut deletes = BTreeSet::new();
    if ok && wr {
        let mut seen = BTreeSet::new();
        walk_allowed(&wdir, &req.write_paths, |rel, b| {
            seen.insert(rel.clone());
            if wt_base.get(&rel).map(String::as_str) != Some(b3(&b).as_str()) {
                writes.insert(rel, b);
            }
        });
        for orig_rel in wt_base.keys() {
            if !seen.contains(orig_rel) {
                deletes.insert(orig_rel.clone());
            }
        }
    }
    drop(eng);
    if let Some(w) = wt {
        w.cleanup().await;
    }
    let mut touched: Vec<String> = writes.keys().cloned().collect();
    touched.extend(deletes.iter().cloned());
    let cap_end = floor_utf8(&text, 2_400);
    let digest = &text[..cap_end];
    let rep = SubagentReport::from_raw(req.id, req.role, ok, digest, touched);
    (idx, rep, usages, writes, deletes)
}

pub async fn execute_subagent_swarm(
    parent: &SwarmParentContext,
    requests: &[SubagentRequest],
    max_turns_per_worker: usize,
    dl: Option<&DeadlineWatch>,
) -> Result<SwarmExecutionOutcome> {
    execute_subagent_swarm_hermetic(parent, requests, max_turns_per_worker, false, dl).await
}

pub async fn execute_subagent_swarm_hermetic(
    parent: &SwarmParentContext,
    requests: &[SubagentRequest],
    max_turns_per_worker: usize,
    hermetic: bool,
    dl: Option<&DeadlineWatch>,
) -> Result<SwarmExecutionOutcome> {
    if parent.current_depth >= 1 || requests.is_empty() {
        return Err(EviternError::ProtocolGuard("invalid depth or empty".into()));
    }
    let cap = parent.max_concurrent_workers.clamp(1, 16);
    validate_subagent_batch(requests, 1, cap)?;

    let root = fs::canonicalize(&parent.repo)?;
    let mut wps = Vec::new();
    for r in requests.iter().filter(|r| r.role.is_write_capable()) {
        wps.extend(r.write_paths.iter().cloned());
    }
    let parent_hashes = snap_hashes(&root, &wps);
    let mut cas_base = BTreeMap::new();
    let lp = parent.ledger_path.as_deref();
    if let Some(lp) = lp.filter(|_| !parent_hashes.is_empty()) {
        let l = DurableStepLedger::open(lp)?;
        for rel in parent_hashes.keys() {
            cas_base.insert(rel.clone(), l.read_cas_file(rel)?.map(|(h, _)| h));
        }
    }

    let hdr = parent.epoch_header_sha256.clone();
    let pool = StickyKeyPool::new_shared(parent.epoch_id, hdr, requests.len().clamp(1, 16))?;
    let key = pool.prompt_cache_key().to_owned();
    let (mut throttle, mut spill_det) = (AdaptiveSwarmThrottle::new(cap), KvSpillDetector::new());
    let (mut next_i, mut tseq, mut spills) = (0usize, 0usize, 0u64);
    let stagger = WarmupState::propagation_stagger_ms(0);
    let board = SwarmBoard::default();
    let has_peers = requests.len() > 1;
    let mut results = BTreeMap::new();

    while next_i < requests.len() {
        if dl.is_some_and(DeadlineWatch::is_expired) {
            return Err(EviternError::DeadlineExceeded("swarm timeout".into()));
        }
        let wave = throttle.next_wave(next_i, requests.len(), stagger);
        next_i += wave.len();
        let mut js = tokio::task::JoinSet::new();
        for (wi, dms) in wave {
            let (pc, rc) = (parent.clone(), requests[wi].clone());
            let (kc, bc, dc) = (key.clone(), board.clone(), dl.cloned());
            js.spawn(async move {
                if dms > 0 {
                    let t = tokio::time::sleep(Duration::from_millis(dms));
                    if let Some(w) = dc.as_ref() {
                        let mut rx = w.subscribe();
                        if w.is_expired()
                            || tokio::select! { () = t => false, _ = rx.changed() => true }
                        {
                            return fail_run(wi, &rc, "stagger expired");
                        }
                    } else {
                        t.await;
                    }
                }
                run_worker(
                    pc,
                    rc,
                    (wi, kc, max_turns_per_worker, hermetic),
                    bc,
                    has_peers,
                    dc,
                )
                .await
            });
        }
        while let Some(joined) = js.join_next().await {
            let run = joined.map_err(|e| EviternError::Runtime(format!("worker join: {e}")))?;
            for u in &run.2 {
                let ev = spill_det.observe_turn(tseq, *u);
                tseq += 1;
                throttle.record_outcome(&ev);
                spills += u64::from(matches!(ev, KvSpillEvent::ReplicaSpill { .. }));
            }
            results.insert(run.0, run);
        }
    }

    let conf = |path, d: &str| EviternError::LayerFsConflict {
        path,
        detail: d.into(),
    };
    let (mut reports, mut merged, mut merged_deletes) = (
        Vec::with_capacity(requests.len()),
        FileMap::new(),
        BTreeSet::new(),
    );
    for (i, req) in requests.iter().enumerate() {
        let Some((_, rep, _, writes, dels)) = results.remove(&i) else {
            reports.push(fail_run(i, req, "worker missing").1);
            continue;
        };
        for (rel, bytes) in writes {
            let norm = canonical_rel_path(&rel)?;
            if !req.role.is_write_capable() || !is_path_allowed(&norm, &req.write_paths) {
                return Err(deny(norm));
            }
            if merged.insert(norm.clone(), bytes).is_some() {
                return Err(conf(norm, "overlap"));
            }
        }
        for rel in dels {
            let norm = canonical_rel_path(&rel)?;
            if !req.role.is_write_capable() || !is_path_allowed(&norm, &req.write_paths) {
                return Err(deny(norm));
            }
            merged_deletes.insert(norm);
        }
        reports.push(rep);
    }

    let mut merged_files: Vec<String> = merged.keys().cloned().collect();
    for d in &merged_deletes {
        if !merged.contains_key(d) {
            merged_files.push(d.clone());
        }
    }
    let mut cas_commit_id = None;
    if !merged.is_empty() || !merged_deletes.is_empty() {
        let mut pre: BTreeMap<String, (PathBuf, Option<Vec<u8>>)> = BTreeMap::new();
        for rel in &merged_files {
            let dst = root.join(rel);
            let rd = || read_regular_file_bounded(&dst, MAX_BYTES).ok_or_else(|| deny(rel.clone()));
            let cur = fs::symlink_metadata(&dst).is_ok().then(rd).transpose()?;
            if cur.as_deref().map(b3).as_deref() != parent_hashes.get(rel).map(String::as_str) {
                return Err(conf(rel.clone(), "drift"));
            }
            let has = |a: &&Path| fs::symlink_metadata(a).is_ok();
            if let Some(d) = dst.parent().and_then(|d| d.ancestors().find(has)) {
                let sym = fs::symlink_metadata(d)?.file_type().is_symlink();
                if sym || !fs::canonicalize(d)?.starts_with(&root) {
                    return Err(deny(rel.clone()));
                }
            }
            pre.insert(rel.clone(), (dst, cur));
        }
        let mut lgr = lp.map(DurableStepLedger::open).transpose()?;
        if let Some(ref mut l) = lgr {
            for r in &merged_files {
                cas_base.entry(r.clone()).or_insert(None);
            }
            let patch = LayerFsPatch {
                session_id: parent.session_id.clone(),
                worker_id: "swarm_merge".into(),
                write_paths: wps,
                read_set: merged_files.iter().cloned().collect::<BTreeSet<_>>(),
                writes: merged.clone(),
                deletes: merged_deletes.clone(),
                conflict_policy: ConflictPolicy::Refuse,
            };
            cas_commit_id = Some(l.commit_layerfs_patch(&patch, &cas_base)?.commit_id);
        }
        let mut applied_paths: Vec<String> = Vec::with_capacity(merged_files.len());
        let rollback = |applied: &[String]| {
            for rel in applied {
                if let Some((q, old)) = pre.get(rel) {
                    let _ = match old {
                        Some(b) => atomic_write_bytes(q, b, false).ok(),
                        None => fs::remove_file(q).ok(),
                    };
                }
            }
        };
        for (rel, bytes) in &merged {
            let Some((dst, _)) = pre.get(rel) else {
                continue;
            };
            let res = (|| -> Result<()> {
                if let Some(d) = dst.parent() {
                    fs::create_dir_all(d)?;
                    if !fs::canonicalize(d)?.starts_with(&root) {
                        return Err(deny(dst.display().to_string()));
                    }
                }
                atomic_write_bytes(dst, bytes, false)
            })();
            if let Err(e) = res {
                rollback(&applied_paths);
                return Err(e);
            }
            applied_paths.push(rel.clone());
        }
        for del_rel in &merged_deletes {
            if !merged.contains_key(del_rel)
                && let Some((dst, _)) = pre.get(del_rel)
                && dst.exists()
            {
                if let Err(e) = fs::remove_file(dst) {
                    rollback(&applied_paths);
                    return Err(EviternError::Io(e));
                }
                applied_paths.push(del_rel.clone());
            }
        }
        for (rel, b) in &merged {
            if let (Some(l), Ok(t)) = (&mut lgr, std::str::from_utf8(b)) {
                sync_file(&root, rel, t, l);
            }
        }
    }
    Ok(SwarmExecutionOutcome {
        reports,
        cas_commit_id,
        spills,
        merged_files,
        board_notes: board.snapshot(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn swarm_exec_rejects_nested_depth_empty_and_overlapping_builders() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("ev_sw_unit_{}", unique_id()));
        fs::create_dir_all(&tmp)?;
        let mk_ctx = |depth: u8| -> Result<SwarmParentContext> {
            Ok(SwarmParentContext {
                repo: tmp.clone(),
                session_id: "s1".into(),
                epoch_id: 1,
                epoch_header_sha256: "h1".into(),
                base_messages: vec![ChatMessage::new("system", "sys")],
                wire_tools: None,
                system_prompt: "sys".into(),
                mcp: McpRegistry::new(64_000)?,
                mcp_invoker: None,
                transport: LlmTransport::new()?,
                provider: ProviderConfig::default(),
                role: RoleBinding::new("p".into(), "m".into(), None),
                api_key: None,
                scout_binding: None,
                ledger_path: None,
                no_sandbox: true,
                host_cmd_timeout_cap_s: 30,
                max_concurrent_workers: 4,
                current_depth: depth,
            })
        };
        let mk_req = |id: &str, role: SubagentRole, d: u8, wp: &[&str]| SubagentRequest {
            id: id.into(),
            role,
            depth: d,
            goal: "g".into(),
            write_paths: wp.iter().map(|s| (*s).into()).collect(),
            budget_tokens: 1_000,
            budget_usd: 0,
        };
        assert!(
            execute_subagent_swarm(
                &mk_ctx(1)?,
                &[mk_req("s", SubagentRole::Scout, 1, &[])],
                2,
                None
            )
            .await
            .is_err()
        );
        assert!(
            execute_subagent_swarm(&mk_ctx(0)?, &[], 2, None)
                .await
                .is_err()
        );
        assert!(
            execute_subagent_swarm(
                &mk_ctx(0)?,
                &[mk_req("s", SubagentRole::Scout, 2, &[])],
                2,
                None
            )
            .await
            .is_err()
        );
        assert!(
            execute_subagent_swarm(
                &mk_ctx(0)?,
                &[mk_req("s", SubagentRole::Scout, 1, &["src/a.rs"])],
                2,
                None
            )
            .await
            .is_err()
        );
        assert!(
            execute_subagent_swarm(
                &mk_ctx(0)?,
                &[
                    mk_req("b1", SubagentRole::Builder, 1, &["src"]),
                    mk_req("b2", SubagentRole::Builder, 1, &["src/lib.rs"]),
                ],
                2,
                None,
            )
            .await
            .is_err()
        );
        let _ = fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn swarm_board_bounds_scrubs_and_piggybacks_unread_peer_notes() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("ev_sw_board_{}", unique_id()));
        fs::create_dir_all(&tmp)?;
        let board = SwarmBoard::default();
        let sc = SecretScrubber::new()?;
        let n1 = board.post(
            "w1",
            "dead_end",
            "avoid patch A; token=sk-proj-1234567890abcdef1234567890",
            &sc,
        );
        assert!(n1.is_some());
        let n1 = n1.as_ref();
        assert!(n1.is_some_and(|n| n.seq == 1 && n.kind == "dead_end"));
        assert!(n1.is_some_and(|n| !n.body.contains("sk-proj-1234567890")));

        // Sibling worker w2 receives w1's note on its next tool call, then not again.
        let eng2 = CodemodeEngine::new(
            CodemodeConfig::for_solver(tmp.clone(), false),
            McpRegistry::new(64_000)?,
        )?
        .with_swarm_board(board.clone(), "w2".into());
        let r1 = eng2.dispatch_host_op("list_files", &serde_json::json!({}), None)?;
        let notes1 = r1.get("swarm_notes").and_then(Value::as_array);
        assert_eq!(notes1.map(Vec::len), Some(1));
        let r2 = eng2.dispatch_host_op("list_files", &serde_json::json!({}), None)?;
        assert!(r2.get("swarm_notes").is_none());

        // Worker w2 posts via swarm_note; w1 sees it, w2 does not see its own note.
        let posted = eng2.dispatch_host_op(
            "swarm_note",
            &serde_json::json!({"kind": "contract", "text": "keep Foo::bar signature"}),
            None,
        )?;
        assert_eq!(
            posted.pointer("/data/posted").and_then(Value::as_bool),
            Some(true)
        );
        let cur1 = std::sync::atomic::AtomicUsize::new(0);
        let u1 = board.drain_unread("w1", &cur1);
        assert_eq!(u1.len(), 1);
        assert_eq!(u1[0].author, "w2");
        assert_eq!(u1[0].kind, "contract");

        // Cap at SWARM_BOARD_MAX_NOTES
        for i in 0..40 {
            let _ = board.post("w3", "bug", &format!("note {i}"), &sc);
        }
        assert_eq!(board.snapshot().len(), SWARM_BOARD_MAX_NOTES);
        let _ = fs::remove_dir_all(&tmp);
        Ok(())
    }
}
