use std::io;
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Gauge, List, ListItem, Paragraph, Wrap};
use ratatui::{Frame, Terminal};

use evitern_core::{
    Config, DurableStepLedger, MemoryAction, MemoryEpochState, OrchestrationMode, OutputStyle,
    OutputStyleEpochState, Result, ThinkingMode, ThinkingViewState,
};

#[derive(Debug, Clone)]
pub struct HudTelemetry {
    pub provider: String,
    pub model: String,
    pub role_label: String,
    pub mode: OrchestrationMode,
    pub style_state: OutputStyleEpochState,
    pub ctx_tokens: usize,
    pub ctx_max_tokens: usize,
    pub warm_kv_hit_pct: f64,
    pub kv_efficiency_pct: f64,
    pub gcd_page_size: Option<u64>,
    pub cumulative_cost_usd: f64,
    pub gateway_allowance_usd: Option<f64>,
    pub thinking_mode: ThinkingMode,
    pub thinking_state: ThinkingViewState,
    pub epoch_id: u64,
    pub log_lines: Vec<String>,
    pub input_buf: String,
}

impl HudTelemetry {
    pub fn from_config(cfg: &Config) -> Self {
        let (provider, model) = cfg.roles.coordinator.as_ref().map_or_else(
            || ("unconfigured".to_owned(), "run `evitern init`".to_owned()),
            |r| (r.provider.clone(), r.model.clone()),
        );
        let role_label = match cfg.orchestration.mode {
            OrchestrationMode::Solo => "solo".to_owned(),
            OrchestrationMode::Asymmetric => {
                let w = cfg
                    .roles
                    .worker
                    .as_ref()
                    .map_or("unset", |r| r.model.as_str());
                format!("coord/{w}")
            }
        };
        let ctx_max = cfg
            .roles
            .coordinator
            .as_ref()
            .and_then(|r| r.context_window)
            .unwrap_or(200_000);
        Self {
            provider,
            model,
            role_label,
            mode: cfg.orchestration.mode,
            style_state: OutputStyleEpochState::new(1, cfg.output_style),
            ctx_tokens: 0,
            ctx_max_tokens: ctx_max,
            warm_kv_hit_pct: 0.0,
            kv_efficiency_pct: 0.0,
            gcd_page_size: None,
            cumulative_cost_usd: 0.0,
            gateway_allowance_usd: None,
            thinking_mode: ThinkingMode::Summary,
            thinking_state: ThinkingViewState::WaitingForThinking,
            epoch_id: 1,
            log_lines: vec![
                "aevitern HUD ready. Commands: /roles, /ste, /dream, /memory, /compact, /think, /quit"
                    .to_owned(),
            ],
            input_buf: String::new(),
        }
    }

