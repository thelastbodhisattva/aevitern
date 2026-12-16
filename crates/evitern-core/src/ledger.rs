use crate::error::{EviternError, Result};
use crate::{canonical_rel_path_cow, hex_lower, hex_lower_32, is_path_allowed, now_rfc3339_buf, set_owner_only_perms, unique_id_buf};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const WORKING_LEDGER_TOKEN_CAP: usize = 500;
pub const WORKING_LEDGER_ENTRY_LIMIT: usize = 40;
const LZ_MAGIC: &[u8; 4] = b"AZ1\0";
const MAX_DECOMPRESS_BYTES: usize = 64 * 1024 * 1024;

macro_rules! str_enum {
    ($name:ident { $($var:ident => $str:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($var),+ }
        impl $name {
            pub fn as_str(self) -> &'static str { match self { $(Self::$var => $str),+ } }
            pub fn parse(s: &str) -> Result<Self> { match s { $($str => Ok(Self::$var),)+ o => Err(EviternError::Runtime(format!("unknown {}: {o}", stringify!($name)))) } }
        }
    };
}
str_enum!(TaskPhase { Idle => "idle", Running => "running", Interrupted => "interrupted", Recovering => "recovering", Completed => "completed", Cancelled => "cancelled" });
str_enum!(ReplayPolicy { Safe => "safe", Unsafe => "unsafe" });
str_enum!(ToolEffectState { Running => "running", Succeeded => "succeeded", Failed => "failed", Uncertain => "uncertain" });
str_enum!(TranscriptKind { User => "user", Assistant => "assistant", ToolCall => "tool_call", ToolResult => "tool_result", SystemNotice => "system_notice" });
str_enum!(WorkingLedgerKind { Goal => "goal", ConfirmedFact => "confirmed_fact", OpenHypothesis => "open_hypothesis", ActiveConstraint => "active_constraint", NextStep => "next_step", Failure => "failure", OpenQuestion => "open_question" });
str_enum!(MemoryAction { Promote => "promote", Consolidate => "consolidate", Tombstone => "tombstone" });

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolEffect {
    pub call_id: String, pub session_id: String, pub tool_name: String, pub args_json: String,
    pub replay_policy: ReplayPolicy, pub state: ToolEffectState,
    pub result_json: Option<String>, pub cas_commit_id: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptEntry {
    pub id: i64, pub session_id: String, pub kind: TranscriptKind, pub body: String, pub byte_len: usize, pub created_at: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkingLedgerEntry {
    pub id: i64, pub session_id: String, pub kind: WorkingLedgerKind, pub body: String,
    pub expiry_condition: Option<String>, pub supersedes_id: Option<i64>, pub closed_reason: Option<String>, pub est_tokens: usize,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEvent {
    pub id: i64, pub scope: String, pub action: MemoryAction, pub content: String,
    pub target_id: Option<i64>, pub provenance: String, pub epoch_id: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemoryEpochState {
    Frozen { active_epoch: u64, snapshot_hash: String, rendered_view: String, last_dream_epoch_secs: u64 },
    Dreaming { active_epoch: u64, snapshot_hash: String, rendered_view: String, last_dream_epoch_secs: u64 },
    SwapReady { active_epoch: u64, snapshot_hash: String, rendered_view: String, next_snapshot_hash: String, next_rendered_view: String, last_dream_epoch_secs: u64 },
}

impl MemoryEpochState {
    pub fn frozen(active_epoch: u64, snapshot_hash: String, rendered_view: String) -> Self {
        Self::Frozen { active_epoch, snapshot_hash, rendered_view, last_dream_epoch_secs: 0 }
    }
    pub fn active_epoch(&self) -> u64 {
        match self { Self::Frozen { active_epoch, .. } | Self::Dreaming { active_epoch, .. } | Self::SwapReady { active_epoch, .. } => *active_epoch }
    }
    pub fn active_rendered_view(&self) -> &str {
        match self { Self::Frozen { rendered_view, .. } | Self::Dreaming { rendered_view, .. } | Self::SwapReady { rendered_view, .. } => rendered_view }
    }
    pub fn active_snapshot_hash(&self) -> &str {
        match self { Self::Frozen { snapshot_hash, .. } | Self::Dreaming { snapshot_hash, .. } | Self::SwapReady { snapshot_hash, .. } => snapshot_hash }
    }
    pub fn start_dream(self, now_secs: u64, cooldown_s: u64) -> Result<Self> {
        let Self::Frozen { active_epoch, snapshot_hash, rendered_view, last_dream_epoch_secs } = self else {
            return Err(EviternError::transition(format!("{self:?}"), "Dreaming"));
        };
        if last_dream_epoch_secs > 0 && now_secs.saturating_sub(last_dream_epoch_secs) < cooldown_s {
            return Err(EviternError::CooldownActive { remaining_s: cooldown_s.saturating_sub(now_secs.saturating_sub(last_dream_epoch_secs)) });
        }
        Ok(Self::Dreaming { active_epoch, snapshot_hash, rendered_view, last_dream_epoch_secs: now_secs })
    }
    pub fn stage_next_snapshot(self, next_snapshot_hash: String, next_rendered_view: String) -> Result<Self> {
        let Self::Dreaming { active_epoch, snapshot_hash, rendered_view, last_dream_epoch_secs } = self else {
            return Err(EviternError::transition(format!("{self:?}"), "SwapReady"));
        };
        Ok(Self::SwapReady { active_epoch, snapshot_hash, rendered_view, next_snapshot_hash, next_rendered_view, last_dream_epoch_secs })
    }
    pub fn commit_epoch_swap(self, next_epoch: u64) -> Result<Self> {
        let Self::SwapReady { active_epoch, next_snapshot_hash, next_rendered_view, last_dream_epoch_secs, .. } = self else {
            return Err(EviternError::transition(format!("{self:?}"), format!("Frozen({next_epoch})")));
        };
        if next_epoch <= active_epoch {
            return Err(EviternError::transition(format!("epoch({active_epoch})"), format!("Frozen({next_epoch})")));
        }
        Ok(Self::Frozen { active_epoch: next_epoch, snapshot_hash: next_snapshot_hash, rendered_view: next_rendered_view, last_dream_epoch_secs })
    }
    pub fn advance_epoch_lockstep(self, next_epoch: u64) -> Result<Self> {
        if next_epoch <= self.active_epoch() {
            return Err(EviternError::transition(format!("epoch({})", self.active_epoch()), format!("epoch({next_epoch})")));
        }
        match self {
            Self::SwapReady { .. } => self.commit_epoch_swap(next_epoch),
            Self::Frozen { snapshot_hash, rendered_view, last_dream_epoch_secs, .. }
            | Self::Dreaming { snapshot_hash, rendered_view, last_dream_epoch_secs, .. } =>
                Ok(Self::Frozen { active_epoch: next_epoch, snapshot_hash, rendered_view, last_dream_epoch_secs }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictPolicy { Refuse, LastWriterWins }
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerFsPatch {
    pub session_id: String, pub worker_id: String, pub write_paths: Vec<String>,
    pub read_set: BTreeSet<String>, pub writes: BTreeMap<String, Vec<u8>>, pub conflict_policy: ConflictPolicy,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CasCommitReceipt { pub commit_id: String, pub tree_hash: String, pub files_committed: Vec<String> }

const SCHEMA_SQL: &str = "\
CREATE TABLE IF NOT EXISTS sessions(session_id TEXT PRIMARY KEY, request_id TEXT UNIQUE NOT NULL, phase TEXT NOT NULL, epoch_id INTEGER NOT NULL DEFAULT 1, prefix_sha256 TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS transcript(id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL, byte_len INTEGER NOT NULL, created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_tr_sid ON transcript(session_id, id);
CREATE TABLE IF NOT EXISTS tool_effects(call_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, tool_name TEXT NOT NULL, args_json TEXT NOT NULL, replay_policy TEXT NOT NULL, state TEXT NOT NULL, result_json TEXT, cas_commit_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_te_sid ON tool_effects(session_id, state);
CREATE TABLE IF NOT EXISTS working_ledger(id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL, expiry_condition TEXT, supersedes_id INTEGER, closed_reason TEXT, est_tokens INTEGER NOT NULL, created_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS memory_events(id INTEGER PRIMARY KEY AUTOINCREMENT, scope TEXT NOT NULL, action TEXT NOT NULL, content TEXT NOT NULL, target_id INTEGER, provenance TEXT NOT NULL, epoch_id INTEGER NOT NULL, created_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS cas_blobs(blake3 TEXT PRIMARY KEY, content BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS cas_files(path TEXT PRIMARY KEY, blake3 TEXT NOT NULL, commit_id TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS cas_commits(commit_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, worker_id TEXT NOT NULL, tree_hash TEXT NOT NULL, files_json TEXT NOT NULL, created_at TEXT NOT NULL);";

pub struct DurableStepLedger {
    conn: Connection,
    db_path: Option<PathBuf>,
    known_blobs: HashSet<[u8; 32]>,
    cas_head_cache: HashMap<String, [u8; 32]>,
    cached_data_version: i64,
}
impl std::fmt::Debug for DurableStepLedger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DurableStepLedger").field("db_path", &self.db_path).finish()
    }
}

impl DurableStepLedger {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(p) = path.parent() && !p.as_os_str().is_empty() { std::fs::create_dir_all(p)?; }
        let conn = Connection::open(path)?;
        let _ = set_owner_only_perms(path, false);
        Self::init(conn, Some(path.to_path_buf()))
    }
    pub fn open_in_memory() -> Result<Self> { Self::init(Connection::open_in_memory()?, None) }
    fn init(conn: Connection, db_path: Option<PathBuf>) -> Result<Self> {
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON; PRAGMA temp_store=MEMORY; PRAGMA mmap_size=268435456; PRAGMA cache_size=-16384;")?;
        conn.execute_batch(SCHEMA_SQL)?;
        let (mut known_blobs, mut cas_head_cache) = (HashSet::new(), HashMap::new());
        {
            let mut st = conn.prepare("SELECT path, blake3 FROM cas_files")?;
            for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (p, h) = row?;
                if let Some(raw) = parse_hex_32(&h) {
                    known_blobs.insert(raw);
                    cas_head_cache.insert(p, raw);
                }
            }
        }
        let cached_data_version: i64 = conn.query_row("PRAGMA data_version;", [], |r| r.get(0))?;
        Ok(Self { conn, db_path, known_blobs, cas_head_cache, cached_data_version })
    }
    pub fn verify_integrity(&self) -> Result<bool> {
        Ok(self.conn.query_row("PRAGMA integrity_check;", [], |r| r.get::<_, String>(0))?.eq_ignore_ascii_case("ok"))
    }
    pub fn admit_session(&mut self, session_id: &str, request_id: &str, prefix_sha256: &str) -> Result<(String, TaskPhase)> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ex = tx.prepare_cached("SELECT session_id, phase FROM sessions WHERE request_id = ?1")?
            .query_row(params![request_id], |r| {
                let p = TaskPhase::parse(r.get_ref(1)?.as_str()?);
                Ok((r.get::<_, String>(0)?, p))
            }).optional()?;
        if let Some((sid, pr)) = ex { tx.commit()?; return Ok((sid, pr?)); }
        let existing_req: Option<String> = tx.prepare_cached("SELECT request_id FROM sessions WHERE session_id = ?1")?
            .query_row(params![session_id], |r| r.get(0)).optional()?;
        if let Some(prev_req) = existing_req {
            return Err(EviternError::transition(
                format!("session({session_id}, request_id={prev_req})"),
                format!("session({session_id}, request_id={request_id})"),
            ));
        }
        let nb = now_rfc3339_buf();
        let now = std::str::from_utf8(&nb).unwrap_or("");
        tx.prepare_cached("INSERT INTO sessions(session_id, request_id, phase, epoch_id, prefix_sha256, created_at, updated_at) VALUES(?1,?2,?3,1,?4,?5,?5)")?
            .execute(params![session_id, request_id, TaskPhase::Running.as_str(), prefix_sha256, now])?;
        tx.commit()?;
        Ok((session_id.to_owned(), TaskPhase::Running))
    }
    pub fn session_prefix_sha256(&self, session_id: &str) -> Result<String> {
        Ok(self.conn.prepare_cached("SELECT prefix_sha256 FROM sessions WHERE session_id = ?1")?.query_row(params![session_id], |r| r.get(0))?)
    }
    pub fn append_transcript(&mut self, session_id: &str, kind: TranscriptKind, body: &str) -> Result<TranscriptEntry> {
        let nb = now_rfc3339_buf();
        let (now, blen) = (std::str::from_utf8(&nb).unwrap_or(""), body.len());
        self.conn.prepare_cached("INSERT INTO transcript(session_id, kind, body, byte_len, created_at) VALUES(?1,?2,?3,?4,?5)")?
            .execute(params![session_id, kind.as_str(), body, blen as i64, now])?;
        Ok(TranscriptEntry { id: self.conn.last_insert_rowid(), session_id: session_id.into(), kind, body: body.into(), byte_len: blen, created_at: now.into() })
    }
    pub fn begin_tool_effect(&mut self, session_id: &str, call_id: &str, tool_name: &str, args_json: &str, replay_policy: ReplayPolicy) -> Result<ToolEffect> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(ex) = load_effect_tx(&tx, call_id)? {
            tx.commit()?;
            return match ex.state {
                ToolEffectState::Uncertain => Err(EviternError::UncertainEffectNoReplay { call_id: ex.call_id, tool_name: ex.tool_name }),
                ToolEffectState::Running if ex.replay_policy == ReplayPolicy::Unsafe => Err(EviternError::EffectAlreadyInFlight { call_id: ex.call_id }),
                _ => Ok(ex),
            };
        }
        let nb = now_rfc3339_buf();
        let now = std::str::from_utf8(&nb).unwrap_or("");
        tx.prepare_cached("INSERT INTO tool_effects(call_id, session_id, tool_name, args_json, replay_policy, state, result_json, cas_commit_id, created_at, updated_at) VALUES(?1,?2,?3,?4,?5,?6,NULL,NULL,?7,?7)")?
            .execute(params![call_id, session_id, tool_name, args_json, replay_policy.as_str(), ToolEffectState::Running.as_str(), now])?;
        tx.commit()?;
        Ok(ToolEffect {
            call_id: call_id.into(), session_id: session_id.into(), tool_name: tool_name.into(),
            args_json: args_json.into(), replay_policy, state: ToolEffectState::Running, result_json: None, cas_commit_id: None,
        })
    }
    pub fn settle_tool_effect(&mut self, call_id: &str, new_state: ToolEffectState, result_json: Option<&str>, cas_commit_id: Option<&str>, transcript_append: Option<(&str, TranscriptKind, &str)>) -> Result<ToolEffect> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let nb = now_rfc3339_buf();
        let now = std::str::from_utf8(&nb).unwrap_or("");
        let updated = tx.prepare_cached("UPDATE tool_effects SET state=?1, result_json=?2, cas_commit_id=?3, updated_at=?4 WHERE call_id=?5 AND state='running' RETURNING call_id, session_id, tool_name, args_json, replay_policy, state, result_json, cas_commit_id")?
            .query_row(params![new_state.as_str(), result_json, cas_commit_id, now, call_id], row_to_effect).optional()?.transpose()?;
        let Some(eff) = updated else {
            let cur: Option<String> = tx.prepare_cached("SELECT state FROM tool_effects WHERE call_id=?1")?.query_row(params![call_id], |r| r.get(0)).optional()?;
            return Err(EviternError::transition(cur.as_deref().unwrap_or("Missing"), new_state.as_str()));
        };
        if let Some((sid, kind, body)) = transcript_append {
            tx.prepare_cached("INSERT INTO transcript(session_id, kind, body, byte_len, created_at) VALUES(?1,?2,?3,?4,?5)")?
                .execute(params![sid, kind.as_str(), body, body.len() as i64, now])?;
        }
        tx.commit()?;
        Ok(eff)
    }
    pub fn recover_interrupted_effects(&mut self, session_id: &str, classify: impl Fn(&str) -> ReplayPolicy) -> Result<(Vec<ToolEffect>, Vec<ToolEffect>)> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let running: Vec<ToolEffect> = tx.prepare_cached("SELECT call_id, session_id, tool_name, args_json, replay_policy, state, result_json, cas_commit_id FROM tool_effects WHERE session_id=?1 AND state='running' ORDER BY rowid ASC")?
            .query_map(params![session_id], row_to_effect)?.collect::<std::result::Result<Vec<_>, _>>()?.into_iter().collect::<Result<Vec<_>>>()?;
        let (nb, mut rep, mut unc) = (now_rfc3339_buf(), Vec::new(), Vec::new());
        let now = std::str::from_utf8(&nb).unwrap_or("");
        for mut e in running {
            if e.replay_policy != ReplayPolicy::Unsafe && classify(&e.tool_name) == ReplayPolicy::Safe { rep.push(e); } else {
                let res = serde_json::json!({"status": "uncertain", "reason": "interrupted non-idempotent effect; never replayed"}).to_string();
                tx.prepare_cached("UPDATE tool_effects SET state='uncertain', result_json=?1, updated_at=?2 WHERE call_id=?3")?.execute(params![res, now, e.call_id])?;
                e.state = ToolEffectState::Uncertain;
                e.result_json = Some(res);
                unc.push(e);
            }
        }
        tx.commit()?;
        Ok((rep, unc))
    }
    pub fn append_working_ledger(&mut self, session_id: &str, kind: WorkingLedgerKind, body: &str, expiry_condition: Option<&str>, supersedes_id: Option<i64>, closed_reason: Option<&str>) -> Result<WorkingLedgerEntry> {
        let est = body.len().div_ceil(4).max(1);
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(sup) = supersedes_id {
            if tx.prepare_cached("SELECT id FROM working_ledger WHERE id=?1 AND session_id=?2 AND closed_reason IS NULL")?.query_row(params![sup, session_id], |r| r.get::<_, i64>(0)).optional()?.is_none() {
                return Err(EviternError::transition(format!("missing/closed working_ledger #{sup}"), "supersede"));
            }
            tx.prepare_cached("UPDATE working_ledger SET closed_reason=?1 WHERE id=?2")?.execute(params![closed_reason.unwrap_or("superseded"), sup])?;
        }
        let (cnt, cur_tok): (i64, i64) = tx.prepare_cached("SELECT COUNT(*), COALESCE(SUM(est_tokens),0) FROM working_ledger WHERE session_id=?1 AND closed_reason IS NULL")?.query_row(params![session_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        if closed_reason.is_none() {
            if cnt as usize >= WORKING_LEDGER_ENTRY_LIMIT { return Err(EviternError::budget("working_ledger_entries", WORKING_LEDGER_ENTRY_LIMIT, cnt as usize + 1)); }
            if cur_tok as usize + est > WORKING_LEDGER_TOKEN_CAP { return Err(EviternError::budget("working_ledger_tokens", WORKING_LEDGER_TOKEN_CAP, cur_tok as usize + est)); }
        }
        let nb = now_rfc3339_buf();
        tx.prepare_cached("INSERT INTO working_ledger(session_id, kind, body, expiry_condition, supersedes_id, closed_reason, est_tokens, created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)")?
            .execute(params![session_id, kind.as_str(), body, expiry_condition, supersedes_id, closed_reason, est as i64, std::str::from_utf8(&nb).unwrap_or("")])?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(WorkingLedgerEntry {
            id, session_id: session_id.into(), kind, body: body.into(), expiry_condition: expiry_condition.map(ToOwned::to_owned),
            supersedes_id, closed_reason: closed_reason.map(ToOwned::to_owned), est_tokens: est,
        })
    }
    pub fn open_working_ledger(&self, session_id: &str) -> Result<Vec<WorkingLedgerEntry>> {
        let mut st = self.conn.prepare_cached("SELECT id, session_id, kind, body, expiry_condition, supersedes_id, closed_reason, est_tokens FROM working_ledger WHERE session_id=?1 AND closed_reason IS NULL ORDER BY id ASC")?;
        st.query_map(params![session_id], |r| {
            let k: String = r.get(2)?;
            Ok(WorkingLedgerKind::parse(&k).map(|kind| WorkingLedgerEntry {
                id: r.get(0).unwrap_or_default(), session_id: r.get(1).unwrap_or_default(), kind,
                body: r.get(3).unwrap_or_default(), expiry_condition: r.get(4).unwrap_or_default(),
                supersedes_id: r.get(5).unwrap_or_default(), closed_reason: r.get(6).unwrap_or_default(),
                est_tokens: r.get::<_, i64>(7).unwrap_or_default() as usize,
            }))
        })?.collect::<std::result::Result<Vec<_>, _>>()?.into_iter().collect()
    }
    pub fn render_working_ledger(&self, session_id: &str) -> Result<String> {
        let mut out = String::from("<working_ledger>\n");
        for e in &self.open_working_ledger(session_id)? { out.push_str(&format!("- [#{} {}] {}\n", e.id, e.kind.as_str(), e.body)); }
        out.push_str("</working_ledger>");
        Ok(out)
    }
    pub fn record_memory(&mut self, scope: &str, action: MemoryAction, content: &str, target_id: Option<i64>, provenance: &str, epoch_id: u64) -> Result<MemoryEvent> {
        if action == MemoryAction::Tombstone {
            let tid = target_id.ok_or_else(|| EviternError::transition("missing target_id", "tombstone"))?;
            if self.conn.prepare_cached("SELECT id FROM memory_events WHERE id=?1 AND action!='tombstone'")?.query_row(params![tid], |r| r.get::<_, i64>(0)).optional()?.is_none() {
                return Err(EviternError::transition(format!("missing memory #{tid}"), "tombstone"));
            }
        }
        let nb = now_rfc3339_buf();
        self.conn.prepare_cached("INSERT INTO memory_events(scope, action, content, target_id, provenance, epoch_id, created_at) VALUES(?1,?2,?3,?4,?5,?6,?7)")?
            .execute(params![scope, action.as_str(), content, target_id, provenance, epoch_id as i64, std::str::from_utf8(&nb).unwrap_or("")])?;
        Ok(MemoryEvent { id: self.conn.last_insert_rowid(), scope: scope.into(), action, content: content.into(), target_id, provenance: provenance.into(), epoch_id })
    }
    pub fn materialize_memory_snapshot(&self) -> Result<(String, String)> {
        let mut st = self.conn.prepare_cached("SELECT id, scope, action, content, target_id FROM memory_events ORDER BY id ASC")?;
        let mut alive: BTreeMap<i64, (String, String)> = BTreeMap::new();
        for row in st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<i64>>(4)?)))? {
            let (id, sc, act, body, tid) = row?;
            if let Some(t) = tid { alive.remove(&t); }
            if MemoryAction::parse(&act)? != MemoryAction::Tombstone { alive.insert(id, (sc, body)); }
        }
        let mut view = String::from("<frozen_memory_view>\n");
        for (id, (sc, body)) in &alive { view.push_str(&format!("- [m{id} {sc}] {body}\n")); }
        view.push_str("</frozen_memory_view>");
        Ok((hex_lower(blake3::hash(view.as_bytes()).as_bytes()), view))
    }

    /// Atomic LayerFS BLAKE3 CAS commit with O(1) RAM head cache + LZ77 compression (INV-01).
    pub fn commit_layerfs_patch(&mut self, patch: &LayerFsPatch, base_hashes: &BTreeMap<String, Option<String>>) -> Result<CasCommitReceipt> {
        let mut norm_reads = BTreeSet::new();
        for r in &patch.read_set { norm_reads.insert(canonical_rel_path_cow(r)?); }
        let mut norm_bases = BTreeMap::new();
        for (k, v) in base_hashes { norm_bases.insert(canonical_rel_path_cow(k)?, v); }
        let mut norm_writes = BTreeMap::new();
        for (raw, bytes) in &patch.writes {
            let p = canonical_rel_path_cow(raw)?;
            if !is_path_allowed(&p, &patch.write_paths) { return Err(EviternError::WritePathDenied { path: raw.clone() }); }
            if norm_writes.insert(p.clone(), bytes.as_slice()).is_some() {
                return Err(EviternError::LayerFsConflict { path: p.into_owned(), detail: "duplicate canonical path in patch".into() });
            }
        }
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let dv: i64 = tx.query_row("PRAGMA data_version;", [], |r| r.get(0))?;
        if dv != self.cached_data_version {
            self.cas_head_cache.clear();
            self.known_blobs.clear();
            let mut st = tx.prepare_cached("SELECT path, blake3 FROM cas_files")?;
            for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (p, h) = row?;
                if let Some(raw) = parse_hex_32(&h) {
                    self.cas_head_cache.insert(p, raw);
                }
            }
            self.cached_data_version = dv;
        }
        let (mut committed, mut hashed) = (Vec::with_capacity(norm_writes.len()), Vec::with_capacity(norm_writes.len()));
        for (p, bytes) in &norm_writes {
            let cur = self.cas_head_cache.get(p.as_ref()).copied();
            if cur.is_some() && !norm_reads.contains(p) {
                return Err(EviternError::LayerFsConflict { path: p.as_ref().to_owned(), detail: "read-before-write required for existing file".into() });
            }
            if patch.conflict_policy == ConflictPolicy::Refuse && let Some(&exp) = norm_bases.get(p) {
                let cur_hex = cur.map(|h| hex_lower(&h));
                if exp != &cur_hex {
                    return Err(EviternError::LayerFsConflict { path: p.as_ref().to_owned(), detail: format!("base hash drift: expected {exp:?}, current {cur_hex:?}") });
                }
            }
            let raw_hash = *blake3::hash(bytes).as_bytes();
            hashed.push((p.as_ref(), *bytes, raw_hash, hex_lower_32(&raw_hash), cur != Some(raw_hash)));
        }
        let (cid_buf, nb, mut th) = (unique_id_buf(), now_rfc3339_buf(), blake3::Hasher::new());
        let (cid, now) = (std::str::from_utf8(&cid_buf).unwrap_or(""), std::str::from_utf8(&nb).unwrap_or(""));
        let mut files_json = String::with_capacity(hashed.len() * 24 + 2);
        files_json.push('[');
        {
            let mut st_blob = tx.prepare_cached("INSERT OR IGNORE INTO cas_blobs(blake3, content) VALUES(?1,?2)")?;
            let mut st_file = tx.prepare_cached("INSERT INTO cas_files(path, blake3, commit_id, updated_at) VALUES(?1,?2,?3,?4) ON CONFLICT(path) DO UPDATE SET blake3=excluded.blake3, commit_id=excluded.commit_id, updated_at=excluded.updated_at")?;
            for (idx, (p, bytes, raw_hash, hex_buf, changed)) in hashed.iter().enumerate() {
                let hex = std::str::from_utf8(hex_buf).unwrap_or("");
                if !self.known_blobs.contains(raw_hash) {
                    st_blob.execute(params![hex, compress_blob(bytes).as_ref()])?;
                }
                if *changed {
                    st_file.execute(params![*p, hex, cid, now])?;
                }
                th.update(p.as_bytes()); th.update(b":"); th.update(hex_buf); th.update(b"\n");
                if idx > 0 { files_json.push(','); }
                push_json_str(&mut files_json, p);
                committed.push((*p).to_owned());
            }
        }
        files_json.push(']');
        let tree_hash = hex_lower(th.finalize().as_bytes());
        tx.prepare_cached("INSERT INTO cas_commits(commit_id, session_id, worker_id, tree_hash, files_json, created_at) VALUES(?1,?2,?3,?4,?5,?6)")?
            .execute(params![cid, patch.session_id, patch.worker_id, tree_hash, files_json, now])?;
        tx.commit()?;
        self.cached_data_version = self.conn.query_row("PRAGMA data_version;", [], |r| r.get(0))?;
        for (p, _, raw_hash, _, changed) in &hashed {
            self.known_blobs.insert(*raw_hash);
            if *changed {
                if let Some(slot) = self.cas_head_cache.get_mut(*p) { *slot = *raw_hash; }
                else { self.cas_head_cache.insert((*p).to_owned(), *raw_hash); }
            }
        }
        Ok(CasCommitReceipt { commit_id: cid.to_owned(), tree_hash, files_committed: committed })
    }
    pub fn read_cas_file(&self, path: &str) -> Result<Option<(String, Vec<u8>)>> {
        let p = canonical_rel_path_cow(path)?;
        let Some((h, raw)) = self.conn.prepare_cached("SELECT f.blake3, b.content FROM cas_files f JOIN cas_blobs b ON f.blake3=b.blake3 WHERE f.path=?1")?
            .query_row(params![p.as_ref()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))).optional()? else { return Ok(None) };
        Ok(Some((h, decompress_blob(&raw)?)))
    }
}

fn wrap_literal_frame(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + src.len() + src.len().div_ceil(128));
    out.extend_from_slice(LZ_MAGIC);
    out.extend_from_slice(&(src.len() as u32).to_le_bytes());
    for ch in src.chunks(128) {
        out.push((ch.len() - 1) as u8);
        out.extend_from_slice(ch);
    }
    out
}

/// Pure-Rust zero-dep LZ77/RLE compressor with magic header and raw fallback.
pub fn compress_blob(src: &[u8]) -> Cow<'_, [u8]> {
    if src.len() > u32::MAX as usize { return Cow::Borrowed(src); }
    if src.len() < 64 {
        return if src.starts_with(LZ_MAGIC) {
            Cow::Owned(wrap_literal_frame(src))
        } else {
            Cow::Borrowed(src)
        };
    }
    let mut out = Vec::with_capacity(src.len() / 2 + 16);
    out.extend_from_slice(LZ_MAGIC);
    out.extend_from_slice(&(src.len() as u32).to_le_bytes());
    let (mut ht, mut i, mut lit_start, mut miss) = ([0u16; 512], 0usize, 0usize, 0usize);
    let flush = |out: &mut Vec<u8>, s: &[u8]| { for ch in s.chunks(128) { out.push((ch.len() - 1) as u8); out.extend_from_slice(ch); } };
    while i + 4 <= src.len() {
        let slot = (u32::from_le_bytes([src[i], src[i + 1], src[i + 2], src[i + 3]]).wrapping_mul(2_654_435_761) >> 23) as usize;
        let mut prev = (i & !0xffff) | (ht[slot] as usize);
        if prev >= i { prev = prev.saturating_sub(0x10000); }
        ht[slot] = i as u16;
        if i > prev && i - prev <= 65_535 && src[prev..prev + 4] == src[i..i + 4] {
            let (dist, mut mlen) = (i - prev, 4usize);
            while mlen < 131 && i + mlen < src.len() && src[prev + mlen] == src[i + mlen] { mlen += 1; }
            if lit_start < i { flush(&mut out, &src[lit_start..i]); }
            out.push(0x80 | (mlen - 4) as u8);
            out.extend_from_slice(&(dist as u16).to_le_bytes());
            i += mlen; lit_start = i; miss = 0;
        } else { miss += 1; i += 1 + (miss >> 5); }
    }
    if lit_start < src.len() { flush(&mut out, &src[lit_start..]); }
    if out.len() < src.len() {
        Cow::Owned(out)
    } else if src.starts_with(LZ_MAGIC) {
        Cow::Owned(wrap_literal_frame(src))
    } else {
        Cow::Borrowed(src)
    }
}

/// Lossless, bomb-safe decompressor for `compress_blob` output (pass-through for uncompressed blobs).
pub fn decompress_blob(raw: &[u8]) -> Result<Vec<u8>> {
    if !raw.starts_with(LZ_MAGIC) { return Ok(raw.to_vec()); }
    if raw.len() < 8 { return Err(EviternError::Runtime("truncated compressed header".into())); }
    let orig_len = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]) as usize;
    if orig_len > MAX_DECOMPRESS_BYTES { return Err(EviternError::Runtime("compressed blob exceeds 64 MiB safety cap".into())); }
    let (mut out, mut i) = (Vec::with_capacity(orig_len.min(raw.len().saturating_mul(8)).min(1024 * 1024)), 8usize);
    while i < raw.len() {
        let tag = raw[i]; i += 1;
        if tag < 0x80 {
            let n = tag as usize + 1;
            if i + n > raw.len() || out.len() + n > orig_len { return Err(EviternError::Runtime("corrupt compressed literal".into())); }
            out.extend_from_slice(&raw[i..i + n]); i += n;
        } else {
            let n = (tag & 0x7f) as usize + 4;
            if i + 2 > raw.len() || out.len() + n > orig_len { return Err(EviternError::Runtime("corrupt compressed match".into())); }
            let dist = u16::from_le_bytes([raw[i], raw[i + 1]]) as usize; i += 2;
            if dist == 0 || dist > out.len() { return Err(EviternError::Runtime("invalid compressed backreference".into())); }
            for _ in 0..n { let b = out[out.len() - dist]; out.push(b); }
        }
    }
    if out.len() != orig_len { return Err(EviternError::Runtime("compressed blob length mismatch".into())); }
    Ok(out)
}

