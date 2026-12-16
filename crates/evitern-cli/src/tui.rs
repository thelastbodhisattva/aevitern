use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use evitern_core::*;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Gauge, Paragraph, Sparkline, Wrap};
use ratatui::{Frame, Terminal};
use std::fmt::Write as _;
use std::io;
use std::time::{Duration, Instant};

const SLASH_CMDS: &[&str] = &[
    "/roles", "/ste", "/dream", "/memory", "/compact", "/think", "/cache", "/help", "/clear",
    "/quit",
];
const HELP_TEXT: &str = "Keys: Enter=run | Tab=fuzzy complete | Up/Down=history | PgUp/PgDn/Home/End=scroll | Esc/Ctrl-C=close/quit\nCmds: /roles /ste [on|off] /dream /memory [note] /compact /think /cache /clear /help /quit";
const HINT_BAR: &str = " Enter:run | Tab:fuzzy-complete | Up/Dn:hist | PgUp/PgDn:scroll | /help | /cache | /ste | /quit ";
const MAX_LOG_LINES: usize = 2_000;
const MAX_HISTORY_LINES: usize = 500;

macro_rules! pub_crate_struct {
    ($(#[$m:meta])* $name:ident { $($f:ident: $t:ty),* $(,)? }) => {
        $(#[$m])* pub(crate) struct $name { $(pub(crate) $f: $t),* }
    };
}
#[derive(Debug, Default)]
pub(crate) struct HudScratch {
    header: String,
    saved_badge: String,
    spill_badge: String,
    ctx_lbl: String,
    kv_lbl: String,
    think_buf: String,
    session_title: String,
    input_clean: String,
    log_buf: String,
}
impl HudScratch {
    pub(crate) fn with_capacity() -> Self {
        Self {
            header: String::with_capacity(256),
            saved_badge: String::with_capacity(32),
            spill_badge: String::with_capacity(24),
            ctx_lbl: String::with_capacity(64),
            kv_lbl: String::with_capacity(64),
            think_buf: String::with_capacity(256),
            session_title: String::with_capacity(32),
            input_clean: String::with_capacity(128),
            log_buf: String::with_capacity(4096),
        }
    }
}
pub_crate_struct!(#[derive(Debug, Clone)] HudTelemetry {
    provider: String, model: String, role_label: String, mode: OrchestrationMode, style_state: OutputStyleEpochState,
    ctx_tokens: usize, ctx_max_tokens: usize, warm_kv_hit_pct: f64, kv_efficiency_pct: f64, gcd_page_size: Option<u64>,
    cumulative_cost_usd: f64, saved_usd: f64, wire_bytes: u64, ok_turns: u64, gateway_allowance_usd: Option<f64>,
    thinking_mode: ThinkingMode, thinking_state: ThinkingViewState, epoch_id: u64, kv_history: Vec<u64>,
    spill_detector: KvSpillDetector, last_spill_warning: Option<String>, log_lines: Vec<String>, input_buf: String,
    scroll_offset: usize, history: Vec<String>, history_idx: Option<usize>, show_help: bool, dirty: bool, last_render_us: u64,
});

fn role_m(r: &Option<RoleBinding>) -> &str {
    r.as_ref().map_or("none", |x| x.model.as_str())
}

impl HudTelemetry {
    pub(crate) fn from_config(cfg: &Config) -> Self {
        let (provider, model) = cfg.roles.coordinator.as_ref().map_or_else(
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
        let ctx_max_tokens = cfg
            .roles
            .coordinator
            .as_ref()
            .and_then(|r| r.context_window)
            .unwrap_or(200_000);
        Self {
            provider: sanitize_terminal_text(&provider),
            model: sanitize_terminal_text(&model),
            role_label: sanitize_terminal_text(&role_label),
            mode: cfg.orchestration.mode,
            style_state: OutputStyleEpochState::new(1, cfg.output_style),
            ctx_tokens: 0,
            ctx_max_tokens,
            warm_kv_hit_pct: 0.0,
            kv_efficiency_pct: 0.0,
            gcd_page_size: None,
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
            log_lines: vec!["aevitern HUD ready. Type /help or Tab for commands.".into()],
            input_buf: String::new(),
            scroll_offset: 0,
            history: Vec::new(),
            history_idx: None,
            show_help: false,
            dirty: true,
            last_render_us: 0,
        }
    }
    #[allow(dead_code)]
    pub(crate) fn record_turn_usage(&mut self, turn: usize, usage: TurnUsage) -> KvSpillEvent {
        let ev = self.spill_detector.observe_turn(turn, usage);
        self.ok_turns = self.ok_turns.saturating_add(1);
        self.warm_kv_hit_pct = self.spill_detector.last_hit_pct();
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
            self.clamp_scroll();
        }
        self.dirty = true;
        ev
    }
    pub(crate) fn push_log(&mut self, line: impl AsRef<str>) {
        if self.log_lines.len() >= MAX_LOG_LINES {
            let excess = self.log_lines.len() + 1 - MAX_LOG_LINES;
            self.log_lines.drain(..excess);
        }
        self.log_lines.push(sanitize_terminal_text(line.as_ref()));
    }
    pub(crate) fn clamp_scroll(&mut self) {
        self.scroll_offset = self
            .scroll_offset
            .min(self.log_lines.len().saturating_sub(1));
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
            self.input_buf.clear();
            self.input_buf.push_str(first);
            self.dirty = true;
        }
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
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            return true;
        }
        self.dirty = true;
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        match k.code {
            KeyCode::Esc if self.show_help => self.show_help = false,
            KeyCode::Esc => return true,
            KeyCode::Tab => self.autocomplete(),
            KeyCode::PageUp => {
                self.scroll_offset = self.scroll_offset.saturating_add(10);
                self.clamp_scroll();
            }
            KeyCode::PageDown => self.scroll_offset = self.scroll_offset.saturating_sub(10),
            KeyCode::Home => self.scroll_offset = self.log_lines.len().saturating_sub(1),
            KeyCode::End => self.scroll_offset = 0,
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
                }
            }
            KeyCode::Down => {
                if let Some(i) = self.history_idx {
                    if i + 1 < self.history.len() {
                        self.history_idx = Some(i + 1);
                        self.input_buf.clone_from(&self.history[i + 1]);
                    } else {
                        self.history_idx = None;
                        self.input_buf.clear();
                    }
                }
            }
            KeyCode::Enter => {
                let cmd = std::mem::take(&mut self.input_buf);
                (self.history_idx, self.scroll_offset) = (None, 0);
                if !cmd.trim().is_empty() {
                    if self.history.len() >= MAX_HISTORY_LINES {
                        let excess = self.history.len() + 1 - MAX_HISTORY_LINES;
                        self.history.drain(..excess);
                    }
                    self.history.push(cmd.clone());
                }
                return self.handle_slash_command(&cmd, cfg, l, mem);
            }
            KeyCode::Backspace => {
                self.input_buf.pop();
            }
            KeyCode::Char(c) => self.input_buf.push(c),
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
                self.scroll_offset = 0;
            }
            "/cache" => {
                let g = self
                    .gcd_page_size
                    .map_or_else(|| "detecting".into(), |p| format!("{p}t"));
                let spills = self.spill_detector.spill_count();
                let spill_status = if spills == 0 {
                    "spills=0 (ok)".into()
                } else {
                    format!(
                        "spills={spills} (consec={})",
                        self.spill_detector.consecutive_spills()
                    )
                };
                let mut line = format!(
                    "[/cache] ep={} hit={:.1}% eff={:.1}% gcd={g} {spill_status} cost=${:.4} saved=${:.4}",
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
                if let Some(w) = &self.last_spill_warning {
                    let _ = write!(line, " | {w}");
                }
                self.push_log(line);
            }
            "/roles" => {
                self.push_log(format!(
                    "[roles] mode={:?} coord={} worker={}",
                    cfg.orchestration.mode,
                    role_m(&cfg.roles.coordinator),
                    role_m(&cfg.roles.worker)
                ));
                for w in cfg.anti_inversion_warnings() {
                    self.push_log(w);
                }
            }
            "/dream" => match mem.clone().start_dream(now_unix_secs(), 300).and_then(|d| {
                l.materialize_memory_snapshot()
                    .and_then(|(h, v)| d.stage_next_snapshot(h, v))
            }) {
                Ok(s) => {
                    *mem = s;
                    self.push_log("[/dream] staged snapshot for next epoch");
                }
                Err(e) => self.push_log(format!("[/dream] {e}")),
            },
            "/memory" => match l.materialize_memory_snapshot() {
                Ok((h, _)) => self.push_log(format!(
                    "[/memory] epoch={} hash={}...",
                    mem.active_epoch(),
                    &h[..12.min(h.len())]
                )),
                Err(e) => self.push_log(format!("[/memory] {e}")),
            },
            "/compact" => {
                let next = self.epoch_id.saturating_add(1);
                match mem
                    .clone()
                    .advance_epoch_lockstep(next)
                    .and_then(|nm| self.style_state.advance_epoch(next).map(|()| nm))
                {
                    Ok(nm) => {
                        (*mem, self.epoch_id) = (nm, next);
                        self.push_log(format!(
                            "[/compact] epoch={next} style={} (lockstep)",
                            self.style_state.frozen_style().as_str()
                        ));
                    }
                    Err(e) => self.push_log(format!("[/compact] {e}")),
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
                let arg = t.strip_prefix("/ste").unwrap_or("").trim();
                let res = match arg {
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
            _ if t.starts_with("/memory ") => match l.record_memory(
                "user",
                MemoryAction::Promote,
                t.strip_prefix("/memory ").unwrap_or("").trim(),
                None,
                "tui:/memory",
                self.epoch_id,
            ) {
                Ok(e) => self.push_log(format!("[/memory] promoted #{} (prefix frozen)", e.id)),
                Err(e) => self.push_log(format!("[/memory] {e}")),
            },
            _ if !t.is_empty() => self.push_log(format!("> {t}")),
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
fn gauge<'a>(title: &'a str, color: Color, ratio: f64, label: &'a str) -> Gauge<'a> {
    Gauge::default()
        .block(blk(title))
        .gauge_style(Style::default().fg(color))
        .ratio(ratio)
        .label(label)
}
fn p_box<'a>(text: &'a str, title: &'a str) -> Paragraph<'a> {
    Paragraph::new(text)
        .wrap(Wrap { trim: false })
        .block(blk(title))
}

pub(crate) fn render_hud(frame: &mut Frame<'_>, hud: &HudTelemetry, sc: &mut HudScratch) {
    let ch = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Length(5),
            Constraint::Min(4),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .split(frame.area());
    sc.header.clear();
    let _ = write!(
        sc.header,
        " {}@{} [{}] | ${:.4}",
        hud.model, hud.provider, hud.role_label, hud.cumulative_cost_usd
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
    let mut spans = Vec::with_capacity(7);
    spans.push(badge(" aevitern ", Color::Cyan));
    spans.push(Span::raw(sc.header.as_str()));
    spans.push(badge(sc.saved_badge.as_str(), Color::Green));
    if hud.style_state.active_style().is_ste80() {
        spans.push(Span::raw(" "));
        spans.push(badge("[STE]", Color::Yellow));
    }
    if spills > 0 {
        sc.spill_badge.clear();
        let _ = write!(sc.spill_badge, "[SPILL x{spills}]");
        spans.push(Span::raw(" "));
        spans.push(badge(sc.spill_badge.as_str(), Color::Red));
    }
    let hud_title = match hud.mode {
        OrchestrationMode::Solo => "HUD [Solo]",
        OrchestrationMode::Asymmetric => "HUD [Asymmetric]",
    };
    frame.render_widget(
        Paragraph::new(Line::from(spans)).block(blk(hud_title)),
        ch[0],
    );

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(40),
            Constraint::Percentage(35),
            Constraint::Percentage(25),
        ])
        .split(ch[1]);
    let ctx_r = if hud.ctx_max_tokens == 0 {
        0.0
    } else {
        (hud.ctx_tokens as f64 / hud.ctx_max_tokens as f64).clamp(0.0, 1.0)
    };
    sc.ctx_lbl.clear();
    let _ = write!(
        sc.ctx_lbl,
        "{}/{} ({:.0}%)",
        hud.ctx_tokens,
        hud.ctx_max_tokens,
        ctx_r * 100.0
    );
    frame.render_widget(
        gauge("Context", Color::Green, ctx_r, sc.ctx_lbl.as_str()),
        cols[0],
    );
    sc.kv_lbl.clear();
    let _ = write!(
        sc.kv_lbl,
        "{:.1}% (eff {:.1}%)",
        hud.warm_kv_hit_pct, hud.kv_efficiency_pct
    );
    let kv_r = if hud.warm_kv_hit_pct.is_finite() {
        (hud.warm_kv_hit_pct / 100.0).clamp(0.0, 1.0)
    } else {
        0.0
    };
    frame.render_widget(
        gauge("KV Hit", Color::Cyan, kv_r, sc.kv_lbl.as_str()),
        cols[1],
    );
    frame.render_widget(
        Sparkline::default()
            .block(blk("KV Trend"))
            .data(&hud.kv_history)
            .max(100)
            .style(Style::default().fg(Color::Cyan)),
        cols[2],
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
            match hud.thinking_mode {
                ThinkingMode::Collapsed => {
                    let _ = write!(sc.think_buf, "{} steps (/think to expand)", st.len());
                }
                ThinkingMode::Summary | ThinkingMode::Expanded => {
                    let start = st.len().saturating_sub(3);
                    for (i, s) in st[start..].iter().enumerate() {
                        if i > 0 {
                            sc.think_buf.push('\n');
                        }
                        let _ = write!(
                            sc.think_buf,
                            "{} {}",
                            s.role.icon(),
                            sanitize_terminal_text(&s.summary)
                        );
                    }
                }
            }
            sc.think_buf.as_str()
        }
    };
    frame.render_widget(Paragraph::new(think_text).block(blk(think_title)), ch[2]);

    let (vis, end) = (
        ch[3].height.saturating_sub(2).max(1) as usize,
        hud.log_lines.len().saturating_sub(hud.scroll_offset),
    );
    sc.log_buf.clear();
    for (i, line) in hud.log_lines[end.saturating_sub(vis)..end]
        .iter()
        .enumerate()
    {
        if i > 0 {
            sc.log_buf.push('\n');
        }
        sc.log_buf.push_str(line);
    }
    let stitle = if hud.scroll_offset > 0 {
        sc.session_title.clear();
        let _ = write!(sc.session_title, "Session (+{} lines)", hud.scroll_offset);
        sc.session_title.as_str()
    } else {
        "Session"
    };
    frame.render_widget(p_box(sc.log_buf.as_str(), stitle), ch[3]);
    sc.input_clean.clear();
    sc.input_clean
        .push_str(&sanitize_terminal_text(&hud.input_buf));
    frame.render_widget(
        Paragraph::new(sc.input_clean.as_str()).block(blk("Command")),
        ch[4],
    );
    frame.render_widget(
        Paragraph::new(HINT_BAR).style(Style::default().fg(Color::DarkGray)),
        ch[5],
    );
    if hud.show_help {
        frame.render_widget(Clear, ch[3]);
        frame.render_widget(p_box(HELP_TEXT, "Help (Esc or /help to close)"), ch[3]);
    }
}

struct TermGuard;
impl Drop for TermGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
}

pub(crate) fn run_tui_loop(cfg: &Config, ledger: &mut DurableStepLedger) -> Result<()> {
    let (h, view) = ledger.materialize_memory_snapshot()?;
    let (mut mem, mut hud) = (
        MemoryEpochState::frozen(1, h, view),
        HudTelemetry::from_config(cfg),
    );
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        prev(info);
    }));
    enable_raw_mode()?;
    let _guard = TermGuard;
    let mut out = io::stdout();
    execute!(out, EnterAlternateScreen)?;
    let mut term = Terminal::new(CrosstermBackend::new(out))?;
    let res = event_loop(&mut term, &mut hud, cfg, ledger, &mut mem);
    let _ = term.show_cursor();
    res
}

