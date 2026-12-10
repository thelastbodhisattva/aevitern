use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{EviternError, Result};
use crate::scrubber::SecretScrubber;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskPhase {
    Admitted,
    Active,
    Compacting,
    Verifying,
    Completed,
    Failed,
    Cancelled,
}

impl TaskPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admitted => "admitted",
            Self::Active => "active",
            Self::Compacting => "compacting",
            Self::Verifying => "verifying",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "admitted" => Ok(Self::Admitted),
            "active" => Ok(Self::Active),
            "compacting" => Ok(Self::Compacting),
            "verifying" => Ok(Self::Verifying),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(EviternError::Config(format!(
                "unknown task phase '{other}'"
            ))),
        }
    }

    pub fn transition(self, next: Self) -> Result<Self> {
        let valid = match (self, next) {
            (Self::Admitted, Self::Active | Self::Cancelled | Self::Failed) => true,
            (
                Self::Active,
                Self::Compacting
                | Self::Verifying
                | Self::Completed
                | Self::Failed
                | Self::Cancelled,
            ) => true,
            (Self::Compacting, Self::Active | Self::Failed | Self::Cancelled) => true,
            (Self::Verifying, Self::Active | Self::Completed | Self::Failed | Self::Cancelled) => {
                true
            }
            (Self::Completed | Self::Failed | Self::Cancelled, _) => false,
            _ => false,
        };
        if valid {
            Ok(next)
        } else {
            Err(EviternError::InvalidTransition {
                machine: "TaskPhase",
                from: self.as_str().to_owned(),
                to: next.as_str().to_owned(),
            })
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayPolicy {
    Safe,
    Unsafe,
}

impl ReplayPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Safe => "safe",
            Self::Unsafe => "unsafe",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "safe" => Ok(Self::Safe),
            "unsafe" => Ok(Self::Unsafe),
            other => Err(EviternError::Config(format!(
                "unknown replay policy '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolEffectState {
    Pending,
    Running,
    Succeeded,
    Failed,
    Uncertain,
}

impl ToolEffectState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Uncertain => "uncertain",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "uncertain" => Ok(Self::Uncertain),
            other => Err(EviternError::Config(format!(
                "unknown effect state '{other}'"
            ))),
        }
    }

    pub fn transition(self, next: Self) -> Result<Self> {
        let valid = matches!(
            (self, next),
            (Self::Pending, Self::Running | Self::Failed)
                | (
                    Self::Running,
                    Self::Succeeded | Self::Failed | Self::Uncertain
                )
        );
        if valid {
            Ok(next)
        } else {
            Err(EviternError::InvalidTransition {
                machine: "ToolEffectState",
                from: self.as_str().to_owned(),
                to: next.as_str().to_owned(),
            })
        }
    }
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptKind {
    User,
    Assistant,
    ToolCall,
    ToolResult,
    SubagentWork,
    Notice,
}

impl TranscriptKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::ToolCall => "tool_call",
            Self::ToolResult => "tool_result",
            Self::SubagentWork => "subagent_work",
            Self::Notice => "notice",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "user" => Ok(Self::User),
            "assistant" => Ok(Self::Assistant),
            "tool_call" => Ok(Self::ToolCall),
            "tool_result" => Ok(Self::ToolResult),
            "subagent_work" => Ok(Self::SubagentWork),
            "notice" => Ok(Self::Notice),
            other => Err(EviternError::Config(format!(
                "unknown transcript kind '{other}'"
            ))),
        }
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerEntryKind {
    Constraint,
    Correction,
    OpenQuestion,
}

impl LedgerEntryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Constraint => "constraint",
            Self::Correction => "correction",
            Self::OpenQuestion => "open_question",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "constraint" => Ok(Self::Constraint),
            "correction" => Ok(Self::Correction),
            "open_question" => Ok(Self::OpenQuestion),
            other => Err(EviternError::Config(format!(
                "unknown ledger kind '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkingLedgerEntry {
    pub id: i64,
    pub session_id: String,
    pub kind: LedgerEntryKind,
    pub body: String,
    pub expiry_condition: Option<String>,
    pub supersedes_id: Option<i64>,
    pub closed_reason: Option<String>,
    pub est_tokens: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryAction {
    Promote,
    Tombstone,
    Supersede,
}

impl MemoryAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Promote => "promote",
            Self::Tombstone => "tombstone",
            Self::Supersede => "supersede",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "promote" => Ok(Self::Promote),
            "tombstone" => Ok(Self::Tombstone),
            "supersede" => Ok(Self::Supersede),
            other => Err(EviternError::Config(format!(
                "unknown memory action '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: i64,
    pub key: String,
    pub action: MemoryAction,
    pub content: String,
    pub target_id: Option<i64>,
    pub provenance_ref: String,
    pub epoch_id: u64,
}

/// Explicit state machine for cache-safe memory epoch swaps & cooldown-gated `/dream` reflection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemoryEpochState {
    Frozen {
        epoch_id: u64,
        snapshot_hash: String,
        rendered_view: String,
    },
    Dreaming {
        epoch_id: u64,
        snapshot_hash: String,
        rendered_view: String,
        cooldown_until_unix: i64,
    },
    StagedSwap {
        epoch_id: u64,
        current_snapshot_hash: String,
        current_rendered_view: String,
        next_epoch_id: u64,
        next_snapshot_hash: String,
        next_rendered_view: String,
    },
}

impl MemoryEpochState {
    pub fn active_rendered_view(&self) -> &str {
        match self {
            Self::Frozen { rendered_view, .. }
            | Self::Dreaming { rendered_view, .. }
            | Self::StagedSwap {
                current_rendered_view: rendered_view,
                ..
            } => rendered_view,
        }
    }

    pub fn active_epoch(&self) -> u64 {
        match self {
            Self::Frozen { epoch_id, .. }
            | Self::Dreaming { epoch_id, .. }
            | Self::StagedSwap { epoch_id, .. } => *epoch_id,
        }
    }

    pub fn start_dream(self, now_unix: i64, cooldown_secs: i64) -> Result<Self> {
        match self {
            Self::Frozen {
                epoch_id,
                snapshot_hash,
                rendered_view,
            } => Ok(Self::Dreaming {
                epoch_id,
                snapshot_hash,
                rendered_view,
                cooldown_until_unix: now_unix.saturating_add(cooldown_secs),
            }),
            other => Err(EviternError::InvalidTransition {
                machine: "MemoryEpochState",
                from: format!("{other:?}"),
                to: "Dreaming".to_owned(),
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
                epoch_id,
                snapshot_hash,
                rendered_view,
                ..
            } => Ok(Self::StagedSwap {
                epoch_id,
                current_snapshot_hash: snapshot_hash,
                current_rendered_view: rendered_view,
                next_epoch_id: epoch_id.saturating_add(1),
                next_snapshot_hash,
                next_rendered_view,
            }),
            other => Err(EviternError::InvalidTransition {
                machine: "MemoryEpochState",
                from: format!("{other:?}"),
                to: "StagedSwap".to_owned(),
            }),
        }
    }

    /// Activates the staged snapshot strictly at an epoch/compaction boundary (0 mid-window KV misses).
    pub fn apply_boundary_swap(self) -> Result<Self> {
        match self {
            Self::StagedSwap {
                next_epoch_id,
                next_snapshot_hash,
                next_rendered_view,
                ..
            } => Ok(Self::Frozen {
                epoch_id: next_epoch_id,
                snapshot_hash: next_snapshot_hash,
                rendered_view: next_rendered_view,
            }),
            other => Err(EviternError::InvalidTransition {
                machine: "MemoryEpochState",
                from: format!("{other:?}"),
                to: "Frozen(swapped)".to_owned(),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    Refuse,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerBranch {
    pub name: String,
    pub head_commit_id: Option<String>,
    pub write_paths: Vec<String>,
    pub conflict_policy: ConflictPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CasCommit {
    pub commit_id: String,
    pub branch: String,
    pub parent_commit_id: Option<String>,
    pub files: BTreeMap<String, String>,
    pub created_at: String,
}

/// Single-commit SQLite WAL substrate unifying `pi-durable` (`DurableStepLedger`),
/// lossless transcript log, compaction-persistent `working_ledger`, append-only memory
/// provenance, and `LayerFS` BLAKE3 CAS snapshots/branches. Zero nested mutexes.
pub struct DurableStepLedger {
    conn: Connection,
    scrubber: SecretScrubber,
    read_paths: BTreeSet<String>,
}

impl std::fmt::Debug for DurableStepLedger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DurableStepLedger")
            .field("read_paths_count", &self.read_paths.len())
            .finish()
    }
}

pub type CasWriteArg<'a> = (&'a str, Option<&'a str>, &'a BTreeMap<String, Vec<u8>>);

impl DurableStepLedger {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        Self::init_conn(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init_conn(conn)
    }

    fn init_conn(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_millis(5_000))?;
        conn.execute_batch(SCHEMA_SQL)?;
        Ok(Self {
            conn,
            scrubber: SecretScrubber::new()?,
            read_paths: BTreeSet::new(),
        })
    }

    pub fn verify_integrity(&self) -> Result<bool> {
        let result: String = self
            .conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
        Ok(result.eq_ignore_ascii_case("ok"))
    }

    /// Idempotent session & task admission (single WAL transaction).
    pub fn admit_session(
        &mut self,
        session_id: &str,
        request_id: &str,
        prefix_sha256: &str,
    ) -> Result<(String, TaskPhase)> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some((existing_id, phase_raw)) = tx
            .query_row(
                "SELECT session_id, phase FROM sessions WHERE request_id = ?1",
                params![request_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        {
            tx.commit()?;
            return Ok((existing_id, TaskPhase::parse(&phase_raw)?));
        }
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "INSERT INTO sessions(session_id, request_id, phase, epoch_id, prefix_sha256, created_at, updated_at)
             VALUES (?1, ?2, ?3, 1, ?4, ?5, ?5)",
            params![session_id, request_id, TaskPhase::Admitted.as_str(), prefix_sha256, now],
        )?;
        tx.commit()?;
        Ok((session_id.to_owned(), TaskPhase::Admitted))
    }

    pub fn transition_phase(&mut self, session_id: &str, next: TaskPhase) -> Result<TaskPhase> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current_raw: String = tx.query_row(
            "SELECT phase FROM sessions WHERE session_id = ?1",
            params![session_id],
            |r| r.get(0),
        )?;
        let current = TaskPhase::parse(&current_raw)?;
        let validated = current.transition(next)?;
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "UPDATE sessions SET phase = ?1, updated_at = ?2 WHERE session_id = ?3",
            params![validated.as_str(), now, session_id],
        )?;
        tx.commit()?;
        Ok(validated)
    }

    pub fn session_prefix_sha256(&self, session_id: &str) -> Result<String> {
        let hash: String = self.conn.query_row(
            "SELECT prefix_sha256 FROM sessions WHERE session_id = ?1",
            params![session_id],
            |r| r.get(0),
        )?;
        Ok(hash)
    }

    pub fn update_session_prefix_sha256(
        &mut self,
        session_id: &str,
        epoch_id: u64,
        hash: &str,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE sessions SET epoch_id = ?1, prefix_sha256 = ?2, updated_at = ?3 WHERE session_id = ?4",
            params![i64::try_from(epoch_id).unwrap_or(i64::MAX), hash, now, session_id],
        )?;
        Ok(())
    }

    /// Append-only lossless transcript persistence (scrubbed before disk).
    pub fn append_transcript(
        &mut self,
        session_id: &str,
        kind: TranscriptKind,
        raw_body: &str,
    ) -> Result<TranscriptEntry> {
        let body = self.scrubber.scrub(raw_body);
        let byte_len = body.len();
        let now = Utc::now().to_rfc3339();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO transcript_entries(session_id, kind, body, byte_len, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![session_id, kind.as_str(), body, byte_len as i64, now],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(TranscriptEntry {
            id,
            session_id: session_id.to_owned(),
            kind,
            body,
            byte_len,
            created_at: now,
        })
    }

    pub fn read_transcript(&self, session_id: &str) -> Result<Vec<TranscriptEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, kind, body, byte_len, created_at
             FROM transcript_entries WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, sid, kind_raw, body, byte_len, created_at) = row?;
            out.push(TranscriptEntry {
                id,
                session_id: sid,
                kind: TranscriptKind::parse(&kind_raw)?,
                body,
                byte_len: usize::try_from(byte_len).unwrap_or(0),
                created_at,
            });
        }
        Ok(out)
    }

    /// Pre-execution intent commit (`Pending -> Running`) strictly BEFORE executing external side effects.
    pub fn begin_tool_effect(
        &mut self,
        session_id: &str,
        call_id: &str,
        tool_name: &str,
        args_json: &str,
        replay_policy: ReplayPolicy,
    ) -> Result<ToolEffect> {
        let clean_args = self.scrubber.scrub(args_json);
        let now = Utc::now().to_rfc3339();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(existing) = load_effect_tx(&tx, call_id)? {
            tx.commit()?;
            if existing.state == ToolEffectState::Uncertain {
                return Err(EviternError::UncertainEffectNoReplay {
                    tool: existing.tool_name,
                    call_id: existing.call_id,
                });
            }
            return Ok(existing);
        }
        let state = ToolEffectState::Pending.transition(ToolEffectState::Running)?;
        tx.execute(
            "INSERT INTO tool_effects(call_id, session_id, tool_name, args_json, replay_policy, state, result_json, cas_commit_id, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL, ?7)",
            params![call_id, session_id, tool_name, clean_args, replay_policy.as_str(), state.as_str(), now],
        )?;
        tx.commit()?;
        Ok(ToolEffect {
            call_id: call_id.to_owned(),
            session_id: session_id.to_owned(),
            tool_name: tool_name.to_owned(),
            args_json: clean_args,
            replay_policy,
            state,
            result_json: None,
            cas_commit_id: None,
        })
    }

    /// Atomically settles a tool effect (`Running -> Succeeded | Failed | Uncertain`), optionally
    /// committing a `LayerFS` CAS snapshot + branch head advance AND transcript record in ONE SQLite WAL tx.
    pub fn settle_tool_effect(
        &mut self,
        call_id: &str,
        target_state: ToolEffectState,
        result_json: Option<&str>,
        cas_write: Option<CasWriteArg<'_>>,
        transcript_append: Option<(&str, TranscriptKind, &str)>,
    ) -> Result<ToolEffect> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = load_effect_tx(&tx, call_id)?.ok_or_else(|| {
            EviternError::Runtime(format!("unknown tool effect call_id '{call_id}'"))
        })?;
        let next_state = existing.state.transition(target_state)?;
        let clean_result = result_json.map(|s| self.scrubber.scrub(s));
        let now = Utc::now().to_rfc3339();

        let cas_commit_id = if let Some((branch_name, expected_head, files)) = cas_write {
            Some(commit_layerfs_tx(
                &tx,
                &self.read_paths,
                branch_name,
                expected_head,
                files,
                &now,
            )?)
        } else {
            None
        };

        if let Some((sid, kind, body)) = transcript_append {
            let clean_body = self.scrubber.scrub(body);
            tx.execute(
                "INSERT INTO transcript_entries(session_id, kind, body, byte_len, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![sid, kind.as_str(), clean_body, clean_body.len() as i64, now],
            )?;
        }

        tx.execute(
            "UPDATE tool_effects SET state = ?1, result_json = ?2, cas_commit_id = ?3, updated_at = ?4
             WHERE call_id = ?5",
            params![next_state.as_str(), clean_result, cas_commit_id, now, call_id],
        )?;
        tx.commit()?;
        Ok(ToolEffect {
            state: next_state,
            result_json: clean_result,
            cas_commit_id,
            ..existing
        })
    }

    /// Crash recovery sweep (`pi-durable` v4 rule):
    /// Every `Running` effect is re-runnable ONLY if BOTH stored `replay_policy == Safe`
    /// AND `current_policy(tool_name) == Safe`. Otherwise it settles permanently to `Uncertain`
    /// so non-idempotent side effects are NEVER duplicated after `SIGKILL`.
    pub fn recover_interrupted_effects<F>(
        &mut self,
        session_id: &str,
        current_policy: F,
    ) -> Result<(Vec<ToolEffect>, Vec<ToolEffect>)>
    where
        F: Fn(&str) -> ReplayPolicy,
    {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut stmt = tx.prepare(
            "SELECT call_id, session_id, tool_name, args_json, replay_policy, state, result_json, cas_commit_id
             FROM tool_effects WHERE session_id = ?1 AND state = 'running' ORDER BY rowid ASC",
        )?;
        let rows = stmt.query_map(params![session_id], row_to_effect_tuple)?;
        let mut running = Vec::new();
        for row in rows {
            running.push(tuple_to_effect(row?)?);
        }
        drop(stmt);

        let now = Utc::now().to_rfc3339();
        let mut replayable = Vec::new();
        let mut uncertain = Vec::new();
        for eff in running {
            if eff.replay_policy == ReplayPolicy::Safe
                && current_policy(&eff.tool_name) == ReplayPolicy::Safe
            {
                replayable.push(eff);
            } else {
                let next = eff.state.transition(ToolEffectState::Uncertain)?;
                let msg = serde_json::json!({
                    "ok": false,
                    "error": {
                        "code": "interrupted_uncertain",
                        "message": format!("Tool '{}' was interrupted and may have partially run; automatic replay refused", eff.tool_name)
                    }
                })
                .to_string();
                tx.execute(
                    "UPDATE tool_effects SET state = ?1, result_json = ?2, updated_at = ?3 WHERE call_id = ?4",
                    params![next.as_str(), msg, now, eff.call_id],
                )?;
                uncertain.push(ToolEffect {
                    state: next,
                    result_json: Some(msg),
                    ..eff
                });
            }
        }
        tx.commit()?;
        Ok((replayable, uncertain))
    }

    pub fn get_tool_effect(&self, call_id: &str) -> Result<Option<ToolEffect>> {
        let row = self
            .conn
            .query_row(
                "SELECT call_id, session_id, tool_name, args_json, replay_policy, state, result_json, cas_commit_id
                 FROM tool_effects WHERE call_id = ?1",
                params![call_id],
                row_to_effect_tuple,
            )
            .optional()?;
        match row {
            Some(t) => Ok(Some(tuple_to_effect(t)?)),
            None => Ok(None),
        }
    }

    /// Append-only `working_ledger` (zero hard DELETE), hard-capped at `<= max_tokens` (<= 500).
    #[expect(
        clippy::too_many_arguments,
        reason = "append-only working ledger fields"
    )]
    pub fn append_working_ledger(
        &mut self,
        session_id: &str,
        kind: LedgerEntryKind,
        raw_body: &str,
        expiry_condition: Option<&str>,
        supersedes_id: Option<i64>,
        closed_reason: Option<&str>,
        max_tokens: usize,
    ) -> Result<WorkingLedgerEntry> {
        let cap = max_tokens.min(500);
        let body = self.scrubber.scrub(raw_body);
        let est_tokens = estimate_tokens(&body);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active = load_active_working_ledger_tx(&tx, session_id)?;
        let active_tokens: usize = active
            .iter()
            .filter(|e| Some(e.id) != supersedes_id)
            .map(|e| e.est_tokens)
            .sum();
        let new_total = if closed_reason.is_some() {
            active_tokens
        } else {
            active_tokens.saturating_add(est_tokens)
        };
        if new_total > cap {
            return Err(EviternError::WorkingLedgerCapExceeded {
                tokens: new_total,
                cap,
            });
        }
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "INSERT INTO working_ledger(session_id, kind, body, expiry_condition, supersedes_id, closed_reason, est_tokens, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                session_id,
                kind.as_str(),
                body,
                expiry_condition,
                supersedes_id,
                closed_reason,
                est_tokens as i64,
                now
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(WorkingLedgerEntry {
            id,
            session_id: session_id.to_owned(),
            kind,
            body,
            expiry_condition: expiry_condition.map(ToOwned::to_owned),
            supersedes_id,
            closed_reason: closed_reason.map(ToOwned::to_owned),
            est_tokens,
        })
    }

    pub fn active_working_ledger(&self, session_id: &str) -> Result<Vec<WorkingLedgerEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, kind, body, expiry_condition, supersedes_id, closed_reason, est_tokens
             FROM working_ledger WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], row_to_wl_tuple)?;
        let mut all = Vec::new();
        for row in rows {
            all.push(tuple_to_wl(row?)?);
        }
        Ok(filter_active_working_ledger(all))
    }

    pub fn render_working_ledger(&self, session_id: &str) -> Result<String> {
        let active = self.active_working_ledger(session_id)?;
        if active.is_empty() {
            return Ok(String::new());
        }
        let mut out = String::from("<working_ledger>\n");
        for e in active {
            use std::fmt::Write as _;
            let _ = writeln!(&mut out, "- [{} #{}] {}", e.kind.as_str(), e.id, e.body);
        }
        out.push_str("</working_ledger>");
        Ok(out)
    }

    /// Append-only provenance-tracked memory (`memory_promote`, `memory_tombstone`, `memory_supersede`).
    pub fn record_memory(
        &mut self,
        key: &str,
        action: MemoryAction,
        raw_content: &str,
        target_id: Option<i64>,
        provenance_ref: &str,
        epoch_id: u64,
    ) -> Result<MemoryEntry> {
        let content = self.scrubber.scrub(raw_content);
        let now = Utc::now().to_rfc3339();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO memory_entries(mem_key, action, content, target_id, provenance_ref, epoch_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                key,
                action.as_str(),
                content,
                target_id,
                provenance_ref,
                i64::try_from(epoch_id).unwrap_or(i64::MAX),
                now
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(MemoryEntry {
            id,
            key: key.to_owned(),
            action,
            content,
            target_id,
            provenance_ref: provenance_ref.to_owned(),
            epoch_id,
        })
    }

    /// Materializes current active memory snapshot deterministically (excluding tombstoned/superseded entries).
    pub fn materialize_memory_snapshot(&self) -> Result<(String, String)> {
        let mut stmt = self.conn.prepare(
            "SELECT id, mem_key, action, content, target_id, provenance_ref, epoch_id
             FROM memory_entries ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
            ))
        })?;
        let mut active: BTreeMap<i64, MemoryEntry> = BTreeMap::new();
        for row in rows {
            let (id, key, action_raw, content, target_id, provenance_ref, epoch_id) = row?;
            let action = MemoryAction::parse(&action_raw)?;
            let entry = MemoryEntry {
                id,
                key,
                action,
                content,
                target_id,
                provenance_ref,
                epoch_id: u64::try_from(epoch_id).unwrap_or(0),
            };
            match action {
                MemoryAction::Promote => {
                    active.insert(id, entry);
                }
                MemoryAction::Tombstone => {
                    if let Some(tid) = target_id {
                        active.remove(&tid);
                    }
                }
                MemoryAction::Supersede => {
                    if let Some(tid) = target_id {
                        active.remove(&tid);
                    }
                    active.insert(id, entry);
                }
            }
        }
        let mut by_key: BTreeMap<String, Vec<&MemoryEntry>> = BTreeMap::new();
        for e in active.values() {
            by_key.entry(e.key.clone()).or_default().push(e);
        }
        let mut rendered = String::from("<memory>\n");
        for (key, entries) in by_key {
            use std::fmt::Write as _;
            for e in entries {
                let _ = writeln!(
                    &mut rendered,
                    "[{key}#{id} src={src}] {body}",
                    id = e.id,
                    src = e.provenance_ref,
                    body = e.content
                );
            }
        }
        rendered.push_str("</memory>");
        let hash = blake3::hash(rendered.as_bytes()).to_hex().to_string();
        Ok((hash, rendered))
    }

    /// Exports active memory entries to a MemFS-compatible Markdown directory.
    pub fn export_memfs(&self, target_dir: &Path) -> Result<Vec<PathBuf>> {
        std::fs::create_dir_all(target_dir)?;
        let (_hash, rendered) = self.materialize_memory_snapshot()?;
        let mem_file = target_dir.join("MEMORY.md");
        std::fs::write(&mem_file, rendered)?;
        Ok(vec![mem_file])
    }

    /// Unified LayerFS branch registration with host-enforced `write_paths` allowlist and `ConflictPolicy::Refuse`.
    pub fn create_branch(
        &mut self,
        branch: &str,
        base_commit_id: Option<&str>,
        write_paths: Vec<String>,
    ) -> Result<LayerBranch> {
        let paths_json = serde_json::to_string(&write_paths)?;
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO layerfs_branches(branch_name, head_commit_id, write_paths_json, conflict_policy, created_at)
             VALUES (?1, ?2, ?3, 'refuse', ?4)",
            params![branch, base_commit_id, paths_json, now],
        )?;
        Ok(LayerBranch {
            name: branch.to_owned(),
            head_commit_id: base_commit_id.map(ToOwned::to_owned),
            write_paths,
            conflict_policy: ConflictPolicy::Refuse,
        })
    }

    pub fn mark_path_read(&mut self, rel_path: &str) {
        self.read_paths.insert(normalize_rel_path(rel_path));
    }

    pub fn branch_head(&self, branch: &str) -> Result<Option<String>> {
        let head: Option<String> = self
            .conn
            .query_row(
                "SELECT head_commit_id FROM layerfs_branches WHERE branch_name = ?1",
                params![branch],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(head)
    }

    pub fn commit_branch_cas(
        &mut self,
        branch: &str,
        expected_head: Option<&str>,
        files: &BTreeMap<String, Vec<u8>>,
    ) -> Result<CasCommit> {
        let now = Utc::now().to_rfc3339();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let commit_id =
            commit_layerfs_tx(&tx, &self.read_paths, branch, expected_head, files, &now)?;
        let mut hashes = BTreeMap::new();
        for (p, bytes) in files {
            hashes.insert(normalize_rel_path(p), blake3_object_id(bytes));
        }
        tx.commit()?;
        Ok(CasCommit {
            commit_id,
            branch: branch.to_owned(),
            parent_commit_id: expected_head.map(ToOwned::to_owned),
            files: hashes,
            created_at: now,
        })
    }

    pub fn read_cas_blob(&self, object_id: &str) -> Result<Option<Vec<u8>>> {
        let blob: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT content FROM layerfs_objects WHERE object_id = ?1",
                params![object_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(blob)
    }
}

pub fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

fn blake3_object_id(bytes: &[u8]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"layerfs/object/v2\0");
    hasher.update(bytes);
    hasher.finalize().to_hex().to_string()
}

