use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind,
    },
    execute,
    terminal::{
        BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
        disable_raw_mode, enable_raw_mode,
    },
};
use evitern_core::*;
use evitern_runtime::*;
use ratatui::{
    Frame, Terminal,
    backend::{Backend, CrosstermBackend},
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

const SLASH_CMDS: &[&str] = &[
    "/roles", "/ste", "/dream", "/memory", "/compact", "/verify", "/think", "/cache", "/rewind",
    "/fork", "/resume", "/model", "/effort", "/mcp", "/mode", "/pin", "/unpin", "/help", "/clear",
    "/quit", "/exit",
];
const HELP_TEXT: &str = "Keys: Enter=run/steer | Tab=complete | Ctrl-Z=CAS undo | Left/Right/Home/End/Del/Ctrl-A/E/W/U=edit | Up/Dn=hist | PgUp/PgDn=scroll | Esc=cancel/clear | Ctrl-C/D=quit\nCmds: /roles /ste [on|off] /mode [auto|confirm|plan] /pin <id> <rule> /unpin <id> /dream /memory [note] /compact /verify <cmd> /think /cache [diff] /rewind [--force] [id] /fork <cas_id> /clear /help /quit /exit";
const HINT_BAR: &str = " Enter:run | Tab:complete | Ctrl-Z:undo | /fork | /mode | /cache | /ste | /help | Ctrl-C:quit ";
const MAX_LOG_LINES: usize = 2_000;
const MAX_HISTORY_LINES: usize = 500;
const MAX_AUTO_STEPS: usize = 30;
pub(crate) const FROZEN_DOC_MAX_BYTES: usize = 8_192;
const FRAME_INTERVAL: Duration = Duration::from_millis(16);
const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[inline]
fn p12(s: &str) -> &str {
    &s[..s.char_indices().nth(12).map_or(s.len(), |(i, _)| i)]
}
fn role_m(r: &Option<RoleBinding>) -> &str {
    r.as_ref().map_or("none", |x| x.model.as_str())
}
const READONLY_TOOLS: &str = "read_files read_file read_files_batch grep glob list_files grep_batch repo_map search_tools query_repo_memory recall_history zoom lsp lsp_definition lsp_references lsp_hover_type lsp_diagnostics";

pub(crate) fn is_readonly_tool(name: &str) -> bool {
    READONLY_TOOLS.split(' ').any(|t| t == name)
}
pub(crate) fn extract_first_error_from_json(out_s: &str) -> Option<(String, String)> {
    let v = serde_json::from_str::<serde_json::Value>(out_s).ok()?;
    let a = v.get("first_error")?.as_array()?;
    Some((a.first()?.as_str()?.into(), a.get(1)?.as_str()?.into()))
}

pub(crate) fn tool_call_failed(name: &str, ok: bool, out_s: &str) -> bool {
    if !ok {
        return true;
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(out_s) else {
        return false;
    };
    let b = |p| v.pointer(p).and_then(serde_json::Value::as_bool);
    let i = |p| v.pointer(p).and_then(serde_json::Value::as_i64);
    if v.get("inner_errors")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|n| n > 0)
        || (name == "codemode"
            && (b("/value/ok") == Some(false) || b("/value/__auto_summary/ok") == Some(false)))
    {
        return true;
    }
    let nz = i("/data/exit_code")
        .or_else(|| i("/value/data/exit_code"))
        .is_some_and(|c| c != 0);
    let to = b("/data/timed_out") == Some(true) || b("/value/data/timed_out") == Some(true);
    matches!(name, "run_cmd" | "diagnostics") && (nz || to)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalMode {
    WorkspaceWrite,
    Auto,
    Confirm,
    Plan,
}
impl ApprovalMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::WorkspaceWrite => "workspace-write",
            Self::Auto => "auto",
            Self::Confirm => "confirm",
            Self::Plan => "plan",
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ApprovalOutcome {
    Approve(Option<BTreeMap<String, Vec<usize>>>),
    Reject(Option<String>),
}

#[derive(Debug, Clone)]
pub(crate) struct PendingApproval {
    pub(crate) prefixes: Vec<String>,
    pub(crate) preview: String,
    pub(crate) resp: LlmResponse,
    pub(crate) shadow: Option<ShadowOverlay>,
    pub(crate) scroll: usize,
    pub(crate) selected_hunks: BTreeMap<String, Vec<bool>>,
    pub(crate) focused_hunk: usize,
    pub(crate) feedback_mode: bool,
    pub(crate) feedback_buf: String,
}

impl PendingApproval {
    fn accepted_hunk_indices(&self) -> Option<BTreeMap<String, Vec<usize>>> {
        self.shadow.as_ref().filter(|s| !s.files.is_empty())?;
        let mut out = BTreeMap::new();
        for (p, v) in &self.selected_hunks {
            let kept = v.iter().enumerate().filter_map(|(i, &b)| b.then_some(i));
            out.insert(p.clone(), kept.collect());
        }
        Some(out)
    }
}

pub(crate) fn is_file_mutating_tool(n: &str) -> bool {
    ["edit_block", "edit_anchored", "tx_patch", "write_file"].contains(&n)
}
fn sl<'a>(t: impl Into<String>, c: Color, b: bool) -> Line<'a> {
    let st = Style::default().fg(c);
    let m = if b {
        st.add_modifier(Modifier::BOLD)
    } else {
        st
    };
    Line::from(Span::styled(t.into(), m))
}

fn active_at_token(input: &str, cursor: usize) -> Option<(usize, usize, &str)> {
    let end = floor_utf8(input, cursor);
    let pre = &input[..end];
    let ws = |i: usize| i + pre[i..].chars().next().map_or(1, char::len_utf8);
    let start = pre.rfind(char::is_whitespace).map_or(0, ws);
    pre[start..].strip_prefix('@').map(|q| (start, end, q))
}

pub(crate) fn complete_at_mentions_from_cache(
    cache: &WorkspaceCache,
    l: &DurableStepLedger,
    query: &str,
) -> Vec<String> {
    let qr = query.trim().trim_start_matches('@');
    let ql = qr.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push = |lbl: String| {
        if out.len() < 8 && seen.insert(lbl.clone()) {
            out.push(lbl);
        }
    };
    let syms = if qr.contains('#') {
        Vec::new()
    } else {
        l.query_repo_symbols(qr, 8).unwrap_or_default()
    };
    for s in &syms {
        if !qr.is_empty() && s.name == qr {
            push(format!("@{} ({}:{})", s.name, s.path, s.start_line));
        }
    }
    for hit in complete_paths_and_symbols(cache, qr, 8) {
        push(format!("@{hit}"));
    }
    for s in syms {
        if ql.is_empty() || s.name.to_ascii_lowercase().contains(&ql) {
            push(format!("@{} ({}:{})", s.name, s.path, s.start_line));
        }
    }
    out
}

#[cfg(test)]
pub(crate) fn complete_at_mentions(repo: &Path, l: &DurableStepLedger, query: &str) -> Vec<String> {
    let mut cache = WorkspaceCache::default();
    refresh_dirty_files_incremental(&mut cache, repo);
    complete_at_mentions_from_cache(&cache, l, query)
}

pub(crate) fn spawn_keystroke_prewarm(cfg: &Config, live: &LiveSession, repo: PathBuf) {
    if let Ok(r) = live.effective_role(cfg)
        && let Some(p) = cfg.providers.get(&r.provider).cloned()
    {
        let (tr, ck) = (
            live.transport.clone(),
            live.pool.prompt_cache_key().to_owned(),
        );
        tokio::spawn(async move {
            tr.prewarm_session(&p, Some(&ck)).await;
        });
    }
    if let Some(ws) = live.ws_cache.clone() {
        tokio::task::spawn_blocking(move || {
            if let Ok(mut g) = ws.lock() {
                refresh_dirty_files_incremental(&mut g, &repo);
            }
        });
    }
}

#[derive(Debug, Default)]
pub(crate) struct HudScratch {
    header: String,
    saved_badge: String,
    spill_badge: String,
    kv_lbl: String,
    think_buf: String,
    session_title: String,
    input_clean: String,
    status_bar: String,
}

impl HudScratch {
    pub(crate) fn with_capacity() -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct HudTelemetry {
    pub(crate) provider: String,
    pub(crate) model: String,
    pub(crate) role_label: String,
    pub(crate) mode: OrchestrationMode,
    pub(crate) style_state: OutputStyleEpochState,
    pub(crate) approval_mode: ApprovalMode,
    pub(crate) allowed_prefixes: BTreeSet<String>,
    pub(crate) pending_approval: Option<PendingApproval>,
    pub(crate) ctx_tokens: usize,
    pub(crate) ctx_max_tokens: usize,
    pub(crate) warm_kv_hit_pct: f64,
    pub(crate) kv_efficiency_pct: f64,
    pub(crate) cumulative_cost_usd: f64,
    pub(crate) saved_usd: f64,
    pub(crate) wire_bytes: u64,
    pub(crate) ok_turns: u64,
    pub(crate) gateway_allowance_usd: Option<f64>,
    pub(crate) thinking_mode: ThinkingMode,
    pub(crate) thinking_state: ThinkingViewState,
    pub(crate) epoch_id: u64,
    pub(crate) kv_history: Vec<u64>,
    pub(crate) spill_detector: KvSpillDetector,
    pub(crate) last_spill_warning: Option<String>,
    pub(crate) last_drift_blame: Option<PrefixDriftBlame>,
    pub(crate) pending_prompt: Option<String>,
    pub(crate) steering_queue: Vec<String>,
    pub(crate) pending_compact: bool,
    pub(crate) pending_verify: Option<String>,
    pub(crate) pending_undo: bool,
    pub(crate) pending_fork: Option<String>,
    pub(crate) pending_resume: Option<String>,
    pub(crate) pending_model_override: Option<String>,
    pub(crate) pending_effort_override: Option<ReasoningEffort>,
    pub(crate) pending_mcp_reload: bool,
    pub(crate) last_undo_cid: Option<String>,
    pub(crate) pending_pins: Vec<(String, Option<String>)>,
    pub(crate) repo_root: PathBuf,
    pub(crate) ws_cache: Option<SharedWsCache>,
    pub(crate) keystroke_prewarm_pending: bool,
    pub(crate) log_lines: Vec<String>,
    pub(crate) input_buf: String,
    pub(crate) cursor_byte_pos: usize,
    pub(crate) scroll_offset: usize,
    pub(crate) history: Vec<String>,
    pub(crate) history_idx: Option<usize>,
    pub(crate) show_help: bool,
    pub(crate) dirty: bool,
    pub(crate) last_render_us: u64,
    pub(crate) in_flight: bool,
    pub(crate) in_flight_since: Option<Instant>,
    pub(crate) spinner_tick: usize,
    pub(crate) active_tool: Option<(usize, usize, String, String)>,
    pub(crate) streaming_line_open: bool,
    pub(crate) streamed_deltas: bool,
    pub(crate) stream_buf: String,
    pub(crate) reasoning_buf: String,
    pub(crate) think_parse_dirty: bool,
    pub(crate) session_id: String,
    pub(crate) econ_summary: String,
    pub(crate) at_completions: Vec<String>,
    pub(crate) at_selected: usize,
    pub(crate) optchat_badge: Option<&'static str>,
    pub(crate) pending_dream: bool,
}

impl HudTelemetry {
    pub(crate) fn from_config(cfg: &Config) -> Self {
        let active = active_tui_binding(cfg).ok();
        let (provider, model) = active.as_ref().map_or_else(
            || ("unconfigured".into(), "run `evitern init`".into()),
            |r| (r.provider.clone(), r.model.clone()),
        );
        let role_label = match cfg.orchestration.mode {
            OrchestrationMode::Solo => "solo".into(),
            OrchestrationMode::Asymmetric => format!(
                "coord/{}",
                cfg.roles
                    .worker
                    .as_ref()
                    .map_or("unset", |r| r.model.as_str())
            ),
        };
        let ctx_max_tokens = active
            .as_ref()
            .and_then(|r| r.context_window)
            .unwrap_or(DEFAULT_CONTEXT_WINDOW_TOKENS);
        Self {
            provider: sanitize_terminal_text(&provider),
            model: sanitize_terminal_text(&model),
            role_label: sanitize_terminal_text(&role_label),
            mode: cfg.orchestration.mode,
            style_state: OutputStyleEpochState::new(1, cfg.output_style),
            approval_mode: ApprovalMode::WorkspaceWrite,
            allowed_prefixes: BTreeSet::new(),
            pending_approval: None,
            ctx_tokens: 0,
            ctx_max_tokens,
            warm_kv_hit_pct: 0.0,
            kv_efficiency_pct: 0.0,
            cumulative_cost_usd: 0.0,
            saved_usd: 0.0,
            wire_bytes: 0,
            ok_turns: 0,
            gateway_allowance_usd: None,
            thinking_mode: ThinkingMode::Summary,
            thinking_state: ThinkingViewState::WaitingForThinking,
            epoch_id: 1,
            kv_history: vec![0],
            spill_detector: KvSpillDetector::new(),
            last_spill_warning: None,
            last_drift_blame: None,
            pending_prompt: None,
            steering_queue: Vec::new(),
            pending_compact: false,
            pending_dream: false,
            pending_verify: None,
            pending_undo: false,
            pending_fork: None,
            pending_resume: None,
            pending_model_override: None,
            pending_effort_override: None,
            pending_mcp_reload: false,
            last_undo_cid: None,
            pending_pins: Vec::new(),
            repo_root: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            ws_cache: None,
            keystroke_prewarm_pending: false,
            log_lines: vec!["aevitern HUD ready. Type /help or Tab for commands.".into()],
            input_buf: String::new(),
            cursor_byte_pos: 0,
            scroll_offset: 0,
            history: Vec::new(),
            history_idx: None,
            show_help: false,
            dirty: true,
            last_render_us: 0,
            in_flight: false,
            in_flight_since: None,
            spinner_tick: 0,
            active_tool: None,
            streaming_line_open: false,
            streamed_deltas: false,
            stream_buf: String::new(),
            reasoning_buf: String::new(),
            think_parse_dirty: false,
            session_id: String::new(),
            econ_summary: String::new(),
            at_completions: Vec::new(),
            at_selected: 0,
            optchat_badge: None,
        }
    }
    fn clear_in_flight(&mut self, live: &mut LiveSession, reset_retry: bool, dirty: bool) {
        live.in_flight = false;
        let _ = reset_retry;
        live.cancel_tx = None;
        self.in_flight = false;
        self.in_flight_since = None;
        self.active_tool = None;
        self.streaming_line_open = false;
        self.think_parse_dirty = false;
        if dirty {
            self.dirty = true;
        }
    }

    fn try_advance_epoch(&mut self, mem: &mut MemoryEpochState) -> Result<u64> {
        let next = self.epoch_id.saturating_add(1);
        let nm = mem
            .clone()
            .advance_epoch_lockstep(next)
            .and_then(|nm| self.style_state.advance_epoch(next).map(|()| nm))?;
        *mem = nm;
        self.epoch_id = next;
        self.pending_compact = true;
        Ok(next)
    }

    fn drain_notices_and_steering(&mut self, live: &mut LiveSession) -> Option<String> {
        let mut extra: Vec<String> = live
            .drain_notices(Some(&mut self.style_state))
            .into_iter()
            .collect();
        extra.extend(
            std::mem::take(&mut self.steering_queue)
                .into_iter()
                .map(|s| format!("[user_steering] {s}")),
        );
        (!extra.is_empty()).then(|| extra.join("\n"))
    }

    pub(crate) fn record_turn_usage(&mut self, turn: usize, usage: TurnUsage) -> KvSpillEvent {
        let ev = self.spill_detector.observe_turn(turn, usage);
        (self.ok_turns, self.warm_kv_hit_pct) = (
            self.ok_turns.saturating_add(1),
            self.spill_detector.last_hit_pct(),
        );
        self.kv_history
            .push(self.warm_kv_hit_pct.round().clamp(0.0, 100.0) as u64);
        if self.kv_history.len() > 64 {
            self.kv_history.remove(0);
        }
        if let KvSpillEvent::ReplicaSpill {
            turn: t,
            prompt_tokens,
            prev_cached,
        } = ev
        {
            let msg = format!(
                "[SPILL] turn {t}: 0% KV hit ({prompt_tokens} prompt tok, prev_cached={prev_cached})"
            );
            self.last_spill_warning = Some(msg.clone());
            self.push_log(msg);
        }
        self.dirty = true;
        ev
    }
    pub(crate) fn push_log(&mut self, line: impl AsRef<str>) {
        (self.streaming_line_open, _) = (false, ());
        let mut added = 0usize;
        for part in line.as_ref().split('\n') {
            if self.log_lines.len() >= MAX_LOG_LINES {
                self.log_lines
                    .drain(..self.log_lines.len() + 1 - MAX_LOG_LINES);
            }
            self.log_lines
                .push(sanitize_terminal_text(part.trim_end_matches('\r')));
            added += 1;
        }
        if self.scroll_offset > 0 {
            self.scroll_offset = self.scroll_offset.saturating_add(added);
        }
        self.clamp_scroll();
    }
    pub(crate) fn push_stream_delta(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        let mut parts = delta.split('\n');
        if let Some(first) = parts.next() {
            let clean = sanitize_terminal_text(first.trim_end_matches('\r'));
            if self.streaming_line_open
                && let Some(last) = self.log_lines.last_mut()
            {
                last.push_str(&clean);
            } else {
                if self.log_lines.len() >= MAX_LOG_LINES {
                    self.log_lines
                        .drain(..self.log_lines.len() + 1 - MAX_LOG_LINES);
                }
                self.log_lines.push(clean);
                self.streaming_line_open = true;
                if self.scroll_offset > 0 {
                    self.scroll_offset = self.scroll_offset.saturating_add(1);
                }
            }
        }
        for part in parts {
            if self.log_lines.len() >= MAX_LOG_LINES {
                self.log_lines
                    .drain(..self.log_lines.len() + 1 - MAX_LOG_LINES);
            }
            self.log_lines
                .push(sanitize_terminal_text(part.trim_end_matches('\r')));
            if self.scroll_offset > 0 {
                self.scroll_offset = self.scroll_offset.saturating_add(1);
            }
        }
        self.clamp_scroll();
        self.dirty = true;
    }
    pub(crate) fn clamp_scroll(&mut self) {
        self.scroll_offset = self
            .scroll_offset
            .min(self.log_lines.len().saturating_sub(1));
    }
    fn clamp_cursor(&mut self) {
        self.cursor_byte_pos = floor_utf8(&self.input_buf, self.cursor_byte_pos);
    }
    fn prev_char_boundary(&self) -> usize {
        if self.cursor_byte_pos == 0 {
            0
        } else {
            floor_utf8(&self.input_buf, self.cursor_byte_pos.saturating_sub(1))
        }
    }
    fn next_char_boundary(&self) -> usize {
        if self.cursor_byte_pos >= self.input_buf.len() {
            self.input_buf.len()
        } else {
            ceil_utf8(&self.input_buf, self.cursor_byte_pos.saturating_add(1))
        }
    }
    pub(crate) fn autocomplete(&mut self) {
        if !self.input_buf.starts_with('/') {
            return;
        }
        let (q, needle) = (
            self.input_buf.as_str(),
            self.input_buf.trim_start_matches('/'),
        );
        let hit = SLASH_CMDS.iter().find(|c| c.starts_with(q)).or_else(|| {
            (!needle.is_empty())
                .then(|| SLASH_CMDS.iter().find(|c| c.contains(needle)))
                .flatten()
        });
        if let Some(&first) = hit {
            (self.input_buf, self.cursor_byte_pos, self.dirty) = (first.into(), first.len(), true);
        }
    }
    pub(crate) fn refresh_at_completions(&mut self, repo: &Path, l: &DurableStepLedger) {
        if let Some((_, _, q)) = active_at_token(&self.input_buf, self.cursor_byte_pos) {
            let q_owned = q.to_owned();
            if self.ws_cache.is_none() {
                let mut c = WorkspaceCache::default();
                refresh_dirty_files_incremental(&mut c, repo);
                self.ws_cache = Some(Arc::new(std::sync::Mutex::new(c)));
            }
            if let Some(ref cache) = self.ws_cache
                && let Ok(g) = cache.try_lock()
            {
                self.at_completions = complete_at_mentions_from_cache(&g, l, &q_owned);
            }
            self.at_selected = self
                .at_selected
                .min(self.at_completions.len().saturating_sub(1));
        } else {
            self.at_completions.clear();
            self.at_selected = 0;
        }
    }
    pub(crate) fn autocomplete_with_context(&mut self, repo: &Path, l: &DurableStepLedger) -> bool {
        if self.input_buf.starts_with('/') {
            self.autocomplete();
            return true;
        }
        let Some((start, end, _)) = active_at_token(&self.input_buf, self.cursor_byte_pos) else {
            return false;
        };
        if self.at_completions.is_empty() {
            self.refresh_at_completions(repo, l);
        }
        let Some(chosen) = self
            .at_completions
            .get(self.at_selected)
            .or_else(|| self.at_completions.first())
            .cloned()
        else {
            return false;
        };
        self.input_buf.replace_range(start..end, &chosen);
        (self.cursor_byte_pos, self.at_selected, self.dirty) = (start + chosen.len(), 0, true);
        self.at_completions.clear();
        true
    }
    pub(crate) fn handle_approval_key(&mut self, k: KeyEvent) -> Option<ApprovalOutcome> {
        let pa = self.pending_approval.as_mut()?;
        if pa.feedback_mode {
            let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
            self.dirty = true;
            return match k.code {
                KeyCode::Esc => {
                    pa.feedback_mode = false;
                    pa.feedback_buf.clear();
                    None
                }
                KeyCode::Enter => {
                    let fb = pa.feedback_buf.trim().to_owned();
                    self.push_log("[rejected] feedback sent to model");
                    Some(ApprovalOutcome::Reject((!fb.is_empty()).then_some(fb)))
                }
                KeyCode::Backspace => {
                    pa.feedback_buf.pop();
                    None
                }
                KeyCode::Char(c) if !ctrl => {
                    pa.feedback_buf.push(c);
                    None
                }
                _ => None,
            };
        }
        if k.modifiers != KeyModifiers::NONE {
            return None;
        }
        self.dirty = true;
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => {
                pa.scroll = pa.scroll.saturating_sub(1);
                None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                pa.scroll = pa.scroll.saturating_add(1);
                None
            }
            KeyCode::PageUp => {
                pa.scroll = pa.scroll.saturating_sub(10);
                None
            }
            KeyCode::PageDown => {
                pa.scroll = pa.scroll.saturating_add(10);
                None
            }
            KeyCode::Tab => {
                let n: usize = pa.selected_hunks.values().map(Vec::len).sum();
                if n > 0 {
                    pa.focused_hunk = (pa.focused_hunk + 1) % n;
                }
                None
            }
            KeyCode::Char(' ') | KeyCode::Char('s') => {
                if let Some(f) = pa
                    .selected_hunks
                    .values_mut()
                    .flatten()
                    .nth(pa.focused_hunk)
                {
                    *f = !*f;
                }
                None
            }
            KeyCode::Char('r') => {
                pa.feedback_mode = true;
                pa.feedback_buf.clear();
                None
            }
            KeyCode::Char('y') => {
                let (ps, sel) = (pa.prefixes.join(", "), pa.accepted_hunk_indices());
                self.push_log(format!("[approved] {ps}"));
                Some(ApprovalOutcome::Approve(sel))
            }
            KeyCode::Char('a') => {
                let (ps, sel) = (pa.prefixes.clone(), pa.accepted_hunk_indices());
                let saved: Vec<String> = ps
                    .into_iter()
                    .filter(|p| {
                        !["run_cmd", "codemode", "spawn_swarm"].contains(&p.as_str())
                            && self.allowed_prefixes.insert(p.clone())
                    })
                    .collect();
                if saved.is_empty() {
                    self.push_log(
                        "[confirm] run_cmd/codemode cannot be session auto-approved; approved once",
                    );
                } else {
                    self.push_log(format!("[approved always] {}", saved.join(", ")));
                }
                Some(ApprovalOutcome::Approve(sel))
            }
            KeyCode::Char('n') | KeyCode::Esc => {
                self.push_log("[rejected] tool call cancelled by user");
                Some(ApprovalOutcome::Reject(None))
            }
            _ => None,
        }
    }
    pub(crate) fn insert_paste(&mut self, text: &str) {
        self.clamp_cursor();
        let clean: String = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .chars()
            .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
            .collect();
        if clean.is_empty() {
            return;
        }
        self.input_buf.insert_str(self.cursor_byte_pos, &clean);
        self.cursor_byte_pos += clean.len();
        self.dirty = true;
    }
    pub(crate) fn handle_key(
        &mut self,
        k: KeyEvent,
        cfg: &Config,
        l: &mut DurableStepLedger,
        mem: &mut MemoryEpochState,
    ) -> bool {
        if k.kind != KeyEventKind::Press {
            return false;
        }
        let (ctrl, shift, alt) = (
            k.modifiers.contains(KeyModifiers::CONTROL),
            k.modifiers.contains(KeyModifiers::SHIFT),
            k.modifiers.contains(KeyModifiers::ALT),
        );
        if ctrl
            && (k.code == KeyCode::Char('c')
                || (k.code == KeyCode::Char('d') && self.input_buf.is_empty()))
        {
            return true;
        }
        self.dirty = true;
        self.clamp_cursor();
        match k.code {
            KeyCode::Esc => {
                self.at_completions.clear();
                if self.show_help {
                    self.show_help = false;
                } else if !self.input_buf.is_empty() {
                    (self.input_buf, self.cursor_byte_pos) = (String::new(), 0);
                }
            }
            KeyCode::Tab => {
                let repo = self.repo_root.clone();
                self.autocomplete_with_context(&repo, l);
            }
            KeyCode::PageUp => {
                self.scroll_offset = self.scroll_offset.saturating_add(10);
                self.clamp_scroll();
            }
            KeyCode::PageDown => self.scroll_offset = self.scroll_offset.saturating_sub(10),
            KeyCode::Left => {
                self.cursor_byte_pos = self.prev_char_boundary();
                let r = self.repo_root.clone();
                self.refresh_at_completions(&r, l);
            }
            KeyCode::Right => {
                self.cursor_byte_pos = self.next_char_boundary();
                let r = self.repo_root.clone();
                self.refresh_at_completions(&r, l);
            }
            KeyCode::Home if ctrl => self.scroll_offset = self.log_lines.len().saturating_sub(1),
            KeyCode::End if ctrl => self.scroll_offset = 0,
            KeyCode::Home | KeyCode::Char('a') if k.code == KeyCode::Home || ctrl => {
                self.cursor_byte_pos = 0
            }
            KeyCode::End | KeyCode::Char('e') if k.code == KeyCode::End || ctrl => {
                self.cursor_byte_pos = self.input_buf.len()
            }
            KeyCode::Char('z') if ctrl && self.input_buf.is_empty() => {
                if self.in_flight {
                    self.push_log("[undo] cannot undo while turn is in flight");
                } else {
                    self.pending_undo = true;
                }
            }
            KeyCode::Char('u') if ctrl => {
                self.input_buf.drain(..self.cursor_byte_pos);
                self.cursor_byte_pos = 0;
                self.at_completions.clear();
            }
            KeyCode::Char('w') if ctrl => {
                let mut p = self.cursor_byte_pos;
                while p > 0 {
                    let prev = floor_utf8(&self.input_buf, p - 1);
                    if self.input_buf[prev..p].chars().all(char::is_whitespace) {
                        p = prev;
                    } else {
                        break;
                    }
                }
                while p > 0 {
                    let prev = floor_utf8(&self.input_buf, p - 1);
                    if !self.input_buf[prev..p].chars().all(char::is_whitespace) {
                        p = prev;
                    } else {
                        break;
                    }
                }
                self.input_buf.drain(p..self.cursor_byte_pos);
                self.cursor_byte_pos = p;
                let repo = self.repo_root.clone();
                self.refresh_at_completions(&repo, l);
            }
            KeyCode::Delete if self.cursor_byte_pos < self.input_buf.len() => {
                let n = self.next_char_boundary();
                self.input_buf.drain(self.cursor_byte_pos..n);
                let repo = self.repo_root.clone();
                self.refresh_at_completions(&repo, l);
            }
            KeyCode::Backspace if self.cursor_byte_pos > 0 => {
                let p = self.prev_char_boundary();
                self.input_buf.drain(p..self.cursor_byte_pos);
                self.cursor_byte_pos = p;
                let repo = self.repo_root.clone();
                self.refresh_at_completions(&repo, l);
            }
            KeyCode::Up if !self.at_completions.is_empty() => {
                self.at_selected = self.at_selected.saturating_sub(1)
            }
            KeyCode::Down if !self.at_completions.is_empty() => {
                self.at_selected =
                    (self.at_selected + 1).min(self.at_completions.len().saturating_sub(1))
            }
            KeyCode::Up if shift || self.history.is_empty() => {
                self.scroll_offset = self.scroll_offset.saturating_add(1);
                self.clamp_scroll();
            }
            KeyCode::Down if shift || self.history.is_empty() => {
                self.scroll_offset = self.scroll_offset.saturating_sub(1)
            }
            KeyCode::Up => {
                let next = self
                    .history_idx
                    .map_or(self.history.len().saturating_sub(1), |i| {
                        i.saturating_sub(1)
                    });
                self.history_idx = Some(next);
                if let Some(h) = self.history.get(next) {
                    self.input_buf.clone_from(h);
                    self.cursor_byte_pos = self.input_buf.len();
                }
            }
            KeyCode::Down => {
                if let Some(i) = self.history_idx {
                    if i + 1 < self.history.len() {
                        self.history_idx = Some(i + 1);
                        self.input_buf.clone_from(&self.history[i + 1]);
                        self.cursor_byte_pos = self.input_buf.len();
                    } else {
                        (self.history_idx, self.input_buf, self.cursor_byte_pos) =
                            (None, String::new(), 0);
                    }
                }
            }
            KeyCode::Enter if alt || shift => {
                self.input_buf.insert(self.cursor_byte_pos, '\n');
                self.cursor_byte_pos += 1;
            }
            KeyCode::Enter
                if self.cursor_byte_pos > 0
                    && self.input_buf[..self.cursor_byte_pos].ends_with('\\') =>
            {
                let p = self.cursor_byte_pos - 1;
                self.input_buf.replace_range(p..self.cursor_byte_pos, "\n");
            }
            KeyCode::Enter => {
                self.at_completions.clear();
                let cmd = std::mem::take(&mut self.input_buf);
                (self.cursor_byte_pos, self.history_idx, self.scroll_offset) = (0, None, 0);
                if !cmd.trim().is_empty() {
                    if self.history.len() >= MAX_HISTORY_LINES {
                        self.history
                            .drain(..self.history.len() + 1 - MAX_HISTORY_LINES);
                    }
                    self.history.push(cmd.clone());
                }
                if self.in_flight && !cmd.trim().starts_with('/') {
                    let t = cmd.trim();
                    if !t.is_empty() {
                        self.push_log(format!("[steer queued] {t}"));
                        self.steering_queue.push(t.to_owned());
                    }
                    return false;
                }
                return self.handle_slash_command(&cmd, cfg, l, mem);
            }
            KeyCode::Char(c) if !ctrl => {
                let was_empty = self.input_buf.is_empty();
                self.input_buf.insert(self.cursor_byte_pos, c);
                self.cursor_byte_pos += c.len_utf8();
                if was_empty && !self.in_flight {
                    self.keystroke_prewarm_pending = true;
                }
                let repo = self.repo_root.clone();
                self.refresh_at_completions(&repo, l);
            }
            _ => self.dirty = false,
        }
        false
    }
    pub(crate) fn handle_slash_command(
        &mut self,
        cmd: &str,
        cfg: &Config,
        l: &mut DurableStepLedger,
        mem: &mut MemoryEpochState,
    ) -> bool {
        self.dirty = true;
        let t = cmd.trim();
        match t {
            "/quit" | "/exit" => return true,
            "/help" => self.show_help = !self.show_help,
            "/clear" => {
                self.log_lines.clear();
                (self.scroll_offset, self.streaming_line_open) = (0, false);
            }
            "/cache diff" => {
                if let Some(b) = &self.last_drift_blame {
                    let blk = b
                        .block_index
                        .map_or_else(|| "none".into(), |i| i.to_string());
                    self.push_log(format!(
                        "[/cache diff] DRIFT segment={} block={} expected={}.. actual={}..",
                        b.segment,
                        blk,
                        p12(&b.expected_hash),
                        p12(&b.actual_hash)
                    ));
                }
                if let Some(w) = &self.last_spill_warning {
                    self.push_log(format!("[/cache diff] SPILL {w}"));
                }
                if self.last_drift_blame.is_none() && self.last_spill_warning.is_none() {
                    self.push_log("[/cache diff] clean: no prefix drift or KV spill recorded");
                }
            }
            "/rewind" => match l.list_cas_commits(None, 10) {
                Ok(cs) if cs.is_empty() => self.push_log("[/rewind] no CAS commits recorded"),
                Ok(cs) => {
                    for c in cs {
                        self.push_log(format!(
                            "[/rewind] {} tree={}.. ({})",
                            c.commit_id,
                            p12(&c.tree_hash),
                            c.created_at
                        ));
                    }
                }
                Err(e) => self.push_log(format!("[/rewind] {e}")),
            },
            _ if t.starts_with("/rewind ") => {
                if self.in_flight {
                    self.push_log("[/rewind] cannot rewind while turn is in flight");
                    return false;
                }
                let rest = t.strip_prefix("/rewind ").unwrap_or("").trim();
                let (force, id) = rest
                    .strip_prefix("--force ")
                    .map_or((false, rest), |r| (true, r.trim()));
                let repo = self.repo_root.clone();
                match l.rewind_to_commit_guarded(&self.session_id, id, &repo, force) {
                    Ok(RewindOutcome::Blocked { continuity }) => {
                        if let Some(n) = continuity.reconciliation_notice {
                            self.push_log(n);
                        }
                        self.push_log(format!(
                            "Use /rewind --force {id} to proceed with explicit reconciliation."
                        ));
                    }
                    Ok(RewindOutcome::Restored {
                        receipt,
                        continuity,
                    }) => {
                        let notice = format_rewind_notice(&receipt);
                        self.push_log(&notice);
                        self.steering_queue
                            .push(format!("[rewind_notice] {notice}"));
                        if let Some(n) = continuity.reconciliation_notice {
                            self.push_log(n);
                        }
                    }
                    Err(e) => self.push_log(format!("[/rewind] {e}")),
                }
            }
            "/fork" => self.push_log("[/fork] usage: /fork <cas_id> (see /rewind for commit IDs)"),
            _ if t.starts_with("/fork ") => {
                if self.in_flight {
                    self.push_log("[/fork] cannot fork while turn is in flight");
                    return false;
                }
                let cid = t.strip_prefix("/fork ").unwrap_or("").trim();
                if cid.is_empty() {
                    self.push_log("[/fork] usage: /fork <cas_id>");
                } else {
                    self.pending_fork = Some(cid.to_owned());
                }
            }
            "/resume" => match l.list_sessions(10) {
                Ok(ss) if ss.is_empty() => self.push_log("[/resume] no sessions recorded"),
                Ok(ss) => {
                    for s in ss {
                        self.push_log(format!("[/resume] {} ({:?})", s.session_id, s.phase));
                    }
                }
                Err(e) => self.push_log(format!("[/resume] {e}")),
            },
            _ if t.starts_with("/resume ") => {
                if self.in_flight {
                    self.push_log("[/resume] cannot resume while turn is in flight");
                    return false;
                }
                let sid = t.strip_prefix("/resume ").unwrap_or("").trim();
                if sid.is_empty() {
                    self.push_log("[/resume] usage: /resume <id|latest>");
                } else {
                    self.pending_resume = Some(sid.to_owned());
                }
            }
            _ if t.starts_with("/model ") => {
                let m = t.strip_prefix("/model ").unwrap_or("").trim();
                if m.is_empty() {
                    self.push_log("[/model] usage: /model <model_id>");
                } else {
                    self.pending_model_override = Some(m.to_owned());
                    self.push_log(format!("[/model] active model -> '{m}'"));
                }
            }
            _ if t.starts_with("/effort ") => {
                let e = t.strip_prefix("/effort ").unwrap_or("").trim();
                match ReasoningEffort::parse(e) {
                    Ok(eff) => {
                        self.pending_effort_override = Some(eff);
                        self.push_log(format!("[/effort] active effort -> '{e}'"));
                    }
                    Err(_) => self.push_log("[/effort] usage: /effort <low|medium|high|xhigh|max>"),
                }
            }
            _ if t == "/mcp" || t.starts_with("/mcp ") => {
                match t.strip_prefix("/mcp").unwrap_or("").trim() {
                    "" | "list" => {
                        if cfg.mcp_servers.is_empty() {
                            self.push_log("[/mcp] no MCP servers configured");
                        } else {
                            for (k, s) in &cfg.mcp_servers {
                                self.push_log(format!(
                                    "[/mcp] {k}: {}",
                                    s.url.as_deref().unwrap_or(&s.command)
                                ));
                            }
                        }
                    }
                    "reload" => {
                        self.pending_mcp_reload = true;
                        self.push_log("[/mcp] reloading deferred index...");
                    }
                    _ => self.push_log("[/mcp] usage: /mcp [list|reload]"),
                }
            }
            _ if t == "/mode" || t.starts_with("/mode ") => {
                match t.strip_prefix("/mode").unwrap_or("").trim() {
                    "" => self.push_log(format!("[/mode] current={}", self.approval_mode.as_str())),
                    "workspace-write" | "workspace" => {
                        self.approval_mode = ApprovalMode::WorkspaceWrite;
                        self.push_log("[/mode] workspace-write");
                    }
                    "auto" => {
                        self.approval_mode = ApprovalMode::Auto;
                        self.push_log("[/mode] auto");
                    }
                    "confirm" => {
                        self.approval_mode = ApprovalMode::Confirm;
                        self.push_log("[/mode] confirm");
                    }
                    "plan" => {
                        self.approval_mode = ApprovalMode::Plan;
                        self.push_log("[/mode] plan");
                    }
                    _ => self.push_log("[/mode] usage: /mode [workspace-write|auto|confirm|plan]"),
                }
            }
            _ if t.starts_with("/pin ") => {
                let rest = t.strip_prefix("/pin ").unwrap_or("").trim();
                if let Some((id, rule)) = rest
                    .split_once(' ')
                    .map(|(a, b)| (a.trim(), b.trim()))
                    .filter(|(a, b)| !a.is_empty() && !b.is_empty())
                {
                    self.pending_pins
                        .push((id.to_owned(), Some(rule.to_owned())));
                    self.push_log(format!("[/pin] pinned '{id}' ([system] frozen)"));
                } else {
                    self.push_log("[/pin] usage: /pin <id> <rule>");
                }
            }
            _ if t.starts_with("/unpin ") => {
                let id = t.strip_prefix("/unpin ").unwrap_or("").trim();
                if !id.is_empty() {
                    self.pending_pins.push((id.to_owned(), None));
                    self.push_log(format!("[/unpin] unpinned '{id}'"));
                } else {
                    self.push_log("[/unpin] usage: /unpin <id>");
                }
            }
            "/cache" => {
                let spills = self.spill_detector.spill_count();
                let sp = if spills == 0 {
                    "spills=0 (ok)".into()
                } else {
                    format!(
                        "spills={spills} (consec={})",
                        self.spill_detector.consecutive_spills()
                    )
                };
                let mut line = format!(
                    "[/cache] ep={} hit={:.1}% eff={:.1}% {sp} cost=${:.4} saved=${:.4}",
                    self.epoch_id,
                    self.warm_kv_hit_pct,
                    self.kv_efficiency_pct,
                    self.cumulative_cost_usd,
                    self.saved_usd
                );
                if self.wire_bytes > 0 {
                    let _ = write!(line, " wire={}B", self.wire_bytes);
                }
                if self.ok_turns > 0 {
                    let _ = write!(
                        line,
                        " $/ok=${:.4}",
                        self.cumulative_cost_usd / self.ok_turns as f64
                    );
                }
                if !self.econ_summary.is_empty() {
                    let _ = write!(line, " | {}", self.econ_summary);
                }
                if let Some(w) = &self.last_spill_warning {
                    let _ = write!(line, " | {w}");
                }
                self.push_log(line);
            }
            "/roles" => {
                self.push_log(format!(
                    "[roles] mode={:?} coord={} reviewer={} worker={} system1={}",
                    cfg.orchestration.mode,
                    role_m(&cfg.roles.coordinator),
                    role_m(&cfg.roles.reviewer),
                    role_m(&cfg.roles.worker),
                    role_m(&cfg.roles.system1)
                ));
                for w in cfg.anti_inversion_warnings() {
                    self.push_log(w);
                }
            }
            "/dream" => match mem.clone().start_dream(now_unix_secs(), 300) {
                Ok(d) if resolve_scout_binding(cfg).is_some() => {
                    *mem = d;
                    self.pending_dream = true;
                    self.push_log("[/dream] started background system1 consolidation");
                }
                Ok(d) => match l.materialize_memory_snapshot().and_then(|(h, v)| {
                    d.stage_next_snapshot(
                        h,
                        render_frozen_memory_with_docs(&v, &self.repo_root, FROZEN_DOC_MAX_BYTES),
                    )
                }) {
                    Ok(s) => {
                        *mem = s;
                        self.push_log("[/dream] staged snapshot for next epoch");
                    }
                    Err(e) => self.push_log(format!("[/dream] {e}")),
                },
                Err(e) => self.push_log(format!("[/dream] {e}")),
            },
            "/memory" => match l.materialize_memory_snapshot() {
                Ok((h, _)) => self.push_log(format!(
                    "[/memory] epoch={} hash={}...",
                    mem.active_epoch(),
                    p12(&h)
                )),
                Err(e) => self.push_log(format!("[/memory] {e}")),
            },
            "/compact" => match self.try_advance_epoch(mem) {
                Ok(next) => self.push_log(format!(
                    "[/compact] epoch={next} style={} (lockstep)",
                    self.style_state.frozen_style().as_str()
                )),
                Err(e) => self.push_log(format!("[/compact] {e}")),
            },
            _ if t == "/verify" || t.starts_with("/verify ") => {
                let cmd = t.strip_prefix("/verify").unwrap_or("").trim();
                if cmd.is_empty() {
                    self.push_log("[/verify] usage: /verify <test-cmd>");
                } else if self.in_flight {
                    self.push_log("[/verify] cannot verify while turn is in flight");
                } else {
                    self.pending_verify = Some(cmd.to_owned());
                    self.push_log(format!("[/verify] queued: {cmd}"));
                }
            }
            "/think" => {
                self.thinking_mode = match self.thinking_mode {
                    ThinkingMode::Collapsed => ThinkingMode::Summary,
                    ThinkingMode::Summary => ThinkingMode::Expanded,
                    ThinkingMode::Expanded => ThinkingMode::Collapsed,
                };
                self.push_log(format!("[/think] {:?}", self.thinking_mode));
            }
            _ if t == "/ste" || t.starts_with("/ste ") => {
                let res = match t.strip_prefix("/ste").unwrap_or("").trim() {
                    "" => {
                        let (n, m) = self.style_state.toggle_mid_window();
                        Ok((n.as_str(), Some(m)))
                    }
                    "on" | "ste80" => {
                        Ok(("ste80", self.style_state.set_mid_window(OutputStyle::Ste80)))
                    }
                    "off" | "default" => Ok((
                        "default",
                        self.style_state.set_mid_window(OutputStyle::Default),
                    )),
                    _ => Err("[/ste] usage: /ste [on|off]"),
                };
                match res {
                    Ok((s, Some(m))) => {
                        self.push_log(format!("[/ste] {s} ([system] frozen)"));
                        self.push_log(m);
                    }
                    Ok((s, None)) => self.push_log(format!("[/ste] already {s}")),
                    Err(e) => self.push_log(e),
                }
            }
            _ if t.starts_with("/memory ") => {
                let note = t.strip_prefix("/memory ").unwrap_or("").trim();
                match l.record_memory(
                    "user",
                    MemoryAction::Promote,
                    note,
                    None,
                    "tui:/memory",
                    self.epoch_id,
                ) {
                    Ok(e) => {
                        self.steering_queue
                            .push(format!("[memory_update] promoted #{}: {note}", e.id));
                        self.push_log(format!("[/memory] promoted #{} (prefix frozen)", e.id));
                    }
                    Err(e) => self.push_log(format!("[/memory] {e}")),
                }
            }
            _ if !t.is_empty() => {
                self.push_log(format!("> {t}"));
                self.pending_prompt = Some(t.to_owned());
            }
            _ => {}
        }
        self.clamp_scroll();
        false
    }
}

fn blk<'a>(t: &'a str) -> Block<'a> {
    Block::default().borders(Borders::ALL).title(t)
}
fn badge<'a>(t: &'a str, bg: Color) -> Span<'a> {
    Span::styled(
        t,
        Style::default()
            .fg(Color::Black)
            .bg(bg)
            .add_modifier(Modifier::BOLD),
    )
}
fn p_box<'a>(text: &'a str, title: &'a str) -> Paragraph<'a> {
    Paragraph::new(text)
        .wrap(Wrap { trim: false })
        .block(blk(title))
}

