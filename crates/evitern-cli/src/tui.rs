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
    OutputStyleEpochState, Result, ThinkingMode, ThinkingViewState, now_unix_secs,
};

#[derive(Debug, Clone)]
pub(crate) struct HudTelemetry {
    pub(crate) provider: String,
    pub(crate) model: String,
    pub(crate) role_label: String,
    pub(crate) mode: OrchestrationMode,
    pub(crate) style_state: OutputStyleEpochState,
    pub(crate) ctx_tokens: usize,
    pub(crate) ctx_max_tokens: usize,
    pub(crate) warm_kv_hit_pct: f64,
    pub(crate) kv_efficiency_pct: f64,
    pub(crate) gcd_page_size: Option<u64>,
    pub(crate) cumulative_cost_usd: f64,
    pub(crate) gateway_allowance_usd: Option<f64>,
    pub(crate) thinking_mode: ThinkingMode,
    pub(crate) thinking_state: ThinkingViewState,
    pub(crate) epoch_id: u64,
    pub(crate) log_lines: Vec<String>,
    pub(crate) input_buf: String,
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
        Self {
            provider, model, role_label, mode: cfg.orchestration.mode,
            style_state: OutputStyleEpochState::new(1, cfg.output_style),
            ctx_tokens: 0, ctx_max_tokens: cfg.roles.coordinator.as_ref().and_then(|r| r.context_window).unwrap_or(200_000),
            warm_kv_hit_pct: 0.0, kv_efficiency_pct: 0.0, gcd_page_size: None, cumulative_cost_usd: 0.0,
            gateway_allowance_usd: None, thinking_mode: ThinkingMode::Summary,
            thinking_state: ThinkingViewState::WaitingForThinking, epoch_id: 1,
            log_lines: vec!["aevitern HUD ready. Commands: /roles, /ste, /dream, /memory, /compact, /think, /quit".into()],
            input_buf: String::new(),
        }
    }

    pub(crate) fn handle_slash_command(
        &mut self,
        cmd: &str,
        cfg: &Config,
        ledger: &mut DurableStepLedger,
        mem: &mut MemoryEpochState,
    ) -> bool {
        let t = cmd.trim();
        if t == "/quit" || t == "/exit" {
            return true;
        }
        if t == "/ste" || t.starts_with("/ste ") {
            match t.strip_prefix("/ste").unwrap_or("").trim() {
                "" => {
                    let (n, msg) = self.style_state.toggle_mid_window();
                    self.log_lines
                        .push(format!("[/ste] {} ([system] frozen)", n.as_str()));
                    self.log_lines.push(msg);
                }
                "on" | "ste80" => match self.style_state.set_mid_window(OutputStyle::Ste80) {
                    Some(m) => {
                        self.log_lines.push("[/ste] ste80 ([system] frozen)".into());
                        self.log_lines.push(m);
                    }
                    None => self.log_lines.push("[/ste] already ste80".into()),
                },
                "off" | "default" => match self.style_state.set_mid_window(OutputStyle::Default) {
                    Some(m) => {
                        self.log_lines
                            .push("[/ste] default ([system] frozen)".into());
                        self.log_lines.push(m);
                    }
                    None => self.log_lines.push("[/ste] already default".into()),
                },
                _ => self.log_lines.push("[/ste] usage: /ste [on|off]".into()),
            }
        } else if t == "/roles" {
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
            self.log_lines.extend(cfg.anti_inversion_warnings());
        } else if t == "/dream" {
            match mem.clone().start_dream(now_unix_secs(), 300).and_then(|d| {
                ledger
                    .materialize_memory_snapshot()
                    .and_then(|(h, v)| d.stage_next_snapshot(h, v))
            }) {
                Ok(s) => {
                    *mem = s;
                    self.log_lines.push(
                        "[/dream] staged consolidated snapshot for next epoch boundary".into(),
                    );
                }
                Err(e) => self.log_lines.push(format!("[/dream] {e}")),
            }
        } else if let Some(rest) = t.strip_prefix("/memory ") {
            match ledger.record_memory(
                "user",
                MemoryAction::Promote,
                rest.trim(),
                None,
                "tui:/memory",
                self.epoch_id,
            ) {
                Ok(e) => self
                    .log_lines
                    .push(format!("[/memory] promoted #{} (prefix frozen)", e.id)),
                Err(e) => self.log_lines.push(format!("[/memory] {e}")),
            }
        } else if t == "/memory" {
            match ledger.materialize_memory_snapshot() {
                Ok((h, _)) => self.log_lines.push(format!(
                    "[/memory] epoch={} hash={}...",
                    mem.active_epoch(),
                    &h[..12.min(h.len())]
                )),
                Err(e) => self.log_lines.push(format!("[/memory] {e}")),
            }
        } else if t == "/compact" {
            let next = self.epoch_id.saturating_add(1);
            match (
                mem.clone().advance_epoch_lockstep(next),
                self.style_state.advance_epoch(next),
            ) {
                (Ok(nm), Ok(())) => {
                    *mem = nm;
                    self.epoch_id = next;
                    self.log_lines.push(format!(
                        "[/compact] epoch={} style={} (lockstep)",
                        next,
                        self.style_state.frozen_style().as_str()
                    ));
                }
                (Err(e), _) | (_, Err(e)) => self.log_lines.push(format!("[/compact] {e}")),
            }
        } else if t == "/think" {
            self.thinking_mode = match self.thinking_mode {
                ThinkingMode::Collapsed => ThinkingMode::Summary,
                ThinkingMode::Summary => ThinkingMode::Expanded,
                ThinkingMode::Expanded => ThinkingMode::Collapsed,
            };
            self.log_lines
                .push(format!("[/think] {:?}", self.thinking_mode));
        } else if !t.is_empty() {
            self.log_lines.push(format!("> {t}"));
        }
        false
    }
}