fn normalize_rel_path(p: &str) -> String {
    p.trim_start_matches("./")
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_owned()
}

fn is_path_allowed(rel_path: &str, allowlist: &[String]) -> bool {
    if allowlist.is_empty() {
        return false;
    }
    let norm = normalize_rel_path(rel_path);
    allowlist.iter().any(|allowed| {
        let a = normalize_rel_path(allowed);
        a == "*" || norm == a || (!a.is_empty() && norm.starts_with(&format!("{a}/")))
    })
}

fn commit_layerfs_tx(
    tx: &rusqlite::Transaction<'_>,
    read_paths: &BTreeSet<String>,
    branch: &str,
    expected_head: Option<&str>,
    files: &BTreeMap<String, Vec<u8>>,
    now: &str,
) -> Result<String> {
    let (actual_head, write_paths_json): (Option<String>, String) = tx.query_row(
        "SELECT head_commit_id, write_paths_json FROM layerfs_branches WHERE branch_name = ?1",
        params![branch],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if actual_head.as_deref() != expected_head {
        return Err(EviternError::BranchConflictRefused {
            branch: branch.to_owned(),
            expected: expected_head.map(ToOwned::to_owned),
            actual: actual_head,
        });
    }
    let allowlist: Vec<String> = serde_json::from_str(&write_paths_json)?;
    // Load existing files at parent commit to enforce Perdura read-before-write guard on overwrites.
    let existing_files: BTreeMap<String, String> = if let Some(ref parent_id) = actual_head {
        let tree_json: String = tx.query_row(
            "SELECT tree_json FROM layerfs_commits WHERE commit_id = ?1",
            params![parent_id],
            |r| r.get(0),
        )?;
        serde_json::from_str(&tree_json)?
    } else {
        BTreeMap::new()
    };

    let mut next_tree = existing_files.clone();
    for (raw_path, bytes) in files {
        let rel = normalize_rel_path(raw_path);
        if rel.contains("..") || rel.starts_with('/') {
            return Err(EviternError::WritePathDenied { path: rel });
        }
        if !is_path_allowed(&rel, &allowlist) {
            return Err(EviternError::WritePathDenied { path: rel });
        }
        if existing_files.contains_key(&rel) && !read_paths.contains(&rel) {
            return Err(EviternError::ReadBeforeWriteViolation { path: rel });
        }
        let oid = blake3_object_id(bytes);
        tx.execute(
            "INSERT OR IGNORE INTO layerfs_objects(object_id, byte_len, content) VALUES (?1, ?2, ?3)",
            params![oid, bytes.len() as i64, bytes],
        )?;
        next_tree.insert(rel, oid);
    }

    let tree_json = serde_json::to_string(&next_tree)?;
    let commit_id = format!(
        "c_{}",
        &blake3::hash(
            format!(
                "{branch}:{}:{tree_json}:{}",
                actual_head.as_deref().unwrap_or("root"),
                Uuid::now_v7()
            )
            .as_bytes()
        )
        .to_hex()[..24]
    );
    tx.execute(
        "INSERT INTO layerfs_commits(commit_id, branch_name, parent_commit_id, tree_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![commit_id, branch, actual_head, tree_json, now],
    )?;
    tx.execute(
        "UPDATE layerfs_branches SET head_commit_id = ?1 WHERE branch_name = ?2",
        params![commit_id, branch],
    )?;
    Ok(commit_id)
}

type EffectTuple = (
    String,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
);

fn row_to_effect_tuple(r: &rusqlite::Row<'_>) -> rusqlite::Result<EffectTuple> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
    ))
}