fn style_log_lines(lines: &[String]) -> Vec<Line<'_>> {
    let mut in_code = false;
    lines
        .iter()
        .map(|l| {
            let s = l.as_str();
            if s.trim_start().starts_with("```") {
                in_code = !in_code;
                return Line::from(Span::styled(s, Style::default().fg(Color::Yellow)));
            }
            if in_code {
                return Line::from(Span::styled(s, Style::default().fg(Color::Gray)));
            }
            let st = if s.starts_with("[error]")
                || s.starts_with("[SPILL]")
                || s.starts_with("[rejected]")
                || s.starts_with("✗ ")
            {
                Some(Style::default().fg(Color::Red).add_modifier(Modifier::BOLD))
            } else if s.starts_with("✓ ") {
                Some(
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                )
            } else if s.starts_with("@@")
                || s.starts_with("# ")
                || s.starts_with("## ")
                || s.starts_with("### ")
            {
                Some(
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                )
            } else if s.starts_with('+') && !s.starts_with("+++") {
                Some(Style::default().fg(Color::Green))
            } else if s.starts_with('-') && !s.starts_with("---") {
                Some(Style::default().fg(Color::Red))
            } else if s.starts_with("> ") {
                Some(Style::default().fg(Color::Cyan))
            } else {
                None
            };
            if let Some(st) = st {
                Line::from(Span::styled(s, st))
            } else if !s.contains('`') {
                Line::raw(s)
            } else {
                Line::from(
                    s.split('`')
                        .enumerate()
                        .filter(|(_, p)| !p.is_empty())
                        .map(|(i, p)| {
                            if i % 2 == 1 {
                                Span::styled(p, Style::default().fg(Color::Yellow))
                            } else {
                                Span::raw(p)
                            }
                        })
                        .collect::<Vec<_>>(),
                )
            }
        })
        .collect()
}

pub(crate) fn render_hud(frame: &mut Frame<'_>, hud: &HudTelemetry, sc: &mut HudScratch) {
    let has_steps = matches!(&hud.thinking_state, ThinkingViewState::Steps(st) if !st.is_empty());
    let think_h = if !has_steps && hud.thinking_mode != ThinkingMode::Expanded {
        1
    } else {
        match hud.thinking_mode {
            ThinkingMode::Collapsed => 1,
            ThinkingMode::Summary => 5,
            ThinkingMode::Expanded => 9,
        }
    };
    let input_rows = if hud.pending_approval.is_some() {
        1u16
    } else {
        (hud.input_buf.split('\n').count() as u16).clamp(1, 6)
    };
    let cmd_h = input_rows + 2;
    let ch = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(1),
            Constraint::Length(think_h),
            Constraint::Min(4),
            Constraint::Length(cmd_h),
            Constraint::Length(1),
        ])
        .split(frame.area());
    sc.header.clear();
    let _ = write!(
        sc.header,
        " {}@{} [{}|{}] | ${:.4}",
        hud.model,
        hud.provider,
        hud.role_label,
        hud.approval_mode.as_str(),
        hud.cumulative_cost_usd
    );
    if let Some(a) = hud.gateway_allowance_usd {
        let _ = write!(sc.header, " / ${a:.2} rem");
    }
    let _ = write!(
        sc.header,
        " | ep {} [lockstep] | {}us ",
        hud.epoch_id, hud.last_render_us
    );
    sc.saved_badge.clear();
    let _ = write!(sc.saved_badge, " ${:.4} saved ", hud.saved_usd);
    let spills = hud.spill_detector.spill_count();
    let mut spans = vec![
        badge(" aevitern ", Color::Cyan),
        Span::raw(sc.header.as_str()),
        badge(sc.saved_badge.as_str(), Color::Green),
    ];
    if hud.style_state.active_style().is_ste80() {
        spans.extend([Span::raw(" "), badge("[STE]", Color::Yellow)]);
    }
    if spills > 0 {
        sc.spill_badge.clear();
        let _ = write!(sc.spill_badge, "[SPILL x{spills}]");
        spans.extend([Span::raw(" "), badge(sc.spill_badge.as_str(), Color::Red)]);
    }
    if let Some(ob) = hud.optchat_badge {
        spans.extend([
            Span::raw(" "),
            badge(
                ob,
                if ob.ends_with("ready") {
                    Color::Green
                } else {
                    Color::Magenta
                },
            ),
        ]);
    }
    let hud_title = if hud.mode == OrchestrationMode::Solo {
        "HUD [Solo]"
    } else {
        "HUD [Asymmetric]"
    };
    frame.render_widget(
        Paragraph::new(Line::from(spans)).block(blk(hud_title)),
        ch[0],
    );
    let ctx_r = if hud.ctx_max_tokens == 0 {
        0.0
    } else {
        (hud.ctx_tokens as f64 / hud.ctx_max_tokens as f64).clamp(0.0, 1.0)
    };
    sc.kv_lbl.clear();
    let _ = write!(
        sc.kv_lbl,
        " ctx {}/{} ({:.0}%) | kv {:.1}% (eff {:.1}%) ",
        hud.ctx_tokens,
        hud.ctx_max_tokens,
        ctx_r * 100.0,
        hud.warm_kv_hit_pct,
        hud.kv_efficiency_pct
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![badge(sc.kv_lbl.as_str(), Color::Cyan)])),
        ch[1],
    );
    let think_title = match hud.thinking_mode {
        ThinkingMode::Collapsed => "Thinking (Collapsed)",
        ThinkingMode::Summary => "Thinking (Summary)",
        ThinkingMode::Expanded => "Thinking (Expanded)",
    };
    let think_text: &str = match &hud.thinking_state {
        ThinkingViewState::WaitingForThinking => "Waiting for thinking content",
        ThinkingViewState::NoThinkingSupplied => "No thinking content supplied",
        ThinkingViewState::Steps(st) => {
            sc.think_buf.clear();
            if hud.thinking_mode == ThinkingMode::Collapsed {
                let _ = write!(
                    sc.think_buf,
                    "Thinking: {} steps (/think to expand)",
                    st.len()
                );
            } else {
                let slice = if hud.thinking_mode == ThinkingMode::Expanded {
                    &st[..]
                } else {
                    &st[st.len().saturating_sub(3)..]
                };
                for (i, s) in slice.iter().enumerate() {
                    if i > 0 {
                        sc.think_buf.push('\n');
                    }
                    if s.summary.bytes().any(|b| b < 0x20 || b == 0x7f) {
                        let _ = write!(
                            sc.think_buf,
                            "{} {}",
                            s.role.icon(),
                            sanitize_terminal_text(&s.summary)
                        );
                    } else {
                        let _ = write!(sc.think_buf, "{} {}", s.role.icon(), s.summary);
                    }
                }
            }
            sc.think_buf.as_str()
        }
    };
    if think_h == 1 {
        frame.render_widget(
            Paragraph::new(think_text).style(Style::default().fg(Color::DarkGray)),
            ch[2],
        );
    } else {
        frame.render_widget(
            Paragraph::new(think_text)
                .wrap(Wrap { trim: false })
                .block(blk(think_title)),
            ch[2],
        );
    }
    let (vis, inner_w, end) = (
        ch[3].height.saturating_sub(2).max(1) as usize,
        ch[3].width.saturating_sub(2).max(1) as usize,
        hud.log_lines.len().saturating_sub(hud.scroll_offset),
    );
    let styled_lines =
        style_log_lines(&hud.log_lines[end.saturating_sub(vis.saturating_mul(2).max(vis))..end]);
    let total_vrows: usize = styled_lines
        .iter()
        .map(|l| l.width().div_ceil(inner_w).max(1))
        .sum();
    let stitle = if hud.scroll_offset > 0 {
        sc.session_title.clear();
        let _ = write!(sc.session_title, "Session (+{} lines)", hud.scroll_offset);
        sc.session_title.as_str()
    } else {
        "Session"
    };
    frame.render_widget(
        Paragraph::new(styled_lines)
            .wrap(Wrap { trim: false })
            .scroll((total_vrows.saturating_sub(vis) as u16, 0))
            .block(blk(stitle)),
        ch[3],
    );
    if let Some(pa) = &hud.pending_approval {
        render_approval_modal(frame, pa, ch[3], ch[4]);
    } else {
        sc.input_clean.clear();
        for ch_c in hud.input_buf.chars() {
            if ch_c == '\n' || !ch_c.is_control() {
                sc.input_clean.push(ch_c);
            }
        }
        let cmd_title = if hud.in_flight {
            "Command (Enter queues [user_steering] | Alt+Enter:newline)"
        } else {
            "Command (Alt+Enter:newline)"
        };
        let raw_pre = &hud.input_buf[..floor_utf8(&hud.input_buf, hud.cursor_byte_pos)];
        let cur_row = raw_pre.bytes().filter(|&b| b == b'\n').count() as u16;
        let last_seg = raw_pre.rsplit_once('\n').map_or(raw_pre, |(_, s)| s);
        let col = Span::raw(if last_seg.bytes().any(|b| b < 0x20 || b == 0x7f) {
            sanitize_terminal_text(last_seg)
        } else {
            last_seg.to_owned()
        })
        .width() as u16;
        let (vscroll, hscroll) = (
            cur_row.saturating_sub(ch[4].height.saturating_sub(3)),
            col.saturating_sub(ch[4].width.saturating_sub(3)),
        );
        frame.render_widget(
            Paragraph::new(sc.input_clean.as_str())
                .scroll((vscroll, hscroll))
                .block(blk(cmd_title)),
            ch[4],
        );
        frame.set_cursor_position((
            ch[4]
                .x
                .saturating_add(1)
                .saturating_add(col.saturating_sub(hscroll)),
            ch[4]
                .y
                .saturating_add(1)
                .saturating_add(cur_row.saturating_sub(vscroll)),
        ));
        if !hud.at_completions.is_empty() {
            render_at_picker(frame, &hud.at_completions, hud.at_selected, ch[3]);
        }
    }
    if hud.in_flight {
        sc.status_bar.clear();
        let (spin, elapsed) = (
            SPINNER[hud.spinner_tick % SPINNER.len()],
            hud.in_flight_since
                .map_or(0.0, |t| t.elapsed().as_secs_f64()),
        );
        if let Some((idx, total, ref name, ref prev)) = hud.active_tool {
            let _ = write!(
                sc.status_bar,
                " {spin} [{idx}/{total}] {name}: {prev} ({elapsed:.1}s) | Esc:cancel "
            );
        } else {
            let _ = write!(
                sc.status_bar,
                " {spin} Streaming ({elapsed:.1}s) | Esc:cancel "
            );
        }
        frame.render_widget(
            Paragraph::new(sc.status_bar.as_str()).style(Style::default().fg(Color::Cyan)),
            ch[5],
        );
    } else {
        frame.render_widget(
            Paragraph::new(HINT_BAR).style(Style::default().fg(Color::DarkGray)),
            ch[5],
        );
    }
    if hud.show_help {
        frame.render_widget(Clear, ch[3]);
        frame.render_widget(p_box(HELP_TEXT, "Help (Esc or /help to close)"), ch[3]);
    }
}