    pub fn handle_slash_command(
        &mut self,
        cmd: &str,
        cfg: &Config,
        ledger: &mut DurableStepLedger,
        mem_state: &mut MemoryEpochState,
    ) -> bool {
        let trimmed = cmd.trim();
        if trimmed == "/quit" || trimmed == "/exit" {
            return true;
        }
        if trimmed == "/ste" || trimmed.starts_with("/ste ") {
            let arg = trimmed.strip_prefix("/ste").unwrap_or("").trim();
            match arg {
                "" => {
                    let (next, notice) = self.style_state.toggle_mid_window();
                    self.log_lines.push(format!(
                        "[/ste] output_style={} (trailing notice queued; [system] prefix frozen)",
                        next.as_str()
                    ));
                    self.log_lines.push(notice);
                }
                "on" | "ste80" => {
                    if let Some(notice) = self.style_state.set_mid_window(OutputStyle::Ste80) {
                        self.log_lines.push(
                            "[/ste] output_style=ste80 (trailing notice queued; [system] prefix frozen)"
                                .to_owned(),
                        );
                        self.log_lines.push(notice);
                    } else {
                        self.log_lines
                            .push("[/ste] already active (ste80)".to_owned());
                    }
                }
                "off" | "default" => {
                    if let Some(notice) = self.style_state.set_mid_window(OutputStyle::Default) {
                        self.log_lines.push(
                            "[/ste] output_style=default (trailing notice queued; [system] prefix frozen)"
                                .to_owned(),
                        );
                        self.log_lines.push(notice);
                    } else {
                        self.log_lines
                            .push("[/ste] already off (default)".to_owned());
                    }
                }
                _ => {
                    self.log_lines
                        .push("[/ste] usage: /ste [on|off]".to_owned());
                }
            }
        } else if trimmed == "/roles" {
            self.log_lines.push(format!(
                "[roles] mode={:?} coord={} worker={}",
                cfg.orchestration.mode,
                cfg.roles
                    .coordinator
                    .as_ref()
                    .map_or("none", |r| r.model.as_str()),
                cfg.roles
                    .worker
                    .as_ref()
                    .map_or("none", |r| r.model.as_str())
            ));
            for w in cfg.anti_inversion_warnings() {
                self.log_lines.push(w);
            }
        } else if trimmed == "/dream" {
            let now = chrono::Utc::now().timestamp();
            match mem_state.clone().start_dream(now, 300) {
                Ok(dreaming) => match ledger.materialize_memory_snapshot() {
                    Ok((h, view)) => match dreaming.stage_next_snapshot(h, view) {
                        Ok(staged) => {
                            *mem_state = staged;
                            self.log_lines.push(
                                "[/dream] staged consolidated memory snapshot for next epoch boundary (0 mid-window KV misses)".to_owned(),
                            );
                        }
                        Err(e) => self.log_lines.push(format!("[/dream] stage error: {e}")),
                    },
                    Err(e) => self.log_lines.push(format!("[/dream] snapshot error: {e}")),
                },
                Err(e) => self.log_lines.push(format!("[/dream] {e}")),
            }
        } else if let Some(rest) = trimmed.strip_prefix("/memory ") {
            match ledger.record_memory("user", MemoryAction::Promote, rest.trim(), None, "tui:/memory", self.epoch_id) {
                Ok(entry) => self.log_lines.push(format!(
                    "[/memory] promoted #{} (trailing notice emitted; prefix stays frozen until epoch swap)",
                    entry.id
                )),
                Err(e) => self.log_lines.push(format!("[/memory] error: {e}")),
            }
        } else if trimmed == "/memory" {
            match ledger.materialize_memory_snapshot() {
                Ok((hash, _)) => self.log_lines.push(format!(
                    "[/memory] epoch={} active_snapshot_blake3={}...",
                    mem_state.active_epoch(),
                    &hash[..12.min(hash.len())]
                )),
                Err(e) => self.log_lines.push(format!("[/memory] error: {e}")),
            }
        } else if trimmed == "/compact" {
            self.epoch_id = self.epoch_id.saturating_add(1);
            if matches!(mem_state, MemoryEpochState::StagedSwap { .. })
                && let Ok(swapped) = mem_state.clone().apply_boundary_swap()
            {
                *mem_state = swapped;
            }
            let _ = self.style_state.advance_epoch(self.epoch_id);
            self.log_lines.push(format!(
                "[/compact] epoch boundary advanced to {} (GCD-aligned summary, style={}, memory swap ready)",
                self.epoch_id,
                self.style_state.frozen_style().as_str()
            ));
        } else if trimmed == "/think" {
            self.thinking_mode = match self.thinking_mode {
                ThinkingMode::Collapsed => ThinkingMode::Summary,
                ThinkingMode::Summary => ThinkingMode::Expanded,
                ThinkingMode::Expanded => ThinkingMode::Collapsed,
            };
            self.log_lines
                .push(format!("[/think] mode -> {:?}", self.thinking_mode));
        } else if !trimmed.is_empty() {
            self.log_lines.push(format!("> {trimmed}"));
        }
        false
    }
}

