use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::error::{EviternError, Result};
use crate::{canonical_rel_path, hex_lower, is_path_allowed, now_rfc3339, unique_id};

pub const WORKING_LEDGER_TOKEN_CAP: usize = 500;
pub const WORKING_LEDGER_ENTRY_LIMIT: usize = 40;

macro_rules! str_enum {
    ($name:ident { $($var:ident => $str:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($var),+ }
        impl $name {
            pub fn as_str(self) -> &'static str { match self { $(Self::$var => $str),+ } }
            pub fn parse(s: &str) -> Result<Self> {
                match s { $($str => Ok(Self::$var),)+ o => Err(EviternError::Runtime(format!("unknown {}: {o}", stringify!($name)))) }
            }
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

/// Cooldown-persistent window-frozen memory epoch state (fixes INV-04).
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
        match self {
            Self::Frozen {
                active_epoch,
                snapshot_hash,
                rendered_view,
                last_dream_epoch_secs,
            } => {
                if last_dream_epoch_secs > 0
                    && now_secs.saturating_sub(last_dream_epoch_secs) < cooldown_s
                {
                    return Err(EviternError::CooldownActive {
                        remaining_s: cooldown_s
                            .saturating_sub(now_secs.saturating_sub(last_dream_epoch_secs)),
                    });
                }
                Ok(Self::Dreaming {
                    active_epoch,
                    snapshot_hash,
                    rendered_view,
                    last_dream_epoch_secs: now_secs,
                })
            }
            o => Err(EviternError::InvalidTransition {
                from: format!("{o:?}"),
                to: "Dreaming".into(),
            }),
        }
    }
    pub fn stage_next_snapshot(
        self,
        next_snapshot_hash: String,
        next_rendered_view: String,
    ) -> Result<Self> {
        match self {
            Self::Dreaming {
                active_epoch,
                snapshot_hash,
                rendered_view,
                last_dream_epoch_secs,
            } => Ok(Self::SwapReady {
                active_epoch,
                snapshot_hash,
                rendered_view,
                next_snapshot_hash,
                next_rendered_view,
                last_dream_epoch_secs,
            }),
            o => Err(EviternError::InvalidTransition {
                from: format!("{o:?}"),
                to: "SwapReady".into(),
            }),
        }
    }
    pub fn commit_epoch_swap(self, next_epoch: u64) -> Result<Self> {
        match self {
            Self::SwapReady {
                active_epoch,
                next_snapshot_hash,
                next_rendered_view,
                last_dream_epoch_secs,
                ..
            } if next_epoch > active_epoch => Ok(Self::Frozen {
                active_epoch: next_epoch,
                snapshot_hash: next_snapshot_hash,
                rendered_view: next_rendered_view,
                last_dream_epoch_secs,
            }),
            o => Err(EviternError::InvalidTransition {
                from: format!("{o:?}"),
                to: format!("Frozen({next_epoch})"),
            }),
        }
    }
    pub fn advance_epoch_lockstep(self, next_epoch: u64) -> Result<Self> {
        if next_epoch <= self.active_epoch() {
            return Err(EviternError::InvalidTransition {
                from: format!("epoch({})", self.active_epoch()),
                to: format!("epoch({next_epoch})"),
            });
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
    pub conflict_policy: ConflictPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CasCommitReceipt {
    pub commit_id: String,
    pub tree_hash: String,
    pub files_committed: Vec<String>,
}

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

/// Single-writer SQLite WAL (`synchronous=FULL`) ledger unifying durability, working ledger, memory, and LayerFS CAS.
pub struct DurableStepLedger {
    conn: Connection,
    db_path: Option<PathBuf>,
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
            std::fs::create_dir_all(p)?;
        }
        Self::init(Connection::open(path)?, Some(path.to_path_buf()))
    }
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?, None)
    }

    fn init(conn: Connection, db_path: Option<PathBuf>) -> Result<Self> {
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON;")?;
        conn.execute_batch(SCHEMA_SQL)?;
        Ok(Self { conn, db_path })
    }

    pub fn verify_integrity(&self) -> Result<bool> {
        Ok(self
            .conn
            .query_row("PRAGMA integrity_check;", [], |r| r.get::<_, String>(0))?
            .eq_ignore_ascii_case("ok"))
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
        let existing = tx
            .prepare_cached("SELECT session_id, phase FROM sessions WHERE request_id = ?1")?
            .query_row(params![request_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?;
        if let Some((sid, pr)) = existing {
            tx.commit()?;
            return Ok((sid, TaskPhase::parse(&pr)?));
        }
        let now = now_rfc3339();
        tx.prepare_cached("INSERT INTO sessions(session_id, request_id, phase, epoch_id, prefix_sha256, created_at, updated_at) VALUES(?1,?2,?3,1,?4,?5,?5)")?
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

    pub fn append_transcript(
        &mut self,
        session_id: &str,
        kind: TranscriptKind,
        body: &str,
    ) -> Result<TranscriptEntry> {
        let (now, blen) = (now_rfc3339(), body.len());
        self.conn.prepare_cached("INSERT INTO transcript(session_id, kind, body, byte_len, created_at) VALUES(?1,?2,?3,?4,?5)")?
            .execute(params![session_id, kind.as_str(), body, blen as i64, now])?;
        Ok(TranscriptEntry {
            id: self.conn.last_insert_rowid(),
            session_id: session_id.into(),
            kind,
            body: body.into(),
            byte_len: blen,
            created_at: now,
        })
    }

    /// Durable intent log for tool effects; rejects Uncertain replay AND duplicate in-flight Unsafe effects (INV-02).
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
                ToolEffectState::Running if ex.replay_policy == ReplayPolicy::Unsafe => {
                    Err(EviternError::EffectAlreadyInFlight {
                        call_id: ex.call_id,
                    })
                }
                _ => Ok(ex),
            };
        }
        let now = now_rfc3339();
        tx.prepare_cached("INSERT INTO tool_effects(call_id, session_id, tool_name, args_json, replay_policy, state, result_json, cas_commit_id, created_at, updated_at) VALUES(?1,?2,?3,?4,?5,?6,NULL,NULL,?7,?7)")?
            .execute(params![call_id, session_id, tool_name, args_json, replay_policy.as_str(), ToolEffectState::Running.as_str(), now])?;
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
        let Some(cur) = load_effect_tx(&tx, call_id)? else {
            return Err(EviternError::InvalidTransition {
                from: "Missing".into(),
                to: new_state.as_str().into(),
            });
        };
        if cur.state != ToolEffectState::Running {
            return Err(EviternError::InvalidTransition {
                from: cur.state.as_str().into(),
                to: new_state.as_str().into(),
            });
        }
        let now = now_rfc3339();
        tx.prepare_cached("UPDATE tool_effects SET state=?1, result_json=?2, cas_commit_id=?3, updated_at=?4 WHERE call_id=?5")?
            .execute(params![new_state.as_str(), result_json, cas_commit_id, now, call_id])?;
        if let Some((sid, kind, body)) = transcript_append {
            tx.prepare_cached("INSERT INTO transcript(session_id, kind, body, byte_len, created_at) VALUES(?1,?2,?3,?4,?5)")?
                .execute(params![sid, kind.as_str(), body, body.len() as i64, now])?;
        }
        tx.commit()?;
        Ok(ToolEffect {
            state: new_state,
            result_json: result_json.map(ToOwned::to_owned),
            cas_commit_id: cas_commit_id.map(ToOwned::to_owned),
            ..cur
        })
    }

    pub fn recover_interrupted_effects(
        &mut self,
        session_id: &str,
        classify: impl Fn(&str) -> ReplayPolicy,
    ) -> Result<(Vec<ToolEffect>, Vec<ToolEffect>)> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let running: Vec<ToolEffect> = {
            let mut stmt = tx.prepare_cached("SELECT call_id, session_id, tool_name, args_json, replay_policy, state, result_json, cas_commit_id FROM tool_effects WHERE session_id=?1 AND state='running' ORDER BY rowid ASC")?;
            stmt.query_map(params![session_id], row_to_effect)?
                .collect::<std::result::Result<Vec<_>, _>>()?
                .into_iter()
                .collect::<Result<Vec<_>>>()?
        };
        let (mut replayable, mut uncertain, now) = (Vec::new(), Vec::new(), now_rfc3339());
        for mut e in running {
            let eff = if e.replay_policy == ReplayPolicy::Unsafe {
                ReplayPolicy::Unsafe
            } else {
                classify(&e.tool_name)
            };
            if eff == ReplayPolicy::Safe {
                replayable.push(e);
            } else {
                let res = serde_json::json!({"status": "uncertain", "reason": "interrupted non-idempotent effect; never replayed"}).to_string();
                tx.prepare_cached("UPDATE tool_effects SET state='uncertain', result_json=?1, updated_at=?2 WHERE call_id=?3")?.execute(params![res, now, e.call_id])?;
                e.state = ToolEffectState::Uncertain;
                e.result_json = Some(res);
                uncertain.push(e);
            }
        }
        tx.commit()?;
        Ok((replayable, uncertain))
    }

    /// Appends a working-ledger entry validating `supersedes_id` belongs to `session_id` (fixes INV-03).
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
            let ok: Option<i64> = tx.prepare_cached("SELECT id FROM working_ledger WHERE id=?1 AND session_id=?2 AND closed_reason IS NULL")?
                .query_row(params![sup, session_id], |r| r.get(0)).optional()?;
            if ok.is_none() {
                return Err(EviternError::InvalidTransition {
                    from: format!("missing/closed working_ledger #{sup}"),
                    to: "supersede".into(),
                });
            }
            tx.prepare_cached("UPDATE working_ledger SET closed_reason=?1 WHERE id=?2")?
                .execute(params![closed_reason.unwrap_or("superseded"), sup])?;
        }
        let (cnt, cur_tok): (i64, i64) = tx.prepare_cached("SELECT COUNT(*), COALESCE(SUM(est_tokens),0) FROM working_ledger WHERE session_id=?1 AND closed_reason IS NULL")?
            .query_row(params![session_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        if closed_reason.is_none() {
            if cnt as usize >= WORKING_LEDGER_ENTRY_LIMIT {
                return Err(EviternError::BudgetExceeded {
                    kind: "working_ledger_entries".into(),
                    limit: WORKING_LEDGER_ENTRY_LIMIT.to_string(),
                    observed: (cnt + 1).to_string(),
                });
            }
            if cur_tok as usize + est > WORKING_LEDGER_TOKEN_CAP {
                return Err(EviternError::BudgetExceeded {
                    kind: "working_ledger_tokens".into(),
                    limit: WORKING_LEDGER_TOKEN_CAP.to_string(),
                    observed: (cur_tok as usize + est).to_string(),
                });
            }
        }
        tx.prepare_cached("INSERT INTO working_ledger(session_id, kind, body, expiry_condition, supersedes_id, closed_reason, est_tokens, created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)")?
            .execute(params![session_id, kind.as_str(), body, expiry_condition, supersedes_id, closed_reason, est as i64, now_rfc3339()])?;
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
        let mut stmt = self.conn.prepare_cached("SELECT id, session_id, kind, body, expiry_condition, supersedes_id, closed_reason, est_tokens FROM working_ledger WHERE session_id=?1 AND closed_reason IS NULL ORDER BY id ASC")?;
        stmt.query_map(params![session_id], |r| {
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
        let open = self.open_working_ledger(session_id)?;
        let mut out = String::from("<working_ledger>\n");
        for e in &open {
            out.push_str(&format!("- [#{} {}] {}\n", e.id, e.kind.as_str(), e.body));
        }
        out.push_str("</working_ledger>");
        Ok(out)
    }

    /// Appends a memory event validating tombstone target exists (fixes INV-03).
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
            let Some(tid) = target_id else {
                return Err(EviternError::InvalidTransition {
                    from: "missing target_id".into(),
                    to: "tombstone".into(),
                });
            };
            let ex: Option<i64> = self
                .conn
                .prepare_cached("SELECT id FROM memory_events WHERE id=?1 AND action!='tombstone'")?
                .query_row(params![tid], |r| r.get(0))
                .optional()?;
            if ex.is_none() {
                return Err(EviternError::InvalidTransition {
                    from: format!("missing memory #{tid}"),
                    to: "tombstone".into(),
                });
            }
        }
        self.conn.prepare_cached("INSERT INTO memory_events(scope, action, content, target_id, provenance, epoch_id, created_at) VALUES(?1,?2,?3,?4,?5,?6,?7)")?
            .execute(params![scope, action.as_str(), content, target_id, provenance, epoch_id as i64, now_rfc3339()])?;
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

    pub fn materialize_memory_snapshot(&self) -> Result<(String, String)> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, scope, action, content, target_id FROM memory_events ORDER BY id ASC",
        )?;
        let mut alive: BTreeMap<i64, (String, String)> = BTreeMap::new();
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<i64>>(4)?,
            ))
        })? {
            let (id, sc, act, body, tid) = row?;
            match MemoryAction::parse(&act)? {
                MemoryAction::Tombstone => {
                    if let Some(t) = tid {
                        alive.remove(&t);
                    }
                }
                MemoryAction::Promote | MemoryAction::Consolidate => {
                    if let Some(t) = tid {
                        alive.remove(&t);
                    }
                    alive.insert(id, (sc, body));
                }
            }
        }
        let mut view = String::from("<frozen_memory_view>\n");
        for (id, (sc, body)) in &alive {
            view.push_str(&format!("- [m{id} {sc}] {body}\n"));
        }
        view.push_str("</frozen_memory_view>");
        let h = blake3::hash(view.as_bytes());
        Ok((hex_lower(h.as_bytes()), view))
    }

    /// Atomic LayerFS BLAKE3 CAS commit with canonical path confinement (fixes INV-01).
    pub fn commit_layerfs_patch(
        &mut self,
        patch: &LayerFsPatch,
        base_hashes: &BTreeMap<String, Option<String>>,
    ) -> Result<CasCommitReceipt> {
        let mut norm_reads = BTreeSet::new();
        for r in &patch.read_set {
            norm_reads.insert(canonical_rel_path(r)?);
        }
        let mut norm_bases = BTreeMap::new();
        for (k, v) in base_hashes {
            norm_bases.insert(canonical_rel_path(k)?, v.clone());
        }
        let mut norm_writes = BTreeMap::new();
        for (raw, bytes) in &patch.writes {
            let p = canonical_rel_path(raw)?;
            if !is_path_allowed(&p, &patch.write_paths) {
                return Err(EviternError::WritePathDenied { path: raw.clone() });
            }
            if norm_writes.insert(p.clone(), bytes.as_slice()).is_some() {
                return Err(EviternError::LayerFsConflict {
                    path: p,
                    detail: "duplicate canonical path in patch".into(),
                });
            }
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut committed = Vec::with_capacity(norm_writes.len());
        let mut hashed = Vec::with_capacity(norm_writes.len());
        for (p, bytes) in &norm_writes {
            let cur: Option<String> = tx
                .prepare_cached("SELECT blake3 FROM cas_files WHERE path=?1")?
                .query_row(params![p], |r| r.get(0))
                .optional()?;
            if cur.is_some() && !norm_reads.contains(p) {
                return Err(EviternError::LayerFsConflict {
                    path: p.clone(),
                    detail: "read-before-write required for existing file".into(),
                });
            }
            if patch.conflict_policy == ConflictPolicy::Refuse
                && let Some(exp) = norm_bases.get(p)
                && exp != &cur
            {
                return Err(EviternError::LayerFsConflict {
                    path: p.clone(),
                    detail: format!("base hash drift: expected {exp:?}, current {cur:?}"),
                });
            }
            let h = blake3::hash(bytes);
            hashed.push((p.as_str(), *bytes, hex_lower(h.as_bytes())));
        }
        let (cid, now) = (unique_id(), now_rfc3339());
        let mut th = blake3::Hasher::new();
        for (p, bytes, hex) in &hashed {
            tx.prepare_cached("INSERT OR IGNORE INTO cas_blobs(blake3, content) VALUES(?1,?2)")?
                .execute(params![hex, *bytes])?;
            tx.prepare_cached("INSERT INTO cas_files(path, blake3, commit_id, updated_at) VALUES(?1,?2,?3,?4) ON CONFLICT(path) DO UPDATE SET blake3=excluded.blake3, commit_id=excluded.commit_id, updated_at=excluded.updated_at")?
                .execute(params![*p, hex, cid, now])?;
            th.update(p.as_bytes());
            th.update(b":");
            th.update(hex.as_bytes());
            th.update(b"\n");
            committed.push((*p).to_owned());
        }
        let tree_hash = hex_lower(th.finalize().as_bytes());
        tx.prepare_cached("INSERT INTO cas_commits(commit_id, session_id, worker_id, tree_hash, files_json, created_at) VALUES(?1,?2,?3,?4,?5,?6)")?
            .execute(params![cid, patch.session_id, patch.worker_id, tree_hash, serde_json::to_string(&committed)?, now])?;
        tx.commit()?;
        Ok(CasCommitReceipt {
            commit_id: cid,
            tree_hash,
            files_committed: committed,
        })
    }

    pub fn read_cas_file(&self, path: &str) -> Result<Option<(String, Vec<u8>)>> {
        let p = canonical_rel_path(path)?;
        Ok(self.conn.prepare_cached("SELECT f.blake3, b.content FROM cas_files f JOIN cas_blobs b ON f.blake3=b.blake3 WHERE f.path=?1")?
            .query_row(params![p], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    }
}

fn row_to_effect(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<ToolEffect>> {
    let (cid, sid, tn, aj, rp, st, rj, cc): (
        String,
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
    ) = (
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
    );
    Ok((|| {
        Ok(ToolEffect {
            call_id: cid,
            session_id: sid,
            tool_name: tn,
            args_json: aj,
            replay_policy: ReplayPolicy::parse(&rp)?,
            state: ToolEffectState::parse(&st)?,
            result_json: rj,
            cas_commit_id: cc,
        })
    })())
}

fn load_effect_tx(tx: &rusqlite::Transaction<'_>, call_id: &str) -> Result<Option<ToolEffect>> {
    tx.prepare_cached("SELECT call_id, session_id, tool_name, args_json, replay_policy, state, result_json, cas_commit_id FROM tool_effects WHERE call_id=?1")?
        .query_row(params![call_id], row_to_effect).optional()?.transpose()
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
        w.insert("src/a.rs".into(), b"v1".to_vec());
        let p = LayerFsPatch {
            session_id: "s".into(),
            worker_id: "w".into(),
            write_paths: vec!["src".into()],
            read_set: BTreeSet::new(),
            writes: w,
            conflict_policy: ConflictPolicy::Refuse,
        };
        let _ = l.commit_layerfs_patch(&p, &BTreeMap::new())?;
        assert!(l.commit_layerfs_patch(&p, &BTreeMap::new()).is_err());
        let mut alias = BTreeMap::new();
        alias.insert("src//a.rs".into(), b"v2".to_vec());
        assert!(
            l.commit_layerfs_patch(&LayerFsPatch { writes: alias, ..p }, &BTreeMap::new())
                .is_err()
        );
        Ok(())
    }
}