fn render_at_picker(f: &mut Frame<'_>, items: &[String], sel: usize, a: Rect) {
    let h = (items.len() as u16 + 2).min(a.height);
    if h < 3 {
        return;
    }
    let pop = Rect::new(a.x, a.y + a.height - h, a.width, h);
    let mut ls = Vec::with_capacity(items.len());
    for (i, s) in items.iter().enumerate() {
        let p = if i == sel { "> " } else { "  " };
        let c = if i == sel { Color::Yellow } else { Color::Cyan };
        ls.push(sl(format!("{p}{s}"), c, i == sel));
    }
    f.render_widget(Clear, pop);
    let w = Paragraph::new(ls).block(blk("@ Completions (Tab=insert, Up/Dn=select)"));
    f.render_widget(w, pop);
}

fn render_approval_modal(f: &mut Frame<'_>, pa: &PendingApproval, main: Rect, bar: Rect) {
    let (mut ls, mut gi) = (Vec::<Line<'_>>::new(), 0usize);
    if let Some(ov) = pa.shadow.as_ref().filter(|s| !s.files.is_empty()) {
        for sf in &ov.files {
            let p = sanitize_terminal_text(&sf.path);
            ls.push(sl(format!("=== {p} ==="), Color::Cyan, true));
            let flags = pa.selected_hunks.get(&sf.path);
            for (hi, h) in sf.hunks.iter().enumerate() {
                let ck = flags.and_then(|v| v.get(hi)).copied().unwrap_or(true);
                let foc = gi == pa.focused_hunk;
                let (m, x) = (if foc { ">" } else { " " }, if ck { "x" } else { " " });
                let hdr = format!("{m}[{x}] Hunk #{hi} {}", sanitize_terminal_text(&h.header));
                let hc = if foc { Color::Yellow } else { Color::Magenta };
                ls.push(sl(hdr, hc, foc));
                for dl in &h.lines {
                    let c = sanitize_terminal_text(dl);
                    let col = match c.as_bytes().first() {
                        Some(b'+') => Color::Green,
                        Some(b'-') => Color::Red,
                        _ => Color::Gray,
                    };
                    ls.push(sl(c, col, false));
                }
                gi += 1;
            }
        }
        let nf = ov.non_file_ops.iter().flat_map(|o| o.lines());
        ls.extend(nf.map(|l| sl(sanitize_terminal_text(l), Color::Yellow, false)));
    } else {
        for l in pa.preview.lines() {
            ls.push(Line::raw(sanitize_terminal_text(l)));
        }
    }
    let ttl = format!(
        "Shadow Diff ({}) [scroll:{}]",
        pa.prefixes.join(", "),
        pa.scroll
    );
    f.render_widget(Clear, main);
    let sc = pa.scroll.min(u16::MAX as usize) as u16;
    let p = Paragraph::new(ls).wrap(Wrap { trim: false });
    f.render_widget(p.scroll((sc, 0)).block(blk(&ttl)), main);
    let hint = " [Up/Dn j/k] Scroll | [Tab] Hunk | [Space/s] Toggle | [y] Commit | [r] Feedback | [n] Reject | [a] Allow ";
    let fb = sanitize_terminal_text(&pa.feedback_buf);
    let act = if pa.feedback_mode {
        format!("Feedback (Enter=send, Esc=back): {fb}")
    } else {
        hint.into()
    };
    let bw = Paragraph::new(act).style(Style::default().fg(Color::Yellow));
    f.render_widget(bw.block(blk("Approval Actions")), bar);
}

struct TermGuard;
impl Drop for TermGuard {
    fn drop(&mut self) {
        let _ = (
            disable_raw_mode(),
            execute!(
                io::stdout(),
                DisableMouseCapture,
                DisableBracketedPaste,
                crossterm::cursor::Show,
                LeaveAlternateScreen
            ),
        );
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ToolCallMeta {
    pub(crate) inner_ops: Vec<String>,
    pub(crate) inner_errors: usize,
    pub(crate) first_error: Option<(String, String)>,
    pub(crate) cas_commits: Vec<String>,
    pub(crate) last_compile_ok: Option<bool>,
}

pub(crate) struct ToolBatchOutcome {
    pub(crate) outputs: Vec<(Option<String>, String, String, bool, String)>,
    pub(crate) metas: Vec<ToolCallMeta>,
    pub(crate) compact_requested: bool,
    pub(crate) diff_changed: bool,
    pub(crate) engine: Option<CodemodeEngine>,
}

impl ToolBatchOutcome {
    fn single_err(tag: &str, err: impl std::fmt::Display) -> Self {
        Self {
            outputs: vec![(
                None,
                tag.into(),
                String::new(),
                false,
                serde_json::json!({"ok": false, "error": err.to_string()}).to_string(),
            )],
            metas: vec![ToolCallMeta::default()],
            compact_requested: false,
            diff_changed: false,
            engine: None,
        }
    }
}

pub(crate) fn observe_tool_batch_doom(
    doom: &mut DoomLoopGuard,
    outputs: &[(Option<String>, String, String, bool, String)],
    metas: &[ToolCallMeta],
    diff_changed: bool,
) -> (bool, Option<DoomLoopAction>) {
    let (mut all_ok, mut all_ro, mut first_call, mut first_fail) = (true, true, None, None);
    for (i, (_, name, args, ok, out_s)) in outputs.iter().enumerate() {
        let meta = metas.get(i);
        let eff_ok =
            *ok && meta.is_none_or(|m| m.inner_errors == 0) && !tool_call_failed(name, *ok, out_s);
        (all_ok, all_ro) = (all_ok && eff_ok, all_ro && eff_ok && is_readonly_tool(name));
        first_call = first_call.or(Some((name.as_str(), args.as_str())));
        if !eff_ok && first_fail.is_none() {
            let fe = meta
                .and_then(|m| m.first_error.clone())
                .or_else(|| extract_first_error_from_json(out_s));
            first_fail = Some((name.as_str(), args.as_str(), out_s.as_str(), fe));
        }
    }
    let act = if all_ok && all_ro {
        None
    } else if let Some((nm, args, out_s, fe)) = first_fail {
        Some(match (nm, fe) {
            ("codemode", Some((op, err))) => doom.observe_codemode_failure(&op, &err, diff_changed),
            (_, Some((_, err))) => doom.observe(nm, args, &err, diff_changed),
            _ => doom.observe(nm, args, out_s, diff_changed),
        })
    } else {
        first_call.map(|(nm, args)| doom.observe(nm, args, "", diff_changed))
    };
    (all_ok, act)
}

enum TurnEvent {
    Input(Event),
    Delta(u64, String),
    ReasoningDelta(u64, String),
    ToolStart {
        turn_gen: u64,
        idx: usize,
        total: usize,
        name: String,
        arg_preview: String,
    },
    LlmDone(u64, LlmResponse, f64, u64, String, String),
    ToolsDone(u64, ToolBatchOutcome),
    Error(u64, String),
    Allowance(f64),
    ShadowCompactionDone {
        target_epoch: u64,
        result: std::result::Result<String, String>,
    },
    DreamDone(std::result::Result<String, String>),
}

pub(crate) type ToolStartCb = Arc<dyn Fn(usize, usize, &str, &str) + Send + Sync>;

pub(crate) type SharedWsCache = Arc<std::sync::Mutex<WorkspaceCache>>;

pub(crate) fn new_codemode(
    ws: (PathBuf, String, Option<PathBuf>, Option<SharedWsCache>),
    deps: (McpRegistry, Option<McpInvoker>, &str),
    flags: (bool, bool, u64, bool),
) -> Result<CodemodeEngine> {
    let lease = SandboxLease::for_solver(ws.0.clone(), flags.1);
    let mut cfg = CodemodeConfig::for_solver(ws.0, flags.1);
    cfg.host_cmd_timeout_cap_s = flags.2;
    if flags.3 {
        cfg.write_paths.clear();
    }
    let mut e = CodemodeEngine::new(cfg, deps.0)?
        .with_prompt_fingerprints(extract_prompt_fingerprints(deps.2))
        .with_session_id(ws.1)
        .with_sandbox(!flags.0)
        .with_sandbox_lease(lease);
    if let Some(lp) = ws.2 {
        e = e.with_ledger_path(lp);
    }
    if let Some(cache) = ws.3 {
        e = e.with_workspace_cache(cache);
    }
    if let Some(iv) = deps.1 {
        e = e.with_mcp_invoker(iv);
    }
    Ok(e)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_tool_batch_async(
    mut eng_slot: Option<CodemodeEngine>,
    repo: PathBuf,
    sid: String,
    tool_calls: Vec<WireToolCall>,
    fallback_blocks: Vec<String>,
    mcp: McpRegistry,
    inv: Option<McpInvoker>,
    sys_prompt: String,
    ledger_path: Option<PathBuf>,
    sandbox: (bool, bool),
    host_cmd_timeout_cap_s: u64,
    cancel_rx: Option<tokio::sync::watch::Receiver<bool>>,
    on_tool_start: Option<ToolStartCb>,
    swarm_inv: Option<SwarmInvoker>,
) -> ToolBatchOutcome {
    tokio::task::spawn_blocking(move || {
        let all_ro_batch =
            !tool_calls.is_empty() && tool_calls.iter().all(|tc| is_readonly_tool(&tc.name));
        let may_run_shell = tool_calls.iter().any(|tc| {
            matches!(tc.name.as_str(), "run_cmd" | "spawn_swarm")
                || (tc.name == "codemode"
                    && (tc.arguments.contains("run_cmd") || tc.arguments.contains("spawn_swarm")))
        }) || fallback_blocks
            .iter()
            .any(|b| b.contains("run_cmd") || b.contains("spawn_swarm"));
        if eng_slot.is_none() {
            match new_codemode(
                (repo.clone(), sid.clone(), ledger_path.clone(), None),
                (mcp, inv, &sys_prompt),
                (sandbox.0, sandbox.1, host_cmd_timeout_cap_s, false),
            ) {
                Ok(e) => eng_slot = Some(e),
                Err(e) => return ToolBatchOutcome::single_err("init", e),
            }
        }
        eng_slot = eng_slot.map(|e| e.set_swarm_invoker(swarm_inv));
        let (mut outputs, mut metas, mut compact_requested) = (Vec::new(), Vec::new(), false);
        let Some(eng) = eng_slot.as_ref() else {
            return ToolBatchOutcome {
                outputs,
                metas,
                compact_requested,
                diff_changed: false,
                engine: eng_slot,
            };
        };
        let fmt_res = |r: Result<CodemodeResult>| match r {
            Ok(res) => {
                let eff_ok = res.effective_ok();
                let meta = ToolCallMeta {
                    inner_ops: res.inner_ops.clone(),
                    inner_errors: res.inner_errors,
                    first_error: res.first_error.clone(),
                    cas_commits: res.cas_commits.clone(),
                    last_compile_ok: res.last_compile_ok,
                };
                let out = compact_tool_output(
                    &serde_json::to_string(&res).unwrap_or_else(|_| "{}".into()),
                    DEFAULT_TOOL_MAX_LINES,
                    DEFAULT_TOOL_MAX_BYTES,
                );
                (eff_ok, res.compact_requested, out, meta)
            }
            Err(e) => (
                false,
                false,
                compact_tool_output(
                    &serde_json::json!({"ok": false, "error": e.to_string()}).to_string(),
                    DEFAULT_TOOL_MAX_LINES,
                    DEFAULT_TOOL_MAX_BYTES,
                ),
                ToolCallMeta::default(),
            ),
        };
        if !tool_calls.is_empty() {
            let total = tool_calls.len();
            if all_ro_batch && total > 1 {
                let batch_res: Vec<_> = std::thread::scope(|s| {
                    let hs: Vec<_> = tool_calls
                        .iter()
                        .enumerate()
                        .map(|(i, tc)| {
                            let (crx, cb) = (cancel_rx.clone(), on_tool_start.clone());
                            s.spawn(move || {
                                if let Some(ref f) = cb {
                                    f(
                                        i + 1,
                                        total,
                                        &tc.name,
                                        &tc.arguments[..floor_utf8(&tc.arguments, 60)],
                                    );
                                }
                                fmt_res(eng.invoke_wire_tool_with_cancel(
                                    &tc.name,
                                    &tc.arguments,
                                    crx,
                                ))
                            })
                        })
                        .collect();
                    hs.into_iter()
                        .map(|h| {
                            h.join().unwrap_or_else(|_| {
                                (
                                    false,
                                    false,
                                    r#"{"ok":false,"error":"tool thread panicked"}"#.into(),
                                    ToolCallMeta::default(),
                                )
                            })
                        })
                        .collect()
                });
                for (tc, (ok, cr, s, meta)) in tool_calls.iter().zip(batch_res) {
                    compact_requested |= cr;
                    outputs.push((
                        Some(tc.id.clone()),
                        tc.name.clone(),
                        tc.arguments.clone(),
                        ok,
                        s,
                    ));
                    metas.push(meta);
                }
            } else {
                for (i, tc) in tool_calls.iter().enumerate() {
                    if let Some(ref f) = on_tool_start {
                        f(
                            i + 1,
                            total,
                            &tc.name,
                            &tc.arguments[..floor_utf8(&tc.arguments, 60)],
                        );
                    }
                    let (ok, cr, s, meta) = fmt_res(eng.invoke_wire_tool_with_cancel(
                        &tc.name,
                        &tc.arguments,
                        cancel_rx.clone(),
                    ));
                    compact_requested |= cr;
                    outputs.push((
                        Some(tc.id.clone()),
                        tc.name.clone(),
                        tc.arguments.clone(),
                        ok,
                        s,
                    ));
                    metas.push(meta);
                }
            }
        } else {
            let total = fallback_blocks.len();
            for (idx, code) in fallback_blocks.into_iter().enumerate() {
                if let Some(ref f) = on_tool_start {
                    f(
                        idx + 1,
                        total,
                        "codemode",
                        code.lines().next().unwrap_or("codemode").trim(),
                    );
                }
                let (ok, cr, s, meta) =
                    fmt_res(eng.eval_script_with_cancel(&code, cancel_rx.clone()));
                compact_requested |= cr;
                outputs.push((None, "codemode".into(), code, ok, s));
                metas.push(meta);
            }
        }
        let has_file_mut_ok = outputs
            .iter()
            .zip(metas.iter())
            .any(|((_, name, _, ok, _), m)| {
                !m.cas_commits.is_empty()
                    || (*ok
                        && m.inner_errors == 0
                        && (is_file_mutating_tool(name)
                            || m.inner_ops.iter().any(|op| is_file_mutating_tool(op))))
            });
        let diff_changed = if all_ro_batch {
            false
        } else if has_file_mut_ok {
            true
        } else if may_run_shell {
            git_status_changed_paths(&repo).is_some_and(|v| !v.is_empty())
        } else {
            false
        };
        ToolBatchOutcome {
            outputs,
            metas,
            compact_requested,
            diff_changed,
            engine: eng_slot,
        }
    })
    .await
    .unwrap_or_else(|e| ToolBatchOutcome::single_err("join", e))
}

enum AnyMcpClient {
    Stdio(Box<StdioMcpClient>),
    Http(McpHttpClient),
}

pub(crate) async fn connect_mcp_invoker(cfg: &Config, reg: &mut McpRegistry) -> Option<McpInvoker> {
    let mut clients = std::collections::BTreeMap::new();
    for (name, scfg) in &cfg.mcp_servers {
        let client = if let Some(ref url) = scfg.url {
            let tok = scfg
                .headers
                .get("Authorization")
                .or_else(|| scfg.headers.get("authorization"))
                .map(|v| v.trim_start_matches("Bearer ").to_owned());
            let c = McpHttpClient::new(name.clone(), url.clone(), tok);
            if let Ok(v) = c.call_rpc("tools/list", serde_json::json!({})).await
                && let Some(arr) = v.get("tools").and_then(|x| x.as_array())
            {
                let defs: Vec<McpToolDef> = arr
                    .iter()
                    .filter_map(|t| {
                        Some(McpToolDef {
                            server: name.clone(),
                            name: t.get("name")?.as_str()?.to_owned(),
                            description: t
                                .get("description")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .to_owned(),
                            input_schema: t
                                .get("inputSchema")
                                .cloned()
                                .unwrap_or_else(|| serde_json::json!({"type":"object"})),
                            ts_signature: String::new(),
                            est_schema_tokens: 64,
                        })
                    })
                    .collect();
                let _ = reload_mcp_deferred_index(reg, defs);
            }
            Some(AnyMcpClient::Http(c))
        } else {
            match StdioMcpClient::connect(name.clone(), scfg).await {
                Ok(mut c) => {
                    if let Err(e) = c.discover_into_registry(reg).await {
                        eprintln!("WARNING: mcp '{name}' discover failed: {e}");
                    }
                    Some(AnyMcpClient::Stdio(Box::new(c)))
                }
                Err(e) => {
                    eprintln!("WARNING: mcp '{name}' connect failed: {e}");
                    None
                }
            }
        };
        if let Some(c) = client {
            clients.insert(name.clone(), Arc::new(tokio::sync::Mutex::new(c)));
        }
    }
    if clients.is_empty() {
        return None;
    }
    let (clients, reg_shared, handle) = (
        Arc::new(clients),
        Arc::new(std::sync::Mutex::new(reg.clone())),
        tokio::runtime::Handle::current(),
    );
    Some(McpInvoker::new(move |srv, name, args| {
        let c = clients
            .get(srv)
            .cloned()
            .ok_or_else(|| EviternError::Runtime(format!("unknown mcp server '{srv}'")))?;
        let reg_snap = reg_shared
            .lock()
            .map(|g| g.clone())
            .map_err(|_| EviternError::Runtime("mcp reg lock".into()))?;
        let (n, (tx, rx)) = (name.to_owned(), std::sync::mpsc::channel());
        handle.spawn(async move {
            let r = match &mut *c.lock().await {
                AnyMcpClient::Stdio(s) => s.invoke(&reg_snap, &n, args).await,
                AnyMcpClient::Http(h) => {
                    h.call_rpc(
                        "tools/call",
                        serde_json::json!({"name": n, "arguments": args}),
                    )
                    .await
                }
            };
            let _ = tx.send(r);
        });
        rx.recv()
            .map_err(|_| EviternError::Runtime("mcp invoker channel closed".into()))?
    }))
}

pub(crate) fn build_swarm_invoker(
    parent: SwarmParentContext,
    handle: tokio::runtime::Handle,
    dl: Option<DeadlineWatch>,
    hermetic: bool,
) -> SwarmInvoker {
    Arc::new(move |reqs, max_turns| {
        let (p, d) = (parent.clone(), dl.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        handle.spawn(async move {
            let _ = tx.send(
                execute_subagent_swarm_hermetic(&p, &reqs, max_turns, hermetic, d.as_ref()).await,
            );
        });
        rx.recv()
            .map_err(|_| EviternError::Runtime("swarm invoker channel closed".into()))?
    })
}

pub(crate) struct LiveSession {
    pub(crate) sid: String,
    pub(crate) env: PromptEnvelope,
    pub(crate) guard: PrefixInvarianceGuard,
    pub(crate) mcp: McpRegistry,
    pub(crate) pool: StickyKeyPool,
    pub(crate) keepalive: KvKeepAliveScheduler,
    pub(crate) econ: RequestEconomicsTracker,
    pub(crate) transport: LlmTransport,
    pub(crate) scrubber: SecretScrubber,
    pub(crate) mcp_invoker: Option<McpInvoker>,
    pub(crate) codemode: Option<CodemodeEngine>,
    pub(crate) ledger_path: Option<PathBuf>,
    pub(crate) no_sandbox: bool,
    pub(crate) hermetic: bool,
    pub(crate) cancel_tx: Option<tokio::sync::watch::Sender<bool>>,
    pub(crate) messages: Vec<ChatMessage>,
    pub(crate) usages: Vec<TurnUsage>,
    pub(crate) turn_idx: usize,
    pub(crate) in_flight: bool,
    pub(crate) sticky_max_output_tokens: Option<usize>,
    pub(crate) turn0_sent: bool,
    pub(crate) turn_gen: u64,
    pub(crate) last_reasoning: Vec<ReasoningBlock>,
    pub(crate) cached_wire_tools: Option<Arc<serde_json::Value>>,
    pub(crate) model_override: Option<String>,
    pub(crate) effort_override: Option<ReasoningEffort>,
    pub(crate) ws_cache: Option<SharedWsCache>,
    pub(crate) prev_msg_tokens: usize,
    pub shadow_optchat: ShadowCompactionFsm,
}

impl LiveSession {
    pub(crate) async fn init(
        cfg: &Config,
        ledger: &mut DurableStepLedger,
        sid: String,
        resume: bool,
        ctx_max: usize,
        mem_view: String,
    ) -> Result<(Self, Option<String>, Vec<String>)> {
        let sid = if resume && sid == "latest" {
            ledger
                .list_sessions(200)?
                .into_iter()
                .find(|s| !s.session_id.starts_with("verify-"))
                .map(|s| s.session_id)
                .ok_or_else(|| EviternError::Config("no previous session to resume".into()))?
        } else {
            sid
        };
        let epoch_id = if resume {
            ledger
                .session_epoch_id(&sid)?
                .ok_or_else(|| EviternError::Config(format!("session '{sid}' not found")))?
        } else {
            1
        };
        let mut mcp = McpRegistry::new(ctx_max)?;
        let mcp_invoker = connect_mcp_invoker(cfg, &mut mcp).await;
        if epoch_id > 1 {
            let _ = mcp.unfreeze_at_epoch(epoch_id);
        }
        mcp.seal_initial_catalog()?;
        let sys = build_system_prompt(cfg.output_style);
        let env = PromptEnvelope {
            session_id: sid.clone(),
            epoch_id,
            tools_json: mcp.frozen_tools_json().to_owned(),
            system_prompt: sys.clone(),
            frozen_memory_view: mem_view,
            sealed_optchat_blocks: Vec::new(),
            raw_followup: Vec::new(),
        };
        let hdr = env.epoch_header_sha256();
        let guard = PrefixInvarianceGuard::new(epoch_id, hdr.clone());
        let pool = StickyKeyPool::new(
            sid.clone(),
            epoch_id,
            hdr,
            cfg.orchestration.max_concurrent_workers.clamp(1, 16),
        )?;
        let scrubber = SecretScrubber::new()?;
        let mut sys_msg = ChatMessage::new(
            "system",
            if env.frozen_memory_view.is_empty() {
                sys
            } else {
                format!("{sys}\n\n{}", env.frozen_memory_view)
            },
        );
        sys_msg.scrub_in_place(&scrubber);
        let (mut messages, mut note, mut restored_logs, mut turn0_sent) =
            (vec![sys_msg], None, Vec::new(), false);
        if let Ok((r, u)) = ledger.recover_interrupted_effects(&sid, |_| ReplayPolicy::Unsafe)
            && (!u.is_empty() || !r.is_empty())
        {
            note = Some(format!(
                "[recovery] {} uncertain, {} resumable effect(s)",
                u.len(),
                r.len()
            ));
        }
        if resume {
            let entries = ledger.load_session_transcript(&sid)?;
            if !entries.is_empty() {
                turn0_sent = true;
                for e in entries {
                    let mut m = match e.kind {
                        TranscriptKind::User => {
                            restored_logs.push(format!("> {}", e.body));
                            ChatMessage::new("user", e.body)
                        }
                        TranscriptKind::Assistant => {
                            let (content, reasoning) = decode_assistant_transcript_body(&e.body);
                            if !content.is_empty() {
                                restored_logs.push(content.clone());
                            }
                            ChatMessage::new("assistant", content).with_reasoning(reasoning)
                        }
                        TranscriptKind::ToolCall => {
                            let tcs: Vec<WireToolCall> =
                                serde_json::from_str(&e.body).unwrap_or_default();
                            if tcs.is_empty() {
                                continue;
                            }
                            if let Some(last) = messages
                                .last_mut()
                                .filter(|m| m.role == "assistant" && m.tool_calls.is_empty())
                            {
                                (last.tool_calls, last.scrubbed) = (tcs, false);
                                last.scrub_in_place(&scrubber);
                                continue;
                            }
                            ChatMessage::assistant_tool_calls("", tcs)
                        }
                        TranscriptKind::ToolResult => {
                            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&e.body)
                                && let (Some(id), Some(c)) = (
                                    v.get("tool_call_id").and_then(|x| x.as_str()),
                                    v.get("content").and_then(|x| x.as_str()),
                                )
                            {
                                restored_logs.push(format!("[tool {id}] {c}"));
                                ChatMessage::tool_result(id, c)
                            } else {
                                restored_logs.push(format!("[codemode] {}", e.body));
                                ChatMessage::new("user", format!("[codemode_result]\n{}", e.body))
                            }
                        }
                        TranscriptKind::SystemNotice => {
                            restored_logs.push(e.body.clone());
                            ChatMessage::new("user", e.body)
                        }
                    };
                    m.scrub_in_place(&scrubber);
                    messages.push(m);
                }
                for tc in unanswered_tail_tool_calls(&messages) {
                    let msg_txt = "[interrupted before tool result]";
                    let _ = ledger.append_transcript(
                        &sid,
                        TranscriptKind::ToolResult,
                        &serde_json::json!({"tool_call_id": tc.id, "content": msg_txt}).to_string(),
                    );
                    let mut tm = ChatMessage::tool_result(tc.id, msg_txt);
                    tm.scrub_in_place(&scrubber);
                    messages.push(tm);
                }
            } else if let Ok(wl) = ledger.render_working_ledger(&sid)
                && wl.contains("- [#")
            {
                let mut m = ChatMessage::new("user", format!("[resumed_session {sid}]\n{wl}"));
                m.scrub_in_place(&scrubber);
                messages.push(m);
            }
        } else {
            let _ =
                ledger.admit_session(&sid, &format!("req-{}", unique_id()), &env.prefix_sha256());
        }
        let transport = LlmTransport::new()?;
        transport.seed_tool_call_seq_from_messages(epoch_id, &messages);
        let last_reasoning: Vec<ReasoningBlock> = messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .and_then(|m| m.reasoning.clone())
            .into_iter()
            .collect();
        if let Ok(r) = active_tui_binding(cfg)
            && let Some(p) = cfg.providers.get(&r.provider).cloned()
        {
            let (tr_w, ck_w) = (transport.clone(), pool.prompt_cache_key().to_owned());
            tokio::spawn(async move {
                tr_w.prewarm_session(&p, Some(&ck_w)).await;
            });
        }
        let cached_wire_tools = serde_json::from_str::<serde_json::Value>(&env.tools_json)
            .ok()
            .map(Arc::new);
        Ok((
            Self {
                sid,
                env,
                guard,
                mcp,
                pool,
                keepalive: KvKeepAliveScheduler::new(
                    cfg.orchestration.kv_keepalive_interval_s.unwrap_or(0),
                    4,
                ),
                econ: RequestEconomicsTracker::new(),
                transport,
                scrubber,
                mcp_invoker,
                codemode: None,
                ledger_path: None,
                no_sandbox: false,
                hermetic: false,
                cancel_tx: None,
                messages,
                usages: Vec::new(),
                turn_idx: 0,
                in_flight: false,
                sticky_max_output_tokens: None,
                turn0_sent,
                turn_gen: 0,
                last_reasoning,
                cached_wire_tools,
                model_override: None,
                effort_override: None,
                ws_cache: None,
                prev_msg_tokens: 0,
                shadow_optchat: ShadowCompactionFsm::new(),
            },
            note,
            restored_logs,
        ))
    }
    pub(crate) fn effective_role(&self, cfg: &Config) -> Result<RoleBinding> {
        let mut role = active_tui_binding(cfg)?.clone();
        if let Some(ref m) = self.model_override {
            role.model = m.clone();
        }
        if let Some(eff) = self.effort_override {
            role.effort = Some(eff);
        }
        Ok(role)
    }
    pub(crate) fn push_message(&mut self, mut m: ChatMessage) {
        m.scrub_in_place(&self.scrubber);
        self.messages.push(m);
    }
    pub(crate) fn drain_notices(
        &mut self,
        style: Option<&mut OutputStyleEpochState>,
    ) -> Option<String> {
        let mut lines: Vec<String> = self
            .mcp
            .drain_trailing_notices()
            .into_iter()
            .map(|n| n.message)
            .collect();
        if let Some(st) = style {
            lines.extend(st.drain_trailing_notices());
        }
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
    pub(crate) fn wire_tools_value(&self) -> Option<serde_json::Value> {
        self.cached_wire_tools.as_deref().cloned()
    }
    pub(crate) async fn compact_to_epoch_with_llm(
        &mut self,
        epoch_id: u64,
        mem_view: Option<String>,
        sys_prompt: Option<String>,
        ledger: Option<&mut DurableStepLedger>,
    ) {
        let ready_swap = self.shadow_optchat.take_ready_swap(self.env.epoch_id);
        self.shadow_optchat.reset();
        let _ = self.mcp.unfreeze_at_epoch(epoch_id);
        (self.env.epoch_id, self.env.tools_json) =
            (epoch_id, self.mcp.frozen_tools_json().to_owned());
        self.cached_wire_tools = serde_json::from_str::<serde_json::Value>(&self.env.tools_json)
            .ok()
            .map(Arc::new);
        if let Some(v) = mem_view {
            self.env.frozen_memory_view = v;
        }
        if let Some(s) = sys_prompt {
            self.env.system_prompt = s;
        }
        let hdr = self.env.epoch_header_sha256();
        let _ = (
            self.guard.advance_epoch(epoch_id, hdr.clone()),
            self.pool.advance_epoch(epoch_id, hdr),
        );
        self.prev_msg_tokens = 0;
        self.transport.set_tool_call_epoch(epoch_id);
        let sys_full = if self.env.frozen_memory_view.is_empty() {
            self.env.system_prompt.clone()
        } else {
            format!(
                "{}\n\n{}",
                self.env.system_prompt, self.env.frozen_memory_view
            )
        };
        if let Some(swap) = ready_swap {
            apply_ready_shadow_swap(&mut self.messages, &swap, sys_full);
            for m in self.messages.iter_mut().take(2) {
                m.scrub_in_place(&self.scrubber);
            }
        } else {
            let folded = fold_stale_tool_messages(&mut self.messages, epoch_id, 8);
            if folded.skip_llm_compaction && !self.messages.is_empty() {
                let mut sm = ChatMessage::new("system", sys_full);
                sm.scrub_in_place(&self.scrubber);
                self.messages[0] = sm;
            } else {
                let mut cut = self.messages.len().saturating_sub(4).max(1);
                while cut > 1 && self.messages.get(cut).is_some_and(|m| m.role == "tool") {
                    cut -= 1;
                }
                let max_tid = ledger
                    .as_deref()
                    .and_then(|l| l.latest_transcript_id(&self.sid).ok())
                    .unwrap_or(0);
                let summary_text = format!(
                    "Epoch {epoch_id} deterministic checkpoint ({} archived messages).",
                    cut.saturating_sub(1)
                );
                let swap = ShadowSwapPayload {
                    target_epoch: epoch_id,
                    covered_until_msg_idx: cut,
                    covered_until_transcript_id: max_tid,
                    summary_sha256: self.env.prefix_sha256(),
                    summary_text,
                };
                apply_ready_shadow_swap(&mut self.messages, &swap, sys_full);
                for m in self.messages.iter_mut().take(2) {
                    m.scrub_in_place(&self.scrubber);
                }
            }
        }
        if let Some(l) = ledger {
            let _ = (
                l.update_session_epoch(&self.sid, epoch_id, &self.env.prefix_sha256()),
                l.append_working_ledger(
                    &self.sid,
                    WorkingLedgerKind::ConfirmedFact,
                    &format!("compacted to epoch {epoch_id}"),
                    None,
                    None,
                    None,
                ),
            );
        }
    }
    pub(crate) fn note_truncation(&mut self, r: &RoleBinding, resp: &LlmResponse) -> Option<usize> {
        if !is_output_truncated(resp.finish_reason.as_deref()) || r.max_output_tokens.is_some() {
            return None;
        }
        let n = promote_output_token_floor(self.sticky_max_output_tokens, resp.usage.output_tokens);
        self.sticky_max_output_tokens = Some(n);
        Some(n)
    }
    pub(crate) fn prepare_user_turn(
        &mut self,
        repo: &Path,
        l: &mut DurableStepLedger,
        prompt: String,
    ) -> String {
        if self.turn0_sent {
            return prompt;
        }
        self.turn0_sent = true;
        let manifest = build_turn0_workspace_manifest_with_query(repo, l, &prompt);
        let _ = l.append_working_ledger(
            &self.sid,
            WorkingLedgerKind::Goal,
            &prompt[..floor_utf8(&prompt, 160)],
            None,
            None,
            None,
        );
        format!("{manifest}\n\n{prompt}")
    }
    pub(crate) fn record_assistant_turn(
        &mut self,
        l: &mut DurableStepLedger,
        resp: &LlmResponse,
        origin: Option<(&str, &str)>,
    ) -> Result<()> {
        self.usages.push(resp.usage);
        self.last_reasoning = resp.reasoning.clone();
        for rb in &mut self.last_reasoning {
            rb.scrub_in_place(&self.scrubber);
        }
        let mut reasoning = match origin {
            Some((provider, model)) => resp.primary_reasoning(provider, model),
            None => resp
                .reasoning
                .first()
                .and_then(|b| resp.primary_reasoning(&b.provider, &b.model)),
        };
        if let Some(rb) = reasoning.as_mut() {
            rb.scrub_in_place(&self.scrubber);
        }
        let scrubbed_text = self.scrubber.scrub_cow(&resp.text);
        let asst_body = encode_assistant_transcript_body(&scrubbed_text, reasoning.as_ref());
        let tc_json = (!resp.tool_calls.is_empty())
            .then(|| serde_json::to_string(&resp.tool_calls).ok())
            .flatten();
        let mut tr: Vec<(TranscriptKind, &str)> = Vec::new();
        if !resp.tool_calls.is_empty() || !resp.text.trim().is_empty() {
            tr.push((TranscriptKind::Assistant, asst_body.as_str()));
        }
        if let Some(ref j) = tc_json {
            tr.push((TranscriptKind::ToolCall, j.as_str()));
        }
        if !tr.is_empty() {
            l.append_transcript_batch(&self.sid, &tr)?;
        }
        if !resp.tool_calls.is_empty() {
            self.push_message(ChatMessage::assistant_with_reasoning(
                resp.text.clone(),
                resp.tool_calls.clone(),
                reasoning,
            ));
        } else if !resp.text.trim().is_empty() {
            self.push_message(
                ChatMessage::new("assistant", resp.text.clone()).with_reasoning(reasoning),
            );
        }
        Ok(())
    }
    pub(crate) fn should_compact(
        &mut self,
        prompt_tokens: u64,
        _cached_tokens: u64,
        ctx_max: usize,
        _rem_turns: u64,
        _in_m: f64,
        _c_m: f64,
    ) -> bool {
        let mut req = LlmRequest::auto(self.messages.clone(), true);
        req.tools = self.wire_tools_value();
        let byte_est = estimate_request_prompt_tokens(&req);
        self.prev_msg_tokens = byte_est;
        let wp = if prompt_tokens > 0 {
            prompt_tokens as usize
        } else {
            byte_est
        };
        ctx_max > 0 && wp >= (ctx_max * 85) / 100
    }
    pub(crate) fn settle_tool_batch(
        &mut self,
        l: &mut DurableStepLedger,
        batch: ToolBatchOutcome,
        doom: &mut DoomLoopGuard,
        on_item: impl FnMut(&str, &str, bool, &str),
    ) -> Result<(bool, bool, Option<DoomLoopAction>, u64, u64)> {
        self.settle_tool_batch_with_tail(l, batch, doom, on_item, |_| None)
    }
    pub(crate) fn settle_tool_batch_with_tail(
        &mut self,
        l: &mut DurableStepLedger,
        batch: ToolBatchOutcome,
        doom: &mut DoomLoopGuard,
        mut on_item: impl FnMut(&str, &str, bool, &str),
        tail_fn: impl FnOnce(bool) -> Option<String>,
    ) -> Result<(bool, bool, Option<DoomLoopAction>, u64, u64)> {
        self.codemode = batch.engine;
        let (all_ok, act) =
            observe_tool_batch_doom(doom, &batch.outputs, &batch.metas, batch.diff_changed);
        let tail = tail_fn(all_ok);
        let (last_idx, mut ok_n, mut err_n, mut tr) = (
            batch.outputs.len().saturating_sub(1),
            0u64,
            0u64,
            Vec::new(),
        );
        for (idx, (tc_id, name, args, ok, mut out_s)) in batch.outputs.into_iter().enumerate() {
            let meta = batch.metas.get(idx);
            let eff_ok = ok
                && meta.is_none_or(|m| m.inner_errors == 0)
                && !tool_call_failed(&name, ok, &out_s);
            if eff_ok {
                ok_n += 1;
            } else {
                err_n += 1;
            }
            on_item(&name, &args, eff_ok, &out_s);
            if idx == last_idx
                && let Some(ref ft) = tail
            {
                out_s.push('\n');
                out_s.push_str(ft);
            }
            let clean = self.scrubber.scrub_cow(&out_s).into_owned();
            if let Some(id) = tc_id {
                tr.push((
                    TranscriptKind::ToolResult,
                    serde_json::json!({"tool_call_id": id, "content": clean}).to_string(),
                ));
                self.push_message(ChatMessage::tool_result(id, clean));
            } else {
                tr.push((TranscriptKind::ToolResult, clean.clone()));
                self.push_message(ChatMessage::new(
                    "user",
                    format!("[codemode_result]\n{clean}"),
                ));
            }
        }
        if !tr.is_empty() {
            let refs: Vec<_> = tr.iter().map(|(k, s)| (*k, s.as_str())).collect();
            l.append_transcript_batch(&self.sid, &refs)?;
        }
        Ok((all_ok, batch.compact_requested, act, ok_n, err_n))
    }
}

fn format_mutating_preview(tc: &WireToolCall) -> String {
    if matches!(tc.name.as_str(), "run_cmd" | "codemode")
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&tc.arguments)
    {
        let ks: &[&str] = if tc.name == "run_cmd" {
            &["cmd", "command"]
        } else {
            &["code"]
        };
        if let Some(s) = ks.iter().find_map(|k| v.get(*k).and_then(|x| x.as_str())) {
            return format!("{}:\n{}", tc.name, &s[..floor_utf8(s, 16_384)]);
        }
    }
    let cut = &tc.arguments[..floor_utf8(&tc.arguments, 4_096)];
    format!("{}({cut})", tc.name)
}

pub(crate) fn ensure_live_codemode<'a>(
    cfg: &Config,
    live: &'a mut LiveSession,
    repo: &Path,
) -> Result<&'a CodemodeEngine> {
    if live.codemode.is_none() {
        let ws = (
            repo.into(),
            live.sid.clone(),
            live.ledger_path.clone(),
            live.ws_cache.clone(),
        );
        let sys = live.env.system_prompt.as_str();
        let deps = (live.mcp.clone(), live.mcp_invoker.clone(), sys);
        let cap = cfg.orchestration.host_cmd_timeout_cap_s;
        live.codemode = Some(new_codemode(
            ws,
            deps,
            (live.no_sandbox, live.hermetic, cap, false),
        )?);
    }
    let err = || EviternError::Runtime("codemode missing".into());
    live.codemode.as_ref().ok_or_else(err)
}

pub(crate) fn stage_pending_approval(
    cfg: &Config,
    live: &mut LiveSession,
    hud: &HudTelemetry,
    repo: &Path,
    resp: LlmResponse,
) -> Option<PendingApproval> {
    let (mut prefixes, mut pres, mut has_file) = (Vec::new(), Vec::new(), false);
    let need = |tc: &WireToolCall| -> Option<String> {
        if hud.approval_mode == ApprovalMode::WorkspaceWrite {
            if is_file_mutating_tool(&tc.name) {
                return None;
            }
            if matches!(tc.name.as_str(), "spawn_swarm" | "spawn_agent") {
                return Some("sub-agent escalation".into());
            }
            if matches!(tc.name.as_str(), "run_cmd" | "codemode") {
                let cmd = serde_json::from_str::<serde_json::Value>(&tc.arguments)
                    .ok()
                    .and_then(|v| {
                        v.get("cmd")
                            .or_else(|| v.get("code"))
                            .and_then(|x| x.as_str())
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| tc.arguments.clone());
                return classify_command_escalation(&cmd).map(|r| format!("[escalation] {r}"));
            }
            return None;
        }
        (["run_cmd", "codemode", "spawn_swarm"].contains(&tc.name.as_str())
            || !hud.allowed_prefixes.contains(&tc.name))
        .then(String::new)
    };
    if !resp.tool_calls.is_empty() {
        for tc in &resp.tool_calls {
            has_file |= is_file_mutating_tool(&tc.name);
            if !is_readonly_tool(&tc.name)
                && let Some(just) = need(tc)
            {
                prefixes.push(tc.name.clone());
                let pre = format_mutating_preview(tc);
                pres.push(if just.is_empty() {
                    pre
                } else {
                    format!("{just}\n{pre}")
                });
            }
        }
    } else if hud.approval_mode != ApprovalMode::WorkspaceWrite
        || !extract_codemode_blocks(&resp.text).is_empty()
    {
        for c in extract_codemode_blocks(&resp.text) {
            let esc = classify_command_escalation(c);
            if hud.approval_mode == ApprovalMode::WorkspaceWrite && esc.is_none() {
                continue;
            }
            prefixes.push("codemode".into());
            let hdr = esc
                .map(|r| format!("[escalation] {r}\n"))
                .unwrap_or_default();
            pres.push(format!("{hdr}codemode:\n{}", &c[..floor_utf8(c, 16_384)]));
        }
    }
    if prefixes.is_empty() {
        return None;
    }
    let (mut files, mut non_file_ops, mut selected_hunks) =
        (Vec::new(), Vec::new(), BTreeMap::new());
    if has_file && let Ok(eng) = ensure_live_codemode(cfg, live, repo) {
        let (mut edits, mut skip_syn, mut direct) = (Vec::new(), false, Vec::new());
        for tc in &resp.tool_calls {
            let is_ed = ["edit_block", "edit_anchored", "tx_patch"].contains(&tc.name.as_str());
            if is_ed && let Ok(v) = serde_json::from_str::<serde_json::Value>(&tc.arguments) {
                let s = v
                    .get("skip_syntax_check")
                    .or_else(|| v.pointer("/opts/skip_syntax_check"));
                skip_syn |= s.and_then(|x| x.as_bool()) == Some(true);
                if tc.name != "tx_patch" {
                    edits.push(v);
                    continue;
                }
                if let Some(a) = v.get("edits").and_then(|x| x.as_array()) {
                    edits.extend(a.iter().cloned());
                    continue;
                }
            }
            if is_file_mutating_tool(&tc.name) {
                direct.push((tc.name.as_str(), tc.arguments.clone()));
            } else if !is_readonly_tool(&tc.name) {
                non_file_ops.push(format_mutating_preview(tc));
            }
        }
        if !edits.is_empty() {
            let a = serde_json::json!({"edits": edits, "skip_syntax_check": skip_syn}).to_string();
            direct.push(("tx_patch", a));
        }
        for (name, args) in direct {
            match eng.preview_shadow_tool_call(name, &args) {
                Ok(sub) => {
                    files.extend(sub.files);
                    non_file_ops.extend(sub.non_file_ops);
                }
                Err(e) => non_file_ops.push(format!("[preview_error {name}] {e}")),
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    if files.windows(2).any(|w| w[0].path == w[1].path) {
        files.clear();
        non_file_ops.clear();
    }
    for f in &files {
        selected_hunks.insert(f.path.clone(), vec![true; f.hunks.len()]);
    }
    let has_ov = !files.is_empty() || !non_file_ops.is_empty();
    let shadow = has_ov.then_some(ShadowOverlay {
        files,
        non_file_ops,
    });
    Some(PendingApproval {
        prefixes,
        preview: pres.join("\n---\n"),
        resp,
        shadow,
        scroll: 0,
        selected_hunks,
        focused_hunk: 0,
        feedback_mode: false,
        feedback_buf: String::new(),
    })
}

pub(crate) fn settle_approval_decision(
    cfg: &Config,
    live: &mut LiveSession,
    l: &mut DurableStepLedger,
    repo: &Path,
    pa: &PendingApproval,
    outcome: ApprovalOutcome,
) -> Result<Option<LlmResponse>> {
    match outcome {
        ApprovalOutcome::Reject(feedback) => {
            let fb = feedback.as_deref().unwrap_or("rejected by user");
            let mut rej = Vec::new();
            for (p, v) in &pa.selected_hunks {
                rej.extend((0..v.len()).map(|i| format!("{p}#{i}")));
            }
            let pay = serde_json::json!({"ok":false,"applied_hunks":Vec::<String>::new(),"rejected_hunks":rej,"user_feedback":fb}).to_string();
            if !pa.resp.tool_calls.is_empty() {
                emit_rejected_tool_results(live, l, &pa.resp.tool_calls, &pay);
            } else {
                let msg = format!("[rejected_codemode]\n{pay}");
                let _ = l.append_transcript(&live.sid, TranscriptKind::SystemNotice, &msg);
                live.push_message(ChatMessage::new("user", msg));
            }
            Ok(None)
        }
        ApprovalOutcome::Approve(sel) => {
            let Some(ov) = pa.shadow.as_ref().filter(|s| !s.files.is_empty()) else {
                return Ok(Some(pa.resp.clone()));
            };
            let eng = ensure_live_codemode(cfg, live, repo)?;
            let res = eng.commit_shadow_overlay(ov, sel.as_ref());
            let err = |e: EviternError| serde_json::json!({"ok": false, "error": e.to_string()});
            let rcpt = res.unwrap_or_else(err).to_string();
            let it = pa.resp.tool_calls.iter().cloned();
            let (mut_tcs, rem): (Vec<_>, Vec<_>) = it.partition(|t| is_file_mutating_tool(&t.name));
            emit_rejected_tool_results(live, l, &mut_tcs, &rcpt);
            Ok((!rem.is_empty()).then(|| LlmResponse {
                tool_calls: rem,
                ..pa.resp.clone()
            }))
        }
    }
}
pub(crate) fn unanswered_tail_tool_calls(messages: &[ChatMessage]) -> Vec<WireToolCall> {
    let mut answered = BTreeSet::new();
    let mut i = messages.len();
    while i > 0 {
        i -= 1;
        if messages[i].role == "tool" {
            if let Some(id) = &messages[i].tool_call_id {
                answered.insert(id.clone());
            }
        } else if messages[i].role == "assistant" && !messages[i].tool_calls.is_empty() {
            return messages[i]
                .tool_calls
                .iter()
                .filter(|tc| !answered.contains(&tc.id))
                .cloned()
                .collect();
        } else {
            break;
        }
    }
    Vec::new()
}
pub(crate) fn emit_rejected_tool_results(
    live: &mut LiveSession,
    l: &mut DurableStepLedger,
    tcs: &[WireToolCall],
    reason: &str,
) {
    for tc in tcs {
        let _ = l.append_transcript(
            &live.sid,
            TranscriptKind::ToolResult,
            &serde_json::json!({"tool_call_id": tc.id, "content": reason}).to_string(),
        );
        live.push_message(ChatMessage::tool_result(tc.id.clone(), reason));
    }
}
pub(crate) fn repair_tail_tool_calls(
    live: &mut LiveSession,
    l: &mut DurableStepLedger,
    reason: &str,
) {
    let tcs = unanswered_tail_tool_calls(&live.messages);
    if !tcs.is_empty() {
        emit_rejected_tool_results(live, l, &tcs, reason);
    }
}
pub(crate) fn format_human_tool_log_hud(
    name: &str,
    args: &str,
    ok: bool,
    raw: &str,
    meta: Option<&ToolCallMeta>,
    kv_hit_pct: f64,
) -> Vec<String> {
    let icon = if ok { "✓" } else { "✗" };
    let v = serde_json::from_str::<serde_json::Value>(raw).ok();
    let ms_s = v
        .as_ref()
        .and_then(|x| x.get("wall_ms").or_else(|| x.get("elapsed_ms"))?.as_u64())
        .map_or_else(String::new, |m| format!(", {m}ms"));
    let data = v.as_ref().and_then(|x| {
        x.pointer("/value/data")
            .or_else(|| x.pointer("/value/__auto_summary/data"))
            .or_else(|| x.pointer("/data"))
    });
    let cas_id = meta
        .and_then(|m| m.cas_commits.last().map(String::as_str))
        .or_else(|| v.as_ref()?.get("cas_commits")?.as_array()?.last()?.as_str())
        .or_else(|| data?.get("cas_commit_id")?.as_str());
    let compile_ok = meta
        .and_then(|m| m.last_compile_ok)
        .or_else(|| v.as_ref()?.get("last_compile_ok")?.as_bool());
    let mut diffs: Vec<(String, String)> = Vec::new();
    if let Some(d) = data {
        if let Some(s) = d
            .get("diff")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
        {
            let p = d
                .get("path")
                .and_then(|x| x.as_str())
                .map(ToOwned::to_owned)
                .unwrap_or_default();
            diffs.push((p, s.to_owned()));
        } else if let Some(obj) = d.get("diffs").and_then(|x| x.as_object()) {
            for (k, val) in obj {
                if let Some(s) = val.as_str().filter(|s| !s.is_empty()) {
                    diffs.push((k.clone(), s.to_owned()));
                }
            }
        }
    }
    let cm_mut = name == "codemode"
        && (cas_id.is_some()
            || !diffs.is_empty()
            || meta.is_some_and(|m| m.inner_ops.iter().any(|op| is_file_mutating_tool(op))));
    let mut lines = Vec::new();
    if is_file_mutating_tool(name) || cm_mut {
        let short_cas = cas_id.map_or("none", |c| &c[..floor_utf8(c, 10)]);
        let phi_mark = if compile_ok.unwrap_or(ok) {
            "✓"
        } else {
            "✗"
        };
        let kv_disp = if kv_hit_pct.is_finite() {
            kv_hit_pct.clamp(0.0, 100.0)
        } else {
            0.0
        };
        let badge = format!("[cas:{short_cas} | Φ: compiles {phi_mark} | KV: {kv_disp:.0}%]");
        let path_lbl = if diffs.len() == 1 {
            diffs[0].0.clone()
        } else if diffs.len() > 1 {
            let names: Vec<&str> = diffs.iter().map(|(p, _)| p.as_str()).take(3).collect();
            format!("{} files ({})", diffs.len(), names.join(", "))
        } else {
            serde_json::from_str::<serde_json::Value>(args)
                .ok()
                .and_then(|a| {
                    a.get("path")
                        .and_then(|p| p.as_str())
                        .map(ToOwned::to_owned)
                })
                .unwrap_or_default()
        };
        if !diffs.is_empty() {
            let add: usize = diffs
                .iter()
                .flat_map(|(_, d)| d.lines())
                .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
                .count();
            let del: usize = diffs
                .iter()
                .flat_map(|(_, d)| d.lines())
                .filter(|l| l.starts_with('-') && !l.starts_with("---"))
                .count();
            lines.push(format!(
                "{icon} {name} {path_lbl} (+{add} -{del}{ms_s}) {badge}"
            ));
            for dl in diffs.iter().flat_map(|(_, d)| d.lines()).take(24) {
                lines.push(dl.to_owned());
            }
        } else {
            lines.push(format!(
                "{icon} {name} {path_lbl} ({}{ms_s}) {badge}",
                if ok { "ok" } else { "err" }
            ));
        }
    } else if matches!(name, "run_cmd" | "diagnostics") {
        let exit_s = data
            .and_then(|d| d.get("exit_code")?.as_i64())
            .map_or_else(String::new, |c| format!("exit {c}"));
        lines.push(format!("{icon} {name} ({exit_s}{ms_s})"));
        for k in ["stdout", "stderr"] {
            if let Some(s) = data
                .and_then(|d| d.get(k)?.as_str())
                .filter(|s| !s.trim().is_empty())
            {
                lines.extend(s.lines().take(6).map(|l| format!("  {l}")));
            }
        }
    } else if !ok && let Some((op, err)) = extract_first_error_from_json(raw) {
        lines.push(format!(
            "{icon} {name} [{op}] error: {}",
            &err[..floor_utf8(&err, 140)]
        ));
    } else if let Some(err) = v.as_ref().and_then(|x| {
        x.get("error")
            .or_else(|| x.pointer("/value/error"))?
            .as_str()
    }) {
        lines.push(format!(
            "{icon} {name} error: {}",
            &err[..floor_utf8(err, 140)]
        ));
    } else {
        lines.push(format!(
            "{icon} {name} ({}{ms_s})",
            if ok { "ok" } else { "err" }
        ));
    }
    lines
}

pub(crate) fn perform_tui_cas_undo(
    repo: &Path,
    hud: &mut HudTelemetry,
    live: &mut LiveSession,
    l: &mut DurableStepLedger,
) -> Result<Option<String>> {
    let cs = l.list_cas_commits(Some(&live.sid), 64)?;
    if cs.is_empty() {
        hud.push_log("[undo] no CAS commits recorded for session");
        hud.dirty = true;
        return Ok(None);
    }
    let target = if let Some(ref cur) = hud.last_undo_cid {
        match cs.iter().position(|c| &c.commit_id == cur) {
            Some(pos) => cs.get(pos + 1),
            None => cs.get(1),
        }
    } else {
        cs.get(1)
    };
    let Some(target) = target else {
        hud.push_log("[undo] already at oldest CAS commit");
        hud.dirty = true;
        return Ok(None);
    };
    let rec = l.rewind_to_commit(&target.commit_id, repo)?;
    live.codemode = None;
    hud.last_undo_cid = Some(target.commit_id.clone());
    let notice = format_rewind_notice(&rec);
    hud.push_log(format!("[undo] {notice}"));
    hud.steering_queue.push(format!("[rewind_notice] {notice}"));
    hud.dirty = true;
    Ok(Some(target.commit_id.clone()))
}

pub(crate) fn perform_tui_session_fork(
    cfg: &Config,
    repo: &Path,
    hud: &mut HudTelemetry,
    live: &mut LiveSession,
    l: &mut DurableStepLedger,
    cas_id: &str,
) -> Result<String> {
    let rec = l.rewind_to_commit(cas_id, repo)?;
    live.codemode = None;
    live.shadow_optchat.reset();
    hud.optchat_badge = None;
    hud.last_undo_cid = None;
    let parent_sid = live.sid.clone();
    let new_sid = format!("fork-{}", unique_id());
    let copied =
        l.fork_session_at_cas_commit(&parent_sid, cas_id, &new_sid, &format!("fork-{cas_id}"))?;
    let ckpt = format!(
        "Forked from session {parent_sid} at CAS commit {cas_id} ({} files restored, {copied} transcript entries).",
        rec.restored_files.len()
    );
    let _ = l.append_working_ledger(
        &new_sid,
        WorkingLedgerKind::ConfirmedFact,
        &ckpt,
        None,
        None,
        Some(cas_id),
    );
    live.sid = new_sid.clone();
    live.env.session_id = new_sid.clone();
    hud.session_id = new_sid.clone();
    live.pool = StickyKeyPool::new(
        new_sid.clone(),
        live.env.epoch_id,
        live.env.epoch_header_sha256(),
        cfg.orchestration.max_concurrent_workers.clamp(1, 16),
    )?;
    live.messages.truncate(1);
    if let Ok(entries) = l.load_session_transcript(&new_sid) {
        for e in entries {
            let m = match e.kind {
                TranscriptKind::User | TranscriptKind::SystemNotice => {
                    ChatMessage::new("user", e.body)
                }
                TranscriptKind::Assistant => {
                    let (c, r) = decode_assistant_transcript_body(&e.body);
                    ChatMessage::new("assistant", c).with_reasoning(r)
                }
                TranscriptKind::ToolCall => {
                    let tcs: Vec<WireToolCall> = serde_json::from_str(&e.body).unwrap_or_default();
                    if tcs.is_empty() {
                        continue;
                    }
                    if let Some(last) = live
                        .messages
                        .last_mut()
                        .filter(|m| m.role == "assistant" && m.tool_calls.is_empty())
                    {
                        last.tool_calls = tcs;
                        continue;
                    }
                    ChatMessage::assistant_tool_calls("", tcs)
                }
                TranscriptKind::ToolResult => {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&e.body)
                        && let (Some(id), Some(c)) = (
                            v.get("tool_call_id").and_then(|x| x.as_str()),
                            v.get("content").and_then(|x| x.as_str()),
                        )
                    {
                        ChatMessage::tool_result(id, c)
                    } else {
                        ChatMessage::new("user", format!("[codemode_result]\n{}", e.body))
                    }
                }
            };
            live.push_message(m);
        }
    }
    repair_tail_tool_calls(live, l, "[forked before tool result]");
    live.turn0_sent = live.messages.len() > 1;
    live.transport
        .seed_tool_call_seq_from_messages(live.env.epoch_id, &live.messages);
    let _ = l.append_transcript(
        &new_sid,
        TranscriptKind::SystemNotice,
        &format!("[fork_checkpoint] {ckpt}"),
    );
    live.push_message(ChatMessage::new(
        "user",
        format!("[fork_checkpoint] {ckpt}"),
    ));
    live.last_reasoning.clear();
    hud.steering_queue.clear();
    hud.push_log(format!("[/fork] {ckpt} -> session {new_sid}"));
    hud.dirty = true;
    Ok(new_sid)
}

fn active_tui_binding(cfg: &Config) -> Result<&RoleBinding> {
    cfg.coordinator_binding()
}
fn spawn_allowance_fetch(
    cfg: &Config,
    tr: &LlmTransport,
    tx: &tokio::sync::mpsc::UnboundedSender<TurnEvent>,
) {
    if let Ok(r) = active_tui_binding(cfg)
        && let Some(p) = cfg.providers.get(&r.provider).cloned()
        && p.usage_endpoint.is_some()
    {
        let (tr, key, tx) = (
            tr.clone(),
            cfg.resolve_api_key(&r.provider).ok().flatten(),
            tx.clone(),
        );
        tokio::spawn(async move {
            if let Some(usd) = tr.fetch_usage_allowance(&p, key.as_deref()).await {
                let _ = tx.send(TurnEvent::Allowance(usd));
            }
        });
    }
}
fn spawn_llm_turn(
    cfg: &Config,
    live: &mut LiveSession,
    hud: &mut HudTelemetry,
    tx: &tokio::sync::mpsc::UnboundedSender<TurnEvent>,
) {
    let (prov, role, api_key) = match live.effective_role(cfg).and_then(|role| {
        let err = || EviternError::UnknownProvider(role.provider.clone());
        let p = cfg.providers.get(&role.provider).ok_or_else(err)?.clone();
        Ok((p, role.clone(), cfg.resolve_api_key(&role.provider)?))
    }) {
        Ok(x) => x,
        Err(e) => return hud.push_log(format!("[config] {e}")),
    };
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    (live.in_flight, hud.in_flight, hud.in_flight_since) = (true, true, Some(Instant::now()));
    (
        hud.active_tool,
        live.cancel_tx,
        hud.think_parse_dirty,
        hud.streaming_line_open,
        hud.streamed_deltas,
    ) = (None, Some(cancel_tx), false, false, false);
    hud.stream_buf.clear();
    hud.reasoning_buf.clear();
    let tgen = live.turn_gen;
    let btx: u64 = live
        .messages
        .iter()
        .map(|m| (m.content.len() + m.role.len()) as u64)
        .sum();
    let (tr, tx_c, msgs, tools, ck, sf, pr, ep) = (
        live.transport.clone(),
        tx.clone(),
        live.messages.clone(),
        live.wire_tools_value(),
        live.pool.prompt_cache_key().to_owned(),
        live.sticky_max_output_tokens,
        live.last_reasoning.clone(),
        live.env.epoch_id,
    );
    tokio::spawn(async move {
        let t0 = Instant::now();
        let mut req = LlmRequest::auto(msgs, true);
        (
            req.tools,
            req.prompt_cache_key,
            req.session_sticky_floor,
            req.prior_reasoning,
            req.epoch_id,
        ) = (tools, Some(ck), sf, pr, Some(ep));
        let (tx_d, tx_r) = (tx_c.clone(), tx_c.clone());
        let dl = Some(DeadlineWatch::with_timeout_and_cancel(
            Duration::from_secs(180),
            Some(cancel_rx.clone()),
        ));
        let hooks = StreamHooks {
            on_delta: Some(Arc::new(move |d| {
                let _ = tx_d.send(TurnEvent::Delta(tgen, d.into()));
            })),
            on_reasoning: Some(Arc::new(move |r| {
                let _ = tx_r.send(TurnEvent::ReasoningDelta(tgen, r.into()));
            })),
            cancel_rx: Some(cancel_rx),
        };
        let ev = match tr
            .send_steerable(&prov, &role, api_key.as_deref(), &req, dl.as_ref(), hooks)
            .await
        {
            Ok(r) => TurnEvent::LlmDone(
                tgen,
                r,
                t0.elapsed().as_secs_f64() * 1e3,
                btx,
                role.provider,
                role.model,
            ),
            Err(e) => TurnEvent::Error(tgen, e.to_string()),
        };
        let _ = tx_c.send(ev);
    });
}

fn spawn_tools_turn(
    cfg: &Config,
    live: &mut LiveSession,
    hud: &mut HudTelemetry,
    resp: &LlmResponse,
    tx: &tokio::sync::mpsc::UnboundedSender<TurnEvent>,
) {
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    (
        live.in_flight,
        hud.in_flight,
        hud.in_flight_since,
        hud.active_tool,
        live.cancel_tx,
    ) = (true, true, Some(Instant::now()), None, Some(cancel_tx));
    let (tgen, cap_s) = (live.turn_gen, cfg.orchestration.host_cmd_timeout_cap_s);
    let blocks: Vec<String> = if resp.tool_calls.is_empty() {
        extract_codemode_blocks(&resp.text)
            .into_iter()
            .map(ToOwned::to_owned)
            .collect()
    } else {
        Vec::new()
    };
    let swarm_dl = DeadlineWatch::with_timeout_and_cancel(
        Duration::from_secs(cap_s.max(60)),
        Some(cancel_rx.clone()),
    );
    let repo_dir = hud.repo_root.clone();
    let swarm_inv = live.build_swarm_invoker(cfg, repo_dir.clone(), None, Some(swarm_dl));
    let (eng, sid, tcs, mcp, inv, sys_p, lp, sb_cfg, tx_c, tx_p) = (
        live.codemode.take(),
        live.sid.clone(),
        resp.tool_calls.clone(),
        live.mcp.clone(),
        live.mcp_invoker.clone(),
        live.env.system_prompt.clone(),
        live.ledger_path.clone(),
        (live.no_sandbox, live.hermetic),
        tx.clone(),
        tx.clone(),
    );
    let on_start: ToolStartCb = Arc::new(move |idx, total, name, prev| {
        let _ = tx_p.send(TurnEvent::ToolStart {
            turn_gen: tgen,
            idx,
            total,
            name: name.to_owned(),
            arg_preview: prev.to_owned(),
        });
    });
    tokio::spawn(async move {
        let out = execute_tool_batch_async(
            eng,
            repo_dir,
            sid,
            tcs,
            blocks,
            mcp,
            inv,
            sys_p,
            lp,
            sb_cfg,
            cap_s,
            Some(cancel_rx),
            Some(on_start),
            swarm_inv,
        )
        .await;
        let _ = tx_c.send(TurnEvent::ToolsDone(tgen, out));
    });
}

pub(crate) fn resolve_scout_binding(
    cfg: &Config,
) -> Option<(ProviderConfig, RoleBinding, Option<String>)> {
    let role = cfg
        .roles
        .system1
        .as_ref()
        .or(cfg.roles.worker.as_ref())
        .or(cfg.roles.coordinator.as_ref())?
        .clone();
    let prov = cfg.providers.get(&role.provider)?.clone();
    let key = cfg.resolve_api_key(&role.provider).ok()?;
    Some((prov, role, key))
}

fn spawn_shadow_compaction(
    cfg: &Config,
    live: &mut LiveSession,
    hud: &mut HudTelemetry,
    l: &DurableStepLedger,
    tx: &tokio::sync::mpsc::UnboundedSender<TurnEvent>,
) {
    let Some((prov, role, key)) = resolve_scout_binding(cfg) else {
        return;
    };
    let mut cut = live
        .messages
        .len()
        .saturating_sub(live.shadow_optchat.keep_recent_msgs)
        .max(1);
    while cut > 1 && live.messages.get(cut).is_some_and(|m| m.role == "tool") {
        cut -= 1;
    }
    if cut <= 1 {
        return;
    }
    let target_epoch = live.env.epoch_id.saturating_add(1);
    let max_tid = l.latest_transcript_id(&live.sid).unwrap_or(0);
    if live
        .shadow_optchat
        .begin_shadow(target_epoch, cut, max_tid)
        .is_err()
    {
        return;
    }
    hud.optchat_badge = Some("optchat:shadow");
    let snippets: Vec<(String, String)> = live.messages[1..cut]
        .iter()
        .map(|m| (m.role.clone(), m.content.clone()))
        .collect();
    let prompt = ShadowCompactionFsm::build_shadow_distill_prompt(max_tid, &snippets);
    let (tr, tx_c) = (live.transport.clone(), tx.clone());
    tokio::spawn(async move {
        let req = LlmRequest::auto(vec![ChatMessage::new("user", prompt)], false);
        let result = tr
            .send(&prov, &role, key.as_deref(), &req, None)
            .await
            .map(|r| r.text)
            .map_err(|e| e.to_string());
        let _ = tx_c.send(TurnEvent::ShadowCompactionDone {
            target_epoch,
            result,
        });
    });
}

fn spawn_dream_consolidation(
    cfg: &Config,
    live: &LiveSession,
    l: &DurableStepLedger,
    tx: &tokio::sync::mpsc::UnboundedSender<TurnEvent>,
) {
    let Some((prov, role, key)) = resolve_scout_binding(cfg) else {
        return;
    };
    let active = l.active_memory_entries().unwrap_or_default();
    let tail: Vec<(String, String)> = live
        .messages
        .iter()
        .skip(1)
        .map(|m| (m.role.clone(), m.content.clone()))
        .collect();
    let prompt = DurableStepLedger::build_dream_consolidation_prompt(&active, &tail);
    let (tr, tx_c) = (live.transport.clone(), tx.clone());
    tokio::spawn(async move {
        let req = LlmRequest::auto(vec![ChatMessage::new("user", prompt)], false);
        let result = tr
            .send(&prov, &role, key.as_deref(), &req, None)
            .await
            .map(|r| r.text)
            .map_err(|e| e.to_string());
        let _ = tx_c.send(TurnEvent::DreamDone(result));
    });
}

impl LiveSession {
    pub(crate) fn build_swarm_invoker(
        &self,
        cfg: &Config,
        repo: PathBuf,
        active_role: Option<&RoleBinding>,
        dl: Option<DeadlineWatch>,
    ) -> Option<SwarmInvoker> {
        let asym = cfg.orchestration.mode == OrchestrationMode::Asymmetric;
        let role = cfg
            .roles
            .worker
            .as_ref()
            .filter(|_| asym)
            .or(active_role)
            .cloned()
            .or_else(|| self.effective_role(cfg).ok())?;
        let provider = cfg.providers.get(&role.provider)?.clone();
        let api_key = cfg.resolve_api_key(&role.provider).ok()?;
        let mut base = self.messages.clone();
        if base
            .last()
            .is_some_and(|m| m.role == "assistant" && !m.tool_calls.is_empty())
        {
            base.pop();
        }
        let parent = SwarmParentContext {
            repo,
            session_id: self.sid.clone(),
            epoch_id: self.env.epoch_id,
            epoch_header_sha256: self.env.epoch_header_sha256(),
            base_messages: base,
            wire_tools: self.wire_tools_value(),
            system_prompt: self.env.system_prompt.clone(),
            mcp: self.mcp.clone(),
            mcp_invoker: self.mcp_invoker.clone(),
            transport: self.transport.clone(),
            provider,
            role,
            api_key,
            scout_binding: resolve_scout_binding(cfg),
            ledger_path: self.ledger_path.clone(),
            no_sandbox: self.no_sandbox,
            host_cmd_timeout_cap_s: cfg.orchestration.host_cmd_timeout_cap_s,
            max_concurrent_workers: cfg.orchestration.max_concurrent_workers,
            current_depth: 0,
        };
        Some(build_swarm_invoker(
            parent,
            tokio::runtime::Handle::current(),
            dl,
            self.hermetic,
        ))
    }
}

pub(crate) struct TuiSkillInput<'a> {
    pub(crate) recipe: &'a str,
    pub(crate) invariant: &'a str,
    pub(crate) pitfall: Option<&'a str>,
    pub(crate) signature: &'a str,
    pub(crate) diff_stat: &'a str,
    pub(crate) touched_files: &'a [String],
}

pub(crate) fn distill_and_stage_tui_skill(
    l: &mut DurableStepLedger,
    mem: &mut MemoryEpochState,
    repo: &Path,
    sid: &str,
    inp: &TuiSkillInput<'_>,
) -> Result<String> {
    let sum = distill_verified_skill_summary(inp.recipe, inp.invariant, inp.pitfall, inp.diff_stat);
    let _ = l.record_coedited_files(sid, inp.touched_files);
    l.record_repo_memory(
        "verified_fix",
        "tui",
        inp.signature,
        &sum,
        inp.touched_files,
        sid,
    )?;
    let (h, raw_v) = l.materialize_memory_snapshot()?;
    let ren = render_frozen_memory_with_docs(&raw_v, repo, FROZEN_DOC_MAX_BYTES);
    use MemoryEpochState as Mes;
    if let Mes::SwapReady {
        next_snapshot_hash: nh,
        next_rendered_view: nv,
        ..
    } = mem
    {
        (*nh, *nv) = (h.clone(), ren);
    } else {
        let m = mem.clone();
        let d = if matches!(m, Mes::Frozen { .. }) {
            m.start_dream(now_unix_secs(), 0)?
        } else {
            m
        };
        *mem = d.stage_next_snapshot(h.clone(), ren)?;
    }
    Ok(sum)
}

fn expand_at_mentions(repo: &Path, scrubber: &SecretScrubber, prompt: &str) -> String {
    let mut attached = Vec::new();
    let canon_root = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
    for tok in prompt.split_whitespace() {
        let Some(raw) = tok.strip_prefix('@') else {
            continue;
        };
        let path_part = raw
            .trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | ')' | '('))
            .split(':')
            .next()
            .unwrap_or("");
        if path_part.is_empty() || path_part.contains("..") || is_internal_read_blocked(path_part) {
            continue;
        }
        let low = path_part.to_ascii_lowercase();
        if CREDENTIAL_DENY_PATTERNS.iter().any(|p| low.contains(p))
            && !low.ends_with(".example")
            && !low.ends_with(".sample")
        {
            continue;
        }
        let full = repo.join(path_part);
        if let Ok(cf) = full.canonicalize()
            && cf.starts_with(&canon_root)
            && cf.is_file()
            && let Ok(txt) = std::fs::read_to_string(&cf)
        {
            let cap = &txt[..floor_utf8(&txt, 4096)];
            attached.push(format!("[@attached {path_part}]\n{}", scrubber.scrub(cap)));
            if attached.len() >= 4 {
                break;
            }
        }
    }
    if attached.is_empty() {
        prompt.to_owned()
    } else {
        format!("{}\n\n{prompt}", attached.join("\n\n"))
    }
}

pub(crate) async fn run_tui_loop(
    cfg: &Config,
    ledger: &mut DurableStepLedger,
    repo: PathBuf,
    resume: Option<String>,
    ledger_path: Option<PathBuf>,
    no_sandbox: bool,
) -> Result<()> {
    let mut hud = HudTelemetry::from_config(cfg);
    hud.repo_root = repo;
    let (h, raw_view) = ledger.materialize_memory_snapshot()?;
    let view = render_frozen_memory_with_docs(&raw_view, &hud.repo_root, FROZEN_DOC_MAX_BYTES);
    let (is_resume, sid) = (
        resume.is_some(),
        resume.unwrap_or_else(|| format!("tui-{}", unique_id())),
    );
    let (mut live, note, restored) = LiveSession::init(
        cfg,
        ledger,
        sid,
        is_resume,
        hud.ctx_max_tokens,
        view.clone(),
    )
    .await?;
    let mut mem = MemoryEpochState::frozen(live.env.epoch_id, h, view);
    hud.style_state = OutputStyleEpochState::new(live.env.epoch_id, cfg.output_style);
    let ws_cache: SharedWsCache = Arc::new(std::sync::Mutex::new(WorkspaceCache::default()));
    (
        live.ledger_path,
        live.no_sandbox,
        live.ws_cache,
        hud.ws_cache,
        hud.epoch_id,
        hud.session_id,
    ) = (
        ledger_path,
        no_sandbox,
        Some(Arc::clone(&ws_cache)),
        Some(Arc::clone(&ws_cache)),
        live.env.epoch_id,
        live.sid.clone(),
    );
    let warm_repo = hud.repo_root.clone();
    tokio::task::spawn_blocking(move || {
        if let Ok(mut g) = ws_cache.lock() {
            refresh_dirty_files_incremental(&mut g, &warm_repo);
        }
    });
    for line in restored {
        hud.push_log(line);
    }
    if let Some(n) = note {
        hud.push_log(n);
    }
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = (
            disable_raw_mode(),
            execute!(
                io::stdout(),
                DisableMouseCapture,
                DisableBracketedPaste,
                crossterm::cursor::Show,
                LeaveAlternateScreen
            ),
        );
        prev(info);
    }));
    enable_raw_mode()?;
    let _guard = TermGuard;
    let mut out = io::stdout();
    execute!(
        out,
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableMouseCapture
    )?;
    let mut term = Terminal::new(CrosstermBackend::new(out))?;
    let res = event_loop(&mut term, &mut hud, cfg, ledger, &mut mem, &mut live).await;
    if let Some(tx) = live.cancel_tx.take() {
        let _ = tx.send(true);
    }
    let _ = (
        ledger.update_session_phase(&live.sid, TaskPhase::Completed),
        ledger.gc_cas_and_checkpoint(20),
        term.show_cursor(),
    );
    res
}

