//! Help overlay.
use crate::tui::state::App;
use crate::tui::widgets::popup::centered_rect_absolute;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};

/// The manual's text, one line per row of the popup.
pub fn help_lines() -> Vec<Line<'static>> {
    vec![
        Line::from(""),
        Line::from(Span::styled(
            " --- Navigation & Display ---",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from("  [q] Quit        | [PgUp/PgDn] Scroll Logs"),
        Line::from("  [/] Search Logs | [Enter] Apply Search/Filter"),
        Line::from("  [g] GPU Metrics | [c] CPU & RAM Metrics"),
        Line::from("  [F1-F4] Overview/Runtime/Models/Tuner [F6] Procs [F7] Logs"),
        Line::from(Span::styled(
            " --- Orchestration & Tuning ---",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from("  [Tab] Toggle Bottom Deck (Interrogator vs Hot-Swap)"), // <-- UPDATED
        Line::from("  [t]/[F4] Tuner (Enter applies, asks y/N)"),
        Line::from("    [Del] default [b] baseline [p] profile [r] refresh"),
        Line::from("    [PgUp/PgDn] messages"),
        Line::from("  [i] Focus Active Deck (Press Esc to cancel)"), // <-- UPDATED
        Line::from("  [Up/Dn] Cycle Logs / Payloads / Sniper Targets"), // <-- UPDATED
        Line::from("  [x] Terminate target (SIGTERM) | [X] Kill (asks y/N)"),
        Line::from(""),
        Line::from(Span::styled(
            " --- Daemon Control (Requires Sudo) ---",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from("  [Shift+S] Start Daemon   | [Shift+X] Stop Daemon"),
        Line::from("  [Shift+R] Restart Daemon"),
        Line::from(""),
        Line::from(Span::styled(
            " --- Tactical Response ---",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        )),
        Line::from("  [Ctrl+D] Crash Dump (Snapshot telemetry to file)"),
        Line::from("  [Ctrl+K] Kill-Switch (Force-kill llama-server)"),
    ]
}

pub fn render(f: &mut Frame, screen: Rect, _app: &mut App) {
    let area = centered_rect_absolute(65, 24, screen);
    f.render_widget(Clear, area);

    let popup_block = Paragraph::new(help_lines())
        .block(
            Block::default()
                .title(" LazyLlama Command Manual ")
                .title_bottom(
                    Line::from(Span::styled(
                        " Press [h] or [Esc] to close ",
                        Style::default().fg(Color::DarkGray),
                    ))
                    .alignment(ratatui::layout::Alignment::Right),
                )
                .borders(Borders::ALL)
                .style(Style::default().fg(Color::Yellow)),
        )
        .alignment(ratatui::layout::Alignment::Left);
    f.render_widget(popup_block, area);
}