pub fn render_hud(frame: &mut Frame<'_>, hud: &HudTelemetry) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Length(6),
            Constraint::Min(5),
            Constraint::Length(3),
        ])
        .split(frame.area());

    // 1. Header telemetry bar: model + provider + role/mode + KV metrics + cost/allowance + optional [STE]
    let gcd_str = hud
        .gcd_page_size
        .map_or_else(|| "detecting".to_owned(), |p| format!("{p}t"));
    let allow_str = hud
        .gateway_allowance_usd
        .map_or_else(String::new, |a| format!(" / ${a:.2} rem"));
    let mut header_spans = vec![
        Span::styled(
            " aevitern ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            " {}@{} [{}] | KV warm {:.1}% (eff {:.1}%, gcd {}) | ${:.4}{} | ep {} ",
            hud.model,
            hud.provider,
            hud.role_label,
            hud.warm_kv_hit_pct,
            hud.kv_efficiency_pct,
            gcd_str,
            hud.cumulative_cost_usd,
            allow_str,
            hud.epoch_id
        )),
    ];
    if hud.style_state.active_style().is_ste80() {
        header_spans.push(Span::styled(
            "[STE]",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let header_line = Line::from(header_spans);
    let header = Paragraph::new(header_line).block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!("HUD [{:?}]", hud.mode)),
    );
    frame.render_widget(header, chunks[0]);

    // 2. Context window gauge
    let ratio = if hud.ctx_max_tokens == 0 {
        0.0
    } else {
        (hud.ctx_tokens as f64 / hud.ctx_max_tokens as f64).clamp(0.0, 1.0)
    };
    let gauge = Gauge::default()
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("Context Window"),
        )
        .gauge_style(Style::default().fg(Color::Green))
        .ratio(ratio)
        .label(format!(
            "{} / {} tok ({:.1}%)",
            hud.ctx_tokens,
            hud.ctx_max_tokens,
            ratio * 100.0
        ));
    frame.render_widget(gauge, chunks[1]);

    // 3. Thinking Steps panel (pi-thinking-steps display plane)
    let thinking_lines: Vec<ListItem<'_>> = match &hud.thinking_state {
        ThinkingViewState::WaitingForThinking => {
            vec![ListItem::new("Waiting for thinking content")]
        }
        ThinkingViewState::NoThinkingSupplied => {
            vec![ListItem::new("No thinking content supplied")]
        }
        ThinkingViewState::Steps(steps) => match hud.thinking_mode {
            ThinkingMode::Collapsed => vec![ListItem::new(format!(
                "{} thinking steps (press /think to expand)",
                steps.len()
            ))],
            ThinkingMode::Summary | ThinkingMode::Expanded => steps
                .iter()
                .rev()
                .take(4)
                .rev()
                .map(|s| ListItem::new(format!("{} {}", s.role.icon(), s.summary)))
                .collect(),
        },
    };
    let thinking_widget = List::new(thinking_lines).block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!("Thinking Steps ({:?})", hud.thinking_mode)),
    );
    frame.render_widget(thinking_widget, chunks[2]);

    // 4. Activity / command log
    let log_text = hud
        .log_lines
        .iter()
        .rev()
        .take(20)
        .rev()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    let log_panel = Paragraph::new(log_text)
        .wrap(Wrap { trim: false })
        .block(Block::default().borders(Borders::ALL).title("Session"));
    frame.render_widget(log_panel, chunks[3]);

    // 5. Command bar
    let input =
        Paragraph::new(hud.input_buf.as_str()).block(Block::default().borders(Borders::ALL).title(
            "Command (/roles, /ste [on|off], /dream, /memory <note>, /compact, /think, /quit)",
        ));
    frame.render_widget(input, chunks[4]);
}

pub fn run_tui_loop(cfg: &Config, ledger: &mut DurableStepLedger) -> Result<()> {
    let (h, view) = ledger.materialize_memory_snapshot()?;
    let mut mem_state = MemoryEpochState::Frozen {
        epoch_id: 1,
        snapshot_hash: h,
        rendered_view: view,
    };
    let mut hud = HudTelemetry::from_config(cfg);

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let res = run_event_loop(&mut terminal, &mut hud, cfg, ledger, &mut mem_state);

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    res
}