async fn compact_tui_epoch(
    hud: &mut HudTelemetry,
    live: &mut LiveSession,
    l: &mut DurableStepLedger,
    mem: &MemoryEpochState,
) {
    hud.pending_compact = false;
    let mv = match l.materialize_memory_snapshot().ok() {
        Some((_, v)) => render_frozen_memory_with_docs(&v, &hud.repo_root, FROZEN_DOC_MAX_BYTES),
        None => mem.active_rendered_view().to_owned(),
    };
    let sys = Some(hud.style_state.frozen_system_prompt());
    live.compact_to_epoch_with_llm(hud.epoch_id, Some(mv), sys, Some(l))
        .await;
    hud.epoch_id = live.env.epoch_id;
    hud.optchat_badge = None;
}

async fn event_loop<B: Backend>(
    term: &mut Terminal<B>,
    hud: &mut HudTelemetry,
    cfg: &Config,
    l: &mut DurableStepLedger,
    mem: &mut MemoryEpochState,
    live: &mut LiveSession,
) -> Result<()> {
    let mut sc = HudScratch::with_capacity();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<TurnEvent>();
    let mut last_draw = Instant::now() - FRAME_INTERVAL;
    let tx_in = tx.clone();
    std::thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if tx_in.send(TurnEvent::Input(ev)).is_err() {
                break;
            }
        }
    });
    let (mut doom, mut auto_steps, mut carry_ev, mut last_goal, mut last_pitfall) = (
        DoomLoopGuard::new(DoomLoopConfig::default()),
        0usize,
        None::<TurnEvent>,
        String::new(),
        None::<String>,
    );
    let (mut spin_tick, mut ka_tick) = (
        tokio::time::interval(Duration::from_millis(83)),
        tokio::time::interval(Duration::from_secs(1)),
    );
    spin_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ka_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    spawn_allowance_fetch(cfg, &live.transport, &tx);
    loop {
        for (id, rule) in std::mem::take(&mut hud.pending_pins) {
            hud.steering_queue.push(rule.map_or_else(
                || format!("[unpin_rule {id}]"),
                |r| format!("[pin_rule {id}] {r}"),
            ));
        }
        if std::mem::take(&mut hud.pending_dream) {
            spawn_dream_consolidation(cfg, live, l, &tx);
        }
        let mut pending_evs: Vec<TurnEvent> = carry_ev.take().into_iter().collect();
        while let Ok(ev) = rx.try_recv() {
            pending_evs.push(ev);
        }
        for ev in pending_evs {
            match ev {
                TurnEvent::Input(ev) => {
                    match ev {
                        Event::Key(k)
                            if k.kind == KeyEventKind::Press && hud.pending_approval.is_some() =>
                        {
                            if k.modifiers.contains(KeyModifiers::CONTROL)
                                && k.code == KeyCode::Char('c')
                            {
                                return Ok(());
                            }
                            if let Some(outcome) = hud.handle_approval_key(k)
                                && let Some(pa) = hud.pending_approval.take()
                            {
                                match settle_approval_decision(
                                    cfg,
                                    live,
                                    l,
                                    &hud.repo_root,
                                    &pa,
                                    outcome,
                                ) {
                                    Ok(Some(rem_resp)) => {
                                        spawn_tools_turn(cfg, live, hud, &rem_resp, &tx)
                                    }
                                    Ok(None) => {
                                        if hud.pending_compact {
                                            compact_tui_epoch(hud, live, l, mem).await;
                                        }
                                        spawn_llm_turn(cfg, live, hud, &tx);
                                    }
                                    Err(e) => {
                                        repair_tail_tool_calls(live, l, &serde_json::json!({"ok": false, "error": e.to_string()}).to_string());
                                        hud.push_log(format!("[approval error] {e}"));
                                    }
                                }
                            }
                        }
                        Event::Key(k)
                            if k.kind == KeyEventKind::Press
                                && k.code == KeyCode::Esc
                                && live.in_flight =>
                        {
                            live.turn_gen = live.turn_gen.wrapping_add(1);
                            if let Some(ctx) = live.cancel_tx.take() {
                                let _ = ctx.send(true);
                            }
                            hud.clear_in_flight(live, true, true);
                            repair_tail_tool_calls(live, l, "[cancelled by user]");
                            hud.push_log("[stream] cancelled");
                        }
                        Event::Key(k) if hud.handle_key(k, cfg, l, mem) => return Ok(()),
                        Event::Mouse(m) => match m.kind {
                            MouseEventKind::ScrollUp => {
                                hud.scroll_offset = hud.scroll_offset.saturating_add(3);
                                hud.clamp_scroll();
                                hud.dirty = true;
                            }
                            MouseEventKind::ScrollDown => {
                                hud.scroll_offset = hud.scroll_offset.saturating_sub(3);
                                hud.dirty = true;
                            }
                            _ => {}
                        },
                        Event::Paste(s) if hud.pending_approval.is_none() => hud.insert_paste(&s),
                        Event::Resize(_, _) => hud.dirty = true,
                        _ => {}
                    }
                }
                TurnEvent::Allowance(usd) => {
                    hud.gateway_allowance_usd = Some(usd);
                    hud.dirty = true;
                }
                TurnEvent::ShadowCompactionDone {
                    target_epoch,
                    result,
                } => {
                    match result {
                        Ok(s)
                            if target_epoch == live.env.epoch_id.saturating_add(1)
                                && !s.trim().is_empty() =>
                        {
                            let _ = live.shadow_optchat.finish_shadow(target_epoch, s);
                            hud.optchat_badge = matches!(
                                live.shadow_optchat.state(),
                                ShadowCompactionState::ReadyToSwap { .. }
                            )
                            .then_some("optchat:ready");
                        }
                        _ => {
                            live.shadow_optchat.fail_or_cancel(target_epoch);
                            hud.optchat_badge = None;
                        }
                    }
                    hud.dirty = true;
                }
                TurnEvent::DreamDone(res) => {
                    let applied = match &res {
                        Ok(ops) => l
                            .apply_dream_ops(ops, live.env.epoch_id, &live.scrubber)
                            .unwrap_or(0),
                        Err(_) => 0,
                    };
                    if let Ok((h, v)) = l.materialize_memory_snapshot()
                        && let Ok(s) = mem.clone().stage_next_snapshot(
                            h,
                            render_frozen_memory_with_docs(
                                &v,
                                &hud.repo_root,
                                FROZEN_DOC_MAX_BYTES,
                            ),
                        )
                    {
                        *mem = s;
                    }
                    match res {
                        Ok(_) => hud.push_log(format!(
                            "[/dream] applied {applied} op(s); staged for next epoch"
                        )),
                        Err(e) => hud.push_log(format!("[/dream] fallback: {e}")),
                    }
                    hud.dirty = true;
                }
                TurnEvent::Delta(g, _)
                | TurnEvent::ReasoningDelta(g, _)
                | TurnEvent::ToolStart { turn_gen: g, .. }
                | TurnEvent::LlmDone(g, _, _, _, _, _)
                | TurnEvent::Error(g, _)
                    if g != live.turn_gen =>
                {
                    continue;
                }
                TurnEvent::ToolsDone(g, out) if g != live.turn_gen => {
                    live.codemode = out.engine;
                    repair_tail_tool_calls(live, l, "[cancelled by user]");
                    continue;
                }
                TurnEvent::ReasoningDelta(_, d) => {
                    hud.reasoning_buf.push_str(&d);
                    (hud.think_parse_dirty, hud.dirty) = (true, true);
                }
                TurnEvent::ToolStart {
                    idx,
                    total,
                    name,
                    arg_preview,
                    ..
                } => (hud.active_tool, hud.dirty) = (Some((idx, total, name, arg_preview)), true),
                TurnEvent::Delta(_, d) => {
                    hud.streamed_deltas = true;
                    hud.push_stream_delta(&d);
                    hud.stream_buf.push_str(&d);
                    if hud.stream_buf.contains("<think>") {
                        hud.think_parse_dirty = true;
                    }
                }
                TurnEvent::LlmDone(_, resp, latency_ms, bytes_tx, prov_name, model_name) => {
                    hud.clear_in_flight(live, true, false);
                    if !resp.text.is_empty() && !hud.streamed_deltas {
                        hud.push_log(&resp.text);
                    }
                    live.turn_idx += 1;
                    let _ = live.record_assistant_turn(l, &resp, Some((&prov_name, &model_name)));
                    let _ = hud.record_turn_usage(live.turn_idx, resp.usage);
                    (hud.kv_efficiency_pct, hud.ctx_tokens) = (
                        compute_kv_metrics(&live.usages).kv_efficiency_ratio * 100.0,
                        resp.usage.prompt_tokens as usize,
                    );
                    let bytes_rx = resp.text.len() as u64;
                    hud.wire_bytes = hud
                        .wire_bytes
                        .saturating_add(bytes_tx.saturating_add(bytes_rx));
                    let (in_m, c_m, out_m) =
                        active_tui_binding(cfg).ok().map_or((0.0, 0.0, 0.0), |r| {
                            (
                                r.input_cost_per_million.unwrap_or(0.0),
                                r.cached_input_cost_per_million.unwrap_or(0.0),
                                r.output_cost_per_million.unwrap_or(0.0),
                            )
                        });
                    live.econ.record_request(
                        bytes_tx, bytes_rx, latency_ms, resp.usage, true, in_m, c_m, out_m,
                    );
                    let es = live.econ.summary();
                    hud.econ_summary =
                        format!("req={} p50={:.0}ms", es.total_requests, es.p50_latency_ms);
                    let cs = compute_cost_savings(&live.usages, in_m, c_m, out_m);
                    (hud.cumulative_cost_usd, hud.saved_usd) = (cs.actual_usd, cs.saved_usd);
                    live.keepalive.record_activity(now_unix_secs());
                    let raw_r = resp
                        .reasoning
                        .iter()
                        .filter_map(|b| b.plaintext.as_deref())
                        .collect::<Vec<_>>()
                        .join("\n");
                    let think_src = if !raw_r.is_empty() {
                        Some(raw_r.as_str())
                    } else if resp.text.contains("<think>") {
                        Some(resp.text.as_str())
                    } else {
                        None
                    };
                    hud.thinking_state = parse_thinking_steps(think_src, true);
                    spawn_allowance_fetch(cfg, &live.transport, &tx);
                    if !hud.pending_compact
                        && live
                            .shadow_optchat
                            .should_atomic_swap(hud.ctx_tokens, hud.ctx_max_tokens)
                        && let Ok(next) = hud.try_advance_epoch(mem)
                    {
                        hud.push_log(format!(
                            "[optchat] high-water ({}/{}), atomic swap -> epoch {next}",
                            hud.ctx_tokens, hud.ctx_max_tokens
                        ));
                    } else if !hud.pending_compact
                        && live.shadow_optchat.should_start_shadow(
                            hud.ctx_tokens,
                            hud.ctx_max_tokens,
                            live.messages.len(),
                        )
                    {
                        spawn_shadow_compaction(cfg, live, hud, l, &tx);
                    } else if !hud.pending_compact
                        && live.should_compact(
                            resp.usage.prompt_tokens,
                            resp.usage.cached_tokens,
                            hud.ctx_max_tokens,
                            8,
                            in_m,
                            c_m,
                        )
                        && let Ok(next) = hud.try_advance_epoch(mem)
                    {
                        hud.push_log(format!(
                            "[compact] soft-water ({}/{}), compacting -> epoch {next}",
                            hud.ctx_tokens, hud.ctx_max_tokens
                        ));
                    }
                    if let Some(f) = active_tui_binding(cfg)
                        .ok()
                        .and_then(|r| live.note_truncation(r, &resp))
                    {
                        hud.push_log(format!("[tokens] truncated; sticky output floor -> {f}"));
                    }
                    if !resp.tool_calls.is_empty()
                        || !extract_codemode_blocks(&resp.text).is_empty()
                    {
                        match hud.approval_mode {
                            ApprovalMode::Plan => {
                                if !resp.tool_calls.is_empty()
                                    && resp.tool_calls.iter().all(|tc| is_readonly_tool(&tc.name))
                                {
                                    spawn_tools_turn(cfg, live, hud, &resp, &tx);
                                } else {
                                    hud.push_log(
                                        "[plan] mutating tool execution suppressed in plan mode",
                                    );
                                    emit_rejected_tool_results(
                                        live,
                                        l,
                                        &resp.tool_calls,
                                        "[rejected/plan mode]",
                                    );
                                }
                            }
                            ApprovalMode::Confirm | ApprovalMode::WorkspaceWrite => {
                                if let Some(pa) = stage_pending_approval(
                                    cfg,
                                    live,
                                    hud,
                                    &hud.repo_root,
                                    resp.clone(),
                                ) {
                                    hud.pending_approval = Some(pa);
                                } else {
                                    spawn_tools_turn(cfg, live, hud, &resp, &tx);
                                }
                            }
                            ApprovalMode::Auto => spawn_tools_turn(cfg, live, hud, &resp, &tx),
                        }
                    }
                    (hud.dirty, last_draw) = (true, Instant::now() - FRAME_INTERVAL);
                }
                TurnEvent::ToolsDone(_, out) => {
                    hud.clear_in_flight(live, false, false);
                    let (mut halted, diff_changed, batch_metas, kv_pct, mut item_i) = (
                        false,
                        out.diff_changed,
                        out.metas.clone(),
                        hud.warm_kv_hit_pct,
                        0usize,
                    );
                    if batch_metas.iter().any(|m| !m.cas_commits.is_empty()) {
                        hud.last_undo_cid = None;
                    }
                    if let Ok((all_ok, compact_req, act, _, _)) =
                        live.settle_tool_batch(l, out, &mut doom, |name, args, ok, text| {
                            let meta = batch_metas.get(item_i);
                            item_i += 1;
                            for line in
                                format_human_tool_log_hud(name, args, ok, text, meta, kv_pct)
                            {
                                hud.push_log(line);
                            }
                        })
                    {
                        match act {
                            Some(DoomLoopAction::Pivot(dir)) => {
                                last_pitfall = Some(dir.chars().take(160).collect());
                                hud.push_log(format!("[doom] {dir}"));
                                let _ = l.append_transcript(
                                    &live.sid,
                                    TranscriptKind::SystemNotice,
                                    &dir,
                                );
                                live.push_message(ChatMessage::new("user", dir));
                            }
                            Some(DoomLoopAction::Halt(r)) => {
                                hud.push_log(format!("[doom halt] {r}"));
                                halted = true;
                            }
                            _ => {}
                        }
                        if all_ok
                            && diff_changed
                            && let Some(pit) = last_pitfall.take()
                        {
                            let (sig, files) = l
                                .list_cas_commits(Some(&live.sid), 1)
                                .ok()
                                .and_then(|v| v.into_iter().next())
                                .map_or_else(
                                    || ("tui-recovered".into(), Vec::new()),
                                    |c| (c.tree_hash, c.files.into_keys().collect()),
                                );
                            let inv = extract_spec_invariants(&last_goal)
                                .into_iter()
                                .next()
                                .unwrap_or_else(|| {
                                    last_goal[..floor_utf8(&last_goal, 120)].to_owned()
                                });
                            if distill_and_stage_tui_skill(
                                l,
                                mem,
                                &hud.repo_root,
                                &live.sid,
                                &TuiSkillInput {
                                    recipe: "tui:recovered_pivot",
                                    invariant: &inv,
                                    pitfall: Some(&pit),
                                    signature: &sig,
                                    diff_stat: "recovered workspace diff",
                                    touched_files: &files,
                                },
                            )
                            .is_ok()
                            {
                                hud.push_log(
                                    "[skill] distilled recovered fix (staged for next epoch)",
                                );
                            }
                        }
                        if compact_req && !hud.pending_compact {
                            let _ = hud.try_advance_epoch(mem);
                        }
                    }
                    if let Some(j) = hud.drain_notices_and_steering(live) {
                        let _ = l.append_transcript(&live.sid, TranscriptKind::SystemNotice, &j);
                        live.push_message(ChatMessage::new("user", j));
                    }
                    if hud.pending_compact {
                        compact_tui_epoch(hud, live, l, mem).await;
                    }
                    if !halted && auto_steps < MAX_AUTO_STEPS {
                        auto_steps += 1;
                        spawn_llm_turn(cfg, live, hud, &tx);
                    }
                    (hud.dirty, last_draw) = (true, Instant::now() - FRAME_INTERVAL);
                }
                TurnEvent::Error(_, e) => {
                    hud.clear_in_flight(live, false, true);
                    hud.push_log(format!("[error] {e}"));
                }
            }
        }
        if std::mem::take(&mut hud.keystroke_prewarm_pending) {
            spawn_keystroke_prewarm(cfg, live, hud.repo_root.clone());
        }
        let idle = !live.in_flight && hud.pending_approval.is_none();
        if idle && hud.pending_undo {
            hud.pending_undo = false;
            let repo = hud.repo_root.clone();
            if let Err(e) = perform_tui_cas_undo(&repo, hud, live, l) {
                hud.push_log(format!("[undo] {e}"));
                hud.dirty = true;
            }
        }
        if idle && let Some(cid) = hud.pending_fork.take() {
            let repo = hud.repo_root.clone();
            if let Err(e) = perform_tui_session_fork(cfg, &repo, hud, live, l, &cid) {
                hud.push_log(format!("[/fork] {e}"));
                hud.dirty = true;
            }
        }
        if idle && hud.pending_compact {
            compact_tui_epoch(hud, live, l, mem).await;
        }
        if idle && let Some(vcmd) = hud.pending_verify.take() {
            let repo = hud.repo_root.clone();
            match run_stage_a_gate_checked(&repo, &vcmd, 120, None, true).await {
                Ok(sa) if sa.passed => {
                    let repo_key = repo
                        .canonicalize()
                        .unwrap_or_else(|_| repo.clone())
                        .to_string_lossy()
                        .into_owned();
                    let _ = l.record_toolchain_recipe(&repo_key, &vcmd, &sa.diff_stat);
                    let inv = extract_spec_invariants(&last_goal)
                        .into_iter()
                        .next()
                        .unwrap_or_else(|| last_goal[..floor_utf8(&last_goal, 120)].to_owned());
                    let _ = distill_and_stage_tui_skill(
                        l,
                        mem,
                        &repo,
                        &live.sid,
                        &TuiSkillInput {
                            recipe: &vcmd,
                            invariant: &inv,
                            pitfall: last_pitfall.take().as_deref(),
                            signature: &sa.tree_hash,
                            diff_stat: &sa.diff_stat,
                            touched_files: &sa.touched_files,
                        },
                    );
                    hud.push_log(format!(
                        "[/verify] passed ({}ms); distilled skill staged for next epoch",
                        sa.wall_ms
                    ));
                }
                Ok(sa) => {
                    last_pitfall = Some(
                        sa.stderr_tail
                            .lines()
                            .last()
                            .unwrap_or("stage_a failed")
                            .chars()
                            .take(160)
                            .collect(),
                    );
                    hud.push_log(format!(
                        "[/verify] failed (exit={}): {}",
                        sa.exit_code,
                        sa.stderr_tail.lines().last().unwrap_or("")
                    ));
                }
                Err(e) => hud.push_log(format!("[/verify] {e}")),
            }
            hud.dirty = true;
        }
        if idle && hud.pending_prompt.is_none() && !hud.steering_queue.is_empty() {
            if hud
                .steering_queue
                .iter()
                .any(|s| s.starts_with("[rewind_notice]"))
            {
                live.codemode = None;
            }
            hud.pending_prompt = Some(
                std::mem::take(&mut hud.steering_queue)
                    .into_iter()
                    .map(|s| {
                        if s.starts_with('[') {
                            s
                        } else {
                            format!("[user_steering] {s}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        if idle && let Some(m) = hud.pending_model_override.take() {
            live.model_override = Some(m.clone());
            hud.model = sanitize_terminal_text(&m);
            hud.dirty = true;
        }
        if idle && let Some(eff) = hud.pending_effort_override.take() {
            live.effort_override = Some(eff);
            hud.dirty = true;
        }
        if idle && hud.pending_mcp_reload {
            hud.pending_mcp_reload = false;
            let mut fresh =
                McpRegistry::new(hud.ctx_max_tokens).unwrap_or_else(|_| live.mcp.clone());
            live.mcp_invoker = connect_mcp_invoker(cfg, &mut fresh).await;
            let n = reload_mcp_deferred_index(&mut live.mcp, fresh.discovered_tools());
            live.codemode = None;
            hud.push_log(format!(
                "[/mcp] reloaded {n} deferred tools (prefix preserved)"
            ));
            hud.dirty = true;
        }
        if idle && let Some(sid) = hud.pending_resume.take() {
            let mv = mem.active_rendered_view().to_owned();
            match LiveSession::init(cfg, l, sid, true, hud.ctx_max_tokens, mv).await {
                Ok((mut nl, note, logs)) => {
                    (nl.ledger_path, nl.no_sandbox, nl.ws_cache) = (
                        live.ledger_path.clone(),
                        live.no_sandbox,
                        live.ws_cache.clone(),
                    );
                    *live = nl;
                    (hud.session_id, hud.epoch_id) = (live.sid.clone(), live.env.epoch_id);
                    for line in logs {
                        hud.push_log(line);
                    }
                    if let Some(n) = note {
                        hud.push_log(n);
                    }
                }
                Err(e) => hud.push_log(format!("[/resume] {e}")),
            }
            hud.dirty = true;
        }
        if idle && let Some(prompt) = hud.pending_prompt.take() {
            let prompt = expand_at_mentions(&hud.repo_root, &live.scrubber, &prompt);
            last_goal.clone_from(&prompt);
            (auto_steps, _) = (0, doom.reset());
            live.last_reasoning.clear();
            let mut prompt = live.prepare_user_turn(&hud.repo_root, l, prompt);
            if let Some(extra) = hud.drain_notices_and_steering(live) {
                prompt = format!("{extra}\n\n{prompt}");
            }
            let _ = l.append_transcript(&live.sid, TranscriptKind::User, &prompt);
            live.push_message(ChatMessage::new("user", prompt));
            if let Err(blame) = live.guard.verify_detailed(&live.env) {
                hud.last_drift_blame = Some(blame);
                if let Ok((ep, nm)) = EpochCoordinator::recover_from_drift(
                    &mut live.guard,
                    &mut live.mcp,
                    &mut hud.style_state,
                    &mut live.pool,
                    mem.clone(),
                    live.env.epoch_header_sha256(),
                ) {
                    (*mem, hud.epoch_id, live.env.epoch_id) = (nm, ep, ep);
                    live.transport.set_tool_call_epoch(ep);
                    hud.push_log(format!("[guard] prefix drift auto-healed -> epoch {ep}"));
                }
            }
            spawn_llm_turn(cfg, live, hud, &tx);
        }
        if idle
            && unanswered_tail_tool_calls(&live.messages).is_empty()
            && let Ok(r) = live.effective_role(cfg)
            && live.keepalive.should_ping(
                now_unix_secs(),
                hud.ctx_tokens as u64,
                r.input_cost_per_million.unwrap_or(0.0),
                r.cached_input_cost_per_million.unwrap_or(0.0),
            )
        {
            live.keepalive.record_ping(now_unix_secs());
            if let Some(p) = cfg.providers.get(&r.provider).cloned() {
                let (tr, role, key, msgs, tools, ck) = (
                    live.transport.clone(),
                    r.clone(),
                    cfg.resolve_api_key(&r.provider).ok().flatten(),
                    live.messages.clone(),
                    live.wire_tools_value(),
                    live.pool.prompt_cache_key().to_owned(),
                );
                tokio::spawn(async move {
                    let _ = tr
                        .send_kv_keepalive_with_tools(
                            &p,
                            &role,
                            key.as_deref(),
                            msgs,
                            tools,
                            ck,
                            None,
                        )
                        .await;
                });
            }
        }
        if hud.dirty && (!live.in_flight || last_draw.elapsed() >= FRAME_INTERVAL) {
            if hud.think_parse_dirty {
                hud.think_parse_dirty = false;
                let src = if !hud.reasoning_buf.is_empty() {
                    Some(hud.reasoning_buf.as_str())
                } else if hud.stream_buf.contains("<think>") {
                    Some(hud.stream_buf.as_str())
                } else {
                    None
                };
                if src.is_some() {
                    hud.thinking_state = parse_thinking_steps(src, false);
                }
            }
            let t0 = Instant::now();
            let _ = execute!(io::stdout(), BeginSynchronizedUpdate);
            let draw_res = term.draw(|f| render_hud(f, hud, &mut sc));
            let _ = execute!(io::stdout(), EndSynchronizedUpdate);
            draw_res.map_err(|e| EviternError::Runtime(format!("tui draw: {e}")))?;
            (hud.last_render_us, hud.dirty, last_draw) =
                (t0.elapsed().as_micros() as u64, false, Instant::now());
        }
        tokio::select! {
            ev = rx.recv() => match ev { Some(e) => carry_ev = Some(e), None => return Ok(()) },
            _ = spin_tick.tick(), if live.in_flight => { (hud.spinner_tick, hud.dirty) = (hud.spinner_tick.wrapping_add(1), true); }
            _ = ka_tick.tick(), if !live.in_flight && cfg.orchestration.kv_keepalive_interval_s.is_some_and(|s| s > 0) && hud.ctx_tokens >= 256 => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn minimalist_hud_renders_and_handles_slash_commands_cleanly() -> Result<()> {
        let cfg = Config::default();
        let mut ledger = DurableStepLedger::open_in_memory()?;
        let mut mem = MemoryEpochState::frozen(1, "h1".into(), "v1".into());
        let mut hud = HudTelemetry::from_config(&cfg);
        assert!(hud.dirty);
        assert!(
            !hud.handle_slash_command("/ste on", &cfg, &mut ledger, &mut mem)
                && hud.style_state.active_style().is_ste80()
        );
        assert!(
            !hud.handle_slash_command("/compact", &cfg, &mut ledger, &mut mem)
                && hud.epoch_id == 2
                && mem.active_epoch() == 2
        );
        hud.input_buf = "/ca".into();
        hud.autocomplete();
        assert_eq!(hud.input_buf, "/cache");
        hud.input_buf = "/mpact".into();
        hud.autocomplete();
        assert_eq!(hud.input_buf, "/compact");
        assert!(!hud.handle_slash_command("/cache", &cfg, &mut ledger, &mut mem));
        assert!(matches!(
            hud.record_turn_usage(
                1,
                TurnUsage {
                    prompt_tokens: 2048,
                    cached_tokens: 0,
                    output_tokens: 50
                }
            ),
            KvSpillEvent::Cold
        ));
        assert!(matches!(
            hud.record_turn_usage(
                2,
                TurnUsage {
                    prompt_tokens: 2048,
                    cached_tokens: 1800,
                    output_tokens: 50
                }
            ),
            KvSpillEvent::WarmHit { .. }
        ));
        assert!(matches!(
            hud.record_turn_usage(
                3,
                TurnUsage {
                    prompt_tokens: 2048,
                    cached_tokens: 0,
                    output_tokens: 50
                }
            ),
            KvSpillEvent::ReplicaSpill { .. }
        ));
        assert_eq!(hud.spill_detector.spill_count(), 1);
        assert!(hud.last_spill_warning.is_some());
        assert!(!hud.handle_slash_command("/cache", &cfg, &mut ledger, &mut mem));
        assert!(hud.log_lines.last().is_some_and(|l| l.contains("spills=1")));
        assert!(!hud.handle_slash_command("/help", &cfg, &mut ledger, &mut mem) && hud.show_help);
        let Ok(mut term) = Terminal::new(TestBackend::new(100, 30));
        let mut scratch = HudScratch::with_capacity();
        let t0 = Instant::now();
        let Ok(_) = term.draw(|f| render_hud(f, &hud, &mut scratch));
        assert!(t0.elapsed() < Duration::from_millis(50));
        assert!(!hud.handle_slash_command("/clear", &cfg, &mut ledger, &mut mem));
        assert!(hud.log_lines.is_empty() && hud.scroll_offset == 0);
        assert!(hud.handle_slash_command("/quit", &cfg, &mut ledger, &mut mem));
        Ok(())
    }

    #[test]
    fn tui_daily_driver_ux_editor_scroll_esc_steering_approval_pin() -> Result<()> {
        let cfg = Config::default();
        let mut ledger = DurableStepLedger::open_in_memory()?;
        let mut mem = MemoryEpochState::frozen(1, "h1".into(), "v1".into());
        let mut hud = HudTelemetry::from_config(&cfg);
        for i in 0..10 {
            hud.push_log(format!("line {i}"));
        }
        hud.scroll_offset = 3;
        hud.push_stream_delta("hello\nworld\n");
        assert!(
            hud.scroll_offset >= 5
                && hud.log_lines.iter().any(|l| l == "hello")
                && hud.log_lines.iter().any(|l| l == "world")
        );
        (hud.input_buf, hud.cursor_byte_pos) = ("draft".into(), 5);
        assert!(!hud.handle_key(
            key(KeyCode::Esc, KeyModifiers::NONE),
            &cfg,
            &mut ledger,
            &mut mem
        ));
        assert!(hud.input_buf.is_empty() && hud.cursor_byte_pos == 0);
        assert!(!hud.handle_key(
            key(KeyCode::Esc, KeyModifiers::NONE),
            &cfg,
            &mut ledger,
            &mut mem
        ));
        for c in "one two".chars() {
            assert!(!hud.handle_key(
                key(KeyCode::Char(c), KeyModifiers::NONE),
                &cfg,
                &mut ledger,
                &mut mem
            ));
        }
        hud.handle_key(
            key(KeyCode::Home, KeyModifiers::NONE),
            &cfg,
            &mut ledger,
            &mut mem,
        );
        hud.handle_key(
            key(KeyCode::Delete, KeyModifiers::NONE),
            &cfg,
            &mut ledger,
            &mut mem,
        );
        assert_eq!(hud.input_buf, "ne two");
        hud.handle_key(
            key(KeyCode::End, KeyModifiers::NONE),
            &cfg,
            &mut ledger,
            &mut mem,
        );
        hud.handle_key(
            key(KeyCode::Char('w'), KeyModifiers::CONTROL),
            &cfg,
            &mut ledger,
            &mut mem,
        );
        assert_eq!(hud.input_buf, "ne ");
        hud.handle_key(
            key(KeyCode::Char('u'), KeyModifiers::CONTROL),
            &cfg,
            &mut ledger,
            &mut mem,
        );
        assert!(hud.input_buf.is_empty());
        (hud.in_flight, hud.input_buf, hud.cursor_byte_pos) = (true, "focus on tests".into(), 14);
        assert!(!hud.handle_key(
            key(KeyCode::Enter, KeyModifiers::NONE),
            &cfg,
            &mut ledger,
            &mut mem
        ));
        assert_eq!(hud.steering_queue, vec!["focus on tests"]);
        assert!(!hud.handle_slash_command("/mode confirm", &cfg, &mut ledger, &mut mem));
        assert_eq!(hud.approval_mode, ApprovalMode::Confirm);
        let dummy_resp = LlmResponse {
            text: String::new(),
            reasoning: vec![],
            tool_calls: vec![],
            usage: TurnUsage {
                prompt_tokens: 0,
                cached_tokens: 0,
                output_tokens: 0,
            },
            throughput: ThroughputMetrics {
                ttft_ms: 0.0,
                total_wall_s: 0.0,
                visible_output_tokens: 0,
                end_to_end_wall_tps: 0.0,
                sustained_decode_tps: None,
                post_ttft_decode_tps: 0.0,
                rolling_tps_p50: None,
                rolling_tps_p95: None,
            },
            finish_reason: None,
            raw_status: 200,
        };
        let mk_pa = |p: &str, pre: &str, resp: LlmResponse| PendingApproval {
            prefixes: vec![p.into()],
            preview: pre.into(),
            resp,
            shadow: None,
            scroll: 0,
            selected_hunks: BTreeMap::new(),
            focused_hunk: 0,
            feedback_mode: false,
            feedback_buf: String::new(),
        };
        hud.pending_approval = Some(mk_pa("codemode", "line1\nline2", dummy_resp.clone()));
        assert_eq!(
            hud.handle_approval_key(key(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            None
        );
        assert!(matches!(
            hud.handle_approval_key(key(KeyCode::Char('a'), KeyModifiers::NONE)),
            Some(ApprovalOutcome::Approve(_))
        ));
        assert!(
            !hud.allowed_prefixes.contains("codemode"),
            "codemode/run_cmd must never be session-wide auto-approved on [a]"
        );
        hud.pending_approval = Some(mk_pa("edit_block", "edit", dummy_resp));
        assert!(matches!(
            hud.handle_approval_key(key(KeyCode::Char('a'), KeyModifiers::NONE)),
            Some(ApprovalOutcome::Approve(_))
        ));
        assert!(hud.allowed_prefixes.contains("edit_block"));
        assert!(!hud.handle_slash_command("/pin r1 never use unwrap", &cfg, &mut ledger, &mut mem));
        assert!(!hud.handle_slash_command("/unpin r1", &cfg, &mut ledger, &mut mem));
        assert_eq!(hud.pending_pins.len(), 2);
        Ok(())
    }

    #[test]
    fn tui_slash_rewind_and_cache_diff_work_and_utf8_safe() -> Result<()> {
        let cfg = Config::default();
        let mut ledger = DurableStepLedger::open_in_memory()?;
        let mut mem = MemoryEpochState::frozen(1, "h1".into(), "v1".into());
        let mut hud = HudTelemetry::from_config(&cfg);
        assert!(!hud.handle_slash_command("/cache diff", &cfg, &mut ledger, &mut mem));
        assert!(hud.log_lines.last().is_some_and(|l| l.contains("clean")));
        let utf8_hash = format!("a{}", "é".repeat(12));
        hud.last_drift_blame = Some(PrefixDriftBlame {
            segment: "system_prompt".into(),
            block_index: None,
            expected_hash: utf8_hash.clone(),
            actual_hash: utf8_hash,
        });
        assert!(!hud.handle_slash_command("/cache diff", &cfg, &mut ledger, &mut mem));
        assert!(
            hud.log_lines
                .last()
                .is_some_and(|l| l.contains("DRIFT") && l.contains("system_prompt"))
        );
        assert!(!hud.handle_slash_command("/rewind", &cfg, &mut ledger, &mut mem));
        assert!(
            hud.log_lines
                .last()
                .is_some_and(|l| l.contains("no CAS commits"))
        );
        hud.input_buf = "/rew".into();
        hud.autocomplete();
        assert_eq!(hud.input_buf, "/rewind");
        Ok(())
    }

    #[test]
    fn lsp_tools_are_marked_readonly() {
        for name in [
            "lsp_definition",
            "lsp_references",
            "lsp_hover_type",
            "lsp_diagnostics",
            "read_file",
            "repo_map",
        ] {
            assert!(is_readonly_tool(name), "{name} should be readonly");
        }
        for name in [
            "edit_block",
            "edit_anchored",
            "tx_patch",
            "write_file",
            "run_cmd",
        ] {
            assert!(!is_readonly_tool(name), "{name} must not be readonly");
        }
    }

    #[tokio::test]
    async fn frozen_docs_and_mid_epoch_skill_distillation_preserve_prefix_until_rollover()
    -> Result<()> {
        let repo = std::env::temp_dir().join(format!("evitern_p3_docs_{}", unique_id()));
        std::fs::create_dir_all(repo.join(".evitern").join("skills"))?;
        std::fs::write(repo.join("AGENTS.md"), "RULE-ALPHA: keep prefixes frozen.")?;
        std::fs::write(
            repo.join(".evitern").join("skills").join("01_rust.md"),
            "SKILL-ONE: run cargo test.",
        )?;

        let cfg = Config::default();
        let mut ledger = DurableStepLedger::open_in_memory()?;
        let (h0, raw0) = ledger.materialize_memory_snapshot()?;
        let frozen0 = render_frozen_memory_with_docs(&raw0, &repo, FROZEN_DOC_MAX_BYTES);
        assert!(frozen0.contains("RULE-ALPHA") && frozen0.contains("SKILL-ONE"));

        let (mut live, _, _) = LiveSession::init(
            &cfg,
            &mut ledger,
            "p3-docs".into(),
            false,
            DEFAULT_CONTEXT_WINDOW_TOKENS,
            frozen0.clone(),
        )
        .await?;
        let mut mem = MemoryEpochState::frozen(live.env.epoch_id, h0, frozen0);
        let prefix_before = live.env.prefix_sha256();
        let sys_before = live.messages[0].content.clone();

        // Mutate workspace skills on disk and distill a verified skill mid-epoch.
        std::fs::write(
            repo.join(".evitern").join("skills").join("02_added.md"),
            "SKILL-TWO: staged for epoch 2 only.",
        )?;
        let touched = vec!["src/auth.rs".into()];
        let distilled = distill_and_stage_tui_skill(
            &mut ledger,
            &mut mem,
            &repo,
            &live.sid,
            &TuiSkillInput {
                recipe: "cargo test auth",
                invariant: "auth token must be verified",
                pitfall: Some("avoid mutating frozen prefix"),
                signature: "tree-abc",
                diff_stat: "src/auth.rs | 4 ++--",
                touched_files: &touched,
            },
        )?;
        assert!(distilled.contains("cargo test auth") && distilled.contains("avoid mutating"));
        assert!(matches!(mem, MemoryEpochState::SwapReady { .. }));

        // INV-KV-33: active epoch prefix and system prompt are 100% invariant mid-epoch.
        assert_eq!(live.env.prefix_sha256(), prefix_before);
        assert_eq!(live.messages[0].content, sys_before);
        assert!(!live.env.frozen_memory_view.contains("SKILL-TWO"));
        assert!(live.guard.verify_detailed(&live.env).is_ok());

        // Advance epoch lockstep -> new docs + distilled skill enter frozen_memory_view.
        mem = mem.advance_epoch_lockstep(2)?;
        let (_, raw1) = ledger.materialize_memory_snapshot()?;
        let refreshed = render_frozen_memory_with_docs(&raw1, &repo, FROZEN_DOC_MAX_BYTES);
        live.compact_to_epoch_with_llm(2, Some(refreshed), None, Some(&mut ledger))
            .await;
        assert_eq!(live.env.epoch_id, 2);
        assert!(live.env.frozen_memory_view.contains("SKILL-TWO"));
        assert!(live.messages[0].content.contains("SKILL-TWO"));
        assert_eq!(mem.active_epoch(), 2);

        let _ = std::fs::remove_dir_all(&repo);
        Ok(())
    }

    fn read_mock_http_json(stream: &mut std::net::TcpStream) -> Option<serde_json::Value> {
        use std::io::Read as _;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
        let (mut buf, mut tmp, mut hdr_end, mut clen) = (Vec::new(), [0u8; 4096], None, 0usize);
        while let Ok(n) = stream.read(&mut tmp) {
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if hdr_end.is_none()
                && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
            {
                hdr_end = Some(pos + 4);
                for line in String::from_utf8_lossy(&buf[..pos]).lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                        && let Ok(len) = v.trim().parse::<usize>()
                    {
                        clen = len;
                    }
                }
            }
            if let Some(end) = hdr_end
                && buf.len() >= end + clen
            {
                return serde_json::from_slice(&buf[end..end + clen]).ok();
            }
        }
        None
    }

    #[tokio::test]
    async fn execute_tool_batch_wires_spawn_swarm_preserving_kv_prefix() -> Result<()> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let srv = std::thread::spawn(move || {
            use std::io::Write as _;
            for _ in 0..8 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let Some(req_json) = read_mock_http_json(&mut stream) else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    continue;
                };
                let body = serde_json::json!({
                    "choices": [{
                        "message": {"role": "assistant", "content": "scout found auth_check in src/auth.rs"},
                        "finish_reason": "stop"
                    }],
                    "usage": {"prompt_tokens": 2048, "completion_tokens": 12, "prompt_tokens_details": {"cached_tokens": 1920}}
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                return Some(req_json);
            }
            None
        });

        let repo = std::env::temp_dir().join(format!("evitern_swarm_wire_{}", unique_id()));
        std::fs::create_dir_all(repo.join("src"))?;
        std::fs::write(
            repo.join("src/auth.rs"),
            "pub fn auth_check() -> bool { true }\n",
        )?;

        let mut cfg = Config::default();
        cfg.providers.insert(
            "local".into(),
            ProviderConfig {
                protocol: ProtocolFormat::OpenAiCompatible,
                base_url: format!("http://{addr}/v1"),
                auth_mode: AuthMode::None,
                ..ProviderConfig::default()
            },
        );
        cfg.roles.coordinator = Some(RoleBinding::new("local".into(), "m1".into(), None));

        let mut ledger = DurableStepLedger::open_in_memory()?;
        let (mut live, _, _) = LiveSession::init(
            &cfg,
            &mut ledger,
            "swarm-wire-sess".into(),
            false,
            DEFAULT_CONTEXT_WINDOW_TOKENS,
            String::new(),
        )
        .await?;
        live.push_message(ChatMessage::new(
            "user",
            "Investigate auth_check in src/auth.rs",
        ));
        live.push_message(ChatMessage::assistant_tool_calls(
            "",
            vec![WireToolCall {
                id: "tc_parent_1".into(),
                name: "codemode".into(),
                arguments: r#"{"code":"tools.spawn_swarm(...)"}"#.into(),
            }],
        ));

        let expected_key =
            StickyKeyPool::new_shared(live.env.epoch_id, live.env.epoch_header_sha256(), 1)?
                .prompt_cache_key()
                .to_owned();
        let swarm_inv = live.build_swarm_invoker(&cfg, repo.clone(), None, None);
        assert!(swarm_inv.is_some());

        let script =
            r#"tools.spawn_swarm([{id: "sc1", role: "scout", goal: "find auth_check"}], 2)"#;
        let out = execute_tool_batch_async(
            live.codemode.take(),
            repo.clone(),
            live.sid.clone(),
            Vec::new(),
            vec![script.into()],
            live.mcp.clone(),
            live.mcp_invoker.clone(),
            live.env.system_prompt.clone(),
            None,
            (true, false),
            30,
            None,
            None,
            swarm_inv,
        )
        .await;
        assert_eq!(out.outputs.len(), 1);
        assert!(
            out.outputs[0].3,
            "spawn_swarm batch failed: {}",
            out.outputs[0].4
        );
        let parsed: serde_json::Value = serde_json::from_str(&out.outputs[0].4)?;
        assert_eq!(parsed["value"]["ok"], true);
        let reports = parsed["value"]["data"]["reports"].as_array();
        assert_eq!(reports.map(Vec::len), Some(1));
        assert_eq!(parsed["value"]["data"]["reports"][0]["id"], "sc1");
        assert_eq!(parsed["value"]["data"]["reports"][0]["ok"], true);
        assert!(
            parsed["value"]["data"]["reports"][0]["body"]
                .as_str()
                .unwrap_or("")
                .contains("auth_check")
        );

        let captured = srv
            .join()
            .map_err(|_| EviternError::Runtime("mock swarm server panicked".into()))?;
        let Some(req_val) = captured else {
            return Err(EviternError::Runtime(
                "mock server did not receive swarm worker request".into(),
            ));
        };
        assert_eq!(req_val["prompt_cache_key"], expected_key);
        assert!(req_val.get("tools").is_some());
        let msgs = req_val["messages"]
            .as_array()
            .ok_or_else(|| EviternError::Runtime("missing messages".into()))?;
        assert_eq!(msgs.len(), 2);
        assert!(msgs.iter().all(|m| m.get("tool_calls").is_none()));
        assert!(
            msgs.last()
                .and_then(|m| m["content"].as_str())
                .unwrap_or("")
                .contains("[subagent id=sc1 role=scout")
        );

        // Depth safety: passing swarm_inv = None on a REUSED engine clears the stale invoker.
        let unconf = execute_tool_batch_async(
            out.engine,
            repo.clone(),
            live.sid.clone(),
            Vec::new(),
            vec![script.into()],
            live.mcp.clone(),
            None,
            live.env.system_prompt.clone(),
            None,
            (true, false),
            30,
            None,
            None,
            None,
        )
        .await;
        let unconf_val: serde_json::Value = serde_json::from_str(&unconf.outputs[0].4)?;
        assert_eq!(unconf_val["value"]["ok"], false);
        assert_eq!(unconf_val["value"]["error"]["code"], "swarm_unconfigured");

        let _ = std::fs::remove_dir_all(&repo);
        Ok(())
    }

    #[tokio::test]
    async fn tui_shadow_diff_modal_partial_hunk_commit_and_inv_kv_34_feedback() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("evitern_p6_shadow_{}", unique_id()));
        std::fs::create_dir_all(dir.join("src"))?;
        let orig = "fn alpha() -> i32 { 1 }\n// 1\n// 2\n// 3\n// 4\n// 5\n// 6\n// 7\n// 8\nfn beta() -> i32 { 2 }\n";
        std::fs::write(dir.join("src/lib.rs"), orig)?;
        let db = dir.join(".evitern/ledger.sqlite");
        let cfg = Config::default();
        let mut ledger = DurableStepLedger::open(&db)?;
        let (mut live, _, _) = LiveSession::init(
            &cfg,
            &mut ledger,
            "p6-shadow".into(),
            false,
            DEFAULT_CONTEXT_WINDOW_TOKENS,
            String::new(),
        )
        .await?;
        live.ledger_path = Some(db.clone());
        live.no_sandbox = true;
        let mut hud = HudTelemetry::from_config(&cfg);
        hud.approval_mode = ApprovalMode::Confirm;

        let mk_resp = |tcs: Vec<WireToolCall>, text: &str| LlmResponse {
            text: text.into(),
            reasoning: vec![ReasoningBlock {
                provider: "local".into(),
                model: "test-model".into(),
                plaintext: Some("analyzing hunks".into()),
                opaque_signature: None,
                redacted: false,
                encrypted_content: None,
                thought_signature: None,
            }],
            tool_calls: tcs,
            usage: TurnUsage {
                prompt_tokens: 100,
                cached_tokens: 80,
                output_tokens: 20,
            },
            throughput: ThroughputMetrics {
                ttft_ms: 1.0,
                total_wall_s: 0.1,
                visible_output_tokens: 20,
                end_to_end_wall_tps: 200.0,
                sustained_decode_tps: None,
                post_ttft_decode_tps: 200.0,
                rolling_tps_p50: None,
                rolling_tps_p95: None,
            },
            finish_reason: Some("tool_calls".into()),
            raw_status: 200,
        };

        // 1. Read-only tool calls skip confirmation in /mode confirm.
        let ro_resp = mk_resp(
            vec![WireToolCall {
                id: "tc-ro".into(),
                name: "read_file".into(),
                arguments: r#"{"path":"src/lib.rs"}"#.into(),
            }],
            "",
        );
        assert!(stage_pending_approval(&cfg, &mut live, &hud, &dir, ro_resp).is_none());

        // 2. Non-file codemode keeps full multi-line preview (never 1-line truncated).
        let cm_resp = mk_resp(Vec::new(), "```codemode\nconst a = 1;\nconst b = 2;\n```");
        let Some(cm_pa) = stage_pending_approval(&cfg, &mut live, &hud, &dir, cm_resp) else {
            return Err(EviternError::Runtime("expected codemode approval".into()));
        };
        assert!(cm_pa.preview.contains("const a = 1;") && cm_pa.preview.contains("const b = 2;"));

        // 3. Multi-hunk tx_patch: preview writes 0 bytes to disk, toggle off hunk #1, commit hunk #0 only.
        let tx_args = serde_json::json!({
            "edits": [
                {"path": "src/lib.rs", "search": "fn alpha() -> i32 { 1 }", "replace": "fn alpha() -> i32 { 10 }"},
                {"path": "src/lib.rs", "search": "fn beta() -> i32 { 2 }", "replace": "fn beta() -> i32 { 20 }"}
            ]
        })
        .to_string();
        let patch_resp = mk_resp(
            vec![WireToolCall {
                id: "tc-patch-1".into(),
                name: "tx_patch".into(),
                arguments: tx_args,
            }],
            "Applying two hunks.",
        );
        live.record_assistant_turn(&mut ledger, &patch_resp, Some(("local", "test-model")))?;
        let asst_idx = live.messages.len() - 1;
        assert_eq!(
            live.messages[asst_idx]
                .reasoning
                .as_ref()
                .and_then(|r| r.plaintext.as_deref()),
            Some("analyzing hunks")
        );
        let frozen_asst = serde_json::to_vec(&live.messages[asst_idx])?;
        let frozen_reason = serde_json::to_vec(&live.last_reasoning)?;

        let Some(pa) = stage_pending_approval(&cfg, &mut live, &hud, &dir, patch_resp) else {
            return Err(EviternError::Runtime(
                "expected shadow diff approval".into(),
            ));
        };
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs"))?,
            orig,
            "preview must never mutate disk"
        );
        assert_eq!(pa.selected_hunks.values().map(Vec::len).sum::<usize>(), 2);
        hud.pending_approval = Some(pa);

        // Render modal on TestBackend + exercise Tab/Space/j/k/y keys.
        let Ok(mut term) = Terminal::new(TestBackend::new(100, 30));
        let mut sc = HudScratch::with_capacity();
        let Ok(_) = term.draw(|f| render_hud(f, &hud, &mut sc));
        assert_eq!(
            hud.handle_approval_key(key(KeyCode::Char('j'), KeyModifiers::NONE)),
            None
        );
        assert_eq!(
            hud.handle_approval_key(key(KeyCode::Char('k'), KeyModifiers::NONE)),
            None
        );
        assert_eq!(
            hud.handle_approval_key(key(KeyCode::Tab, KeyModifiers::NONE)),
            None
        );
        assert_eq!(
            hud.handle_approval_key(key(KeyCode::Char(' '), KeyModifiers::NONE)),
            None
        );
        let Some(outcome) = hud.handle_approval_key(key(KeyCode::Char('y'), KeyModifiers::NONE))
        else {
            return Err(EviternError::Runtime("expected approve outcome".into()));
        };
        let Some(pa_done) = hud.pending_approval.take() else {
            return Err(EviternError::Runtime("missing pending approval".into()));
        };
        let rem = settle_approval_decision(&cfg, &mut live, &mut ledger, &dir, &pa_done, outcome)?;
        assert!(rem.is_none());

        let hybrid = std::fs::read_to_string(dir.join("src/lib.rs"))?;
        assert!(hybrid.contains("fn alpha() -> i32 { 10 }"));
        assert!(hybrid.contains("fn beta() -> i32 { 2 }"));
        assert_eq!(serde_json::to_vec(&live.messages[asst_idx])?, frozen_asst);
        assert_eq!(serde_json::to_vec(&live.last_reasoning)?, frozen_reason);
        let tr_last = live
            .messages
            .last()
            .ok_or_else(|| EviternError::Runtime("missing tool_result".into()))?;
        assert_eq!(tr_last.role, "tool");
        assert_eq!(tr_last.tool_call_id.as_deref(), Some("tc-patch-1"));
        assert!(
            tr_last.content.contains("\"applied_hunks\"")
                && tr_last.content.contains("\"rejected_hunks\"")
        );

        // 4. [r] Feedback rejection preserves INV-KV-34 assistant tool_calls + ReasoningBlock byte-identically.
        let rej_resp = mk_resp(
            vec![WireToolCall {
                id: "tc-patch-2".into(),
                name: "edit_block".into(),
                arguments: serde_json::json!({
                    "path": "src/lib.rs",
                    "search": "fn beta() -> i32 { 2 }",
                    "replace": "fn beta() -> i32 { 99 }"
                })
                .to_string(),
            }],
            "Updating beta.",
        );
        live.record_assistant_turn(&mut ledger, &rej_resp, Some(("local", "test-model")))?;
        let rej_asst_idx = live.messages.len() - 1;
        let rej_asst_bytes = serde_json::to_vec(&live.messages[rej_asst_idx])?;
        let rej_reason_bytes = serde_json::to_vec(&live.last_reasoning)?;

        let Some(pa2) = stage_pending_approval(&cfg, &mut live, &hud, &dir, rej_resp) else {
            return Err(EviternError::Runtime(
                "expected second shadow approval".into(),
            ));
        };
        hud.pending_approval = Some(pa2);
        assert_eq!(
            hud.handle_approval_key(key(KeyCode::Char('r'), KeyModifiers::NONE)),
            None
        );
        for ch in "keep beta unchanged".chars() {
            assert_eq!(
                hud.handle_approval_key(key(KeyCode::Char(ch), KeyModifiers::NONE)),
                None
            );
        }
        let Some(rej_out) = hud.handle_approval_key(key(KeyCode::Enter, KeyModifiers::NONE)) else {
            return Err(EviternError::Runtime(
                "expected reject feedback outcome".into(),
            ));
        };
        let Some(pa2_done) = hud.pending_approval.take() else {
            return Err(EviternError::Runtime("missing pa2".into()));
        };
        let rem2 =
            settle_approval_decision(&cfg, &mut live, &mut ledger, &dir, &pa2_done, rej_out)?;
        assert!(rem2.is_none());
        assert_eq!(std::fs::read_to_string(dir.join("src/lib.rs"))?, hybrid);
        assert_eq!(
            serde_json::to_vec(&live.messages[rej_asst_idx])?,
            rej_asst_bytes
        );
        assert_eq!(serde_json::to_vec(&live.last_reasoning)?, rej_reason_bytes);
        let tr2 = live
            .messages
            .last()
            .ok_or_else(|| EviternError::Runtime("missing rejection tool_result".into()))?;
        assert_eq!(tr2.role, "tool");
        assert_eq!(tr2.tool_call_id.as_deref(), Some("tc-patch-2"));
        let tr2_v: serde_json::Value = serde_json::from_str(&tr2.content)?;
        assert_eq!(tr2_v["ok"], false);
        assert_eq!(tr2_v["user_feedback"], "keep beta unchanged");
        assert!(
            tr2_v["rejected_hunks"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        );

        // 5. Out-of-alphabetical multi-file edit_block calls (src/z.rs then src/a.rs) keep
        // render order aligned 1-to-1 with selected_hunks (BTreeMap), so Space on hunk 0 toggles
        // src/a.rs#0 OFF while committing src/z.rs#0; same-file multi-edit_block coalesces cleanly.
        std::fs::write(dir.join("src/a.rs"), "pub fn a() -> i32 { 1 }\n")?;
        std::fs::write(dir.join("src/z.rs"), "pub fn z() -> i32 { 2 }\n")?;
        let multi_resp = mk_resp(
            vec![
                WireToolCall {
                    id: "tc-z".into(),
                    name: "edit_block".into(),
                    arguments: serde_json::json!({"path":"src/z.rs","search":"fn z() -> i32 { 2 }","replace":"fn z() -> i32 { 22 }"}).to_string(),
                },
                WireToolCall {
                    id: "tc-a".into(),
                    name: "edit_block".into(),
                    arguments: serde_json::json!({"path":"src/a.rs","search":"fn a() -> i32 { 1 }","replace":"fn a() -> i32 { 11 }"}).to_string(),
                },
            ],
            "Editing z then a.",
        );
        live.record_assistant_turn(&mut ledger, &multi_resp, Some(("local", "test-model")))?;
        let Some(pa_m) = stage_pending_approval(&cfg, &mut live, &hud, &dir, multi_resp) else {
            return Err(EviternError::Runtime("expected multi-file approval".into()));
        };
        let ov_paths: Vec<&str> = pa_m
            .shadow
            .as_ref()
            .map(|o| o.files.iter().map(|f| f.path.as_str()).collect())
            .unwrap_or_default();
        assert_eq!(ov_paths, vec!["src/a.rs", "src/z.rs"]);
        hud.pending_approval = Some(pa_m);
        // Focused hunk 0 is src/a.rs#0 -> Space toggles it OFF, y commits only src/z.rs#0.
        assert_eq!(
            hud.handle_approval_key(key(KeyCode::Char(' '), KeyModifiers::NONE)),
            None
        );
        let Some(out_m) = hud.handle_approval_key(key(KeyCode::Char('y'), KeyModifiers::NONE))
        else {
            return Err(EviternError::Runtime("expected multi-file approve".into()));
        };
        let Some(pa_m_done) = hud.pending_approval.take() else {
            return Err(EviternError::Runtime("missing pa_m".into()));
        };
        assert!(
            settle_approval_decision(&cfg, &mut live, &mut ledger, &dir, &pa_m_done, out_m)?
                .is_none()
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("src/a.rs"))?,
            "pub fn a() -> i32 { 1 }\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("src/z.rs"))?,
            "pub fn z() -> i32 { 22 }\n"
        );

        // 6. Same-file multi-edit_block calls coalesce cleanly into 1 ShadowFileDiff without clobber.
        std::fs::write(
            dir.join("src/a.rs"),
            "fn x() -> i32 { 1 }\n// 1\n// 2\n// 3\n// 4\n// 5\n// 6\n// 7\n// 8\nfn y() -> i32 { 2 }\n",
        )?;
        let same_resp = mk_resp(
            vec![
                WireToolCall {
                    id: "tc-s1".into(),
                    name: "edit_block".into(),
                    arguments: serde_json::json!({"path":"src/a.rs","search":"fn x() -> i32 { 1 }","replace":"fn x() -> i32 { 100 }"}).to_string(),
                },
                WireToolCall {
                    id: "tc-s2".into(),
                    name: "edit_block".into(),
                    arguments: serde_json::json!({"path":"src/a.rs","search":"fn y() -> i32 { 2 }","replace":"fn y() -> i32 { 200 }"}).to_string(),
                },
            ],
            "Two edits in src/a.rs.",
        );
        live.record_assistant_turn(&mut ledger, &same_resp, Some(("local", "test-model")))?;
        let Some(pa_s) = stage_pending_approval(&cfg, &mut live, &hud, &dir, same_resp) else {
            return Err(EviternError::Runtime("expected same-file approval".into()));
        };
        assert_eq!(pa_s.shadow.as_ref().map(|o| o.files.len()), Some(1));
        assert_eq!(pa_s.selected_hunks.get("src/a.rs").map(Vec::len), Some(2));
        assert!(
            settle_approval_decision(
                &cfg,
                &mut live,
                &mut ledger,
                &dir,
                &pa_s,
                ApprovalOutcome::Approve(None)
            )?
            .is_none()
        );
        let same_after = std::fs::read_to_string(dir.join("src/a.rs"))?;
        assert!(
            same_after.contains("fn x() -> i32 { 100 }")
                && same_after.contains("fn y() -> i32 { 200 }")
        );

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn tui_at_file_and_symbol_autocomplete_ranks_and_completes_in_place() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("evitern_p6_at_{}", unique_id()));
        std::fs::create_dir_all(dir.join("src"))?;
        std::fs::create_dir_all(dir.join("tests"))?;
        std::fs::write(
            dir.join("src/auth_guard.rs"),
            "pub fn verify_auth_token() {}\n",
        )?;
        std::fs::write(dir.join("src/alpha.rs"), "pub fn alpha() {}\n")?;
        std::fs::write(dir.join("tests/auth_test.rs"), "fn test_auth() {}\n")?;
        let mut ledger = DurableStepLedger::open_in_memory()?;
        ledger.upsert_repo_file_graph(
            "src/auth_guard.rs",
            1,
            "b1",
            &[
                IndexedSymbol {
                    path: "src/auth_guard.rs".into(),
                    name: "verify_auth_token".into(),
                    kind: "fn".into(),
                    scope: String::new(),
                    start_line: 12,
                    end_line: 20,
                    sig: "pub fn verify_auth_token()".into(),
                },
                IndexedSymbol {
                    path: "src/auth_guard.rs".into(),
                    name: "AuthConfig".into(),
                    kind: "struct".into(),
                    scope: String::new(),
                    start_line: 3,
                    end_line: 8,
                    sig: "pub struct AuthConfig".into(),
                },
            ],
            &[],
        )?;

        let items = complete_at_mentions(&dir, &ledger, "auth");
        assert!(!items.is_empty() && items.len() <= 8);
        assert!(items.iter().any(|c| c == "@src/auth_guard.rs"));
        assert!(
            items
                .iter()
                .any(|c| c == "@verify_auth_token (src/auth_guard.rs:12)")
        );
        assert!(
            items
                .iter()
                .any(|c| c == "@AuthConfig (src/auth_guard.rs:3)")
        );

        let cfg = Config::default();
        let mut hud = HudTelemetry::from_config(&cfg);
        hud.input_buf = "Inspect @verify_auth_token now".into();
        hud.cursor_byte_pos = "Inspect @verify_auth_token".len();
        hud.refresh_at_completions(&dir, &ledger);
        assert!(!hud.at_completions.is_empty());
        assert!(hud.autocomplete_with_context(&dir, &ledger));
        assert_eq!(
            hud.input_buf,
            "Inspect @verify_auth_token (src/auth_guard.rs:12) now"
        );
        assert_eq!(
            hud.cursor_byte_pos,
            "Inspect @verify_auth_token (src/auth_guard.rs:12)".len()
        );

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn v08_p1_resume_restores_scrubbed_reasoning_and_seeds_monotonic_tc_seq() -> Result<()> {
        let cfg = Config::default();
        let mut ledger = DurableStepLedger::open_in_memory()?;
        let (mut live, _, _) = LiveSession::init(
            &cfg,
            &mut ledger,
            "v08-p1-resume".into(),
            false,
            DEFAULT_CONTEXT_WINDOW_TOKENS,
            String::new(),
        )
        .await?;
        let resp = LlmResponse {
            text: String::new(),
            reasoning: vec![ReasoningBlock {
                provider: "local".into(),
                model: "m1".into(),
                plaintext: Some(
                    "checking key sk-ant-api03-1234567890abcdefghij1234567890abcdefghij before edit"
                        .into(),
                ),
                opaque_signature: Some("sig-opaque-1".into()),
                redacted: false,
                encrypted_content: None,
                thought_signature: None,
            }],
            tool_calls: vec![
                WireToolCall {
                    id: "tc_1_0".into(),
                    name: "codemode".into(),
                    arguments: "{}".into(),
                },
                WireToolCall {
                    id: "tc_1_1".into(),
                    name: "read_file".into(),
                    arguments: "{}".into(),
                },
            ],
            usage: TurnUsage::default(),
            throughput: ThroughputMetrics {
                ttft_ms: 1.0,
                total_wall_s: 0.1,
                visible_output_tokens: 4,
                end_to_end_wall_tps: 40.0,
                sustained_decode_tps: None,
                post_ttft_decode_tps: 40.0,
                rolling_tps_p50: None,
                rolling_tps_p95: None,
            },
            finish_reason: Some("tool_calls".into()),
            raw_status: 200,
        };
        live.record_assistant_turn(&mut ledger, &resp, Some(("local", "m1")))?;
        emit_rejected_tool_results(&mut live, &mut ledger, &resp.tool_calls, r#"{"ok":true}"#);
        ledger.update_session_epoch(&live.sid, 2, &live.env.prefix_sha256())?;

        // Verify SQLite transcript scrubbed the secret before writing.
        let entries = ledger.load_session_transcript(&live.sid)?;
        assert!(entries.iter().all(|e| !e.body.contains("sk-ant-api03")));

        // Resume and verify lossless reasoning restoration + monotonic tc_{epoch}_{seq} seeding.
        let (resumed, _, logs) = LiveSession::init(
            &cfg,
            &mut ledger,
            "v08-p1-resume".into(),
            true,
            DEFAULT_CONTEXT_WINDOW_TOKENS,
            String::new(),
        )
        .await?;
        assert!(logs.iter().all(|l| !l.contains("__evitern_assistant_v1")));
        let asst = resumed
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .ok_or_else(|| EviternError::Runtime("missing restored assistant".into()))?;
        let rb = asst
            .reasoning
            .as_ref()
            .ok_or_else(|| EviternError::Runtime("missing restored reasoning".into()))?;
        assert_eq!(rb.provider, "local");
        assert_eq!(rb.model, "m1");
        assert_eq!(rb.opaque_signature.as_deref(), Some("sig-opaque-1"));
        let pt = rb.plaintext.as_deref().unwrap_or("");
        assert!(pt.contains("[REDACTED_SECRET]") && !pt.contains("sk-ant-api03"));
        assert_eq!(asst.tool_calls.len(), 2);
        assert_eq!(resumed.transport.tool_call_epoch(), 2);
        assert!(resumed.transport.tool_call_seq() >= 2);
        assert_eq!(resumed.transport.next_tool_call_id(None), "tc_2_2");
        Ok(())
    }

    #[tokio::test]
    async fn wave2_perform_tui_session_fork_reloads_sliced_transcript_once_and_repairs_orphans()
    -> Result<()> {
        let dir = std::env::temp_dir().join(format!("evitern_fork_tui_{}", unique_id()));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("a.txt"), "v1\n")?;
        let mut ledger = DurableStepLedger::open_in_memory()?;
        let cfg = Config::default();
        let (mut live, _, _) = LiveSession::init(
            &cfg,
            &mut ledger,
            "parent-fork-1".into(),
            false,
            DEFAULT_CONTEXT_WINDOW_TOKENS,
            String::new(),
        )
        .await?;
        let mut hud = HudTelemetry::from_config(&cfg);
        hud.repo_root = dir.clone();
        ledger.append_transcript(&live.sid, TranscriptKind::User, "first turn")?;
        let mut writes = BTreeMap::new();
        writes.insert("a.txt".to_string(), b"v1\n".to_vec());
        let cas = ledger.commit_layerfs_patch(
            &LayerFsPatch {
                session_id: live.sid.clone(),
                worker_id: "w1".into(),
                write_paths: vec!["a.txt".into()],
                read_set: BTreeSet::new(),
                writes,
                deletes: BTreeSet::new(),
                conflict_policy: ConflictPolicy::Refuse,
            },
            &BTreeMap::new(),
        )?;
        // Assistant tool call right at fork boundary (unanswered in transcript)
        ledger.append_transcript(&live.sid, TranscriptKind::Assistant, "editing")?;
        ledger.append_transcript(
            &live.sid,
            TranscriptKind::ToolCall,
            &serde_json::to_string(&vec![WireToolCall {
                id: "tc_1_0".into(),
                name: "tx_patch".into(),
                arguments: "{}".into(),
            }])?,
        )?;
        let new_sid =
            perform_tui_session_fork(&cfg, &dir, &mut hud, &mut live, &mut ledger, &cas.commit_id)?;
        assert_ne!(new_sid, "parent-fork-1");
        let ckpt_count = live
            .messages
            .iter()
            .filter(|m| m.content.contains("[fork_checkpoint]"))
            .count();
        assert_eq!(ckpt_count, 1, "must append [fork_checkpoint] exactly once");
        assert!(
            unanswered_tail_tool_calls(&live.messages).is_empty(),
            "forked session must have zero orphaned tool_calls"
        );
        assert!(
            live.messages
                .iter()
                .any(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("tc_1_0")),
            "orphaned tool_call must be repaired before [fork_checkpoint]"
        );
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn wave3_tui_asymmetric_plan_readonly_ctrlz_greenfield_and_effort_slash() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("ev_w3_tui_{}", unique_id()));
        std::fs::create_dir_all(&dir)?;
        let db = dir.join("ledger.db");
        let mut cfg = Config::default();
        cfg.orchestration.mode = OrchestrationMode::Asymmetric;
        cfg.providers.insert(
            "p".into(),
            ProviderConfig {
                base_url: "http://127.0.0.1:9".into(),
                auth_mode: AuthMode::None,
                ..ProviderConfig::default()
            },
        );
        cfg.roles.coordinator = Some(RoleBinding::new(
            "p".into(),
            "frontier-coord".into(),
            Some(ReasoningEffort::High),
        ));
        cfg.roles.worker = Some(RoleBinding::new(
            "p".into(),
            "flash-worker".into(),
            Some(ReasoningEffort::Medium),
        ));
        // 1. Asymmetric mode routes TUI to coordinator, never worker.
        assert_eq!(active_tui_binding(&cfg)?.model, "frontier-coord");
        // 2. Default approval mode is WorkspaceWrite; escalation gates destructive run_cmd.
        let mut l = DurableStepLedger::open(&db)?;
        let mut mem = MemoryEpochState::frozen(1, "h".into(), "v".into());
        let mut hud = HudTelemetry::from_config(&cfg);
        hud.repo_root = dir.clone();
        assert_eq!(hud.approval_mode, ApprovalMode::WorkspaceWrite);
        let (mut live, _, _) = LiveSession::init(
            &cfg,
            &mut l,
            "w3-tui".into(),
            false,
            DEFAULT_CONTEXT_WINDOW_TOKENS,
            String::new(),
        )
        .await?;
        live.ledger_path = Some(db.clone());
        live.no_sandbox = true;
        hud.session_id = live.sid.clone();
        let esc_resp = LlmResponse {
            text: String::new(),
            reasoning: Vec::new(),
            tool_calls: vec![WireToolCall {
                id: "tc1".into(),
                name: "run_cmd".into(),
                arguments: r#"{"cmd":"rm -rf /tmp/foo"}"#.into(),
            }],
            usage: TurnUsage::default(),
            throughput: compute_throughput(0.0, 0.0, 0, &[]),
            finish_reason: Some("tool_calls".into()),
            raw_status: 200,
        };
        let pa = stage_pending_approval(&cfg, &mut live, &hud, &dir, esc_resp);
        assert!(pa.is_some_and(|p| p.preview.contains("[escalation]")));
        // 3. Plan mode read-only allow predicate.
        assert!(
            ["read_files", "grep", "glob", "lsp"]
                .iter()
                .all(|t| is_readonly_tool(t))
        );
        assert!(!is_readonly_tool("tx_patch"));
        // 4. Slash commands: /resume, /model, /effort set real pending overrides (not steering_queue).
        assert!(!hud.handle_slash_command("/resume", &cfg, &mut l, &mut mem));
        assert!(!hud.handle_slash_command("/model custom-next", &cfg, &mut l, &mut mem));
        assert!(!hud.handle_slash_command("/effort high", &cfg, &mut l, &mut mem));
        assert_eq!(hud.pending_model_override.as_deref(), Some("custom-next"));
        assert_eq!(hud.pending_effort_override, Some(ReasoningEffort::High));
        assert!(hud.steering_queue.is_empty());
        live.model_override = hud.pending_model_override.take();
        live.effort_override = hud.pending_effort_override.take();
        assert_eq!(live.effective_role(&cfg)?.model, "custom-next");
        // 5. Commit #1 greenfield Ctrl-Z undo via real write_file + perform_tui_cas_undo deletes file.
        let eng = ensure_live_codemode(&cfg, &mut live, &dir)?;
        let _ = eng.invoke_wire_tool(
            "write_file",
            r#"{"path":"greenfield.txt","content":"new content"}"#,
        )?;
        let gf = dir.join("greenfield.txt");
        assert!(gf.exists());
        perform_tui_cas_undo(&dir, &mut hud, &mut live, &mut l)?;
        assert!(
            !gf.exists(),
            "Ctrl-Z on commit #1 greenfield file must delete it"
        );
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn wave3_5k_file_run_cmd_wrapper_overhead_under_25ms() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("ev_w3_5k_{}", unique_id()));
        std::fs::create_dir_all(&dir)?;
        for d in 0..50 {
            let sub = dir.join(format!("d{d:02}"));
            std::fs::create_dir_all(&sub)?;
            for f in 0..100 {
                std::fs::write(sub.join(format!("f{f:03}.txt")), "x")?;
            }
        }
        let mcp = McpRegistry::new(DEFAULT_CONTEXT_WINDOW_TOKENS)?;
        let eng = CodemodeEngine::new(CodemodeConfig::for_workspace(dir.clone()), mcp)?
            .with_sandbox(false);
        let mut overheads = Vec::new();
        for _ in 0..5 {
            let t_bare = Instant::now();
            let mut c = if let Some(bash) = detect_windows_posix_bash() {
                let mut cmd = std::process::Command::new(bash);
                cmd.args(["-c", "echo ok"]);
                cmd
            } else {
                let mut cmd = std::process::Command::new("sh");
                cmd.args(["-c", "echo ok"]);
                cmd
            };
            let _ = c.current_dir(&dir).output();
            let bare_ms = t_bare.elapsed().as_secs_f64() * 1000.0;
            let t_wrap = Instant::now();
            let _ = eng.invoke_wire_tool("run_cmd", r#"{"cmd":"echo ok"}"#)?;
            let wrap_ms = t_wrap.elapsed().as_secs_f64() * 1000.0;
            overheads.push((wrap_ms - bare_ms).max(0.0));
        }
        overheads.sort_by(|a, b| a.total_cmp(b));
        assert!(
            overheads[2] <= 25.0,
            "run_cmd wrapper median overhead {:.2}ms > 25ms",
            overheads[2]
        );
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn optchat_v2_nonblocking_shadow_sawtooth_preserves_concurrent_turns_and_recall_history()
    -> Result<()> {
        let dir = std::env::temp_dir().join(format!("ev_optchat_v2_{}", unique_id()));
        std::fs::create_dir_all(&dir)?;
        let db_path = dir.join("ledger.db");
        let mut ledger = DurableStepLedger::open(&db_path)?;
        let cfg = Config::default();
        let sid = format!("optchat-v2-{}", unique_id());
        let (mut live, _, _) =
            LiveSession::init(&cfg, &mut ledger, sid.clone(), false, 1000, String::new()).await?;

        for i in 0..5 {
            let u = if i == 0 {
                "early_anchor_fact_42 cas_commit_id=deadbeef".to_string()
            } else {
                format!("user turn {i}")
            };
            let a = format!("assistant turn {i}");
            ledger.append_transcript(&sid, TranscriptKind::User, &u)?;
            ledger.append_transcript(&sid, TranscriptKind::Assistant, &a)?;
            live.push_message(ChatMessage::new("user", u));
            live.push_message(ChatMessage::new("assistant", a));
        }

        let prefix_before = live.env.prefix_sha256();
        assert!(
            live.shadow_optchat
                .should_start_shadow(700, 1000, live.messages.len())
        );
        let cut = live
            .messages
            .len()
            .saturating_sub(live.shadow_optchat.keep_recent_msgs)
            .max(1);
        let max_tid = ledger.latest_transcript_id(&sid)?;
        live.shadow_optchat.begin_shadow(2, cut, max_tid)?;
        assert_eq!(live.env.prefix_sha256(), prefix_before);

        // Concurrent turns added while shadow compaction is running must survive atomic swap verbatim.
        live.push_message(ChatMessage::new(
            "user",
            "concurrent user turn during shadow",
        ));
        live.push_message(ChatMessage::new(
            "assistant",
            "concurrent assistant reply during shadow",
        ));

        live.shadow_optchat
            .finish_shadow(2, "semantic checkpoint: cas_commit_id=deadbeef".into())?;
        assert!(live.shadow_optchat.should_atomic_swap(850, 1000));

        live.compact_to_epoch_with_llm(2, Some("refreshed mem".into()), None, Some(&mut ledger))
            .await;

        assert_eq!(live.env.epoch_id, 2);
        assert_eq!(*live.shadow_optchat.state(), ShadowCompactionState::Idle);
        assert!(live.messages[1].content.contains("[optchat_epoch_summary]"));
        assert!(
            live.messages[1]
                .content
                .contains(&format!("[endless_archive: transcript_id 1..={max_tid}"))
        );
        assert!(
            live.messages
                .iter()
                .any(|m| m.content == "concurrent user turn during shadow")
        );
        assert!(
            live.messages
                .iter()
                .any(|m| m.content == "concurrent assistant reply during shadow")
        );

        // recall_history is read-only (auto-allowed in Plan & WorkspaceWrite modes) and zooms into SQLite.
        assert!(is_readonly_tool("recall_history"));
        let mcp = McpRegistry::new(DEFAULT_CONTEXT_WINDOW_TOKENS)?;
        let eng = CodemodeEngine::new(CodemodeConfig::for_workspace(dir.clone()), mcp)?
            .with_session_id(sid)
            .with_ledger_path(db_path)
            .with_sandbox(false);
        let recalled =
            eng.invoke_wire_tool("recall_history", r#"{"query":"early_anchor_fact_42"}"#)?;
        assert!(recalled.value.to_string().contains("early_anchor_fact_42"));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
