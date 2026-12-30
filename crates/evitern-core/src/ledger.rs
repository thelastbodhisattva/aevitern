use crate::error::{EviternError, Result};
use crate::scrubber::SecretScrubber;
use crate::{
    canonical_rel_path_cow, hex_lower, hex_lower_32, is_path_allowed, now_rfc3339_buf,
    set_owner_only_perms, unique_id_buf,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const WORKING_LEDGER_TOKEN_CAP: usize = 500;
pub const WORKING_LEDGER_ENTRY_LIMIT: usize = 40;
const GENESIS_AUDIT_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

macro_rules! str_enum {
    ($name:ident { $($var:ident => $str:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($var),+
        }
        impl $name {
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$var => $str),+
                }
            }
            pub fn parse(s: &str) -> Result<Self> {
                match s {
                    $($str => Ok(Self::$var),)+
                    other => Err(EviternError::Runtime(format!("unknown {}: {other}", stringify!($name)))),
                }
            }
        }
    };
}

str_enum!(TaskPhase {
    Idle => "idle",
    Running => "running",
    Interrupted => "interrupted",
    Recovering => "recovering",
    Completed => "completed",
    Cancelled => "cancelled",
});
str_enum!(ReplayPolicy { Safe => "safe", Unsafe => "unsafe" });
str_enum!(ToolEffectState {
    Running => "running",
    Succeeded => "succeeded",
    Failed => "failed",
    Uncertain => "uncertain",
});
str_enum!(TranscriptKind {
    User => "user",
    Assistant => "assistant",
    ToolCall => "tool_call",
    ToolResult => "tool_result",
    SystemNotice => "system_notice",
});
str_enum!(WorkingLedgerKind {
    Goal => "goal",
    ConfirmedFact => "confirmed_fact",
    OpenHypothesis => "open_hypothesis",
    ActiveConstraint => "active_constraint",
    NextStep => "next_step",
    Failure => "failure",
    OpenQuestion => "open_question",
});
str_enum!(MemoryAction {
    Promote => "promote",
    Consolidate => "consolidate",
    Tombstone => "tombstone",
});

