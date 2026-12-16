use std::fmt;

macro_rules! def_errors {
    ($($var:ident $body:tt),+ $(,)?) => {
        #[derive(Debug)]
        pub enum EviternError { $($var $body),+ }
    };
}

def_errors!(
    Config(String), UnknownProvider(String), Io(std::io::Error), Sqlite(rusqlite::Error),
    Json(serde_json::Error), TomlDe(toml::de::Error), TomlSer(toml::ser::Error),
    InvalidTransition { from: String, to: String }, WritePathDenied { path: String },
    LayerFsConflict { path: String, detail: String },
    UncertainEffectNoReplay { call_id: String, tool_name: String },
    EffectAlreadyInFlight { call_id: String }, CooldownActive { remaining_s: u64 },
    BudgetExceeded { kind: String, limit: String, observed: String },
    ProtocolGuard(String), DeadlineExceeded(String), VerifierRejected(String), Runtime(String),
);

impl EviternError {
    pub fn transition(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self::InvalidTransition { from: from.into(), to: to.into() }
    }
    pub fn budget(kind: &str, limit: usize, observed: usize) -> Self {
        Self::BudgetExceeded { kind: kind.into(), limit: limit.to_string(), observed: observed.to_string() }
    }
}

impl fmt::Display for EviternError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(s) | Self::ProtocolGuard(s) | Self::DeadlineExceeded(s)
            | Self::VerifierRejected(s) | Self::Runtime(s) => f.write_str(s),
            Self::UnknownProvider(s) => write!(f, "unknown provider '{s}'"),
            Self::Io(e) => write!(f, "io: {e}"),
            Self::Sqlite(e) => write!(f, "sqlite: {e}"),
            Self::Json(e) => write!(f, "json: {e}"),
            Self::TomlDe(e) => write!(f, "toml: {e}"),
            Self::TomlSer(e) => write!(f, "toml: {e}"),
            Self::InvalidTransition { from, to } => write!(f, "transition {from}->{to}"),
            Self::WritePathDenied { path } => write!(f, "write denied: {path}"),
            Self::LayerFsConflict { path, detail } => write!(f, "conflict {path}: {detail}"),
            Self::UncertainEffectNoReplay { call_id, tool_name } => write!(f, "uncertain {call_id} ({tool_name})"),
            Self::EffectAlreadyInFlight { call_id } => write!(f, "in flight: {call_id}"),
            Self::CooldownActive { remaining_s } => write!(f, "cooldown {remaining_s}s"),
            Self::BudgetExceeded { kind, limit, observed } => write!(f, "{kind} {observed}>{limit}"),
        }
    }
}

impl std::error::Error for EviternError {}
macro_rules! impl_from_err { ($($ty:ty => $var:ident),+ $(,)?) => { $(impl From<$ty> for EviternError { fn from(e: $ty) -> Self { Self::$var(e) } })+ }; }
impl_from_err!(std::io::Error => Io, rusqlite::Error => Sqlite, serde_json::Error => Json, toml::de::Error => TomlDe, toml::ser::Error => TomlSer);
pub type Result<T> = std::result::Result<T, EviternError>;