fn parse_hex_32(s: &str) -> Option<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 { return None; }
    let nib = |c: u8| match c { b'0'..=b'9' => Some(c - b'0'), b'a'..=b'f' => Some(c - b'a' + 10), b'A'..=b'F' => Some(c - b'A' + 10), _ => None };
    let mut out = [0u8; 32];
    for i in 0..32 { out[i] = (nib(b[i * 2])? << 4) | nib(b[i * 2 + 1])?; }
    Some(out)
}
fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    if s.bytes().all(|b| b >= 0x20 && b != b'"' && b != b'\\') {
        out.push_str(s);
    } else if let Ok(esc) = serde_json::to_string(s) {
        out.pop();
        out.push_str(&esc);
        return;
    }
    out.push('"');
}
fn row_to_effect(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<ToolEffect>> {
    let rp = match ReplayPolicy::parse(r.get_ref(4)?.as_str()?) { Ok(v) => v, Err(e) => return Ok(Err(e)) };
    let st = match ToolEffectState::parse(r.get_ref(5)?.as_str()?) { Ok(v) => v, Err(e) => return Ok(Err(e)) };
    Ok(Ok(ToolEffect {
        call_id: r.get(0)?, session_id: r.get(1)?, tool_name: r.get(2)?, args_json: r.get(3)?,
        replay_policy: rp, state: st, result_json: r.get(6)?, cas_commit_id: r.get(7)?,
    }))
}
fn load_effect_tx(tx: &rusqlite::Transaction<'_>, call_id: &str) -> Result<Option<ToolEffect>> {
    tx.prepare_cached("SELECT call_id, session_id, tool_name, args_json, replay_policy, state, result_json, cas_commit_id FROM tool_effects WHERE call_id=?1")?.query_row(params![call_id], row_to_effect).optional()?.transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn durable_effect_recovery_never_replays_unsafe_tool() -> Result<()> {
        let mut l = DurableStepLedger::open_in_memory()?;
        l.admit_session("s1", "r1", "h1")?;
        l.begin_tool_effect("s1", "c-u", "charge", "{}", ReplayPolicy::Unsafe)?;
        assert!(matches!(l.begin_tool_effect("s1", "c-u", "charge", "{}", ReplayPolicy::Unsafe), Err(EviternError::EffectAlreadyInFlight { .. })));
        l.begin_tool_effect("s1", "c-s", "read", "{}", ReplayPolicy::Safe)?;
        let (rep, unc) = l.recover_interrupted_effects("s1", |n| if n == "read" { ReplayPolicy::Safe } else { ReplayPolicy::Unsafe })?;
        assert_eq!((rep.len(), unc.len()), (1, 1));
        assert!(matches!(l.begin_tool_effect("s1", "c-u", "charge", "{}", ReplayPolicy::Unsafe), Err(EviternError::UncertainEffectNoReplay { .. })));
        Ok(())
    }
    #[test]
    fn working_ledger_enforces_500_token_cap_and_append_only_supersession() -> Result<()> {
        let mut l = DurableStepLedger::open_in_memory()?;
        let e1 = l.append_working_ledger("s1", WorkingLedgerKind::Goal, "fix bug", None, None, None)?;
        let _ = l.append_working_ledger("s1", WorkingLedgerKind::Goal, "fix bug v2", None, Some(e1.id), None)?;
        assert_eq!(l.open_working_ledger("s1")?.len(), 1);
        assert!(l.append_working_ledger("s1", WorkingLedgerKind::Goal, "x", None, Some(9999), None).is_err());
        assert!(l.append_working_ledger("s1", WorkingLedgerKind::ConfirmedFact, &"x".repeat(2_400), None, None, None).is_err());
        Ok(())
    }
    #[test]
    fn memory_epoch_state_preserves_frozen_prefix_until_boundary() -> Result<()> {
        let s = MemoryEpochState::frozen(1, "h1".into(), "v1".into()).start_dream(100, 60)?.stage_next_snapshot("h2".into(), "v2".into())?;
        assert_eq!(s.active_rendered_view(), "v1");
        let s2 = s.commit_epoch_swap(2)?;
        assert_eq!(s2.active_rendered_view(), "v2");
        assert!(matches!(s2.start_dream(120, 60), Err(EviternError::CooldownActive { .. })));
        Ok(())
    }
    #[test]
    fn layerfs_enforces_allowlist_read_before_write_and_conflict_refuse() -> Result<()> {
        let mut l = DurableStepLedger::open_in_memory()?;
        let mut w = BTreeMap::new();
        w.insert("src/a.rs".into(), b"v1".repeat(200));
        let p = LayerFsPatch { session_id: "s".into(), worker_id: "w".into(), write_paths: vec!["src".into()], read_set: BTreeSet::new(), writes: w, conflict_policy: ConflictPolicy::Refuse };
        let _ = l.commit_layerfs_patch(&p, &BTreeMap::new())?;
        assert_eq!(l.read_cas_file("src/a.rs")?.map(|(_, b)| b), Some(b"v1".repeat(200)));
        assert!(l.commit_layerfs_patch(&p, &BTreeMap::new()).is_err());
        let mut alias = BTreeMap::new();
        alias.insert("src//a.rs".into(), b"v2".to_vec());
        assert!(l.commit_layerfs_patch(&LayerFsPatch { writes: alias, ..p }, &BTreeMap::new()).is_err());
        Ok(())
    }
}
