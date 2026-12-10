use thiserror::Error;

pub type Result<T> = std::result::Result<T, EviternError>;

#[derive(Debug, Error)]
pub enum EviternError {
    #[error("configuration error: {0}")]
    Config(String),

    #[error(
        "missing required role binding '{role}'; configure via `evitern init`, `evitern.toml`, or CLI flags"
    )]
    MissingRoleBinding { role: String },

    #[error("unknown provider '{0}' referenced by role binding")]
    UnknownProvider(String),

    #[error("invalid state transition in {machine}: cannot move from {from} to {to}")]
    InvalidTransition {
        machine: &'static str,
        from: String,
        to: String,
    },

    #[error("storage error: {0}")]
    Storage(#[from] rusqlite::Error),

    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("toml parse error: {0}")]
    TomlDe(#[from] toml::de::Error),

    #[error("toml encode error: {0}")]
    TomlSer(#[from] toml::ser::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("regex error: {0}")]
    Regex(#[from] regex::Error),

    #[error("write path '{path}' denied by allowlist")]
    WritePathDenied { path: String },

    #[error(
        "read-before-write guard failed for '{path}': file must be read or created before overwrite"
    )]
    ReadBeforeWriteViolation { path: String },

    #[error(
        "layerfs conflict refused on branch '{branch}': expected head {expected:?}, actual {actual:?}"
    )]
    BranchConflictRefused {
        branch: String,
        expected: Option<String>,
        actual: Option<String>,
    },

    #[error("delegation depth {depth} exceeds strict depth-1 cap")]
    DepthCapExceeded { depth: u8 },

    #[error(
        "non-idempotent tool '{tool}' (call {call_id}) was interrupted and settled as Uncertain; automatic replay refused"
    )]
    UncertainEffectNoReplay { tool: String, call_id: String },

    #[error("working ledger token budget exceeded ({tokens} > {cap})")]
    WorkingLedgerCapExceeded { tokens: usize, cap: usize },

    #[error("protocol guard violation: {0}")]
    ProtocolGuard(String),

    #[error("tool '{0}' is unavailable or was removed in current window")]
    ToolUnavailable(String),

    #[error("deadline exceeded: {0}")]
    DeadlineExceeded(String),

    #[error("verifier rejected: {0}")]
    VerifierRejected(String),

    #[error("runtime error: {0}")]
    Runtime(String),
}