fn run_event_loop<B: Backend>(
    terminal: &mut Terminal<B>,
    hud: &mut HudTelemetry,
    cfg: &Config,
    ledger: &mut DurableStepLedger,
    mem_state: &mut MemoryEpochState,
) -> Result<()> {
    loop {
        terminal
            .draw(|f| render_hud(f, hud))
            .map_err(|e| evitern_core::EviternError::Runtime(format!("tui draw failed: {e}")))?;
        if event::poll(Duration::from_millis(100))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            match key.code {
                KeyCode::Esc => break,
                KeyCode::Enter => {
                    let cmd = std::mem::take(&mut hud.input_buf);
                    if hud.handle_slash_command(&cmd, cfg, ledger, mem_state) {
                        break;
                    }
                }
                KeyCode::Backspace => {
                    hud.input_buf.pop();
                }
                KeyCode::Char(c) => {
                    hud.input_buf.push(c);
                }
                _ => {}
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use evitern_core::{PrefixBlock, PromptEnvelope, USER_STE80_STYLE_NOTICE};
    use ratatui::backend::TestBackend;

    fn buffer_text(term: &Terminal<TestBackend>) -> String {
        let buf = term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                if let Some(cell) = buf.cell((x, y)) {
                    out.push_str(cell.symbol());
                }
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn minimalist_hud_renders_and_handles_slash_commands_cleanly() -> Result<()> {
        let cfg = Config::default();
        let mut ledger = DurableStepLedger::open_in_memory()?;
        let (h, v) = ledger.materialize_memory_snapshot()?;
        let mut mem = MemoryEpochState::Frozen {
            epoch_id: 1,
            snapshot_hash: h,
            rendered_view: v,
        };
        let mut hud = HudTelemetry::from_config(&cfg);
        hud.warm_kv_hit_pct = 98.9;
        hud.kv_efficiency_pct = 99.3;
        hud.gcd_page_size = Some(128);

        // Default: [STE] badge must NOT appear.
        let backend = TestBackend::new(120, 24);
        let Ok(mut term) = Terminal::new(backend);
        let Ok(_) = term.draw(|f| render_hud(f, &hud));
        assert!(!buffer_text(&term).contains("[STE]"));

        // Freeze initial prefix before toggling /ste mid-window.
        let env0 = PromptEnvelope {
            session_id: "tui-ste".to_owned(),
            epoch_id: 1,
            tools_json: "[]".to_owned(),
            system_prompt: hud.style_state.frozen_system_prompt(),
            frozen_memory_view: String::new(),
            sealed_optchat_blocks: vec![],
            raw_followup: vec![],
        };
        let h0 = env0.prefix_sha256();

        // /ste (no arg) toggles ON -> [STE] badge appears, trailing notice queued, [system] frozen!
        assert!(!hud.handle_slash_command("/ste", &cfg, &mut ledger, &mut mem));
        assert_eq!(hud.style_state.active_style(), OutputStyle::Ste80);
        assert_eq!(hud.style_state.frozen_style(), OutputStyle::Default);
        let notices = hud.style_state.drain_trailing_notices();
        assert_eq!(notices, vec![USER_STE80_STYLE_NOTICE.to_owned()]);
        let env1 = PromptEnvelope {
            system_prompt: hud.style_state.frozen_system_prompt(),
            raw_followup: notices
                .into_iter()
                .map(|content| PrefixBlock {
                    label: "style_notice".to_owned(),
                    content,
                })
                .collect(),
            ..env0
        };
        assert_eq!(env1.prefix_sha256(), h0);

        let Ok(_) = term.draw(|f| render_hud(f, &hud));
        assert!(buffer_text(&term).contains("[STE]"));

        // /ste off disables -> [STE] badge disappears.
        assert!(!hud.handle_slash_command("/ste off", &cfg, &mut ledger, &mut mem));
        assert_eq!(hud.style_state.active_style(), OutputStyle::Default);
        let Ok(_) = term.draw(|f| render_hud(f, &hud));
        assert!(!buffer_text(&term).contains("[STE]"));

        // /ste on then /compact folds into epoch 2 [system].
        assert!(!hud.handle_slash_command("/ste on", &cfg, &mut ledger, &mut mem));
        assert!(!hud.handle_slash_command(
            "/memory Always verify WAL",
            &cfg,
            &mut ledger,
            &mut mem
        ));
        assert!(!hud.handle_slash_command("/dream", &cfg, &mut ledger, &mut mem));
        assert!(!hud.handle_slash_command("/compact", &cfg, &mut ledger, &mut mem));
        assert_eq!(hud.epoch_id, 2);
        assert_eq!(hud.style_state.frozen_style(), OutputStyle::Ste80);
        assert!(
            hud.style_state
                .frozen_system_prompt()
                .contains(USER_STE80_STYLE_NOTICE)
        );
        Ok(())
    }
}