pub(crate) fn render_hud(frame: &mut Frame<'_>, hud: &HudTelemetry) {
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
    let gcd = hud
        .gcd_page_size
        .map_or_else(|| "detecting".into(), |p| format!("{p}t"));
    let rem = hud
        .gateway_allowance_usd
        .map_or_else(String::new, |a| format!(" / ${a:.2} rem"));
    let mut spans = vec![
        Span::styled(
            " aevitern ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            " {}@{} [{}] | KV {:.1}% (eff {:.1}%, gcd {gcd}) | ${:.4}{rem} | ep {} ",
            hud.model,
            hud.provider,
            hud.role_label,
            hud.warm_kv_hit_pct,
            hud.kv_efficiency_pct,
            hud.cumulative_cost_usd,
            hud.epoch_id
        )),
    ];
    if hud.style_state.active_style().is_ste80() {
        spans.push(Span::styled(
            "[STE]",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!("HUD [{:?}]", hud.mode)),
        ),
        chunks[0],
    );
    let ratio = if hud.ctx_max_tokens == 0 {
        0.0
    } else {
        (hud.ctx_tokens as f64 / hud.ctx_max_tokens as f64).clamp(0.0, 1.0)
    };
    frame.render_widget(
        Gauge::default()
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
            )),
        chunks[1],
    );
    let tlines: Vec<ListItem<'_>> = match &hud.thinking_state {
        ThinkingViewState::WaitingForThinking => {
            vec![ListItem::new("Waiting for thinking content")]
        }
        ThinkingViewState::NoThinkingSupplied => {
            vec![ListItem::new("No thinking content supplied")]
        }
        ThinkingViewState::Steps(st) => match hud.thinking_mode {
            ThinkingMode::Collapsed => vec![ListItem::new(format!(
                "{} steps (/think to expand)",
                st.len()
            ))],
            ThinkingMode::Summary | ThinkingMode::Expanded => st
                .iter()
                .rev()
                .take(4)
                .rev()
                .map(|s| ListItem::new(format!("{} {}", s.role.icon(), s.summary)))
                .collect(),
        },
    };
    frame.render_widget(
        List::new(tlines).block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!("Thinking ({:?})", hud.thinking_mode)),
        ),
        chunks[2],
    );
    let log = hud
        .log_lines
        .iter()
        .rev()
        .take(20)
        .rev()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    frame.render_widget(
        Paragraph::new(log)
            .wrap(Wrap { trim: false })
            .block(Block::default().borders(Borders::ALL).title("Session")),
        chunks[3],
    );
    frame.render_widget(
        Paragraph::new(hud.input_buf.as_str()).block(
            Block::default()
                .borders(Borders::ALL)
                .title("Command (/roles, /ste [on|off], /dream, /memory, /compact, /think, /quit)"),
        ),
        chunks[4],
    );
}

pub(crate) fn run_tui_loop(cfg: &Config, ledger: &mut DurableStepLedger) -> Result<()> {
    let (h, view) = ledger.materialize_memory_snapshot()?;
    let (mut mem, mut hud) = (
        MemoryEpochState::frozen(1, h, view),
        HudTelemetry::from_config(cfg),
    );
    enable_raw_mode()?;
    let mut out = io::stdout();
    execute!(out, EnterAlternateScreen)?;
    let mut term = Terminal::new(CrosstermBackend::new(out))?;
    let res = event_loop(&mut term, &mut hud, cfg, ledger, &mut mem);
    disable_raw_mode()?;
    execute!(term.backend_mut(), LeaveAlternateScreen)?;
    term.show_cursor()?;
    res
}

fn event_loop<B: Backend>(
    term: &mut Terminal<B>,
    hud: &mut HudTelemetry,
    cfg: &Config,
    ledger: &mut DurableStepLedger,
    mem: &mut MemoryEpochState,
) -> Result<()> {
    loop {
        term.draw(|f| render_hud(f, hud))
            .map_err(|e| evitern_core::EviternError::Runtime(format!("tui draw: {e}")))?;
        if event::poll(Duration::from_millis(100))?
            && let Event::Key(k) = event::read()?
            && k.kind == KeyEventKind::Press
        {
            match k.code {
                KeyCode::Esc => break,
                KeyCode::Enter => {
                    let cmd = std::mem::take(&mut hud.input_buf);
                    if hud.handle_slash_command(&cmd, cfg, ledger, mem) {
                        break;
                    }
                }
                KeyCode::Backspace => {
                    hud.input_buf.pop();
                }
                KeyCode::Char(c) => hud.input_buf.push(c),
                _ => {}
            }
        }
    }
    Ok(())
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
        assert!(
            !hud.handle_slash_command("/ste on", &cfg, &mut ledger, &mut mem)
                && hud.style_state.active_style().is_ste80()
        );
        assert!(
            !hud.handle_slash_command("/compact", &cfg, &mut ledger, &mut mem)
                && hud.epoch_id == 2
                && mem.active_epoch() == 2
        );
        let Ok(mut term) = Terminal::new(TestBackend::new(100, 30));
        let Ok(_) = term.draw(|f| render_hud(f, &hud));
        assert!(hud.handle_slash_command("/quit", &cfg, &mut ledger, &mut mem));
        Ok(())
    }
}