const SCHEMA_SQL: &str = "\
CREATE TABLE IF NOT EXISTS sessions(session_id TEXT PRIMARY KEY, request_id TEXT UNIQUE NOT NULL, phase TEXT NOT NULL, epoch_id INTEGER NOT NULL DEFAULT 1, prefix_sha256 TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS transcript(id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL, byte_len INTEGER NOT NULL, created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_tr_sid ON transcript(session_id, id);
CREATE TABLE IF NOT EXISTS tool_effects(call_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, tool_name TEXT NOT NULL, args_json TEXT NOT NULL, replay_policy TEXT NOT NULL, state TEXT NOT NULL, result_json TEXT, cas_commit_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_te_sid ON tool_effects(session_id, state);
CREATE TABLE IF NOT EXISTS working_ledger(id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL, expiry_condition TEXT, supersedes_id INTEGER, closed_reason TEXT, est_tokens INTEGER NOT NULL, created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_wl_sid_closed ON working_ledger(session_id, closed_reason);
CREATE TABLE IF NOT EXISTS memory_events(id INTEGER PRIMARY KEY AUTOINCREMENT, scope TEXT NOT NULL, action TEXT NOT NULL, content TEXT NOT NULL, target_id INTEGER, provenance TEXT NOT NULL, epoch_id INTEGER NOT NULL, created_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS cas_blobs(blake3 TEXT PRIMARY KEY, content BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS cas_files(path TEXT PRIMARY KEY, blake3 TEXT NOT NULL, commit_id TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS cas_commits(commit_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, worker_id TEXT NOT NULL, tree_hash TEXT NOT NULL, files_json TEXT NOT NULL, created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_cas_commits_sid ON cas_commits(session_id);
CREATE TABLE IF NOT EXISTS audit_chain(seq INTEGER PRIMARY KEY AUTOINCREMENT, prev_hash TEXT NOT NULL, entry_hash TEXT NOT NULL, kind TEXT NOT NULL, ref_id TEXT NOT NULL, created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_audit_kind_ref ON audit_chain(kind, ref_id);
CREATE TABLE IF NOT EXISTS repo_coedits(file_a TEXT NOT NULL, file_b TEXT NOT NULL, count INTEGER NOT NULL DEFAULT 1, last_session TEXT NOT NULL, updated_at TEXT NOT NULL, PRIMARY KEY(file_a, file_b));
CREATE INDEX IF NOT EXISTS idx_coedits_b ON repo_coedits(file_b);
CREATE TABLE IF NOT EXISTS repo_memories(id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, scope TEXT NOT NULL, signature TEXT NOT NULL, summary TEXT NOT NULL, files_json TEXT NOT NULL, session_id TEXT NOT NULL, created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_rm_kind ON repo_memories(kind, id DESC);
CREATE TABLE IF NOT EXISTS repo_file_index(path TEXT PRIMARY KEY, mtime_ns INTEGER NOT NULL, blake3 TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS repo_symbols(id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL, name TEXT NOT NULL, kind TEXT NOT NULL, scope TEXT NOT NULL, start_line INTEGER NOT NULL, end_line INTEGER NOT NULL, sig TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_repo_symbols_path ON repo_symbols(path);
CREATE INDEX IF NOT EXISTS idx_repo_symbols_name ON repo_symbols(name);
CREATE INDEX IF NOT EXISTS idx_repo_symbols_name_nc ON repo_symbols(name COLLATE NOCASE);
CREATE TABLE IF NOT EXISTS repo_edges(caller_path TEXT NOT NULL, caller_symbol TEXT NOT NULL, caller_line INTEGER NOT NULL, callee_name TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_repo_edges_callee ON repo_edges(callee_name);
CREATE INDEX IF NOT EXISTS idx_repo_edges_caller ON repo_edges(caller_path, caller_symbol);";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolEffect {
    pub call_id: String,
    pub session_id: String,
    pub tool_name: String,
    pub args_json: String,
    pub replay_policy: ReplayPolicy,
    pub state: ToolEffectState,
    pub result_json: Option<String>,
    pub cas_commit_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptEntry {
    pub id: i64,
    pub session_id: String,
    pub kind: TranscriptKind,
    pub body: String,
    pub byte_len: usize,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkingLedgerEntry {
    pub id: i64,
    pub session_id: String,
    pub kind: WorkingLedgerKind,
    pub body: String,
    pub expiry_condition: Option<String>,
    pub supersedes_id: Option<i64>,
    pub closed_reason: Option<String>,
    pub est_tokens: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEvent {
    pub id: i64,
    pub scope: String,
    pub action: MemoryAction,
    pub content: String,
    pub target_id: Option<i64>,
    pub provenance: String,
    pub epoch_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemoryEpochState {
    Frozen {
        active_epoch: u64,
        snapshot_hash: String,
        rendered_view: String,
        last_dream_epoch_secs: u64,
    },
    Dreaming {
        active_epoch: u64,
        snapshot_hash: String,
        rendered_view: String,
        last_dream_epoch_secs: u64,
    },
    SwapReady {
        active_epoch: u64,
        snapshot_hash: String,
        rendered_view: String,
        next_snapshot_hash: String,
        next_rendered_view: String,
        last_dream_epoch_secs: u64,
    },
}

impl MemoryEpochState {
    pub fn frozen(active_epoch: u64, snapshot_hash: String, rendered_view: String) -> Self {
        Self::Frozen {
            active_epoch,
            snapshot_hash,
            rendered_view,
            last_dream_epoch_secs: 0,
        }
    }

    pub fn active_epoch(&self) -> u64 {
        match self {
            Self::Frozen { active_epoch, .. }
            | Self::Dreaming { active_epoch, .. }
            | Self::SwapReady { active_epoch, .. } => *active_epoch,
        }
    }

    pub fn active_rendered_view(&self) -> &str {
        match self {
            Self::Frozen { rendered_view, .. }
            | Self::Dreaming { rendered_view, .. }
            | Self::SwapReady { rendered_view, .. } => rendered_view,
        }
    }

    pub fn active_snapshot_hash(&self) -> &str {
        match self {
            Self::Frozen { snapshot_hash, .. }
            | Self::Dreaming { snapshot_hash, .. }
            | Self::SwapReady { snapshot_hash, .. } => snapshot_hash,
        }
    }

    pub fn start_dream(self, now_secs: u64, cooldown_s: u64) -> Result<Self> {
        let Self::Frozen {
            active_epoch,
            snapshot_hash,
            rendered_view,
            last_dream_epoch_secs,
        } = self
        else {
            return Err(EviternError::transition(format!("{self:?}"), "Dreaming"));
        };
        let elapsed = now_secs.saturating_sub(last_dream_epoch_secs);
        if last_dream_epoch_secs > 0 && elapsed < cooldown_s {
            return Err(EviternError::CooldownActive {
                remaining_s: cooldown_s.saturating_sub(elapsed),
            });
        }
        Ok(Self::Dreaming {
            active_epoch,
            snapshot_hash,
            rendered_view,
            last_dream_epoch_secs: now_secs,
        })
    }

    pub fn stage_next_snapshot(
        self,
        next_snapshot_hash: String,
        next_rendered_view: String,
    ) -> Result<Self> {
        let Self::Dreaming {
            active_epoch,
            snapshot_hash,
            rendered_view,
            last_dream_epoch_secs,
        } = self
        else {
            return Err(EviternError::transition(format!("{self:?}"), "SwapReady"));
        };
        Ok(Self::SwapReady {
            active_epoch,
            snapshot_hash,
            rendered_view,
            next_snapshot_hash,
            next_rendered_view,
            last_dream_epoch_secs,
        })
    }

    pub fn commit_epoch_swap(self, next_epoch: u64) -> Result<Self> {
        let Self::SwapReady {
            active_epoch,
            next_snapshot_hash,
            next_rendered_view,
            last_dream_epoch_secs,
            ..
        } = self
        else {
            return Err(EviternError::transition(
                format!("{self:?}"),
                format!("Frozen({next_epoch})"),
            ));
        };
        if next_epoch <= active_epoch {
            return Err(EviternError::transition(
                format!("epoch({active_epoch})"),
                format!("Frozen({next_epoch})"),
            ));
        }
        Ok(Self::Frozen {
            active_epoch: next_epoch,
            snapshot_hash: next_snapshot_hash,
            rendered_view: next_rendered_view,
            last_dream_epoch_secs,
        })
    }

    pub fn advance_epoch_lockstep(self, next_epoch: u64) -> Result<Self> {
        if next_epoch <= self.active_epoch() {
            return Err(EviternError::transition(
                format!("epoch({})", self.active_epoch()),
                format!("epoch({next_epoch})"),
            ));
        }
        match self {
            Self::SwapReady { .. } => self.commit_epoch_swap(next_epoch),
            Self::Frozen {
                snapshot_hash,
                rendered_view,
                last_dream_epoch_secs,
                ..
            }
            | Self::Dreaming {
                snapshot_hash,
                rendered_view,
                last_dream_epoch_secs,
                ..
            } => Ok(Self::Frozen {
                active_epoch: next_epoch,
                snapshot_hash,
                rendered_view,
                last_dream_epoch_secs,
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictPolicy {
    Refuse,
    LastWriterWins,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerFsPatch {
    pub session_id: String,
    pub worker_id: String,
    pub write_paths: Vec<String>,
    pub read_set: BTreeSet<String>,
    pub writes: BTreeMap<String, Vec<u8>>,
    pub deletes: BTreeSet<String>,
    pub conflict_policy: ConflictPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CasCommitReceipt {
    pub commit_id: String,
    pub tree_hash: String,
    pub files_committed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CasCommitSummary {
    pub commit_id: String,
    pub session_id: String,
    pub worker_id: String,
    pub tree_hash: String,
    pub files: BTreeMap<String, String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewindReceipt {
    pub target_commit_id: String,
    pub restored_files: Vec<String>,
    pub tree_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub phase: TaskPhase,
    pub epoch_id: u64,
    pub prefix_sha256: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditChainReport {
    pub valid: bool,
    pub entries_checked: usize,
    pub broken_at_seq: Option<i64>,
    pub tip_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewindContinuityReport {
    pub safe_to_rewind: bool,
    pub target_commit_id: String,
    pub blocking_effects: Vec<String>,
    pub reconciliation_notice: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RewindOutcome {
    Restored {
        receipt: RewindReceipt,
        continuity: RewindContinuityReport,
    },
    Blocked {
        continuity: RewindContinuityReport,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoMemoryEntry {
    pub id: i64,
    pub kind: String,
    pub scope: String,
    pub signature: String,
    pub summary: String,
    pub files: Vec<String>,
    pub session_id: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoEditPair {
    pub file_a: String,
    pub file_b: String,
    pub count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PagedResult<T> {
    pub items: Vec<T>,
    pub returned: usize,
    pub total_matches: usize,
    pub remaining: usize,
    pub offset: usize,
    pub est_tokens: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CasGcReport {
    pub blobs_deleted: usize,
    pub commits_deleted: usize,
    pub wal_checkpoint_busy: i64,
    pub wal_frames_log: i64,
    pub wal_frames_checkpointed: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexedSymbol {
    pub path: String,
    pub name: String,
    pub kind: String,
    pub scope: String,
    pub start_line: usize,
    pub end_line: usize,
    pub sig: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexedCallEdge {
    pub caller_path: String,
    pub caller_symbol: String,
    pub caller_line: usize,
    pub callee_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoGraphFileEntry {
    pub path: String,
    pub mtime_ns: i64,
    pub blake3: String,
    pub symbols: Vec<IndexedSymbol>,
    pub edges: Vec<IndexedCallEdge>,
}

pub struct DurableStepLedger {
    conn: Connection,
    db_path: Option<PathBuf>,
    known_blobs: HashSet<[u8; 32]>,
    cas_head_cache: HashMap<String, [u8; 32]>,
    cached_data_version: i64,
}

impl std::fmt::Debug for DurableStepLedger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DurableStepLedger")
            .field("db_path", &self.db_path)
            .finish()
    }
}

impl DurableStepLedger {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(p) = path.parent()
            && !p.as_os_str().is_empty()
        {
            let existed = p.exists();
            std::fs::create_dir_all(p)?;
            if !existed || p.file_name().and_then(|n| n.to_str()) == Some(".evitern") {
                let _ = set_owner_only_perms(p, true);
            }
        }
        #[cfg(unix)]
        if !path.exists() {
            use std::os::unix::fs::OpenOptionsExt as _;
            let _ = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(path);
        }
        let conn = Connection::open(path)?;
        Self::init(conn, Some(path.to_path_buf()))
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?, None)
    }

    fn init(conn: Connection, db_path: Option<PathBuf>) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA page_size=4096; PRAGMA auto_vacuum=INCREMENTAL; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON; PRAGMA temp_store=MEMORY; PRAGMA mmap_size=67108864; PRAGMA cache_size=-16000;",
        )?;
        conn.execute_batch(SCHEMA_SQL)?;
        if let Some(ref p) = db_path {
            lock_db_sidecars(p);
        }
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
        Ok(Self {
            conn,
            db_path,
            known_blobs,
            cas_head_cache,
            cached_data_version,
        })
    }

    pub fn verify_integrity(&self) -> Result<bool> {
        Ok(self
            .conn
            .query_row("PRAGMA integrity_check;", [], |r| r.get::<_, String>(0))?
            .eq_ignore_ascii_case("ok"))
    }

    pub fn checkpoint_passive(&self) -> Result<(i64, i64, i64)> {
        let report: (i64, i64, i64) =
            self.conn
                .query_row("PRAGMA wal_checkpoint(PASSIVE);", [], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?;
        if let Some(ref p) = self.db_path {
            lock_db_sidecars(p);
        }
        Ok(report)
    }

    pub fn admit_session(
        &mut self,
        session_id: &str,
        request_id: &str,
        prefix_sha256: &str,
    ) -> Result<(String, TaskPhase)> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ex = tx
            .prepare_cached("SELECT session_id, phase FROM sessions WHERE request_id = ?1")?
            .query_row(params![request_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    TaskPhase::parse(r.get_ref(1)?.as_str()?),
                ))
            })
            .optional()?;
        if let Some((sid, pr)) = ex {
            tx.commit()?;
            return Ok((sid, pr?));
        }
        if let Some(prev_req) = tx
            .prepare_cached("SELECT request_id FROM sessions WHERE session_id = ?1")?
            .query_row(params![session_id], |r| r.get::<_, String>(0))
            .optional()?
        {
            return Err(EviternError::transition(
                format!("session({session_id}, request_id={prev_req})"),
                format!("session({session_id}, request_id={request_id})"),
            ));
        }
        let nb = now_rfc3339_buf();
        let now = std::str::from_utf8(&nb).unwrap_or("");
        tx.prepare_cached(
            "INSERT INTO sessions(session_id, request_id, phase, epoch_id, prefix_sha256, created_at, updated_at) VALUES(?1,?2,?3,1,?4,?5,?5)",
        )?
        .execute(params![session_id, request_id, TaskPhase::Running.as_str(), prefix_sha256, now])?;
        tx.commit()?;
        Ok((session_id.to_owned(), TaskPhase::Running))
    }

    pub fn session_prefix_sha256(&self, session_id: &str) -> Result<String> {
        Ok(self
            .conn
            .prepare_cached("SELECT prefix_sha256 FROM sessions WHERE session_id = ?1")?
            .query_row(params![session_id], |r| r.get(0))?)
    }

    pub fn latest_session_id(&self) -> Result<Option<String>> {
        Ok(self
            .conn
            .prepare_cached("SELECT session_id FROM sessions ORDER BY rowid DESC LIMIT 1")?
            .query_row([], |r| r.get(0))
            .optional()?)
    }

    pub fn session_epoch_id(&self, session_id: &str) -> Result<Option<u64>> {
        Ok(self
            .conn
            .prepare_cached("SELECT epoch_id FROM sessions WHERE session_id = ?1")?
            .query_row(params![session_id], |r| r.get::<_, i64>(0))
            .optional()?
            .map(|e| e.max(0) as u64))
    }

    pub fn update_session_epoch(
        &mut self,
        session_id: &str,
        epoch_id: u64,
        prefix_sha256: &str,
    ) -> Result<()> {
        let nb = now_rfc3339_buf();
        let now = std::str::from_utf8(&nb).unwrap_or("");
        let changed = self
            .conn
            .prepare_cached(
                "UPDATE sessions SET epoch_id=?1, prefix_sha256=?2, updated_at=?3 WHERE session_id=?4",
            )?
            .execute(params![epoch_id as i64, prefix_sha256, now, session_id])?;
        if changed == 0 {
            return Err(EviternError::Runtime(format!(
                "unknown session: {session_id}"
            )));
        }
        Ok(())
    }

    pub fn update_session_phase(&mut self, session_id: &str, phase: TaskPhase) -> Result<()> {
        let nb = now_rfc3339_buf();
        let now = std::str::from_utf8(&nb).unwrap_or("");
        let changed = self
            .conn
            .prepare_cached("UPDATE sessions SET phase=?1, updated_at=?2 WHERE session_id=?3")?
            .execute(params![phase.as_str(), now, session_id])?;
        if changed == 0 {
            return Err(EviternError::Runtime(format!(
                "unknown session: {session_id}"
            )));
        }
        Ok(())
    }

    pub fn load_session_transcript(&self, session_id: &str) -> Result<Vec<TranscriptEntry>> {
        let mut st = self.conn.prepare_cached(
            "SELECT id, session_id, kind, body, byte_len, created_at FROM transcript WHERE session_id=?1 ORDER BY id ASC",
        )?;
        let rows = st
            .query_map(params![session_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|(id, session_id, kind, body, byte_len, created_at)| {
                Ok(TranscriptEntry {
                    id,
                    session_id,
                    kind: TranscriptKind::parse(&kind)?,
                    body,
                    byte_len: byte_len.max(0) as usize,
                    created_at,
                })
            })
            .collect()
    }

    pub fn latest_transcript_id(&self, session_id: &str) -> Result<i64> {
        let mut st = self
            .conn
            .prepare_cached("SELECT COALESCE(MAX(id), 0) FROM transcript WHERE session_id=?1")?;
        Ok(st.query_row(params![session_id], |r| r.get::<_, i64>(0))?)
    }

    pub fn recall_session_history(
        &self,
        session_id: &str,
        query: Option<&str>,
        from_id: Option<i64>,
        to_id: Option<i64>,
        limit: usize,
        max_bytes: usize,
    ) -> Result<Vec<TranscriptEntry>> {
        let lim = if limit == 0 { 12 } else { limit.clamp(1, 50) } as i64;
        let budget = if max_bytes == 0 {
            8_192
        } else {
            max_bytes.min(32_768)
        };
        let q = query.map(str::trim).filter(|s| !s.is_empty());
        let mut st = self.conn.prepare_cached(
            "SELECT id, session_id, kind, body, byte_len, created_at FROM transcript \
             WHERE session_id=?1 \
               AND (?2 IS NULL OR id >= ?2) \
               AND (?3 IS NULL OR id <= ?3) \
               AND (?4 IS NULL OR INSTR(LOWER(body), LOWER(?4)) > 0) \
             ORDER BY id ASC LIMIT ?5",
        )?;
        let rows = st
            .query_map(params![session_id, from_id, to_id, q, lim], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let (mut out, mut used) = (Vec::with_capacity(rows.len()), 0usize);
        for (id, sid, kind, mut body, byte_len, created_at) in rows {
            if used >= budget {
                break;
            }
            let rem = budget - used;
            if body.len() > rem {
                body.truncate(crate::floor_utf8(&body, rem));
            }
            used += body.len();
            out.push(TranscriptEntry {
                id,
                session_id: sid,
                kind: TranscriptKind::parse(&kind)?,
                body,
                byte_len: byte_len.max(0) as usize,
                created_at,
            });
        }
        Ok(out)
    }

    pub fn append_transcript(
        &mut self,
        session_id: &str,
        kind: TranscriptKind,
        body: &str,
    ) -> Result<TranscriptEntry> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let nb = now_rfc3339_buf();
        let (now, blen) = (std::str::from_utf8(&nb).unwrap_or(""), body.len());
        tx.prepare_cached(
            "INSERT INTO transcript(session_id, kind, body, byte_len, created_at) VALUES(?1,?2,?3,?4,?5)",
        )?
        .execute(params![session_id, kind.as_str(), body, blen as i64, now])?;
        let id = tx.last_insert_rowid();
        let mut id_buf = [0u8; 24];
        append_audit_tx(&tx, "transcript", fmt_i64_buf(id, &mut id_buf), now)?;
        tx.commit()?;
        Ok(TranscriptEntry {
            id,
            session_id: session_id.into(),
            kind,
            body: body.into(),
            byte_len: blen,
            created_at: now.into(),
        })
    }

    pub fn append_transcript_batch(
        &mut self,
        session_id: &str,
        items: &[(TranscriptKind, &str)],
    ) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let nb = now_rfc3339_buf();
        let now = std::str::from_utf8(&nb).unwrap_or("");
        let mut id_buf = [0u8; 24];
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO transcript(session_id, kind, body, byte_len, created_at) VALUES(?1,?2,?3,?4,?5)",
            )?;
            for &(kind, body) in items {
                st.execute(params![
                    session_id,
                    kind.as_str(),
                    body,
                    body.len() as i64,
                    now
                ])?;
                append_audit_tx(
                    &tx,
                    "transcript",
                    fmt_i64_buf(tx.last_insert_rowid(), &mut id_buf),
                    now,
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn begin_tool_effect(
        &mut self,
        session_id: &str,
        call_id: &str,
        tool_name: &str,
        args_json: &str,
        replay_policy: ReplayPolicy,
    ) -> Result<ToolEffect> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(ex) = load_effect_tx(&tx, call_id)? {
            tx.commit()?;
            return match ex.state {
                ToolEffectState::Uncertain => Err(EviternError::UncertainEffectNoReplay {
                    call_id: ex.call_id,
                    tool_name: ex.tool_name,
                }),
                ToolEffectState::Running => Err(EviternError::EffectAlreadyInFlight {
                    call_id: ex.call_id,
                }),
                _ => Ok(ex),
            };
        }
        let nb = now_rfc3339_buf();
        tx.prepare_cached(
            "INSERT INTO tool_effects(call_id, session_id, tool_name, args_json, replay_policy, state, result_json, cas_commit_id, created_at, updated_at) VALUES(?1,?2,?3,?4,?5,?6,NULL,NULL,?7,?7)",
        )?
        .execute(params![
            call_id,
            session_id,
            tool_name,
            args_json,
            replay_policy.as_str(),
            ToolEffectState::Running.as_str(),
            std::str::from_utf8(&nb).unwrap_or("")
        ])?;
        tx.commit()?;
        Ok(ToolEffect {
            call_id: call_id.into(),
            session_id: session_id.into(),
            tool_name: tool_name.into(),
            args_json: args_json.into(),
            replay_policy,
            state: ToolEffectState::Running,
            result_json: None,
            cas_commit_id: None,
        })
    }

    pub fn settle_tool_effect(
        &mut self,
        call_id: &str,
        new_state: ToolEffectState,
        result_json: Option<&str>,
        cas_commit_id: Option<&str>,
        transcript_append: Option<(&str, TranscriptKind, &str)>,
    ) -> Result<ToolEffect> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let nb = now_rfc3339_buf();
        let now = std::str::from_utf8(&nb).unwrap_or("");
        let updated = tx
            .prepare_cached(
                "UPDATE tool_effects SET state=?1, result_json=?2, cas_commit_id=?3, updated_at=?4 WHERE call_id=?5 AND state='running' RETURNING call_id, session_id, tool_name, args_json, replay_policy, state, result_json, cas_commit_id",
            )?
            .query_row(params![new_state.as_str(), result_json, cas_commit_id, now, call_id], row_to_effect)
            .optional()?
            .transpose()?;
        let Some(eff) = updated else {
            let cur: Option<String> = tx
                .prepare_cached("SELECT state FROM tool_effects WHERE call_id=?1")?
                .query_row(params![call_id], |r| r.get(0))
                .optional()?;
            return Err(EviternError::transition(
                cur.as_deref().unwrap_or("Missing"),
                new_state.as_str(),
            ));
        };
        if let Some((sid, kind, body)) = transcript_append {
            tx.prepare_cached(
                "INSERT INTO transcript(session_id, kind, body, byte_len, created_at) VALUES(?1,?2,?3,?4,?5)",
            )?
            .execute(params![sid, kind.as_str(), body, body.len() as i64, now])?;
        }
        append_audit_tx(&tx, "tool_effect", call_id, now)?;
        tx.commit()?;
        Ok(eff)
    }

    pub fn recover_interrupted_effects(
        &mut self,
        session_id: &str,
        classify: impl Fn(&str) -> ReplayPolicy,
    ) -> Result<(Vec<ToolEffect>, Vec<ToolEffect>)> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let running: Vec<ToolEffect> = tx
            .prepare_cached(
                "SELECT call_id, session_id, tool_name, args_json, replay_policy, state, result_json, cas_commit_id FROM tool_effects WHERE session_id=?1 AND state='running' ORDER BY rowid ASC",
            )?
            .query_map(params![session_id], row_to_effect)?
            .collect::<std::result::Result<Vec<_>, _>>()?
            .into_iter()
            .collect::<Result<Vec<_>>>()?;
        let (nb, mut rep, mut unc) = (now_rfc3339_buf(), Vec::new(), Vec::new());
        let now = std::str::from_utf8(&nb).unwrap_or("");
        for mut e in running {
            if e.replay_policy != ReplayPolicy::Unsafe
                && classify(&e.tool_name) == ReplayPolicy::Safe
            {
                rep.push(e);
            } else {
                let res =
                    r#"{"status":"uncertain","reason":"interrupted non-idempotent effect; never replayed"}"#
                        .to_owned();
                tx.prepare_cached(
                    "UPDATE tool_effects SET state='uncertain', result_json=?1, updated_at=?2 WHERE call_id=?3",
                )?
                .execute(params![res, now, e.call_id])?;
                append_audit_tx(&tx, "tool_effect", &e.call_id, now)?;
                e.state = ToolEffectState::Uncertain;
                e.result_json = Some(res);
                unc.push(e);
            }
        }
        tx.commit()?;
        Ok((rep, unc))
    }

    pub fn append_working_ledger(
        &mut self,
        session_id: &str,
        kind: WorkingLedgerKind,
        body: &str,
        expiry_condition: Option<&str>,
        supersedes_id: Option<i64>,
        closed_reason: Option<&str>,
    ) -> Result<WorkingLedgerEntry> {
        let est = body.len().div_ceil(4).max(1);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(sup) = supersedes_id {
            if tx
                .prepare_cached(
                    "SELECT id FROM working_ledger WHERE id=?1 AND session_id=?2 AND closed_reason IS NULL",
                )?
                .query_row(params![sup, session_id], |r| r.get::<_, i64>(0))
                .optional()?
                .is_none()
            {
                return Err(EviternError::transition(
                    format!("missing/closed working_ledger #{sup}"),
                    "supersede",
                ));
            }
            tx.prepare_cached("UPDATE working_ledger SET closed_reason=?1 WHERE id=?2")?
                .execute(params![closed_reason.unwrap_or("superseded"), sup])?;
        }
        let (cnt, cur_tok): (i64, i64) = tx
            .prepare_cached(
                "SELECT COUNT(*), COALESCE(SUM(est_tokens),0) FROM working_ledger WHERE session_id=?1 AND closed_reason IS NULL",
            )?
            .query_row(params![session_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        if closed_reason.is_none() {
            if cnt as usize >= WORKING_LEDGER_ENTRY_LIMIT {
                return Err(EviternError::budget(
                    "working_ledger_entries",
                    WORKING_LEDGER_ENTRY_LIMIT,
                    cnt as usize + 1,
                ));
            }
            if cur_tok as usize + est > WORKING_LEDGER_TOKEN_CAP {
                return Err(EviternError::budget(
                    "working_ledger_tokens",
                    WORKING_LEDGER_TOKEN_CAP,
                    cur_tok as usize + est,
                ));
            }
        }
        let nb = now_rfc3339_buf();
        tx.prepare_cached(
            "INSERT INTO working_ledger(session_id, kind, body, expiry_condition, supersedes_id, closed_reason, est_tokens, created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        )?
        .execute(params![
            session_id,
            kind.as_str(),
            body,
            expiry_condition,
            supersedes_id,
            closed_reason,
            est as i64,
            std::str::from_utf8(&nb).unwrap_or("")
        ])?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(WorkingLedgerEntry {
            id,
            session_id: session_id.into(),
            kind,
            body: body.into(),
            expiry_condition: expiry_condition.map(ToOwned::to_owned),
            supersedes_id,
            closed_reason: closed_reason.map(ToOwned::to_owned),
            est_tokens: est,
        })
    }

    pub fn open_working_ledger(&self, session_id: &str) -> Result<Vec<WorkingLedgerEntry>> {
        let mut st = self.conn.prepare_cached(
            "SELECT id, session_id, kind, body, expiry_condition, supersedes_id, closed_reason, est_tokens FROM working_ledger WHERE session_id=?1 AND closed_reason IS NULL ORDER BY id ASC",
        )?;
        st.query_map(params![session_id], |r| {
            let k: String = r.get(2)?;
            Ok(WorkingLedgerKind::parse(&k).map(|kind| WorkingLedgerEntry {
                id: r.get(0).unwrap_or_default(),
                session_id: r.get(1).unwrap_or_default(),
                kind,
                body: r.get(3).unwrap_or_default(),
                expiry_condition: r.get(4).unwrap_or_default(),
                supersedes_id: r.get(5).unwrap_or_default(),
                closed_reason: r.get(6).unwrap_or_default(),
                est_tokens: r.get::<_, i64>(7).unwrap_or_default() as usize,
            }))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
        .into_iter()
        .collect()
    }

    pub fn render_working_ledger(&self, session_id: &str) -> Result<String> {
        let mut out = String::from("<working_ledger>\n");
        for e in &self.open_working_ledger(session_id)? {
            out.push_str(&format!("- [#{} {}] {}\n", e.id, e.kind.as_str(), e.body));
        }
        out.push_str("</working_ledger>");
        Ok(out)
    }

    pub fn record_memory(
        &mut self,
        scope: &str,
        action: MemoryAction,
        content: &str,
        target_id: Option<i64>,
        provenance: &str,
        epoch_id: u64,
    ) -> Result<MemoryEvent> {
        if action == MemoryAction::Tombstone {
            let tid = target_id
                .ok_or_else(|| EviternError::transition("missing target_id", "tombstone"))?;
            if self
                .conn
                .prepare_cached("SELECT id FROM memory_events WHERE id=?1 AND action!='tombstone'")?
                .query_row(params![tid], |r| r.get::<_, i64>(0))
                .optional()?
                .is_none()
            {
                return Err(EviternError::transition(
                    format!("missing memory #{tid}"),
                    "tombstone",
                ));
            }
        }
        let nb = now_rfc3339_buf();
        self.conn
            .prepare_cached(
                "INSERT INTO memory_events(scope, action, content, target_id, provenance, epoch_id, created_at) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            )?
            .execute(params![
                scope,
                action.as_str(),
                content,
                target_id,
                provenance,
                epoch_id as i64,
                std::str::from_utf8(&nb).unwrap_or("")
            ])?;
        Ok(MemoryEvent {
            id: self.conn.last_insert_rowid(),
            scope: scope.into(),
            action,
            content: content.into(),
            target_id,
            provenance: provenance.into(),
            epoch_id,
        })
    }

    pub fn active_memory_entries(&self) -> Result<Vec<(i64, String, String)>> {
        let mut st = self.conn.prepare_cached(
            "SELECT id, scope, action, content, target_id FROM memory_events ORDER BY id ASC",
        )?;
        let mut alive: BTreeMap<i64, (String, String)> = BTreeMap::new();
        for row in st.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<i64>>(4)?,
            ))
        })? {
            let (id, sc, act, body, tid) = row?;
            if let Some(t) = tid {
                alive.remove(&t);
            }
            if MemoryAction::parse(&act)? != MemoryAction::Tombstone {
                alive.insert(id, (sc, body));
            }
        }
        Ok(alive.into_iter().map(|(id, (s, b))| (id, s, b)).collect())
    }

    pub fn materialize_memory_snapshot(&self) -> Result<(String, String)> {
        let alive = self.active_memory_entries()?;
        let mut view = String::from("<frozen_memory_view>\n");
        for (id, sc, body) in &alive {
            view.push_str(&format!("- [m{id} {sc}] {body}\n"));
        }
        view.push_str("</frozen_memory_view>");
        Ok((blake3::hash(view.as_bytes()).to_hex().to_string(), view))
    }

    pub fn apply_dream_ops(
        &mut self,
        ops_text: &str,
        epoch_id: u64,
        sc: &SecretScrubber,
    ) -> Result<usize> {
        const MAX_DREAM_OPS: usize = 8;
        const HEDGES: &[&str] = &[
            "may have",
            "might have",
            "possibly",
            "reportedly",
            "probably",
        ];
        let mut active_ids: BTreeSet<i64> = self
            .active_memory_entries()?
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        let mut applied = 0usize;
        for raw in ops_text.lines() {
            if applied >= MAX_DREAM_OPS {
                break;
            }
            let line = raw.trim().trim_start_matches("- ").trim();
            if line.is_empty() || line.eq_ignore_ascii_case("LEAVE") {
                continue;
            }
            let mut parts = line.splitn(4, '|');
            let Some(op) = parts.next().map(str::trim) else {
                continue;
            };
            let clean_fact = |s: &str| -> Option<String> {
                let low = s.to_ascii_lowercase();
                if HEDGES.iter().any(|h| low.contains(h)) {
                    return None;
                }
                let scrubbed = sc.scrub_cow(s);
                let flat: String = scrubbed.split_whitespace().collect::<Vec<_>>().join(" ");
                if flat.is_empty() {
                    return None;
                }
                let end = crate::floor_utf8(&flat, 240);
                Some(flat[..end].to_owned())
            };
            match op.to_ascii_uppercase().as_str() {
                "NEW" => {
                    let (Some(scope), Some(fact_raw)) = (parts.next(), parts.next()) else {
                        continue;
                    };
                    let scope = scope.trim();
                    if !scope.is_empty()
                        && let Some(fact) = clean_fact(fact_raw)
                    {
                        self.record_memory(
                            scope,
                            MemoryAction::Promote,
                            &fact,
                            None,
                            "dream:system1",
                            epoch_id,
                        )?;
                        applied += 1;
                    }
                }
                "UPDATE" => {
                    let (Some(id_s), Some(scope), Some(fact_raw)) =
                        (parts.next(), parts.next(), parts.next())
                    else {
                        continue;
                    };
                    let Ok(id) = id_s.trim().trim_start_matches('m').parse::<i64>() else {
                        continue;
                    };
                    let scope = scope.trim();
                    if !scope.is_empty()
                        && active_ids.contains(&id)
                        && let Some(fact) = clean_fact(fact_raw)
                    {
                        self.record_memory(
                            scope,
                            MemoryAction::Consolidate,
                            &fact,
                            Some(id),
                            "dream:system1",
                            epoch_id,
                        )?;
                        active_ids.remove(&id);
                        applied += 1;
                    }
                }
                "FORGET" => {
                    let Some(id_s) = parts.next() else {
                        continue;
                    };
                    let Ok(id) = id_s.trim().trim_start_matches('m').parse::<i64>() else {
                        continue;
                    };
                    if active_ids.remove(&id) {
                        self.record_memory(
                            "dream",
                            MemoryAction::Tombstone,
                            "",
                            Some(id),
                            "dream:system1",
                            epoch_id,
                        )?;
                        applied += 1;
                    }
                }
                _ => {}
            }
        }
        Ok(applied)
    }

    pub fn build_dream_consolidation_prompt(
        active: &[(i64, String, String)],
        tail: &[(String, String)],
    ) -> String {
        let mut p = String::from(
            "Consolidate durable repository memories from the session tail.\n\
             Use compact state tags (<=120+50*|ops| words): KNOWN -> TOOLS -> PATTERN -> OP.\n\
             Under OP emit 0..8 lines, each strictly one of:\n\
             NEW|<scope>|<verified_fact>\n\
             UPDATE|<id>|<scope>|<updated_fact>\n\
             FORGET|<id>\n\
             LEAVE\n\
             Never speculate or hedge (no 'may have', 'possibly', 'probably').\n\nACTIVE_MEMORIES:\n",
        );
        for (id, sc, body) in active.iter().take(40) {
            p.push_str(&format!("- [m{id} {sc}] {body}\n"));
        }
        p.push_str("\nSESSION_TAIL:\n");
        for (role, text) in tail.iter().rev().take(12).rev() {
            let end = crate::floor_utf8(text, 600);
            p.push_str(&format!("[{role}] {}\n", &text[..end]));
        }
        p
    }

    pub fn commit_layerfs_patch(
        &mut self,
        patch: &LayerFsPatch,
        base_hashes: &BTreeMap<String, Option<String>>,
    ) -> Result<CasCommitReceipt> {
        self.commit_layerfs_inner(patch, base_hashes, None)
    }

    pub fn record_baseline_commit(
        &mut self,
        session_id: &str,
        worker_id: &str,
        files: &BTreeMap<String, Option<Vec<u8>>>,
    ) -> Result<Option<CasCommitReceipt>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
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
        let mut new_entries: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
        for (raw_path, opt_bytes) in files {
            let norm = canonical_rel_path_cow(raw_path)?.into_owned();
            let already_tracked = self
                .cas_head_cache
                .keys()
                .any(|k| k.eq_ignore_ascii_case(&norm));
            if !already_tracked {
                new_entries.insert(norm, opt_bytes.clone());
            }
        }
        if new_entries.is_empty() {
            tx.commit()?;
            return Ok(None);
        }
        let (cid_buf, nb, mut th) = (unique_id_buf(), now_rfc3339_buf(), blake3::Hasher::new());
        let (cid, now) = (
            std::str::from_utf8(&cid_buf).unwrap_or(""),
            std::str::from_utf8(&nb).unwrap_or(""),
        );
        let mut merged: BTreeMap<String, String> = self
            .cas_head_cache
            .iter()
            .map(|(k, v)| {
                let hex_buf = hex_lower_32(v);
                (
                    k.clone(),
                    std::str::from_utf8(&hex_buf).unwrap_or("").to_owned(),
                )
            })
            .collect();
        let mut st_blob =
            tx.prepare_cached("INSERT OR IGNORE INTO cas_blobs(blake3, content) VALUES(?1,?2)")?;
        let mut committed = Vec::with_capacity(new_entries.len());
        for (norm, opt_bytes) in &new_entries {
            if let Some(bytes) = opt_bytes {
                let raw_hash = *blake3::hash(bytes).as_bytes();
                let hex_buf = hex_lower_32(&raw_hash);
                let hex = std::str::from_utf8(&hex_buf).unwrap_or("").to_owned();
                st_blob.execute(params![&hex, bytes.as_slice()])?;
                merged.insert(norm.clone(), hex);
            } else {
                merged.insert(norm.clone(), String::new());
            }
            committed.push(norm.clone());
        }
        drop(st_blob);
        let mut files_json = String::with_capacity(merged.len() * 96 + 2);
        files_json.push('{');
        for (idx, (p, hex)) in merged.iter().enumerate() {
            th.update(p.as_bytes());
            th.update(b":");
            th.update(hex.as_bytes());
            th.update(b"\n");
            if idx > 0 {
                files_json.push(',');
            }
            push_json_str(&mut files_json, p);
            files_json.push(':');
            push_json_str(&mut files_json, hex);
        }
        files_json.push('}');
        let tree_hash = th.finalize().to_hex().to_string();
        tx.prepare_cached(
            "INSERT INTO cas_commits(commit_id, session_id, worker_id, tree_hash, files_json, created_at) VALUES(?1,?2,?3,?4,?5,?6)",
        )?
        .execute(params![cid, session_id, worker_id, tree_hash, files_json, now])?;
        append_audit_tx(&tx, "cas_commit", cid, now)?;
        tx.commit()?;
        Ok(Some(CasCommitReceipt {
            commit_id: cid.to_owned(),
            tree_hash,
            files_committed: committed,
        }))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "atomic CAS commit with deletes + tool_effect settlement"
    )]
    pub fn commit_layerfs_with_deletes_and_settle(
        &mut self,
        session_id: &str,
        worker_id: &str,
        files: &BTreeMap<String, Vec<u8>>,
        deletes: &BTreeSet<String>,
        policy: ConflictPolicy,
        call_id: &str,
        result_json: &str,
    ) -> Result<String> {
        let mut read_set: BTreeSet<String> = files.keys().cloned().collect();
        read_set.extend(deletes.iter().cloned());
        let patch = LayerFsPatch {
            session_id: session_id.into(),
            worker_id: worker_id.into(),
            write_paths: vec!["*".into()],
            read_set,
            writes: files.clone(),
            deletes: deletes.clone(),
            conflict_policy: policy,
        };
        Ok(self
            .commit_layerfs_inner(&patch, &BTreeMap::new(), Some((call_id, result_json)))?
            .commit_id)
    }

    pub fn commit_layerfs_and_settle_effect(
        &mut self,
        session_id: &str,
        worker_id: &str,
        files: &BTreeMap<String, Vec<u8>>,
        policy: ConflictPolicy,
        call_id: &str,
        result_json: &str,
    ) -> Result<String> {
        self.commit_layerfs_with_deletes_and_settle(
            session_id,
            worker_id,
            files,
            &BTreeSet::new(),
            policy,
            call_id,
            result_json,
        )
    }

    fn commit_layerfs_inner(
        &mut self,
        patch: &LayerFsPatch,
        base_hashes: &BTreeMap<String, Option<String>>,
        settle: Option<(&str, &str)>,
    ) -> Result<CasCommitReceipt> {
        let (mut norm_reads, mut norm_bases, mut norm_writes, mut norm_deletes, mut seen_lower) = (
            BTreeSet::new(),
            BTreeMap::new(),
            BTreeMap::new(),
            Vec::new(),
            HashSet::new(),
        );
        for r in &patch.read_set {
            norm_reads.insert(canonical_rel_path_cow(r)?.to_ascii_lowercase());
        }
        for (k, v) in base_hashes {
            norm_bases.insert(canonical_rel_path_cow(k)?.to_ascii_lowercase(), v);
        }
        for (raw, bytes) in &patch.writes {
            let p = canonical_rel_path_cow(raw)?;
            if !is_path_allowed(&p, &patch.write_paths) {
                return Err(EviternError::WritePathDenied { path: raw.clone() });
            }
            if !seen_lower.insert(p.to_ascii_lowercase())
                || norm_writes.insert(p.clone(), bytes.as_slice()).is_some()
            {
                return Err(EviternError::LayerFsConflict {
                    path: p.into_owned(),
                    detail: "duplicate canonical path in patch".into(),
                });
            }
        }
        for raw in &patch.deletes {
            let p = canonical_rel_path_cow(raw)?;
            if !is_path_allowed(&p, &patch.write_paths) {
                return Err(EviternError::WritePathDenied { path: raw.clone() });
            }
            if !seen_lower.insert(p.to_ascii_lowercase()) {
                return Err(EviternError::LayerFsConflict {
                    path: p.into_owned(),
                    detail: "duplicate canonical path in patch".into(),
                });
            }
            norm_deletes.push(p);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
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
        let (mut committed, mut hashed) = (
            Vec::with_capacity(norm_writes.len()),
            Vec::with_capacity(norm_writes.len()),
        );
        for (p, bytes) in &norm_writes {
            let p_low = p.to_ascii_lowercase();
            let (canon_path, cur) = if let Some(&h) = self.cas_head_cache.get(p.as_ref()) {
                (p.as_ref().to_owned(), Some(h))
            } else if let Some((k, &h)) = self
                .cas_head_cache
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(p.as_ref()))
            {
                (k.clone(), Some(h))
            } else {
                (p.as_ref().to_owned(), None)
            };
            if cur.is_some() && !norm_reads.contains(&p_low) {
                return Err(EviternError::LayerFsConflict {
                    path: canon_path,
                    detail: "read-before-write required for existing file".into(),
                });
            }
            if patch.conflict_policy == ConflictPolicy::Refuse
                && let Some(&exp) = norm_bases.get(&p_low)
            {
                let cur_hex = cur.map(|h| hex_lower(&h));
                if exp != &cur_hex {
                    return Err(EviternError::LayerFsConflict {
                        path: canon_path,
                        detail: format!("base hash drift: expected {exp:?}, current {cur_hex:?}"),
                    });
                }
            }
            let raw_hash = *blake3::hash(bytes).as_bytes();
            hashed.push((
                canon_path,
                *bytes,
                raw_hash,
                hex_lower_32(&raw_hash),
                cur != Some(raw_hash),
            ));
        }
        let (cid_buf, nb, mut th) = (unique_id_buf(), now_rfc3339_buf(), blake3::Hasher::new());
        let (cid, now) = (
            std::str::from_utf8(&cid_buf).unwrap_or(""),
            std::str::from_utf8(&nb).unwrap_or(""),
        );
        let mut deleted_keys: Vec<String> = Vec::with_capacity(norm_deletes.len());
        for p in &norm_deletes {
            if let Some(k) = self
                .cas_head_cache
                .keys()
                .find(|k| k.eq_ignore_ascii_case(p.as_ref()))
                .cloned()
            {
                deleted_keys.push(k);
            } else {
                deleted_keys.push(p.as_ref().to_owned());
            }
        }
        let mut full_tree: BTreeMap<&str, [u8; 32]> = self
            .cas_head_cache
            .iter()
            .map(|(k, &v)| (k.as_str(), v))
            .collect();
        {
            let mut st_blob = tx
                .prepare_cached("INSERT OR IGNORE INTO cas_blobs(blake3, content) VALUES(?1,?2)")?;
            let mut st_file = tx.prepare_cached(
                "INSERT INTO cas_files(path, blake3, commit_id, updated_at) VALUES(?1,?2,?3,?4) ON CONFLICT(path) DO UPDATE SET blake3=excluded.blake3, commit_id=excluded.commit_id, updated_at=excluded.updated_at",
            )?;
            let mut st_del = tx.prepare_cached("DELETE FROM cas_files WHERE path=?1")?;
            for (p, bytes, raw_hash, hex_buf, changed) in &hashed {
                let hex = std::str::from_utf8(hex_buf).unwrap_or("");
                if !self.known_blobs.contains(raw_hash) {
                    st_blob.execute(params![hex, *bytes])?;
                }
                if *changed {
                    st_file.execute(params![p.as_str(), hex, cid, now])?;
                }
                full_tree.insert(p.as_str(), *raw_hash);
                committed.push(p.clone());
            }
            for k in &deleted_keys {
                st_del.execute(params![k.as_str()])?;
                full_tree.remove(k.as_str());
                committed.push(k.clone());
            }
        }
        let mut files_json = String::with_capacity(full_tree.len() * 96 + 2);
        files_json.push('{');
        for (idx, (p, raw_hash)) in full_tree.iter().enumerate() {
            let hex_buf = hex_lower_32(raw_hash);
            let hex = std::str::from_utf8(&hex_buf).unwrap_or("");
            th.update(p.as_bytes());
            th.update(b":");
            th.update(&hex_buf);
            th.update(b"\n");
            if idx > 0 {
                files_json.push(',');
            }
            push_json_str(&mut files_json, p);
            files_json.push(':');
            push_json_str(&mut files_json, hex);
        }
        files_json.push('}');
        let tree_hash = th.finalize().to_hex().to_string();
        tx.prepare_cached(
            "INSERT INTO cas_commits(commit_id, session_id, worker_id, tree_hash, files_json, created_at) VALUES(?1,?2,?3,?4,?5,?6)",
        )?
        .execute(params![cid, patch.session_id, patch.worker_id, tree_hash, files_json, now])?;
        append_audit_tx(&tx, "cas_commit", cid, now)?;
        if let Some((call_id, result_json)) = settle {
            let updated = tx
                .prepare_cached(
                    "UPDATE tool_effects SET state='succeeded', result_json=?1, cas_commit_id=?2, updated_at=?3 WHERE call_id=?4 AND state='running' RETURNING call_id",
                )?
                .query_row(params![result_json, cid, now, call_id], |r| r.get::<_, String>(0))
                .optional()?;
            if updated.is_none() {
                let cur: Option<String> = tx
                    .prepare_cached("SELECT state FROM tool_effects WHERE call_id=?1")?
                    .query_row(params![call_id], |r| r.get(0))
                    .optional()?;
                return Err(EviternError::transition(
                    cur.as_deref().unwrap_or("Missing"),
                    ToolEffectState::Succeeded.as_str(),
                ));
            }
            append_audit_tx(&tx, "tool_effect", call_id, now)?;
        }
        tx.commit()?;
        self.cached_data_version = self
            .conn
            .query_row("PRAGMA data_version;", [], |r| r.get(0))?;
        for (p, _, raw_hash, _, changed) in hashed {
            self.known_blobs.insert(raw_hash);
            if changed {
                self.cas_head_cache.insert(p, raw_hash);
            }
        }
        for k in deleted_keys {
            self.cas_head_cache.remove(&k);
        }
        Ok(CasCommitReceipt {
            commit_id: cid.to_owned(),
            tree_hash,
            files_committed: committed,
        })
    }

    pub fn read_cas_file(&self, path: &str) -> Result<Option<(String, Vec<u8>)>> {
        let p = canonical_rel_path_cow(path)?;
        let Some((h, raw)) = self
            .conn
            .prepare_cached(
                "SELECT f.blake3, b.content FROM cas_files f JOIN cas_blobs b ON f.blake3=b.blake3 WHERE f.path=?1",
            )?
            .query_row(params![p.as_ref()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)))
            .optional()?
        else {
            return Ok(None);
        };
        Ok(Some((h, raw)))
    }

    pub fn list_cas_commits(
        &self,
        session_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<CasCommitSummary>> {
        let collect = |r: &rusqlite::Row<'_>| -> rusqlite::Result<(String, String, String, String, String, String)> {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        };
        let rows: Vec<_> = if let Some(sid) = session_id {
            self.conn
                .prepare_cached(
                    "SELECT commit_id, session_id, worker_id, tree_hash, files_json, created_at FROM cas_commits WHERE session_id=?1 ORDER BY rowid DESC LIMIT ?2",
                )?
                .query_map(params![sid, limit as i64], collect)?
                .collect::<std::result::Result<Vec<_>, _>>()?
        } else {
            self.conn
                .prepare_cached(
                    "SELECT commit_id, session_id, worker_id, tree_hash, files_json, created_at FROM cas_commits ORDER BY rowid DESC LIMIT ?1",
                )?
                .query_map(params![limit as i64], collect)?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        rows.into_iter()
            .map(
                |(commit_id, session_id, worker_id, tree_hash, files_json, created_at)| {
                    Ok(CasCommitSummary {
                        commit_id,
                        session_id,
                        worker_id,
                        tree_hash,
                        files: parse_commit_files(&files_json)?,
                        created_at,
                    })
                },
            )
            .collect()
    }

    pub fn rewind_to_commit(
        &mut self,
        commit_id: &str,
        workspace_root: &Path,
    ) -> Result<RewindReceipt> {
        let canon_root = std::fs::canonicalize(workspace_root)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some((tree_hash, files_json)) = tx
            .prepare_cached("SELECT tree_hash, files_json FROM cas_commits WHERE commit_id=?1")?
            .query_row(params![commit_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?
        else {
            return Err(EviternError::Runtime(format!(
                "unknown cas commit: {commit_id}"
            )));
        };
        let (files, nb) = (parse_commit_files(&files_json)?, now_rfc3339_buf());
        let now = std::str::from_utf8(&nb).unwrap_or("");
        let mut to_write = Vec::with_capacity(files.len());
        let mut target_paths = BTreeSet::new();
        let mut tombstones = BTreeSet::new();
        {
            let mut st_blob = tx.prepare_cached("SELECT content FROM cas_blobs WHERE blake3=?1")?;
            let mut st_file = tx.prepare_cached(
                "INSERT INTO cas_files(path, blake3, commit_id, updated_at) VALUES(?1,?2,?3,?4) ON CONFLICT(path) DO UPDATE SET blake3=excluded.blake3, commit_id=excluded.commit_id, updated_at=excluded.updated_at",
            )?;
            for (raw_path, blake3_hex) in files {
                let norm = canonical_rel_path_cow(&raw_path)?.into_owned();
                if blake3_hex.is_empty() {
                    tombstones.insert(norm);
                    continue;
                }
                let raw_hash = parse_hex_32(&blake3_hex).ok_or_else(|| {
                    EviternError::Runtime(format!("invalid blake3 hash for {norm}"))
                })?;
                let data: Vec<u8> = st_blob
                    .query_row(params![blake3_hex], |r| r.get(0))
                    .optional()?
                    .ok_or_else(|| {
                        EviternError::Runtime(format!("missing cas blob {blake3_hex} for {norm}"))
                    })?;
                if blake3::hash(&data).as_bytes() != &raw_hash {
                    return Err(EviternError::Runtime(format!(
                        "cas blob digest mismatch for {norm}"
                    )));
                }
                let mut cur = workspace_root.to_path_buf();
                for comp in Path::new(&norm).components() {
                    cur.push(comp);
                    if let Ok(m) = std::fs::symlink_metadata(&cur)
                        && m.file_type().is_symlink()
                    {
                        return Err(EviternError::WritePathDenied { path: norm });
                    }
                }
                st_file.execute(params![&norm, &blake3_hex, commit_id, now])?;
                target_paths.insert(norm.clone());
                to_write.push((norm, raw_hash, data));
            }
        }
        let mut to_remove_set: BTreeSet<String> = {
            let mut st = tx.prepare_cached("SELECT path FROM cas_files")?;
            let existing: Vec<String> = st
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            existing
                .into_iter()
                .filter(|p| !target_paths.contains(p))
                .collect()
        };
        to_remove_set.extend(tombstones);
        let to_remove: Vec<String> = to_remove_set.into_iter().collect();
        for rem in &to_remove {
            tx.prepare_cached("DELETE FROM cas_files WHERE path=?1")?
                .execute(params![rem])?;
        }
        let mut restored_files = Vec::with_capacity(to_write.len());
        for (norm, _, data) in &to_write {
            let dest = workspace_root.join(norm);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
                if !std::fs::canonicalize(parent)?.starts_with(&canon_root) {
                    return Err(EviternError::WritePathDenied { path: norm.clone() });
                }
            }
            if let Ok(m) = std::fs::symlink_metadata(&dest)
                && m.file_type().is_symlink()
            {
                return Err(EviternError::WritePathDenied { path: norm.clone() });
            }
            crate::atomic_write_bytes(&dest, data, false)?;
            restored_files.push(norm.clone());
        }
        for rem in &to_remove {
            if let Ok(norm_rem) = canonical_rel_path_cow(rem) {
                let dest = workspace_root.join(norm_rem.as_ref());
                if let Ok(m) = std::fs::symlink_metadata(&dest)
                    && !m.file_type().is_symlink()
                    && m.is_file()
                    && let Some(parent) = dest.parent()
                    && let Ok(cp) = std::fs::canonicalize(parent)
                    && cp.starts_with(&canon_root)
                {
                    let _ = std::fs::remove_file(&dest);
                }
            }
        }
        append_audit_tx(&tx, "cas_rewind", commit_id, now)?;
        tx.commit()?;
        let dv: i64 = self
            .conn
            .query_row("PRAGMA data_version;", [], |r| r.get(0))?;
        if dv != self.cached_data_version {
            self.known_blobs.clear();
        }
        self.cached_data_version = dv;
        self.cas_head_cache.clear();
        for (norm, raw_hash, _) in to_write {
            self.known_blobs.insert(raw_hash);
            self.cas_head_cache.insert(norm, raw_hash);
        }
        Ok(RewindReceipt {
            target_commit_id: commit_id.to_owned(),
            restored_files,
            tree_hash,
        })
    }

    pub fn fork_session_at_cas_commit(
        &mut self,
        parent_session_id: &str,
        cas_commit_id: &str,
        new_session_id: &str,
        new_request_id: &str,
    ) -> Result<usize> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(commit_ts): Option<String> = tx
            .prepare_cached("SELECT created_at FROM cas_commits WHERE commit_id=?1")?
            .query_row(params![cas_commit_id], |r| r.get(0))
            .optional()?
        else {
            return Err(EviternError::Runtime(format!(
                "unknown cas commit: {cas_commit_id}"
            )));
        };
        let Some((epoch_id, prefix_sha)): Option<(i64, String)> = tx
            .prepare_cached("SELECT epoch_id, prefix_sha256 FROM sessions WHERE session_id=?1")?
            .query_row(params![parent_session_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
        else {
            return Err(EviternError::Runtime(format!(
                "unknown session: {parent_session_id}"
            )));
        };
        let nb = now_rfc3339_buf();
        let now = std::str::from_utf8(&nb).unwrap_or("");
        tx.prepare_cached(
            "INSERT INTO sessions(session_id, request_id, phase, epoch_id, prefix_sha256, created_at, updated_at) VALUES(?1,?2,'running',?3,?4,?5,?5)",
        )?
        .execute(params![new_session_id, new_request_id, epoch_id, prefix_sha, now])?;
        let max_id: Option<i64> = tx
            .prepare_cached(
                "SELECT MAX(id) FROM transcript WHERE session_id=?1 AND INSTR(body, ?2) > 0",
            )?
            .query_row(params![parent_session_id, cas_commit_id], |r| r.get(0))?;
        let rows: Vec<(String, String, i64, String)> = if let Some(cut_id) = max_id {
            let mut st = tx.prepare_cached(
                "SELECT kind, body, byte_len, created_at FROM transcript WHERE session_id=?1 AND id<=?2 ORDER BY id ASC",
            )?;
            let mapped = st.query_map(params![parent_session_id, cut_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?;
            mapped.collect::<std::result::Result<Vec<_>, _>>()?
        } else {
            let mut st = tx.prepare_cached(
                "SELECT kind, body, byte_len, created_at FROM transcript WHERE session_id=?1 AND created_at<=?2 ORDER BY id ASC",
            )?;
            let mapped = st.query_map(params![parent_session_id, &commit_ts], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?;
            mapped.collect::<std::result::Result<Vec<_>, _>>()?
        };
        let mut copied = 0usize;
        {
            let mut ins = tx.prepare_cached(
                "INSERT INTO transcript(session_id, kind, body, byte_len, created_at) VALUES(?1,?2,?3,?4,?5)",
            )?;
            for (kind, body, byte_len, created_at) in rows {
                ins.execute(params![new_session_id, kind, body, byte_len, created_at])?;
                copied += 1;
            }
        }
        append_audit_tx(&tx, "session_fork", new_session_id, now)?;
        tx.commit()?;
        Ok(copied)
    }

    pub fn list_sessions(&self, limit: usize) -> Result<Vec<SessionSummary>> {
        let mut st = self.conn.prepare_cached(
            "SELECT session_id, phase, epoch_id, prefix_sha256, created_at, updated_at FROM sessions ORDER BY rowid DESC LIMIT ?1",
        )?;
        let rows = st
            .query_map(params![limit as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(
                |(session_id, phase, epoch_id, prefix_sha256, created_at, updated_at)| {
                    Ok(SessionSummary {
                        session_id,
                        phase: TaskPhase::parse(&phase)?,
                        epoch_id: epoch_id.max(0) as u64,
                        prefix_sha256,
                        created_at,
                        updated_at,
                    })
                },
            )
            .collect()
    }

    pub fn verify_audit_chain(&self) -> Result<AuditChainReport> {
        let mut st = self.conn.prepare_cached(
            "SELECT seq, prev_hash, entry_hash, kind, ref_id, created_at FROM audit_chain ORDER BY seq ASC",
        )?;
        let (mut expected_prev, mut checked, mut tip) =
            (GENESIS_AUDIT_HASH.to_owned(), 0usize, None);
        for row in st.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            ))
        })? {
            let (seq, prev_hash, entry_hash, kind, ref_id, created_at) = row?;
            checked += 1;
            if prev_hash != expected_prev
                || entry_hash != compute_audit_hash(&prev_hash, &kind, &ref_id, &created_at)
            {
                return Ok(AuditChainReport {
                    valid: false,
                    entries_checked: checked,
                    broken_at_seq: Some(seq),
                    tip_hash: tip,
                });
            }
            expected_prev = entry_hash.clone();
            tip = Some(entry_hash);
        }
        Ok(AuditChainReport {
            valid: true,
            entries_checked: checked,
            broken_at_seq: None,
            tip_hash: tip,
        })
    }

    pub fn export_flight_bundle(
        &self,
        session_id: &str,
        scrubber: &SecretScrubber,
    ) -> Result<Vec<u8>> {
        let transcript: Vec<serde_json::Value> = self
            .conn
            .prepare_cached(
                "SELECT id, kind, body, created_at FROM transcript WHERE session_id=?1 ORDER BY id ASC",
            )?
            .query_map(params![session_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?
            .into_iter()
            .map(|(id, kind, body, created_at)| {
                serde_json::json!({ "id": id, "kind": kind, "body": scrubber.scrub(&body), "created_at": created_at })
            })
            .collect();
        let tool_effects: Vec<serde_json::Value> = self
            .conn
            .prepare_cached(
                "SELECT call_id, tool_name, args_json, state, result_json, cas_commit_id FROM tool_effects WHERE session_id=?1 ORDER BY rowid ASC",
            )?
            .query_map(params![session_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?
            .into_iter()
            .map(|(cid, name, args, state, res, commit)| {
                serde_json::json!({
                    "call_id": cid,
                    "tool_name": name,
                    "args_json": scrubber.scrub(&args),
                    "state": state,
                    "result_json": res.map(|s| scrubber.scrub(&s)),
                    "cas_commit_id": commit
                })
            })
            .collect();
        let payload = serde_json::json!({
            "session_id": session_id,
            "transcript": transcript,
            "tool_effects": tool_effects,
            "cas_commits": self.list_cas_commits(Some(session_id), 256)?,
            "audit_report": self.verify_audit_chain()?
        });
        let digest = blake3::hash(&serde_json::to_vec(&payload)?)
            .to_hex()
            .to_string();
        Ok(serde_json::to_vec(&serde_json::json!({
            "manifest_blake3": digest,
            "payload": payload
        }))?)
    }

    pub fn check_rewind_continuity(
        &self,
        session_id: &str,
        target_commit_id: &str,
    ) -> Result<RewindContinuityReport> {
        let cseq: Option<i64> = self
            .conn
            .prepare_cached(
                "SELECT seq FROM audit_chain WHERE kind='cas_commit' AND ref_id=?1 ORDER BY seq DESC LIMIT 1",
            )?
            .query_row(params![target_commit_id], |r| r.get(0))
            .optional()?;
        let te_sql = if cseq.is_some() {
            "SELECT call_id, tool_name, state FROM tool_effects WHERE (?3='' OR session_id=?3) AND replay_policy='unsafe' AND state IN ('running','succeeded','uncertain') AND NOT (tool_name IN ('write_file','edit_block') AND cas_commit_id IS NOT NULL) AND (cas_commit_id IS NULL OR cas_commit_id!=?1) AND (state IN ('running','uncertain') OR call_id IN (SELECT ref_id FROM audit_chain WHERE kind='tool_effect' AND seq>?2)) ORDER BY rowid ASC"
        } else {
            "SELECT call_id, tool_name, state FROM tool_effects WHERE (?3='' OR session_id=?3) AND replay_policy='unsafe' AND state IN ('running','succeeded','uncertain') AND NOT (tool_name IN ('write_file','edit_block') AND cas_commit_id IS NOT NULL) AND (cas_commit_id IS NULL OR cas_commit_id!=?1) AND (?2 IS NULL OR 1=1) ORDER BY rowid ASC"
        };
        let mut blocking = Vec::new();
        for row in self.conn.prepare_cached(te_sql)?.query_map(
            params![target_commit_id, cseq, session_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )? {
            let (cid, tn, st) = row?;
            blocking.push(format!("tool_effect:{cid}:{tn}:{st}"));
        }
        let safe = blocking.is_empty();
        let notice = (!safe).then(|| {
            format!(
                "[rewind-continuity] {} non-idempotent/unsafe effect(s) after commit {target_commit_id}: {}",
                blocking.len(),
                blocking.join("; ")
            )
        });
        Ok(RewindContinuityReport {
            safe_to_rewind: safe,
            target_commit_id: target_commit_id.into(),
            blocking_effects: blocking,
            reconciliation_notice: notice,
        })
    }

    pub fn rewind_to_commit_guarded(
        &mut self,
        session_id: &str,
        target_commit_id: &str,
        workspace_root: &Path,
        force_with_notice: bool,
    ) -> Result<RewindOutcome> {
        let continuity = self.check_rewind_continuity(session_id, target_commit_id)?;
        if !continuity.safe_to_rewind && !force_with_notice {
            return Ok(RewindOutcome::Blocked { continuity });
        }
        let receipt = self.rewind_to_commit(target_commit_id, workspace_root)?;
        Ok(RewindOutcome::Restored {
            receipt,
            continuity,
        })
    }

    pub fn record_coedited_files(&mut self, session_id: &str, files: &[String]) -> Result<usize> {
        let mut set = BTreeSet::new();
        for f in files {
            set.insert(canonical_rel_path_cow(f)?.into_owned());
        }
        let norm: Vec<String> = set.into_iter().take(16).collect();
        if norm.len() < 2 {
            return Ok(0);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let nb = now_rfc3339_buf();
        let now = std::str::from_utf8(&nb).unwrap_or("");
        let mut pairs = 0usize;
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO repo_coedits(file_a, file_b, count, last_session, updated_at) VALUES(?1,?2,1,?3,?4) ON CONFLICT(file_a, file_b) DO UPDATE SET count=count+1, last_session=excluded.last_session, updated_at=excluded.updated_at",
            )?;
            for i in 0..norm.len() {
                for j in (i + 1)..norm.len() {
                    st.execute(params![&norm[i], &norm[j], session_id, now])?;
                    pairs += 1;
                }
            }
        }
        tx.commit()?;
        Ok(pairs)
    }

    pub fn query_coedited_files(&self, file_path: &str, limit: usize) -> Result<Vec<CoEditPair>> {
        let p = canonical_rel_path_cow(file_path)?;
        let mut st = self.conn.prepare_cached(
            "SELECT file_a, file_b, count FROM repo_coedits WHERE file_a=?1 OR file_b=?1 ORDER BY count DESC, file_a ASC, file_b ASC LIMIT ?2",
        )?;
        Ok(st
            .query_map(params![p.as_ref(), limit as i64], |r| {
                Ok(CoEditPair {
                    file_a: r.get(0)?,
                    file_b: r.get(1)?,
                    count: r.get(2)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn record_repo_memory(
        &mut self,
        kind: &str,
        scope: &str,
        signature: &str,
        summary: &str,
        files: &[String],
        session_id: &str,
    ) -> Result<RepoMemoryEntry> {
        let mut norm = Vec::with_capacity(files.len());
        for f in files {
            norm.push(canonical_rel_path_cow(f)?.into_owned());
        }
        let files_json = serde_json::to_string(&norm)?;
        let nb = now_rfc3339_buf();
        let now = std::str::from_utf8(&nb).unwrap_or("");
        self.conn
            .prepare_cached(
                "INSERT INTO repo_memories(kind, scope, signature, summary, files_json, session_id, created_at) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            )?
            .execute(params![kind, scope, signature, summary, files_json, session_id, now])?;
        Ok(RepoMemoryEntry {
            id: self.conn.last_insert_rowid(),
            kind: kind.into(),
            scope: scope.into(),
            signature: signature.into(),
            summary: summary.into(),
            files: norm,
            session_id: session_id.into(),
            created_at: now.into(),
        })
    }

    pub fn query_repo_memory_paged(
        &self,
        query: &str,
        kind: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> Result<PagedResult<RepoMemoryEntry>> {
        let rows = self.load_repo_memories(kind)?;
        Ok(bm25_rank_and_page(rows, query, offset, limit))
    }

    fn load_repo_memories(&self, kind: Option<&str>) -> Result<Vec<RepoMemoryEntry>> {
        let collect = |r: &rusqlite::Row<'_>| -> rusqlite::Result<RepoMemoryEntry> {
            let fj: String = r.get(5)?;
            Ok(RepoMemoryEntry {
                id: r.get(0)?,
                kind: r.get(1)?,
                scope: r.get(2)?,
                signature: r.get(3)?,
                summary: r.get(4)?,
                files: serde_json::from_str(&fj).unwrap_or_default(),
                session_id: r.get(6)?,
                created_at: r.get(7)?,
            })
        };
        if let Some(k) = kind {
            Ok(self
                .conn
                .prepare_cached(
                    "SELECT id, kind, scope, signature, summary, files_json, session_id, created_at FROM repo_memories WHERE kind=?1 ORDER BY id DESC",
                )?
                .query_map(params![k], collect)?
                .collect::<std::result::Result<Vec<_>, _>>()?)
        } else {
            Ok(self
                .conn
                .prepare_cached(
                    "SELECT id, kind, scope, signature, summary, files_json, session_id, created_at FROM repo_memories ORDER BY id DESC",
                )?
                .query_map([], collect)?
                .collect::<std::result::Result<Vec<_>, _>>()?)
        }
    }

    pub fn record_toolchain_recipe(
        &mut self,
        repo_root: &str,
        cmd: &str,
        note: &str,
    ) -> Result<()> {
        let scrubber = SecretScrubber::new()?;
        let clean_cmd = collapse_single_line(&scrubber.scrub(cmd), 240);
        if clean_cmd.is_empty() {
            return Ok(());
        }
        let clean_note = collapse_single_line(&scrubber.scrub(note), 200);
        let summary = if clean_note.is_empty() {
            clean_cmd.clone()
        } else {
            collapse_single_line(&format!("{clean_cmd} — {clean_note}"), 320)
        };
        let scope = normalize_repo_scope(repo_root);
        let nb = now_rfc3339_buf();
        let now = std::str::from_utf8(&nb).unwrap_or("");
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<i64> = tx
            .prepare_cached(
                "SELECT id FROM repo_memories WHERE kind='toolchain_recipe' AND scope=?1 AND signature=?2 ORDER BY id DESC LIMIT 1",
            )?
            .query_row(params![&scope, &clean_cmd], |r| r.get(0))
            .optional()?;
        if let Some(id) = existing {
            tx.prepare_cached("UPDATE repo_memories SET summary=?1, created_at=?2 WHERE id=?3")?
                .execute(params![&summary, now, id])?;
        } else {
            tx.prepare_cached(
                "INSERT INTO repo_memories(kind, scope, signature, summary, files_json, session_id, created_at) VALUES('toolchain_recipe',?1,?2,?3,'[]','recipe',?4)",
            )?
            .execute(params![&scope, &clean_cmd, &summary, now])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn gc_cas_and_checkpoint(&mut self, keep_sessions: usize) -> Result<CasGcReport> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let kept_sids: HashSet<String> = tx
            .prepare_cached("SELECT session_id FROM sessions ORDER BY rowid DESC LIMIT ?1")?
            .query_map(params![keep_sessions as i64], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<HashSet<_>, _>>()?;
        let mut pinned_commits: HashSet<String> = HashSet::new();
        for sql in [
            "SELECT DISTINCT commit_id FROM cas_files",
            "SELECT DISTINCT cas_commit_id FROM tool_effects WHERE cas_commit_id IS NOT NULL",
        ] {
            let mut st = tx.prepare_cached(sql)?;
            for row in st.query_map([], |r| r.get::<_, String>(0))? {
                pinned_commits.insert(row?);
            }
        }
        let all_commits: Vec<(String, String, String)> = tx
            .prepare_cached("SELECT commit_id, session_id, files_json FROM cas_commits")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let (mut kept_blobs, mut commits_deleted) = (HashSet::<String>::new(), 0usize);
        {
            let mut del_c = tx.prepare_cached("DELETE FROM cas_commits WHERE commit_id=?1")?;
            for (cid, sid, fjson) in all_commits {
                if kept_sids.contains(&sid) || pinned_commits.contains(&cid) {
                    if let Ok(files) = parse_commit_files(&fjson) {
                        for h in files.into_values() {
                            if !h.is_empty() {
                                kept_blobs.insert(h);
                            }
                        }
                    }
                } else {
                    commits_deleted += del_c.execute(params![cid])?;
                }
            }
        }
        {
            let mut st = tx.prepare_cached("SELECT DISTINCT blake3 FROM cas_files")?;
            for row in st.query_map([], |r| r.get::<_, String>(0))? {
                kept_blobs.insert(row?);
            }
        }
        let all_blobs: Vec<String> = tx
            .prepare_cached("SELECT blake3 FROM cas_blobs")?
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut blobs_deleted = 0usize;
        {
            let mut del_b = tx.prepare_cached("DELETE FROM cas_blobs WHERE blake3=?1")?;
            for b in all_blobs {
                if !kept_blobs.contains(&b) {
                    blobs_deleted += del_b.execute(params![b])?;
                }
            }
        }
        tx.commit()?;
        self.cached_data_version = 0;
        self.cas_head_cache.clear();
        self.known_blobs.clear();
        self.conn
            .execute_batch("PRAGMA incremental_vacuum(64); PRAGMA optimize;")?;
        let (wal_checkpoint_busy, wal_frames_log, wal_frames_checkpointed): (i64, i64, i64) = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE);", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
        if let Some(ref p) = self.db_path {
            lock_db_sidecars(p);
        }
        Ok(CasGcReport {
            blobs_deleted,
            commits_deleted,
            wal_checkpoint_busy,
            wal_frames_log,
            wal_frames_checkpointed,
        })
    }

    pub fn load_repo_file_index(&self) -> Result<HashMap<String, (i64, String)>> {
        let mut st = self
            .conn
            .prepare_cached("SELECT path, mtime_ns, blake3 FROM repo_file_index")?;
        Ok(st
            .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub fn upsert_repo_file_graph(
        &mut self,
        path: &str,
        mtime_ns: i64,
        blake3: &str,
        symbols: &[IndexedSymbol],
        edges: &[IndexedCallEdge],
    ) -> Result<()> {
        self.upsert_repo_file_graph_batch(&[RepoGraphFileEntry {
            path: path.to_owned(),
            mtime_ns,
            blake3: blake3.to_owned(),
            symbols: symbols.to_vec(),
            edges: edges.to_vec(),
        }])?;
        Ok(())
    }

    pub fn upsert_repo_file_graph_batch(
        &mut self,
        entries: &[RepoGraphFileEntry],
    ) -> Result<usize> {
        if entries.is_empty() {
            return Ok(0);
        }
        let mut norms = Vec::with_capacity(entries.len());
        for entry in entries {
            norms.push(canonical_rel_path_cow(&entry.path)?);
        }
        let nb = now_rfc3339_buf();
        let now = std::str::from_utf8(&nb).unwrap_or("");
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut del_sym = tx.prepare_cached("DELETE FROM repo_symbols WHERE path=?1")?;
            let mut del_edge = tx.prepare_cached("DELETE FROM repo_edges WHERE caller_path=?1")?;
            let mut ins_file = tx.prepare_cached(
                "INSERT INTO repo_file_index(path,mtime_ns,blake3,updated_at) VALUES(?1,?2,?3,?4) ON CONFLICT(path) DO UPDATE SET mtime_ns=excluded.mtime_ns,blake3=excluded.blake3,updated_at=excluded.updated_at",
            )?;
            let mut ins_sym = tx.prepare_cached(
                "INSERT INTO repo_symbols(path,name,kind,scope,start_line,end_line,sig) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            )?;
            let mut ins_edge = tx.prepare_cached(
                "INSERT INTO repo_edges(caller_path,caller_symbol,caller_line,callee_name) VALUES(?1,?2,?3,?4)",
            )?;
            for (entry, norm) in entries.iter().zip(norms.iter()) {
                let p = norm.as_ref();
                del_sym.execute(params![p])?;
                del_edge.execute(params![p])?;
                ins_file.execute(params![p, entry.mtime_ns, &entry.blake3, now])?;
                for s in &entry.symbols {
                    ins_sym.execute(params![
                        p,
                        &s.name,
                        &s.kind,
                        &s.scope,
                        s.start_line as i64,
                        s.end_line as i64,
                        &s.sig
                    ])?;
                }
                for e in &entry.edges {
                    ins_edge.execute(params![
                        p,
                        &e.caller_symbol,
                        e.caller_line as i64,
                        &e.callee_name
                    ])?;
                }
            }
        }
        tx.commit()?;
        Ok(entries.len())
    }

    pub fn prune_repo_file_graph(&mut self, live_paths: &HashSet<String>) -> Result<usize> {
        let live: HashSet<String> = live_paths
            .iter()
            .map(|p| {
                canonical_rel_path_cow(p)
                    .map(Cow::into_owned)
                    .unwrap_or_else(|_| p.clone())
            })
            .collect();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let indexed: Vec<String> = tx
            .prepare_cached("SELECT path FROM repo_file_index")?
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        let mut removed = 0usize;
        {
            let mut del_sym = tx.prepare_cached("DELETE FROM repo_symbols WHERE path=?1")?;
            let mut del_edge = tx.prepare_cached("DELETE FROM repo_edges WHERE caller_path=?1")?;
            let mut del_file = tx.prepare_cached("DELETE FROM repo_file_index WHERE path=?1")?;
            for p in indexed.into_iter().filter(|p| !live.contains(p)) {
                del_sym.execute(params![&p])?;
                del_edge.execute(params![&p])?;
                removed += del_file.execute(params![&p])?;
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    pub fn query_repo_symbols(&self, query: &str, limit: usize) -> Result<Vec<IndexedSymbol>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut st = self.conn.prepare_cached(
            "SELECT path,name,kind,scope,start_line,end_line,sig FROM repo_symbols WHERE (?1='' OR name=?1 OR INSTR(LOWER(name),LOWER(?1))>0) ORDER BY CASE WHEN ?1='' THEN 0 WHEN name=?1 THEN 0 WHEN LOWER(name)=LOWER(?1) THEN 1 ELSE 2 END,path ASC,start_line ASC,name ASC LIMIT ?2",
        )?;
        let rows = st.query_map(params![query.trim(), limit as i64], |r| {
            Ok(IndexedSymbol {
                path: r.get(0)?,
                name: r.get(1)?,
                kind: r.get(2)?,
                scope: r.get(3)?,
                start_line: r.get::<_, i64>(4)?.max(0) as usize,
                end_line: r.get::<_, i64>(5)?.max(0) as usize,
                sig: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn query_repo_callers(
        &self,
        callee_name: &str,
        limit: usize,
    ) -> Result<Vec<IndexedCallEdge>> {
        let q = callee_name.trim();
        if limit == 0 || q.is_empty() {
            return Ok(Vec::new());
        }
        let mut st = self.conn.prepare_cached(
            "SELECT caller_path,caller_symbol,caller_line,callee_name FROM repo_edges WHERE callee_name=?1 ORDER BY caller_path ASC,caller_line ASC,caller_symbol ASC LIMIT ?2",
        )?;
        let rows = st.query_map(params![q, limit as i64], |r| {
            Ok(IndexedCallEdge {
                caller_path: r.get(0)?,
                caller_symbol: r.get(1)?,
                caller_line: r.get::<_, i64>(2)?.max(0) as usize,
                callee_name: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn load_all_repo_symbols(&self, limit: usize) -> Result<Vec<IndexedSymbol>> {
        self.query_repo_symbols("", limit)
    }
}

fn lock_db_sidecars(path: &Path) {
    let _ = set_owner_only_perms(path, false);
    let mut wal = path.as_os_str().to_os_string();
    wal.push("-wal");
    let mut shm = path.as_os_str().to_os_string();
    shm.push("-shm");
    let _ = set_owner_only_perms(Path::new(&wal), false);
    let _ = set_owner_only_perms(Path::new(&shm), false);
}

pub fn format_rewind_notice(receipt: &RewindReceipt) -> String {
    let short_tree: String = receipt.tree_hash.chars().take(12).collect();
    format!(
        "[rewind] Restored {} file(s) to commit {} (tree {}): {}",
        receipt.restored_files.len(),
        receipt.target_commit_id,
        short_tree,
        receipt.restored_files.join(", ")
    )
}

pub fn decode_flight_bundle(bytes: &[u8]) -> Result<serde_json::Value> {
    let val: serde_json::Value = serde_json::from_slice(bytes)?;
    let claimed = val
        .get("manifest_blake3")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| EviternError::Runtime("flight bundle missing manifest_blake3".into()))?;
    let payload = val
        .get("payload")
        .ok_or_else(|| EviternError::Runtime("flight bundle missing payload".into()))?;
    let actual = blake3::hash(&serde_json::to_vec(payload)?)
        .to_hex()
        .to_string();
    if claimed != actual {
        return Err(EviternError::Runtime(format!(
            "flight bundle manifest mismatch: expected {claimed}, got {actual}"
        )));
    }
    Ok(val)
}

fn parse_commit_files(files_json: &str) -> Result<BTreeMap<String, String>> {
    match serde_json::from_str::<serde_json::Value>(files_json)? {
        serde_json::Value::Object(m) => m
            .into_iter()
            .map(|(k, v)| {
                v.as_str().map(|s| (k, s.to_owned())).ok_or_else(|| {
                    EviternError::Runtime("invalid cas_commits files_json map value".into())
                })
            })
            .collect(),
        serde_json::Value::Array(a) => a
            .into_iter()
            .map(|v| {
                v.as_str()
                    .map(|s| (s.to_owned(), String::new()))
                    .ok_or_else(|| {
                        EviternError::Runtime("invalid cas_commits files_json array item".into())
                    })
            })
            .collect(),
        _ => Err(EviternError::Runtime(
            "invalid cas_commits files_json format".into(),
        )),
    }
}

fn fmt_i64_buf(n: i64, buf: &mut [u8; 24]) -> &str {
    let neg = n < 0;
    let mut u = n.unsigned_abs();
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (u % 10) as u8;
        u /= 10;
        if u == 0 {
            break;
        }
    }
    if neg {
        pos -= 1;
        buf[pos] = b'-';
    }
    std::str::from_utf8(&buf[pos..]).unwrap_or("0")
}

fn compute_audit_hash_buf(prev_hash: &str, kind: &str, ref_id: &str, created_at: &str) -> [u8; 64] {
    let mut h = blake3::Hasher::new();
    for p in [
        prev_hash.as_bytes(),
        b"\0",
        kind.as_bytes(),
        b"\0",
        ref_id.as_bytes(),
        b"\0",
        created_at.as_bytes(),
    ] {
        h.update(p);
    }
    hex_lower_32(h.finalize().as_bytes())
}

fn compute_audit_hash(prev_hash: &str, kind: &str, ref_id: &str, created_at: &str) -> String {
    let buf = compute_audit_hash_buf(prev_hash, kind, ref_id, created_at);
    std::str::from_utf8(&buf).unwrap_or("").to_owned()
}

fn append_audit_tx(
    tx: &rusqlite::Transaction<'_>,
    kind: &str,
    ref_id: &str,
    now: &str,
) -> Result<()> {
    let prev = tx
        .prepare_cached("SELECT entry_hash FROM audit_chain ORDER BY seq DESC LIMIT 1")?
        .query_row([], |r| r.get::<_, String>(0))
        .optional()?;
    let prev_ref = prev.as_deref().unwrap_or(GENESIS_AUDIT_HASH);
    let entry_buf = compute_audit_hash_buf(prev_ref, kind, ref_id, now);
    let entry_hash = std::str::from_utf8(&entry_buf).unwrap_or("");
    tx.prepare_cached(
        "INSERT INTO audit_chain(prev_hash, entry_hash, kind, ref_id, created_at) VALUES(?1,?2,?3,?4,?5)",
    )?
    .execute(params![prev_ref, entry_hash, kind, ref_id, now])?;
    Ok(())
}

fn parse_hex_32(s: &str) -> Option<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 {
        return None;
    }
    let nib = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = (nib(b[i * 2])? << 4) | nib(b[i * 2 + 1])?;
    }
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
    let rp = match ReplayPolicy::parse(r.get_ref(4)?.as_str()?) {
        Ok(v) => v,
        Err(e) => return Ok(Err(e)),
    };
    let st = match ToolEffectState::parse(r.get_ref(5)?.as_str()?) {
        Ok(v) => v,
        Err(e) => return Ok(Err(e)),
    };
    Ok(Ok(ToolEffect {
        call_id: r.get(0)?,
        session_id: r.get(1)?,
        tool_name: r.get(2)?,
        args_json: r.get(3)?,
        replay_policy: rp,
        state: st,
        result_json: r.get(6)?,
        cas_commit_id: r.get(7)?,
    }))
}

fn load_effect_tx(tx: &rusqlite::Transaction<'_>, call_id: &str) -> Result<Option<ToolEffect>> {
    tx.prepare_cached(
        "SELECT call_id, session_id, tool_name, args_json, replay_policy, state, result_json, cas_commit_id FROM tool_effects WHERE call_id=?1",
    )?
    .query_row(params![call_id], row_to_effect)
    .optional()?
    .transpose()
}

fn normalize_repo_scope(repo_root: &str) -> String {
    let raw = repo_root.trim();
    if raw.is_empty() {
        return "workspace".to_owned();
    }
    let resolved = if raw != "workspace" {
        if let Ok(canon) = std::fs::canonicalize(raw) {
            canon.to_string_lossy().into_owned()
        } else {
            let p = Path::new(raw);
            if !raw.starts_with('/')
                && !raw.starts_with('\\')
                && !p.is_absolute()
                && (raw == "." || raw == ".." || p.exists())
                && let Ok(cwd) = std::env::current_dir()
            {
                cwd.join(p).to_string_lossy().into_owned()
            } else {
                raw.to_owned()
            }
        }
    } else {
        raw.to_owned()
    };
    let mut norm = resolved.replace('\\', "/");
    if let Some(unc) = norm.strip_prefix("//?/UNC/") {
        norm = format!("//{unc}");
    } else if let Some(stripped) = norm.strip_prefix("//?/") {
        norm = stripped.to_owned();
    }
    if norm.len() >= 2 && norm.as_bytes()[0].is_ascii_alphabetic() && norm.as_bytes()[1] == b':' {
        norm.replace_range(0..1, &norm[0..1].to_ascii_lowercase());
    }
    let (prefix, rest) = if let Some(r) = norm.strip_prefix("//") {
        ("//", r)
    } else if norm.len() >= 2
        && norm.as_bytes()[0].is_ascii_alphabetic()
        && norm.as_bytes()[1] == b':'
    {
        if norm.as_bytes().get(2) == Some(&b'/') {
            (&norm[..3], &norm[3..])
        } else {
            (&norm[..2], &norm[2..])
        }
    } else if let Some(r) = norm.strip_prefix('/') {
        ("/", r)
    } else {
        ("", norm.as_str())
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if let Some(last) = parts.last()
                    && *last != ".."
                {
                    parts.pop();
                } else if prefix.is_empty() {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let joined = format!("{prefix}{}", parts.join("/"));
    let trimmed = joined.trim_end_matches('/');
    if trimmed.is_empty() {
        if joined.starts_with('/') {
            "/".to_owned()
        } else {
            "workspace".to_owned()
        }
    } else {
        trimmed.to_owned()
    }
}

fn collapse_single_line(s: &str, max_bytes: usize) -> String {
    let mut flat = String::with_capacity(s.len().min(max_bytes));
    let mut prev_ws = true;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                flat.push(' ');
                prev_ws = true;
            }
        } else {
            flat.push(ch);
            prev_ws = false;
        }
    }
    let t = flat.trim();
    if t.len() <= max_bytes {
        return t.to_owned();
    }
    if max_bytes <= 3 {
        let end = crate::floor_utf8(t, max_bytes);
        return t[..end].to_owned();
    }
    let end = crate::floor_utf8(t, max_bytes - 3);
    format!("{}...", &t[..end])
}

fn push_camel_subwords(word: &str, out: &mut Vec<String>) {
    let b = word.as_bytes();
    let mut start = 0usize;
    for i in 1..b.len() {
        let prev = b[i - 1];
        let cur = b[i];
        let next = b.get(i + 1).copied();
        let camel = (prev.is_ascii_lowercase() && cur.is_ascii_uppercase())
            || (prev.is_ascii_uppercase()
                && cur.is_ascii_uppercase()
                && next.is_some_and(|n| n.is_ascii_lowercase()))
            || (prev.is_ascii_alphabetic() != cur.is_ascii_alphabetic());
        if camel {
            if i - start >= 2 {
                out.push(word[start..i].to_ascii_lowercase());
            }
            start = i;
        }
    }
    if start > 0 && b.len() - start >= 2 {
        out.push(word[start..].to_ascii_lowercase());
    }
}

pub fn tokenize_bm25(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for chunk in text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        if chunk.is_empty() {
            continue;
        }
        let full = chunk.to_ascii_lowercase();
        out.push(full);
        if chunk.contains('_') {
            for part in chunk.split('_') {
                if part.len() >= 2 {
                    out.push(part.to_ascii_lowercase());
                    push_camel_subwords(part, &mut out);
                }
            }
        } else {
            push_camel_subwords(chunk, &mut out);
        }
    }
    out
}

fn memory_kind_confidence(kind: &str) -> f64 {
    match kind {
        "compile_antibody" => 1.30,
        "toolchain_recipe" => 1.25,
        "verified_fix" => 1.20,
        _ => 1.00,
    }
}

fn bm25_rank_entries(rows: Vec<RepoMemoryEntry>, query: &str) -> Vec<RepoMemoryEntry> {
    if rows.is_empty() {
        return rows;
    }
    let mut q_toks = Vec::new();
    let mut q_seen = HashSet::new();
    for t in tokenize_bm25(query) {
        if q_seen.insert(t.clone()) {
            q_toks.push(t);
        }
    }
    if q_toks.is_empty() {
        return rows;
    }
    let docs: Vec<(HashMap<String, usize>, usize)> = rows
        .iter()
        .map(|e| {
            let mut tf: HashMap<String, usize> = HashMap::new();
            let mut add = |text: &str, w: usize| {
                for tok in tokenize_bm25(text) {
                    *tf.entry(tok).or_insert(0) += w;
                }
            };
            add(&e.signature, 3);
            add(&e.summary, 2);
            add(&e.scope, 1);
            for f in &e.files {
                add(f, 1);
            }
            let dl: usize = tf.values().copied().sum();
            (tf, dl)
        })
        .collect();
    let n = docs.len() as f64;
    let avg_dl = (docs.iter().map(|(_, dl)| *dl).sum::<usize>() as f64 / n).max(1.0);
    let mut df: HashMap<&str, usize> = HashMap::new();
    for qt in &q_toks {
        let count = docs
            .iter()
            .filter(|(tf, _)| tf.contains_key(qt.as_str()))
            .count();
        if count > 0 {
            df.insert(qt.as_str(), count);
        }
    }
    if df.is_empty() {
        return Vec::new();
    }
    let min_id = rows.iter().map(|e| e.id).min().unwrap_or(0);
    let max_id = rows.iter().map(|e| e.id).max().unwrap_or(min_id);
    let span_id = (max_id - min_id).max(1) as f64;
    const K1: f64 = 1.5;
    const B: f64 = 0.75;

    let mut scored: Vec<(f64, RepoMemoryEntry)> = rows
        .into_iter()
        .zip(docs)
        .filter_map(|(entry, (tf, dl))| {
            let dl_f = dl as f64;
            let mut bm25 = 0.0f64;
            for qt in &q_toks {
                let Some(&f_u) = tf.get(qt.as_str()) else {
                    continue;
                };
                let f = f_u as f64;
                let d = *df.get(qt.as_str()).unwrap_or(&0) as f64;
                let idf = ((n - d + 0.5) / (d + 0.5) + 1.0).ln();
                bm25 += idf * (f * (K1 + 1.0)) / (f + K1 * (1.0 - B + B * dl_f / avg_dl));
            }
            if bm25 <= 0.0 || !bm25.is_finite() {
                return None;
            }
            let recency = 1.0 + 0.15 * ((entry.id - min_id).max(0) as f64 / span_id);
            let conf = memory_kind_confidence(&entry.kind);
            Some((bm25 * conf * recency, entry))
        })
        .collect();
    scored.sort_by(|(sa, a), (sb, b)| sb.total_cmp(sa).then_with(|| b.id.cmp(&a.id)));
    scored.into_iter().map(|(_, e)| e).collect()
}

fn bm25_rank_and_page(
    rows: Vec<RepoMemoryEntry>,
    query: &str,
    offset: usize,
    limit: usize,
) -> PagedResult<RepoMemoryEntry> {
    let ranked = bm25_rank_entries(rows, query);
    let total_matches = ranked.len();
    let items: Vec<RepoMemoryEntry> = ranked.into_iter().skip(offset).take(limit).collect();
    let returned = items.len();
    let remaining = total_matches.saturating_sub(offset.saturating_add(returned));
    let est_tokens = items
        .iter()
        .map(|e| {
            let bytes = e.kind.len()
                + e.scope.len()
                + e.signature.len()
                + e.summary.len()
                + e.files.iter().map(String::len).sum::<usize>();
            bytes.div_ceil(4).max(1)
        })
        .sum();
    PagedResult {
        items,
        returned,
        total_matches,
        remaining,
        offset,
        est_tokens,
    }
}

fn read_confined_doc(
    repo: &Path,
    canon_repo: Option<&Path>,
    rel: &str,
    max_bytes: usize,
) -> Option<String> {
    use std::io::Read as _;
    let mut cur = repo.to_path_buf();
    for comp in Path::new(rel).components() {
        cur.push(comp);
        if std::fs::symlink_metadata(&cur)
            .ok()?
            .file_type()
            .is_symlink()
        {
            return None;
        }
    }
    if !std::fs::symlink_metadata(&cur).ok()?.is_file()
        || canon_repo
            .is_some_and(|cr| !std::fs::canonicalize(&cur).is_ok_and(|c| c.starts_with(cr)))
    {
        return None;
    }
    let mut buf = Vec::new();
    std::fs::File::open(&cur)
        .ok()?
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut buf)
        .ok()?;
    let len = match std::str::from_utf8(&buf) {
        Ok(_) => buf.len(),
        Err(e) if e.error_len().is_none() => e.valid_up_to(),
        Err(_) => return None,
    };
    buf.truncate(len);
    String::from_utf8(buf).ok()
}

pub fn load_workspace_instruction_docs(repo: &Path, max_bytes: usize) -> Vec<(String, String)> {
    if max_bytes == 0 {
        return Vec::new();
    }
    let canon_repo = std::fs::canonicalize(repo).ok();
    let mut cands = vec!["AGENTS.md".to_owned(), "CLAUDE.md".to_owned()];
    let is_dir = |p: &Path| {
        std::fs::symlink_metadata(p).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
    };
    let skills_dir = repo.join(".evitern").join("skills");
    if is_dir(&repo.join(".evitern"))
        && is_dir(&skills_dir)
        && let Ok(rd) = std::fs::read_dir(&skills_dir)
    {
        let mut skills: Vec<String> = rd
            .flatten()
            .filter_map(|e| {
                e.file_name()
                    .into_string()
                    .ok()
                    .filter(|n| n.ends_with(".md"))
                    .map(|n| format!(".evitern/skills/{n}"))
            })
            .collect();
        skills.sort();
        cands.extend(skills);
    }
    let (mut out, mut used) = (Vec::new(), 0usize);
    for rel in cands {
        if used >= max_bytes {
            break;
        }
        let Some(text) = read_confined_doc(
            repo,
            canon_repo.as_deref(),
            &rel,
            max_bytes.saturating_sub(used),
        ) else {
            continue;
        };
        let trimmed = text.trim();
        let take = crate::floor_utf8(trimmed, max_bytes.saturating_sub(used));
        if take == 0 {
            continue;
        }
        used = used.saturating_add(take);
        out.push((rel, trimmed[..take].to_owned()));
    }
    out
}

pub fn render_frozen_memory_with_docs(
    ledger_mem_view: &str,
    repo: &Path,
    max_doc_bytes: usize,
) -> String {
    let docs = load_workspace_instruction_docs(repo, max_doc_bytes);
    if docs.is_empty() {
        return ledger_mem_view.to_owned();
    }
    let mut out = String::from(ledger_mem_view);
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str("<repo_instructions>\n");
    for (rel, body) in docs {
        out.push_str(&format!("## {rel}\n{body}\n"));
    }
    out.push_str("</repo_instructions>");
    out
}

pub fn distill_verified_skill_summary(
    toolchain_recipe: &str,
    subsystem_invariant: &str,
    pitfall_avoided: Option<&str>,
    diff_stat: &str,
) -> String {
    let clean = |s: &str, cap: usize| {
        let j = s.split_whitespace().collect::<Vec<_>>().join(" ");
        j[..crate::floor_utf8(&j, cap)].to_owned()
    };
    let pit = pitfall_avoided
        .map(|p| clean(p, 160))
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "none".into());
    format!(
        "toolchain: {} | invariant: {} | pitfall: {pit} | diff: {}",
        clean(toolchain_recipe, 160),
        clean(subsystem_invariant, 240),
        clean(diff_stat, 240),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durable_effect_recovery_never_replays_unsafe_tool() -> Result<()> {
        let mut l = DurableStepLedger::open_in_memory()?;
        l.admit_session("s1", "r1", "h1")?;
        l.begin_tool_effect("s1", "c-u", "charge", "{}", ReplayPolicy::Unsafe)?;
        assert!(matches!(
            l.begin_tool_effect("s1", "c-u", "charge", "{}", ReplayPolicy::Unsafe),
            Err(EviternError::EffectAlreadyInFlight { .. })
        ));
        l.begin_tool_effect("s1", "c-s", "read", "{}", ReplayPolicy::Safe)?;
        let (rep, unc) = l.recover_interrupted_effects("s1", |n| {
            if n == "read" {
                ReplayPolicy::Safe
            } else {
                ReplayPolicy::Unsafe
            }
        })?;
        assert_eq!((rep.len(), unc.len()), (1, 1));
        assert!(matches!(
            l.begin_tool_effect("s1", "c-u", "charge", "{}", ReplayPolicy::Unsafe),
            Err(EviternError::UncertainEffectNoReplay { .. })
        ));
        Ok(())
    }

    #[test]
    fn working_ledger_enforces_500_token_cap_and_append_only_supersession() -> Result<()> {
        let mut l = DurableStepLedger::open_in_memory()?;
        let e1 =
            l.append_working_ledger("s1", WorkingLedgerKind::Goal, "fix bug", None, None, None)?;
        let _ = l.append_working_ledger(
            "s1",
            WorkingLedgerKind::Goal,
            "fix bug v2",
            None,
            Some(e1.id),
            None,
        )?;
        assert_eq!(l.open_working_ledger("s1")?.len(), 1);
        assert!(
            l.append_working_ledger("s1", WorkingLedgerKind::Goal, "x", None, Some(9999), None)
                .is_err()
        );
        assert!(
            l.append_working_ledger(
                "s1",
                WorkingLedgerKind::ConfirmedFact,
                &"x".repeat(2_400),
                None,
                None,
                None
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn memory_epoch_state_preserves_frozen_prefix_until_boundary() -> Result<()> {
        let s = MemoryEpochState::frozen(1, "h1".into(), "v1".into())
            .start_dream(100, 60)?
            .stage_next_snapshot("h2".into(), "v2".into())?;
        assert_eq!(s.active_rendered_view(), "v1");
        let s2 = s.commit_epoch_swap(2)?;
        assert_eq!(s2.active_rendered_view(), "v2");
        assert!(matches!(
            s2.start_dream(120, 60),
            Err(EviternError::CooldownActive { .. })
        ));
        Ok(())
    }

    #[test]
    fn layerfs_enforces_allowlist_read_before_write_and_conflict_refuse() -> Result<()> {
        let mut l = DurableStepLedger::open_in_memory()?;
        let mut w = BTreeMap::new();
        w.insert("src/a.rs".into(), b"v1".repeat(200));
        let p = LayerFsPatch {
            session_id: "s".into(),
            worker_id: "w".into(),
            write_paths: vec!["src".into()],
            read_set: BTreeSet::new(),
            writes: w,
            deletes: BTreeSet::new(),
            conflict_policy: ConflictPolicy::Refuse,
        };
        let _ = l.commit_layerfs_patch(&p, &BTreeMap::new())?;
        assert_eq!(
            l.read_cas_file("src/a.rs")?.map(|(_, b)| b),
            Some(b"v1".repeat(200))
        );
        assert!(l.commit_layerfs_patch(&p, &BTreeMap::new()).is_err());
        let mut alias = BTreeMap::new();
        alias.insert("src//a.rs".into(), b"v2".to_vec());
        assert!(
            l.commit_layerfs_patch(&LayerFsPatch { writes: alias, ..p }, &BTreeMap::new())
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn format_rewind_notice_handles_multibyte_utf8() {
        let r = RewindReceipt {
            target_commit_id: "c1".into(),
            restored_files: vec!["a.rs".into()],
            tree_hash: format!("a{}", "é".repeat(10)),
        };
        assert!(format_rewind_notice(&r).contains("tree a"));
    }

    #[test]
    fn rewind_continuity_and_state_transfers_work() -> Result<()> {
        let mut l = DurableStepLedger::open_in_memory()?;
        l.admit_session("s1", "r1", "h1")?;
        let mut w = BTreeMap::new();
        w.insert("a.txt".into(), b"v1".to_vec());
        let c1 = l.commit_layerfs_patch(
            &LayerFsPatch {
                session_id: "s1".into(),
                worker_id: "w1".into(),
                write_paths: vec!["*".into()],
                read_set: BTreeSet::new(),
                writes: w,
                deletes: BTreeSet::new(),
                conflict_policy: ConflictPolicy::Refuse,
            },
            &BTreeMap::new(),
        )?;
        assert!(
            l.check_rewind_continuity("s1", &c1.commit_id)?
                .safe_to_rewind
        );
        l.begin_tool_effect("s1", "call-ext-1", "deploy", "{}", ReplayPolicy::Unsafe)?;
        l.settle_tool_effect(
            "call-ext-1",
            ToolEffectState::Succeeded,
            Some("{}"),
            None,
            None,
        )?;
        let rep = l.check_rewind_continuity("s1", &c1.commit_id)?;
        assert!(
            !rep.safe_to_rewind
                && rep.blocking_effects.len() == 1
                && rep.reconciliation_notice.is_some()
        );
        let dir = std::env::temp_dir().join(format!("evitern_s10_{}", crate::unique_id()));
        std::fs::create_dir_all(&dir)?;
        assert!(matches!(
            l.rewind_to_commit_guarded("s1", &c1.commit_id, &dir, false)?,
            RewindOutcome::Blocked { .. }
        ));
        assert!(matches!(
            l.rewind_to_commit_guarded("s1", &c1.commit_id, &dir, true)?,
            RewindOutcome::Restored { .. }
        ));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn repo_coedits_and_memories_work() -> Result<()> {
        let mut l = DurableStepLedger::open_in_memory()?;
        assert_eq!(
            l.record_coedited_files(
                "s1",
                &["src\\b.rs".into(), "src/a.rs".into(), "src//a.rs".into()]
            )?,
            1
        );
        assert_eq!(
            l.record_coedited_files(
                "s2",
                &["src/a.rs".into(), "src/b.rs".into(), "src/c.rs".into()]
            )?,
            3
        );
        let co = l.query_coedited_files("src/a.rs", 10)?;
        assert_eq!(co.len(), 2);
        assert_eq!(
            (co[0].file_a.as_str(), co[0].file_b.as_str(), co[0].count),
            ("src/a.rs", "src/b.rs", 2)
        );
        let m1 = l.record_repo_memory(
            "bug",
            "auth",
            "token_expiry",
            "refresh token race",
            &["src/auth.rs".into()],
            "s1",
        )?;
        let m2 = l.record_repo_memory(
            "pattern",
            "ledger",
            "wal_mode",
            "sqlite wal tuning",
            &["src/ledger.rs".into()],
            "s1",
        )?;
        assert!(m2.id > m1.id);
        let p_all = l.query_repo_memory_paged("", None, 0, 1)?;
        assert_eq!(
            (
                p_all.returned,
                p_all.total_matches,
                p_all.remaining,
                p_all.items[0].id
            ),
            (1, 2, 1, m2.id)
        );
        let p_q = l.query_repo_memory_paged("token race", Some("bug"), 0, 5)?;
        assert_eq!(
            (
                p_q.returned,
                p_q.total_matches,
                p_q.remaining,
                p_q.items[0].id
            ),
            (1, 1, 0, m1.id)
        );
        Ok(())
    }

    #[test]
    fn repo_graph_incremental_upsert_prune_and_deterministic_queries() -> Result<()> {
        let mut l = DurableStepLedger::open_in_memory()?;
        let sym = |path: &str, name: &str, scope: &str, start_line: usize, end_line: usize| {
            IndexedSymbol {
                path: path.into(),
                name: name.into(),
                kind: "fn".into(),
                scope: scope.into(),
                start_line,
                end_line,
                sig: format!("fn {name}()"),
            }
        };
        let edge =
            |caller_path: &str, caller_symbol: &str, caller_line: usize, callee_name: &str| {
                IndexedCallEdge {
                    caller_path: caller_path.into(),
                    caller_symbol: caller_symbol.into(),
                    caller_line,
                    callee_name: callee_name.into(),
                }
            };

        l.upsert_repo_file_graph(
            "src/b.rs",
            200,
            "hash_b",
            &[
                sym("src/b.rs", "my_handle_req_helper", "impl Router", 10, 20),
                sym("src/b.rs", "handleXreq", "", 30, 35),
                sym("src/b.rs", "Handle_Req", "", 5, 9),
            ],
            &[
                edge("src/b.rs", "dispatch", 40, "handle_req"),
                edge("src/b.rs", "dispatch_early", 12, "handle_req"),
            ],
        )?;
        l.upsert_repo_file_graph(
            "src\\a.rs",
            100,
            "hash_a",
            &[sym("src/a.rs", "handle_req", "impl Server", 15, 45)],
            &[edge("src/a.rs", "boot", 50, "handle_req")],
        )?;

        let idx = l.load_repo_file_index()?;
        assert_eq!(idx.len(), 2);
        assert_eq!(idx.get("src/a.rs"), Some(&(100, "hash_a".to_owned())));
        assert_eq!(idx.get("src/b.rs"), Some(&(200, "hash_b".to_owned())));

        let all = l.load_all_repo_symbols(10)?;
        let all_keys: Vec<(&str, usize, &str)> = all
            .iter()
            .map(|s| (s.path.as_str(), s.start_line, s.name.as_str()))
            .collect();
        assert_eq!(
            all_keys,
            vec![
                ("src/a.rs", 15, "handle_req"),
                ("src/b.rs", 5, "Handle_Req"),
                ("src/b.rs", 10, "my_handle_req_helper"),
                ("src/b.rs", 30, "handleXreq"),
            ]
        );

        let q = l.query_repo_symbols("handle_req", 10)?;
        let names: Vec<&str> = q.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["handle_req", "Handle_Req", "my_handle_req_helper"]
        );
        assert!(l.query_repo_symbols("handle_req", 0)?.is_empty());

        let callers = l.query_repo_callers("handle_req", 10)?;
        let caller_keys: Vec<(&str, usize, &str)> = callers
            .iter()
            .map(|e| {
                (
                    e.caller_path.as_str(),
                    e.caller_line,
                    e.caller_symbol.as_str(),
                )
            })
            .collect();
        assert_eq!(
            caller_keys,
            vec![
                ("src/a.rs", 50, "boot"),
                ("src/b.rs", 12, "dispatch_early"),
                ("src/b.rs", 40, "dispatch"),
            ]
        );
        assert!(l.query_repo_callers("handle_req", 0)?.is_empty());

        l.upsert_repo_file_graph(
            "src/a.rs",
            150,
            "hash_a2",
            &[sym("src/a.rs", "handle_req_v2", "impl Server", 18, 48)],
            &[],
        )?;
        assert_eq!(
            l.load_repo_file_index()?.get("src/a.rs"),
            Some(&(150, "hash_a2".to_owned()))
        );
        assert_eq!(l.query_repo_callers("handle_req", 10)?.len(), 2);

        let live = HashSet::from(["src/a.rs".to_owned()]);
        assert_eq!(l.prune_repo_file_graph(&live)?, 1);
        assert_eq!(l.load_repo_file_index()?.len(), 1);
        assert_eq!(l.load_all_repo_symbols(10)?.len(), 1);
        assert!(l.query_repo_callers("handle_req", 10)?.is_empty());
        Ok(())
    }

    #[test]
    fn workspace_instruction_docs_and_skill_distillation() -> Result<()> {
        let base = std::env::temp_dir().join(format!("evitern_p3_docs_{}", crate::unique_id()));
        let repo = base.join("repo");
        let skills = repo.join(".evitern").join("skills");
        std::fs::create_dir_all(&skills)?;
        let outside = base.join("secret.md");
        std::fs::write(&outside, "SECRET_OUTSIDE")?;
        std::fs::write(repo.join("AGENTS.md"), "Agent rule one.")?;
        std::fs::write(repo.join("CLAUDE.md"), "Claude rule two.")?;
        std::fs::write(skills.join("b_skill.md"), "Skill B body.")?;
        std::fs::write(skills.join("a_skill.md"), "Skill A body.")?;
        std::fs::write(skills.join("bad_utf8.md"), [0xffu8, 0xfe, 0xfd])?;
        std::fs::write(skills.join("ignored.txt"), "not markdown")?;
        let link_path = skills.join("link.md");
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&outside, &link_path).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&outside, &link_path).is_ok();

        let docs = load_workspace_instruction_docs(&repo, 8_192);
        let names: Vec<&str> = docs.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "AGENTS.md",
                "CLAUDE.md",
                ".evitern/skills/a_skill.md",
                ".evitern/skills/b_skill.md"
            ]
        );
        if linked {
            assert!(
                docs.iter()
                    .all(|(k, v)| k != ".evitern/skills/link.md" && !v.contains("SECRET_OUTSIDE"))
            );
        }

        std::fs::write(repo.join("AGENTS.md"), "é".repeat(5_000))?;
        let capped = load_workspace_instruction_docs(&repo, 8_192);
        let total_bytes: usize = capped.iter().map(|(_, v)| v.len()).sum();
        assert!(total_bytes <= 8_192 && total_bytes > 0);
        assert_eq!(capped.len(), 1);
        assert!(load_workspace_instruction_docs(&repo, 0).is_empty());

        let frozen = render_frozen_memory_with_docs(
            "<frozen_memory_view>\n</frozen_memory_view>",
            &repo,
            128,
        );
        assert!(
            frozen.contains("<frozen_memory_view>")
                && frozen.contains("<repo_instructions>")
                && frozen.contains("## AGENTS.md")
        );
        assert_eq!(
            frozen,
            render_frozen_memory_with_docs(
                "<frozen_memory_view>\n</frozen_memory_view>",
                &repo,
                128
            )
        );

        let skill = distill_verified_skill_summary(
            "cargo test -p core",
            "preserve frozen prefix",
            Some("avoid mutating tools_json"),
            "1 file changed,\n2 insertions(+)",
        );
        assert_eq!(
            skill,
            "toolchain: cargo test -p core | invariant: preserve frozen prefix | pitfall: avoid mutating tools_json | diff: 1 file changed, 2 insertions(+)"
        );
        assert!(
            distill_verified_skill_summary("go test ./...", "inv", None, "d")
                .contains("pitfall: none")
        );

        let _ = std::fs::remove_dir_all(&base);
        Ok(())
    }

    #[test]
    fn repo_file_graph_batch_1500_entries_on_disk_under_500ms_and_passive_checkpoint() -> Result<()>
    {
        let dir = std::env::temp_dir().join(format!("evitern_batch_graph_{}", crate::unique_id()));
        let db_path = dir.join(".evitern").join("o.db");
        let mut l = DurableStepLedger::open(&db_path)?;

        let sync_mode: i64 = l.conn.query_row("PRAGMA synchronous;", [], |r| r.get(0))?;
        assert_eq!(sync_mode, 1, "WAL must use PRAGMA synchronous=NORMAL (1)");

        assert_eq!(l.upsert_repo_file_graph_batch(&[])?, 0);

        let entries: Vec<RepoGraphFileEntry> = (0..1_500usize)
            .map(|i| {
                let p = format!("pkg/m{:02}/file_{i:04}.go", i % 30);
                RepoGraphFileEntry {
                    path: p.clone(),
                    mtime_ns: 1_000 + i as i64,
                    blake3: format!("{i:064x}"),
                    symbols: vec![IndexedSymbol {
                        path: p.clone(),
                        name: format!("Handler{i}"),
                        kind: "func".into(),
                        scope: "Server".into(),
                        start_line: 10,
                        end_line: 25,
                        sig: format!("func (s *Server) Handler{i}()"),
                    }],
                    edges: vec![IndexedCallEdge {
                        caller_path: p,
                        caller_symbol: format!("Server::Handler{i}"),
                        caller_line: 15,
                        callee_name: "DispatchCore".into(),
                    }],
                }
            })
            .collect();

        let t0 = std::time::Instant::now();
        let written = l.upsert_repo_file_graph_batch(&entries)?;
        let elapsed_ms = t0.elapsed().as_millis();
        assert_eq!(written, 1_500);
        assert!(
            elapsed_ms < 500,
            "1,500-entry single-tx repo graph sync took {elapsed_ms} ms (expected < 500 ms)"
        );

        let idx = l.load_repo_file_index()?;
        assert_eq!(idx.len(), 1_500);
        assert_eq!(
            idx.get("pkg/m00/file_0000.go"),
            Some(&(1_000, format!("{:064x}", 0)))
        );
        assert_eq!(l.query_repo_symbols("Handler1499", 5)?.len(), 1);
        assert_eq!(l.query_repo_callers("DispatchCore", 2_000)?.len(), 1_500);

        // Update one entry via batch and ensure stale symbols/edges are replaced cleanly.
        let replaced = l.upsert_repo_file_graph_batch(&[RepoGraphFileEntry {
            path: "pkg\\m00\\file_0000.go".into(),
            mtime_ns: 9_999,
            blake3: "deadbeef".into(),
            symbols: vec![IndexedSymbol {
                path: "pkg/m00/file_0000.go".into(),
                name: "Handler0V2".into(),
                kind: "func".into(),
                scope: "Server".into(),
                start_line: 12,
                end_line: 20,
                sig: "func (s *Server) Handler0V2()".into(),
            }],
            edges: vec![],
        }])?;
        assert_eq!(replaced, 1);
        assert!(
            l.query_repo_symbols("Handler0", 5)?
                .iter()
                .all(|s| s.name != "Handler0")
        );
        assert_eq!(l.query_repo_symbols("Handler0V2", 5)?.len(), 1);
        assert_eq!(l.query_repo_callers("DispatchCore", 2_000)?.len(), 1_499);

        let (busy, _log, _ckpt) = l.checkpoint_passive()?;
        assert_eq!(busy, 0);
        assert!(l.verify_integrity()?);
        drop(l);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn bm25_repo_memory_recipes_scrubbing_and_scope_normalization() -> Result<()> {
        let mut l = DurableStepLedger::open_in_memory()?;

        // Deduplicated toolchain_recipe upsert + secret scrubbing.
        let fake_tok = format!("{}{}", "sk-test-", "ABCDEFGHIJKLMNOPQRSTUVWXYZ123456");
        l.record_toolchain_recipe(
            r"D:\repo\app\",
            "go test -count=1 ./internal/resolver/dns",
            &format!("pass with token {fake_tok}"),
        )?;
        l.record_toolchain_recipe(
            "D:/repo/app",
            "go test -count=1 ./internal/resolver/dns",
            "verified Stage A with -timeout 8s",
        )?;
        let recipes = l.query_repo_memory_paged("", Some("toolchain_recipe"), 0, 10)?;
        assert_eq!(
            recipes.total_matches, 1,
            "toolchain_recipe must upsert/dedup"
        );
        assert!(recipes.items[0].summary.contains("-timeout 8s"));
        assert!(!recipes.items[0].summary.contains(&fake_tok));

        let fake_tok2 = format!("{}{}", "sk-test-", "SECRETVALUE1234567890ABCDEF1234");
        l.record_repo_memory(
            "verified_fix",
            "fanout",
            "InstallLocal",
            &format!("handle InstallLocal symlink target and secret {fake_tok2}"),
            &["pkg/cmd/extension/manager.go".into()],
            "s1",
        )?;

        // BM25 CamelCase + snake_case subword query ranks exact subword match #1.
        let camel_q = l.query_repo_memory_paged("install local symlink", None, 0, 5)?;
        assert!(!camel_q.items.is_empty());
        assert_eq!(camel_q.items[0].signature, "InstallLocal");

        assert_eq!(
            normalize_repo_scope(r"\\?\D:\nonexistent_repo\sub\..\.\"),
            "d:/nonexistent_repo"
        );
        assert_eq!(
            normalize_repo_scope("/nonexistent_repo/a/../b/./"),
            "/nonexistent_repo/b"
        );
        let cwd = std::env::current_dir()?;
        let cwd_s = cwd.to_string_lossy().into_owned();
        assert_eq!(normalize_repo_scope("."), normalize_repo_scope(&cwd_s));
        Ok(())
    }

    #[test]
    fn baseline_tombstone_commit_undoes_create_delete_and_rename() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("evitern_undo_{}", crate::unique_id()));
        std::fs::create_dir_all(&dir)?;
        let mut l = DurableStepLedger::open_in_memory()?;
        l.admit_session("s1", "r1", "h1")?;

        // Initial workspace: `old.txt` exists ("orig"), `new.txt` and `renamed.txt` do not.
        std::fs::write(dir.join("old.txt"), b"orig")?;
        let mut baseline = BTreeMap::new();
        baseline.insert("old.txt".into(), Some(b"orig".to_vec()));
        baseline.insert("new.txt".into(), None);
        baseline.insert("renamed.txt".into(), None);
        let base_c = l
            .record_baseline_commit("s1", "w1", &baseline)?
            .ok_or_else(|| EviternError::Runtime("expected baseline commit".into()))?;

        // Simulate create (`new.txt`), delete (`old.txt`), rename (`old.txt` -> `renamed.txt`).
        std::fs::write(dir.join("new.txt"), b"created")?;
        std::fs::write(dir.join("renamed.txt"), b"orig")?;
        std::fs::remove_file(dir.join("old.txt"))?;

        // Rewind to baseline commit #1 (Ctrl-Z undo):
        let receipt = l.rewind_to_commit(&base_c.commit_id, &dir)?;
        assert_eq!(receipt.restored_files, vec!["old.txt".to_owned()]);
        assert_eq!(std::fs::read(dir.join("old.txt"))?, b"orig");
        assert!(
            !dir.join("new.txt").exists(),
            "created file must be deleted on undo"
        );
        assert!(
            !dir.join("renamed.txt").exists(),
            "renamed dest must be deleted on undo"
        );

        // Commit 1 edits `a.rs`; redundant baseline for `a.rs` is skipped (`None`).
        let mut w1 = BTreeMap::new();
        w1.insert("a.rs".into(), b"fn a() {}".to_vec());
        std::fs::write(dir.join("a.rs"), b"fn a() {}")?;
        l.commit_layerfs_patch(
            &LayerFsPatch {
                session_id: "s1".into(),
                worker_id: "w1".into(),
                write_paths: vec!["*".into()],
                read_set: BTreeSet::new(),
                writes: w1,
                deletes: BTreeSet::new(),
                conflict_policy: ConflictPolicy::Refuse,
            },
            &BTreeMap::new(),
        )?;
        let mut dup_base = BTreeMap::new();
        dup_base.insert("a.rs".into(), Some(b"fn a() {}".to_vec()));
        assert!(l.record_baseline_commit("s1", "w1", &dup_base)?.is_none());

        // Commit 2 records baseline for `b.rs` (merging `a.rs`), creates `b.rs`, then rewinds:
        // `a.rs` MUST remain intact while `b.rs` is deleted.
        let mut b2 = BTreeMap::new();
        b2.insert("b.rs".into(), None);
        let base_c2 = l
            .record_baseline_commit("s1", "w1", &b2)?
            .ok_or_else(|| EviternError::Runtime("expected baseline commit 2".into()))?;
        std::fs::write(dir.join("b.rs"), b"fn b() {}")?;
        l.rewind_to_commit(&base_c2.commit_id, &dir)?;
        assert_eq!(std::fs::read(dir.join("a.rs"))?, b"fn a() {}");
        assert!(!dir.join("b.rs").exists());

        // Post-delete CAS commit removes `a.rs` so rewinding to it does NOT resurrect `a.rs`.
        let del_c = l.commit_layerfs_patch(
            &LayerFsPatch {
                session_id: "s1".into(),
                worker_id: "w1".into(),
                write_paths: vec!["*".into()],
                read_set: BTreeSet::from(["a.rs".into()]),
                writes: BTreeMap::new(),
                deletes: BTreeSet::from(["a.rs".into()]),
                conflict_policy: ConflictPolicy::Refuse,
            },
            &BTreeMap::new(),
        )?;
        std::fs::remove_file(dir.join("a.rs"))?;
        l.rewind_to_commit(&del_c.commit_id, &dir)?;
        assert!(!dir.join("a.rs").exists());

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn fork_session_at_cas_commit_slices_transcript_at_commit_boundary() -> Result<()> {
        let mut l = DurableStepLedger::open_in_memory()?;
        l.admit_session("parent", "req-p", "hdr-p")?;
        l.append_transcript("parent", TranscriptKind::User, "turn 1")?;
        let mut w = BTreeMap::new();
        w.insert("a.rs".into(), b"v1".to_vec());
        let c1 = l.commit_layerfs_patch(
            &LayerFsPatch {
                session_id: "parent".into(),
                worker_id: "w1".into(),
                write_paths: vec!["*".into()],
                read_set: BTreeSet::new(),
                writes: w,
                deletes: BTreeSet::new(),
                conflict_policy: ConflictPolicy::Refuse,
            },
            &BTreeMap::new(),
        )?;
        // Record the ToolResult carrying c1.commit_id, then a same-second post-commit turn.
        l.append_transcript(
            "parent",
            TranscriptKind::ToolResult,
            &format!("{{\"cas_commit_id\":\"{}\"}}", c1.commit_id),
        )?;
        l.append_transcript(
            "parent",
            TranscriptKind::Assistant,
            "same-second turn after commit",
        )?;
        let copied = l.fork_session_at_cas_commit("parent", &c1.commit_id, "fork1", "req-f1")?;
        assert_eq!(copied, 2);
        let tr = l.load_session_transcript("fork1")?;
        assert_eq!(tr.len(), 2);
        assert_eq!(tr[0].body, "turn 1");
        assert!(tr[1].body.contains(&c1.commit_id));
        Ok(())
    }

    #[test]
    fn recall_session_history_supports_id_range_keyword_and_utf8_budget() -> Result<()> {
        let mut l = DurableStepLedger::open_in_memory()?;
        assert_eq!(l.latest_transcript_id("s1")?, 0);
        let e1 = l.append_transcript("s1", TranscriptKind::User, "check src/optchat.rs")?;
        let e2 = l.append_transcript(
            "s1",
            TranscriptKind::Assistant,
            "ShadowCompactionFsm cas_commit_id=deadbeef café",
        )?;
        let e3 = l.append_transcript("s1", TranscriptKind::ToolResult, "other session detail")?;
        let _ = l.append_transcript("s2", TranscriptKind::User, "cas_commit_id=deadbeef")?;
        assert_eq!(l.latest_transcript_id("s1")?, e3.id);

        // ID range recall
        let ranged = l.recall_session_history("s1", None, Some(e1.id), Some(e2.id), 12, 8_192)?;
        assert_eq!(ranged.len(), 2);
        assert_eq!(ranged[0].id, e1.id);
        assert_eq!(ranged[1].id, e2.id);

        // Case-insensitive keyword recall isolated to session
        let matched = l.recall_session_history("s1", Some("CAS_COMMIT_ID"), None, None, 0, 0)?;
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].id, e2.id);
        assert_eq!(matched[0].body, e2.body);

        // UTF-8 safe byte budget truncation
        let bounded = l.recall_session_history("s1", Some("café"), None, None, 10, 45)?;
        assert_eq!(bounded.len(), 1);
        assert!(bounded[0].body.len() <= 45);
        assert!(bounded[0].body.is_char_boundary(bounded[0].body.len()));
        Ok(())
    }

    #[test]
    fn dream_consolidation_applies_new_update_forget_and_filters_hedges() -> Result<()> {
        let mut l = DurableStepLedger::open_in_memory()?;
        let sc = SecretScrubber::new()?;
        let m1 = l.record_memory("repo", MemoryAction::Promote, "old port 8080", None, "u", 1)?;
        let m2 = l.record_memory(
            "repo",
            MemoryAction::Promote,
            "stale temp note",
            None,
            "u",
            1,
        )?;

        let active = l.active_memory_entries()?;
        assert_eq!(active.len(), 2);
        let prompt = DurableStepLedger::build_dream_consolidation_prompt(
            &active,
            &[("user".into(), "switched port to 9090".into())],
        );
        assert!(prompt.contains(&format!("[m{} repo]", m1.id)));
        assert!(prompt.contains("KNOWN -> TOOLS -> PATTERN -> OP"));

        let ops = format!(
            "KNOWN: port changed\n\
             OP:\n\
             UPDATE|m{}|repo|port is now 9090\n\
             FORGET|m{}\n\
             NEW|build|cargo test --offline passes\n\
             NEW|spec|this may have been a flaky test\n\
             FORGET|99999\n\
             LEAVE\n",
            m1.id, m2.id
        );
        let applied = l.apply_dream_ops(&ops, 2, &sc)?;
        assert_eq!(applied, 3);

        let (_, view) = l.materialize_memory_snapshot()?;
        assert!(view.contains("port is now 9090"));
        assert!(view.contains("cargo test --offline passes"));
        assert!(!view.contains("old port 8080"));
        assert!(!view.contains("stale temp note"));
        assert!(!view.contains("flaky test"));
        Ok(())
    }
}
