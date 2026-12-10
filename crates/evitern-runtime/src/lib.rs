pub mod codemode;
pub mod eval;
pub mod mcp_client;
pub mod process;
pub mod transport;
pub mod verifier;

pub use codemode::{CodemodeConfig, CodemodeEngine, CodemodeResult, System1Client};
pub use eval::{
    EvalArmResult, EvalSummary, EvalTaskSpec, IntervalMs, NonInferiorityReport,
    compute_non_inferiority, interval_union_ms, materialize_zero_docker_task,
    verify_anti_leak_workspace,
};
pub use mcp_client::StdioMcpClient;
pub use process::{
    CheckpointStatus, CommandOutput, DeadlineWatch, SolveCheckpoint, atomic_write_solve_checkpoint,
    run_isolated_command,
};
pub use transport::{ChatMessage, LlmRequest, LlmResponse, LlmTransport, UsageQuota};
pub use verifier::{
    StageAResult, StageBContext, VerifierOutcome, assemble_stage_b_context, run_stage_a_gate,
};
