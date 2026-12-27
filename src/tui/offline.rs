//! The OFFLINE screen (REQ-TUI-001/AC2, REQ-DMN-007/AC2): no daemon answered. Lists what was
//! tried and says how to start one; the TUI never starts it itself.
use crate::client::DAEMON_AT;
use ratatui::{
    Frame,
    layout::Alignment,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
};

pub fn draw(f: &mut Frame, tried: &[String]) {
    let bold = |c| Style::default().fg(c).add_modifier(Modifier::BOLD);
    let mut lines = vec![
        Line::from(""),
        Line::from(Span::styled("OFFLINE", bold(Color::Red))),
        Line::from(""),
        Line::from("No LazyLlama daemon answered. Endpoints tried:"),
    ];
    lines.extend(tried.iter().map(|t| Line::from(format!("  {t}"))));
    // a daemon that took the connection runs: a second one would be refused
    let advice = if tried.iter().any(|t| t.contains(DAEMON_AT)) {
        "It runs: see `journalctl --user -u lazyllama`."
    } else {
        "Start it with `lazyllama daemon`, or `systemctl --user start lazyllama`."
    };
    lines.extend([
        Line::from(""),
        Line::from(advice),
        Line::from("Retrying every second. Press q to quit."),
    ]);
    let p = Paragraph::new(lines)
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: false })
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" LAZYLLAMA ")
                .style(Style::default().fg(Color::Red)),
        );
    f.render_widget(p, f.area());
}
