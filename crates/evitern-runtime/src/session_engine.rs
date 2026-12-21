use crate::codemode::CodemodeEngine;
use crate::process::DeadlineWatch;
use crate::tools::{dispatch_native_wire_tool, native_wire_tool_schemas};
use crate::transport::{ChatMessage, LlmRequest, LlmTransport, WireToolCall};
use evitern_core::{
    EviternError, PrefixInvarianceGuard, ProviderConfig, Result, RoleBinding, ShadowSwapPayload,
    TurnUsage,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Default turn cap for unified `SessionEngine` loops (raised from 8 -> 30).
pub const DEFAULT_SESSION_MAX_TURNS: usize = 30;
/// Default reserve kept for post-loop verification & cleanup.
pub const DEFAULT_VERIFY_RESERVE_SECS: u64 = 15;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionStopReason {
    Completed,
    MaxTurns,
    DeadlineReached,
    Cancelled,
    Error(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SessionEvent {
    TurnStarted {
        turn: usize,
        remaining_ms: u64,
    },
    StreamDelta {
        text: String,
    },
    ToolBatchStarted {
        count: usize,
        names: Vec<String>,
    },
    ToolCallFinished {
        id: String,
        name: String,
        ok: bool,
        wall_ms: u64,
        output_preview: String,
    },
    TurnCompleted {
        turn: usize,
        usage: TurnUsage,
        prefix_hit_ratio: f64,
    },
    Compacted {
        epoch: u64,
        removed_messages: usize,
    },
    Finished {
        reason: SessionStopReason,
        final_text: String,
        turns: usize,
        total_usage: TurnUsage,
    },
}

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub session_id: String,
    pub max_turns: usize,
    pub verify_reserve_secs: u64,
    pub max_tokens_per_turn: usize,
    pub include_mcp: bool,
    pub include_codemode: bool,
    pub prompt_cache_key: Option<String>,
    pub auto_compact_threshold_tokens: u64,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            session_id: "default".into(),
            max_turns: DEFAULT_SESSION_MAX_TURNS,
            verify_reserve_secs: DEFAULT_VERIFY_RESERVE_SECS,
            max_tokens_per_turn: 8_192,
            include_mcp: false,
            include_codemode: cfg!(feature = "codemode"),
            prompt_cache_key: None,
            auto_compact_threshold_tokens: 120_000,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolBatchResult {
    pub id: String,
    pub name: String,
    pub ok: bool,
    pub wall_ms: u64,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct SessionOutcome {
    pub reason: SessionStopReason,
    pub final_text: String,
    pub turns: usize,
    pub total_usage: TurnUsage,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Tier1FoldResult {
    pub folded_count: usize,
    pub freed_bytes: usize,
    pub freed_ratio: f64,
    pub skip_llm_compaction: bool,
}

/// Unified async event-streaming turn engine shared by TUI, CLI headless, ACP, Daemon, and Subagents.
pub struct SessionEngine {
    transport: LlmTransport,
    provider: ProviderConfig,
    role: RoleBinding,
    api_key: Option<String>,
    codemode: Arc<CodemodeEngine>,
    config: SessionConfig,
    prefix_guard: Option<PrefixInvarianceGuard>,
    epoch: u64,
    messages: Vec<ChatMessage>,
    total_usage: TurnUsage,
    cancel_rx: Option<tokio::sync::watch::Receiver<bool>>,
}

impl std::fmt::Debug for SessionEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionEngine")
            .field("session_id", &self.config.session_id)
            .field("epoch", &self.epoch)
            .field("messages_len", &self.messages.len())
            .finish()
    }
}

/// Standalone Tier-1 zero-LLM deterministic observation folding over a message slice.
pub fn fold_stale_tool_messages(
    messages: &mut [ChatMessage],
    epoch: u64,
    keep_recent: usize,
) -> Tier1FoldResult {
    let keep = keep_recent.max(8);
    if messages.len() <= keep + 2 {
        return Tier1FoldResult::default();
    }
    let total_bytes: usize = messages.iter().map(|m| m.content.len()).sum();
    if total_bytes == 0 {
        return Tier1FoldResult::default();
    }
    let cutoff = messages.len().saturating_sub(keep);
    let mut folded_count = 0usize;
    let mut freed_bytes = 0usize;
    for m in messages[..cutoff].iter_mut() {
        if m.role == "tool" && m.content.len() > 256 {
            let orig_len = m.content.len();
            let tag = m.tool_call_id.as_deref().unwrap_or("tool");
            let stub = format!("[folded: {tag} ({orig_len} bytes) @ epoch {epoch}]");
            freed_bytes = freed_bytes.saturating_add(orig_len.saturating_sub(stub.len()));
            m.content = stub;
            folded_count += 1;
        }
    }
    let freed_ratio = freed_bytes as f64 / total_bytes as f64;
    Tier1FoldResult {
        folded_count,
        freed_bytes,
        freed_ratio,
        skip_llm_compaction: freed_ratio >= 0.35,
    }
}

impl SessionEngine {
    pub fn new(
        transport: LlmTransport,
        provider: ProviderConfig,
        role: RoleBinding,
        api_key: Option<String>,
        codemode: Arc<CodemodeEngine>,
        config: SessionConfig,
    ) -> Self {
        Self {
            transport,
            provider,
            role,
            api_key,
            codemode,
            config,
            prefix_guard: None,
            epoch: 1,
            messages: Vec::new(),
            total_usage: TurnUsage::default(),
            cancel_rx: None,
        }
    }

    pub fn with_cancel(mut self, rx: tokio::sync::watch::Receiver<bool>) -> Self {
        self.cancel_rx = Some(rx);
        self
    }

    pub fn push_message(&mut self, msg: ChatMessage) {
        self.messages.push(msg);
    }

    pub fn messages(&self) -> &[ChatMessage] {
        &self.messages
    }

    pub fn total_usage(&self) -> &TurnUsage {
        &self.total_usage
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Computes per-turn deadline budget: `outer.remaining().saturating_sub(verify_reserve)`.
    /// Returns `None` if `outer` is `None`; returns `Some(expired)` if no turn budget remains.
    pub fn turn_deadline(
        outer: Option<&DeadlineWatch>,
        verify_reserve_secs: u64,
    ) -> Option<DeadlineWatch> {
        let d = outer?;
        let reserve = Duration::from_secs(verify_reserve_secs);
        let rem = d.remaining().saturating_sub(reserve);
        Some(DeadlineWatch::with_timeout_and_cancel(
            rem,
            Some(d.subscribe()),
        ))
    }

    fn is_cancelled(&self) -> bool {
        self.cancel_rx.as_ref().is_some_and(|rx| *rx.borrow())
    }

    fn is_readonly_wire_tool(name: &str) -> bool {
        matches!(
            name,
            "read_files"
                | "read_file"
                | "read_files_batch"
                | "grep"
                | "grep_batch"
                | "glob"
                | "list_files"
                | "repo_map"
                | "recall_history"
                | "lsp"
                | "lsp_definition"
                | "lsp_references"
                | "lsp_hover_type"
                | "lsp_diagnostics"
        )
    }

    /// Executes a batch of wire tool calls: read-only calls run concurrently; mutating calls run sequentially.
    pub async fn execute_tool_batch(&self, calls: &[WireToolCall]) -> Vec<ToolBatchResult> {
        let all_readonly = calls.iter().all(|c| Self::is_readonly_wire_tool(&c.name));
        if all_readonly && calls.len() > 1 {
            let mut handles = Vec::with_capacity(calls.len());
            for tc in calls {
                let engine = Arc::clone(&self.codemode);
                let id = tc.id.clone();
                let name = tc.name.clone();
                let raw_args = tc.arguments.clone();
                let cancel = self.cancel_rx.clone();
                handles.push(tokio::task::spawn_blocking(move || {
                    run_single_wire_tool(&engine, &id, &name, &raw_args, cancel.as_ref())
                }));
            }
            let mut out = Vec::with_capacity(handles.len());
            for (idx, h) in handles.into_iter().enumerate() {
                match h.await {
                    Ok(res) => out.push(res),
                    Err(e) => {
                        let tc = &calls[idx];
                        out.push(ToolBatchResult {
                            id: tc.id.clone(),
                            name: tc.name.clone(),
                            ok: false,
                            wall_ms: 0,
                            content: json!({"ok": false, "error": format!("join_error: {e}")})
                                .to_string(),
                        });
                    }
                }
            }
            return out;
        }

        let mut out = Vec::with_capacity(calls.len());
        for tc in calls {
            let engine = Arc::clone(&self.codemode);
            let id = tc.id.clone();
            let name = tc.name.clone();
            let raw_args = tc.arguments.clone();
            let cancel = self.cancel_rx.clone();
            let res = tokio::task::spawn_blocking(move || {
                run_single_wire_tool(&engine, &id, &name, &raw_args, cancel.as_ref())
            })
            .await
            .unwrap_or_else(|e| ToolBatchResult {
                id: tc.id.clone(),
                name: tc.name.clone(),
                ok: false,
                wall_ms: 0,
                content: json!({"ok": false, "error": format!("join_error: {e}")}).to_string(),
            });
            out.push(res);
        }
        out
    }

    /// Tier-1 zero-LLM deterministic observation folding at epoch rollover / high-water trigger.
    /// Replaces superseded stale tool outputs with compact `[folded: ...]` stubs while retaining
    /// the last `>= 8` active messages verbatim; returns `skip_llm_compaction = true` when
    /// deterministic clearing frees `>= 35%` of total message bytes.
    pub fn compact_stale_tool_results(&mut self, keep_recent: usize) -> Tier1FoldResult {
        let res = fold_stale_tool_messages(&mut self.messages, self.epoch, keep_recent);
        if res.folded_count > 0 {
            self.epoch = self.epoch.saturating_add(1);
            self.prefix_guard = None;
        }
        res
    }

    /// Runs the unified turn loop until completion, turn limit, deadline reserve, or cancellation.
    pub async fn run_until_done(
        &mut self,
        outer_dl: Option<&DeadlineWatch>,
        mut on_event: impl FnMut(SessionEvent),
    ) -> Result<SessionOutcome> {
        let tools_val = Value::Array(native_wire_tool_schemas(
            self.config.include_mcp,
            self.config.include_codemode,
        ));
        let mut final_text = String::new();
        let mut turns = 0usize;

        for turn in 1..=self.config.max_turns.max(1) {
            if self.is_cancelled() {
                let outcome = SessionOutcome {
                    reason: SessionStopReason::Cancelled,
                    final_text,
                    turns,
                    total_usage: self.total_usage,
                };
                on_event(SessionEvent::Finished {
                    reason: outcome.reason.clone(),
                    final_text: outcome.final_text.clone(),
                    turns: outcome.turns,
                    total_usage: outcome.total_usage,
                });
                return Ok(outcome);
            }

            let turn_dl = Self::turn_deadline(outer_dl, self.config.verify_reserve_secs);
            if let Some(ref dl) = turn_dl
                && dl.remaining().is_zero()
            {
                let outcome = SessionOutcome {
                    reason: SessionStopReason::DeadlineReached,
                    final_text,
                    turns,
                    total_usage: self.total_usage,
                };
                on_event(SessionEvent::Finished {
                    reason: outcome.reason.clone(),
                    final_text: outcome.final_text.clone(),
                    turns: outcome.turns,
                    total_usage: outcome.total_usage,
                });
                return Ok(outcome);
            }

            let remaining_ms = turn_dl
                .as_ref()
                .map_or(u64::MAX, |d| d.remaining().as_millis() as u64);
            on_event(SessionEvent::TurnStarted { turn, remaining_ms });

            let mut req = LlmRequest::auto(self.messages.clone(), false);
            if self.config.max_tokens_per_turn > 0 {
                req.max_tokens = Some(self.config.max_tokens_per_turn);
            }
            req.tools = Some(tools_val.clone());
            req.prompt_cache_key = self.config.prompt_cache_key.clone();

            let resp = match self
                .transport
                .send(
                    &self.provider,
                    &self.role,
                    self.api_key.as_deref(),
                    &req,
                    turn_dl.as_ref(),
                )
                .await
            {
                Ok(r) => r,
                Err(EviternError::DeadlineExceeded(_)) => {
                    let outcome = SessionOutcome {
                        reason: SessionStopReason::DeadlineReached,
                        final_text,
                        turns,
                        total_usage: self.total_usage,
                    };
                    on_event(SessionEvent::Finished {
                        reason: outcome.reason.clone(),
                        final_text: outcome.final_text.clone(),
                        turns: outcome.turns,
                        total_usage: outcome.total_usage,
                    });
                    return Ok(outcome);
                }
                Err(e) => return Err(e),
            };

            turns = turn;
            self.total_usage.prompt_tokens = self
                .total_usage
                .prompt_tokens
                .saturating_add(resp.usage.prompt_tokens);
            self.total_usage.output_tokens = self
                .total_usage
                .output_tokens
                .saturating_add(resp.usage.output_tokens);
            self.total_usage.cached_tokens = self
                .total_usage
                .cached_tokens
                .saturating_add(resp.usage.cached_tokens);

            let prefix_hit_ratio = if resp.usage.prompt_tokens > 0 {
                resp.usage.cached_tokens as f64 / resp.usage.prompt_tokens as f64
            } else {
                0.0
            };

            if !resp.text.is_empty() {
                final_text = resp.text.clone();
                on_event(SessionEvent::StreamDelta {
                    text: resp.text.clone(),
                });
            }

            let mut asst = ChatMessage::new("assistant", resp.text.clone());
            asst.tool_calls = resp.tool_calls.clone();
            asst.reasoning = resp.primary_reasoning(&self.role.provider, &self.role.model);
            self.messages.push(asst);

            on_event(SessionEvent::TurnCompleted {
                turn,
                usage: resp.usage,
                prefix_hit_ratio,
            });

            if resp.tool_calls.is_empty() {
                let outcome = SessionOutcome {
                    reason: SessionStopReason::Completed,
                    final_text,
                    turns,
                    total_usage: self.total_usage,
                };
                on_event(SessionEvent::Finished {
                    reason: outcome.reason.clone(),
                    final_text: outcome.final_text.clone(),
                    turns: outcome.turns,
                    total_usage: outcome.total_usage,
                });
                return Ok(outcome);
            }

            let names = resp.tool_calls.iter().map(|c| c.name.clone()).collect();
            on_event(SessionEvent::ToolBatchStarted {
                count: resp.tool_calls.len(),
                names,
            });

            let results = self.execute_tool_batch(&resp.tool_calls).await;
            for r in results {
                let preview_end = evitern_core::floor_utf8(&r.content, 160);
                on_event(SessionEvent::ToolCallFinished {
                    id: r.id.clone(),
                    name: r.name.clone(),
                    ok: r.ok,
                    wall_ms: r.wall_ms,
                    output_preview: r.content[..preview_end].to_owned(),
                });
                let mut tm = ChatMessage::new("tool", r.content);
                tm.tool_call_id = Some(r.id);
                self.messages.push(tm);
            }

            if resp.usage.prompt_tokens >= self.config.auto_compact_threshold_tokens {
                let folded = self.compact_stale_tool_results(8);
                if folded.folded_count > 0 {
                    on_event(SessionEvent::Compacted {
                        epoch: self.epoch,
                        removed_messages: folded.folded_count,
                    });
                }
            }
        }

        let outcome = SessionOutcome {
            reason: SessionStopReason::MaxTurns,
            final_text,
            turns,
            total_usage: self.total_usage,
        };
        on_event(SessionEvent::Finished {
            reason: outcome.reason.clone(),
            final_text: outcome.final_text.clone(),
            turns: outcome.turns,
            total_usage: outcome.total_usage,
        });
        Ok(outcome)
    }
}

/// Atomically swaps `messages[1..cut]` (where `cut = swap.covered_until_msg_idx.min(messages.len())`)
/// with ONE semantic `[optchat_epoch_summary]` message while preserving ALL tail messages `cut..`
/// added during shadow compaction verbatim and refreshing `messages[0]` with `refreshed_system`.
pub fn apply_ready_shadow_swap(
    messages: &mut Vec<ChatMessage>,
    swap: &ShadowSwapPayload,
    refreshed_system: String,
) -> usize {
    if messages.is_empty() {
        messages.push(ChatMessage::new("system", refreshed_system));
        return 0;
    }
    messages[0].content = refreshed_system;
    let cut = swap.covered_until_msg_idx.min(messages.len());
    if cut <= 1 {
        return 0;
    }
    let archived = cut - 1;
    let summary = format!(
        "[optchat_epoch_summary]\n{}\n[endless_archive: transcript_id 1..={} — call recall_history to inspect verbatim]",
        swap.summary_text.trim(),
        swap.covered_until_transcript_id
    );
    messages.splice(1..cut, std::iter::once(ChatMessage::new("user", summary)));
    archived
}

fn run_single_wire_tool(
    engine: &CodemodeEngine,
    id: &str,
    name: &str,
    raw_args: &str,
    cancel: Option<&tokio::sync::watch::Receiver<bool>>,
) -> ToolBatchResult {
    let t0 = Instant::now();
    let args: Value = if raw_args.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str(raw_args) {
            Ok(v) => v,
            Err(e) => {
                return ToolBatchResult {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    ok: false,
                    wall_ms: t0.elapsed().as_millis() as u64,
                    content: json!({"ok": false, "error": format!("invalid_json: {e}")})
                        .to_string(),
                };
            }
        }
    };
    match dispatch_native_wire_tool(engine, name, &args, cancel) {
        Ok(v) => {
            let ok = v.get("ok").and_then(Value::as_bool).unwrap_or(true);
            ToolBatchResult {
                id: id.to_owned(),
                name: name.to_owned(),
                ok,
                wall_ms: t0.elapsed().as_millis() as u64,
                content: v.to_string(),
            }
        }
        Err(e) => ToolBatchResult {
            id: id.to_owned(),
            name: name.to_owned(),
            ok: false,
            wall_ms: t0.elapsed().as_millis() as u64,
            content: json!({"ok": false, "error": e.to_string()}).to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_deadline_reserves_verify_grace_budget() {
        let outer = DeadlineWatch::with_timeout(Duration::from_secs(10));
        let turn = SessionEngine::turn_deadline(Some(&outer), 15);
        assert!(turn.is_some_and(|d| d.remaining().is_zero()));

        let outer_long = DeadlineWatch::with_timeout(Duration::from_secs(60));
        let turn_long = SessionEngine::turn_deadline(Some(&outer_long), 15);
        assert!(turn_long.is_some_and(|d| d.remaining() >= Duration::from_secs(40)));
    }

    #[test]
    fn wave2_tier1_zero_llm_folding_frees_over_35_percent_and_keeps_recent_turns() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("evitern_t1_{}", evitern_core::unique_id()));
        std::fs::create_dir_all(&tmp)?;
        let cm = Arc::new(
            CodemodeEngine::new(
                crate::CodemodeConfig::for_workspace(tmp.clone()),
                evitern_core::McpRegistry::new(128_000)?,
            )?
            .with_sandbox(false),
        );
        let mut eng = SessionEngine::new(
            LlmTransport::new()?,
            ProviderConfig::default(),
            RoleBinding::new("p".into(), "m".into(), None),
            None,
            cm,
            SessionConfig::default(),
        );
        eng.push_message(ChatMessage::new("system", "sys"));
        for i in 0..4 {
            let mut tm = ChatMessage::new("tool", "x".repeat(4_000));
            tm.tool_call_id = Some(format!("tc_{i}"));
            eng.push_message(tm);
        }
        for i in 0..8 {
            eng.push_message(ChatMessage::new("user", format!("recent_{i}")));
        }
        let res = eng.compact_stale_tool_results(8);
        assert_eq!(res.folded_count, 4);
        assert!(res.freed_ratio >= 0.35);
        assert!(res.skip_llm_compaction);
        assert_eq!(
            eng.messages().last().map(|m| m.content.as_str()),
            Some("recent_7")
        );
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }

    #[test]
    fn optchat_shadow_swap_preserves_tail_messages_and_refreshes_system() {
        let mut msgs = vec![
            ChatMessage::new("system", "sys_v1"),
            ChatMessage::new("user", "u1"),
            ChatMessage::new("assistant", "a1"),
            ChatMessage::new("user", "u2"),
            ChatMessage::new("assistant", "a2"),
            ChatMessage::new("user", "tail_during_shadow_1"),
            ChatMessage::new("assistant", "tail_during_shadow_2"),
        ];
        let swap = ShadowSwapPayload {
            target_epoch: 1,
            covered_until_msg_idx: 5,
            covered_until_transcript_id: 42,
            summary_text: "Distilled epoch 0 state.".into(),
            summary_sha256: "abc".into(),
        };
        let archived = apply_ready_shadow_swap(&mut msgs, &swap, "sys_v2_refreshed".into());
        assert_eq!(archived, 4);
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[0].content, "sys_v2_refreshed");
        assert!(msgs[1].content.contains("[optchat_epoch_summary]"));
        assert!(msgs[1].content.contains("Distilled epoch 0 state."));
        assert!(msgs[1].content.contains(
            "[endless_archive: transcript_id 1..=42 — call recall_history to inspect verbatim]"
        ));
        assert_eq!(msgs[2].content, "tail_during_shadow_1");
        assert_eq!(msgs[3].content, "tail_during_shadow_2");
    }

    #[test]
    fn optchat_prefix_remains_frozen_during_shadow_compaction() -> Result<()> {
        let mut fsm = evitern_core::ShadowCompactionFsm::new();
        let make_env =
            |epoch_id: u64, sys: &str, blocks: Vec<String>| evitern_core::PromptEnvelope {
                session_id: "s0".into(),
                epoch_id,
                tools_json: "[]".into(),
                system_prompt: sys.into(),
                frozen_memory_view: "mem_v0".into(),
                sealed_optchat_blocks: blocks
                    .into_iter()
                    .map(|content| evitern_core::PrefixBlock {
                        label: "msg".into(),
                        content,
                    })
                    .collect(),
                raw_followup: vec![evitern_core::PrefixBlock {
                    label: "live".into(),
                    content: "live".into(),
                }],
            };
        let frozen_sys = "frozen_system_prompt_epoch_0";
        let env0 = make_env(0, frozen_sys, vec!["u1".into(), "a1".into()]);
        let mut guard = PrefixInvarianceGuard::new(0, env0.epoch_header_sha256());
        let h0 = guard
            .verify_detailed(&env0)
            .map_err(|b| EviternError::Runtime(format!("{b:?}")))?;
        fsm.begin_shadow(1, 2, 42)?;
        // During Compacting, prefix header & sealed history stay 100% immutable (0 prefix mutation).
        let env_during = make_env(0, frozen_sys, vec!["u1".into(), "a1".into(), "u2".into()]);
        guard
            .verify_detailed(&env_during)
            .map_err(|b| EviternError::Runtime(format!("{b:?}")))?;
        assert_eq!(env_during.epoch_header_sha256(), env0.epoch_header_sha256());
        assert!(!h0.is_empty());
        fsm.finish_shadow(1, "summary".into())?;
        let swap = fsm
            .take_ready_swap(0)
            .ok_or_else(|| EviternError::Runtime("expected ready swap".into()))?;
        let mut msgs = vec![
            ChatMessage::new("system", frozen_sys),
            ChatMessage::new("user", "old_turn"),
            ChatMessage::new("user", "live_tail"),
        ];
        let archived = apply_ready_shadow_swap(&mut msgs, &swap, "refreshed_epoch_1".into());
        assert_eq!(archived, 1);
        assert_eq!(msgs[2].content, "live_tail");
        // New epoch advances cleanly after atomic swap.
        let env1 = make_env(1, &msgs[0].content, vec![msgs[1].content.clone()]);
        let mut guard1 = PrefixInvarianceGuard::new(1, env1.epoch_header_sha256());
        guard1
            .verify_detailed(&env1)
            .map_err(|b| EviternError::Runtime(format!("{b:?}")))?;
        Ok(())
    }
}