fn event_loop<B: Backend>(
    term: &mut Terminal<B>,
    hud: &mut HudTelemetry,
    cfg: &Config,
    l: &mut DurableStepLedger,
    mem: &mut MemoryEpochState,
) -> Result<()> {
    let mut sc = HudScratch::with_capacity();
    loop {
        if hud.dirty {
            let t0 = Instant::now();
            term.draw(|f| render_hud(f, hud, &mut sc))
                .map_err(|e| EviternError::Runtime(format!("tui draw: {e}")))?;
            hud.last_render_us = t0.elapsed().as_micros() as u64;
            hud.dirty = false;
        }
        if event::poll(Duration::from_millis(50))? {
            loop {
                match event::read()? {
                    Event::Key(k) if hud.handle_key(k, cfg, l, mem) => return Ok(()),
                    Event::Resize(_, _) => hud.dirty = true,
                    _ => {}
                }
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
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
                    prompt_tokens: 1000,
                    cached_tokens: 0,
                    output_tokens: 50,
                },
            ),
            KvSpillEvent::Cold
        ));
        assert!(matches!(
            hud.record_turn_usage(
                2,
                TurnUsage {
                    prompt_tokens: 1000,
                    cached_tokens: 900,
                    output_tokens: 50,
                },
            ),
            KvSpillEvent::WarmHit { .. }
        ));
        assert!(matches!(
            hud.record_turn_usage(
                3,
                TurnUsage {
                    prompt_tokens: 1000,
                    cached_tokens: 0,
                    output_tokens: 50,
                },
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
        let Ok(_) = term.draw(|f| render_hud(f, &hud, &mut scratch));
        assert!(!hud.handle_slash_command("/clear", &cfg, &mut ledger, &mut mem));
        assert!(hud.log_lines.is_empty() && hud.scroll_offset == 0);
        assert!(hud.handle_slash_command("/quit", &cfg, &mut ledger, &mut mem));
        Ok(())
    }
}