fn tuple_to_effect(t: EffectTuple) -> Result<ToolEffect> {
    Ok(ToolEffect {
        call_id: t.0,
        session_id: t.1,
        tool_name: t.2,
        args_json: t.3,
        replay_policy: ReplayPolicy::parse(&t.4)?,
        state: ToolEffectState::parse(&t.5)?,
        result_json: t.6,
        cas_commit_id: t.7,
    })
}

fn load_effect_tx(tx: &rusqlite::Transaction<'_>, call_id: &str) -> Result<Option<ToolEffect>> {
    let row = tx
        .query_row(
            "SELECT call_id, session_id, tool_name, args_json, replay_policy, state, result_json, cas_commit_id
             FROM tool_effects WHERE call_id = ?1",
            params![call_id],
            row_to_effect_tuple,
        )
        .optional()?;
    match row {
        Some(t) => Ok(Some(tuple_to_effect(t)?)),
        None => Ok(None),
    }
}

type WlTuple = (
    i64,
    String,
    String,
    String,
    Option<String>,
    Option<i64>,
    Option<String>,
    i64,
);

fn row_to_wl_tuple(r: &rusqlite::Row<'_>) -> rusqlite::Result<WlTuple> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
    ))
}

fn tuple_to_wl(t: WlTuple) -> Result<WorkingLedgerEntry> {
    Ok(WorkingLedgerEntry {
        id: t.0,
        session_id: t.1,
        kind: LedgerEntryKind::parse(&t.2)?,
        body: t.3,
        expiry_condition: t.4,
        supersedes_id: t.5,
        closed_reason: t.6,
        est_tokens: usize::try_from(t.7).unwrap_or(0),
    })
}

fn load_active_working_ledger_tx(
    tx: &rusqlite::Transaction<'_>,
    session_id: &str,
) -> Result<Vec<WorkingLedgerEntry>> {
    let mut stmt = tx.prepare(
        "SELECT id, session_id, kind, body, expiry_condition, supersedes_id, closed_reason, est_tokens
         FROM working_ledger WHERE session_id = ?1 ORDER BY id ASC",
    )?;
    let rows = stmt.query_map(params![session_id], row_to_wl_tuple)?;
    let mut all = Vec::new();
    for row in rows {
        all.push(tuple_to_wl(row?)?);
    }
    Ok(filter_active_working_ledger(all))
}

fn filter_active_working_ledger(all: Vec<WorkingLedgerEntry>) -> Vec<WorkingLedgerEntry> {
    let mut superseded = BTreeSet::new();
    for e in &all {
        if let Some(sid) = e.supersedes_id {
            superseded.insert(sid);
        }
    }
    all.into_iter()
        .filter(|e| e.closed_reason.is_none() && !superseded.contains(&e.id))
        .collect()
}

const SCHEMA_SQL: &str = r"
CREATE TABLE IF NOT EXISTS sessions (
    session_id TEXT PRIMARY KEY,
    request_id TEXT NOT NULL UNIQUE,
    phase TEXT NOT NULL,
    epoch_id INTEGER NOT NULL,
    prefix_sha256 TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS transcript_entries (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    kind TEXT NOT NULL,
    body TEXT NOT NULL,
    byte_len INTEGER NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS tool_effects (
    call_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    tool_name TEXT NOT NULL,
    args_json TEXT NOT NULL,
    replay_policy TEXT NOT NULL,
    state TEXT NOT NULL,
    result_json TEXT,
    cas_commit_id TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS working_ledger (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    kind TEXT NOT NULL,
    body TEXT NOT NULL,
    expiry_condition TEXT,
    supersedes_id INTEGER,
    closed_reason TEXT,
    est_tokens INTEGER NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS memory_entries (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    mem_key TEXT NOT NULL,
    action TEXT NOT NULL,
    content TEXT NOT NULL,
    target_id INTEGER,
    provenance_ref TEXT NOT NULL,
    epoch_id INTEGER NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS layerfs_objects (
    object_id TEXT PRIMARY KEY,
    byte_len INTEGER NOT NULL,
    content BLOB NOT NULL
);

CREATE TABLE IF NOT EXISTS layerfs_branches (
    branch_name TEXT PRIMARY KEY,
    head_commit_id TEXT,
    write_paths_json TEXT NOT NULL,
    conflict_policy TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS layerfs_commits (
    commit_id TEXT PRIMARY KEY,
    branch_name TEXT NOT NULL REFERENCES layerfs_branches(branch_name),
    parent_commit_id TEXT,
    tree_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durable_effect_recovery_never_replays_unsafe_tool() -> Result<()> {
        let mut ledger = DurableStepLedger::open_in_memory()?;
        ledger.admit_session("s1", "req1", "hash0")?;
        ledger.begin_tool_effect("s1", "call-unsafe", "run_cmd", "{}", ReplayPolicy::Unsafe)?;
        ledger.begin_tool_effect("s1", "call-safe", "read_file", "{}", ReplayPolicy::Safe)?;

        let (replayable, uncertain) = ledger.recover_interrupted_effects("s1", |name| {
            if name == "read_file" {
                ReplayPolicy::Safe
            } else {
                ReplayPolicy::Unsafe
            }
        })?;
        assert_eq!(replayable.len(), 1);
        assert_eq!(replayable[0].call_id, "call-safe");
        assert_eq!(uncertain.len(), 1);
        assert_eq!(uncertain[0].call_id, "call-unsafe");
        assert_eq!(uncertain[0].state, ToolEffectState::Uncertain);
        assert!(ledger.verify_integrity()?);
        // H-6 regression: re-submitting Uncertain effect MUST return UncertainEffectNoReplay
        assert!(matches!(
            ledger.begin_tool_effect("s1", "call-unsafe", "run_cmd", "{}", ReplayPolicy::Unsafe),
            Err(EviternError::UncertainEffectNoReplay { .. })
        ));
        Ok(())
    }

    #[test]
    fn layerfs_enforces_allowlist_read_before_write_and_conflict_refuse() -> Result<()> {
        let mut ledger = DurableStepLedger::open_in_memory()?;
        ledger.create_branch("main", None, vec!["src".to_owned()])?;

        let mut bad = BTreeMap::new();
        bad.insert("etc/passwd".to_owned(), b"nope".to_vec());
        assert!(matches!(
            ledger.commit_branch_cas("main", None, &bad),
            Err(EviternError::WritePathDenied { .. })
        ));

        let mut ok = BTreeMap::new();
        ok.insert("src/a.rs".to_owned(), b"fn a() {}".to_vec());
        let c1 = ledger.commit_branch_cas("main", None, &ok)?;

        // ConflictPolicy::Refuse rejects stale expected_head
        assert!(matches!(
            ledger.commit_branch_cas("main", None, &ok),
            Err(EviternError::BranchConflictRefused { .. })
        ));

        // Perdura read-before-write rejects overwriting src/a.rs before reading it
        let mut overwrite = BTreeMap::new();
        overwrite.insert("src/a.rs".to_owned(), b"fn a() { 1 }".to_vec());
        assert!(matches!(
            ledger.commit_branch_cas("main", Some(&c1.commit_id), &overwrite),
            Err(EviternError::ReadBeforeWriteViolation { .. })
        ));

        ledger.mark_path_read("src/a.rs");
        let c2 = ledger.commit_branch_cas("main", Some(&c1.commit_id), &overwrite)?;
        assert_eq!(c2.parent_commit_id.as_deref(), Some(c1.commit_id.as_str()));

        // H-1 regression: empty allowlist fails closed; trailing slash prefix works cleanly
        ledger.create_branch("empty_ro", None, vec![])?;
        assert!(matches!(
            ledger.commit_branch_cas("empty_ro", None, &ok),
            Err(EviternError::WritePathDenied { .. })
        ));
        ledger.create_branch("slash_ok", None, vec!["src/".to_owned()])?;
        assert!(ledger.commit_branch_cas("slash_ok", None, &ok).is_ok());
        Ok(())
    }

    #[test]
    fn working_ledger_enforces_500_token_cap_and_append_only_supersession() -> Result<()> {
        let mut ledger = DurableStepLedger::open_in_memory()?;
        ledger.admit_session("s1", "req1", "h")?;
        let e1 = ledger.append_working_ledger(
            "s1",
            LedgerEntryKind::Constraint,
            "Never hardcode model names.",
            None,
            None,
            None,
            500,
        )?;
        let _e2 = ledger.append_working_ledger(
            "s1",
            LedgerEntryKind::Correction,
            "Use solo mode by default.",
            None,
            Some(e1.id),
            None,
            500,
        )?;
        let active = ledger.active_working_ledger("s1")?;
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].body, "Use solo mode by default.");

        let huge = "x".repeat(2_200);
        assert!(matches!(
            ledger.append_working_ledger(
                "s1",
                LedgerEntryKind::Constraint,
                &huge,
                None,
                None,
                None,
                500
            ),
            Err(EviternError::WorkingLedgerCapExceeded { .. })
        ));
        Ok(())
    }

    #[test]
    fn memory_epoch_state_preserves_frozen_prefix_until_boundary() -> Result<()> {
        let mut ledger = DurableStepLedger::open_in_memory()?;
        let m1 = ledger.record_memory(
            "user",
            MemoryAction::Promote,
            "Prefer Rust",
            None,
            "turn:1",
            1,
        )?;
        let (h1, v1) = ledger.materialize_memory_snapshot()?;
        let state = MemoryEpochState::Frozen {
            epoch_id: 1,
            snapshot_hash: h1,
            rendered_view: v1.clone(),
        };
        let dreaming = state.start_dream(100, 60)?;
        assert_eq!(dreaming.active_rendered_view(), v1);

        ledger.record_memory(
            "user",
            MemoryAction::Tombstone,
            "",
            Some(m1.id),
            "dream:1",
            2,
        )?;
        ledger.record_memory(
            "env",
            MemoryAction::Promote,
            "Linux x86_64",
            None,
            "dream:1",
            2,
        )?;
        let (h2, v2) = ledger.materialize_memory_snapshot()?;
        let staged = dreaming.stage_next_snapshot(h2, v2.clone())?;
        // Still frozen at epoch 1 until compaction boundary!
        assert_eq!(staged.active_rendered_view(), v1);
        assert_eq!(staged.active_epoch(), 1);

        let swapped = staged.apply_boundary_swap()?;
        assert_eq!(swapped.active_rendered_view(), v2);
        assert_eq!(swapped.active_epoch(), 2);
        assert!(!v2.contains("Prefer Rust"));
        assert!(v2.contains("Linux x86_64"));
        Ok(())
    }
}
