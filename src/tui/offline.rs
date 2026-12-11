//! The OFFLINE screen (REQ-TUI-001/AC2, REQ-DMN-007/AC2): no daemon answered. Lists what was
//! tried and says how to start one; the TUI never starts it itself.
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
        Line::from("No Saltnitor daemon answered. Endpoints tried:"),
    ];
    lines.extend(tried.iter().map(|t| Line::from(format!("  {t}"))));
    lines.extend([
        Line::from(""),
        Line::from("Start it with `saltnitor daemon`, or `systemctl --user start saltnitor`."),
        Line::from("Retrying every second. Press q to quit."),
    ]);
    let p = Paragraph::new(lines)
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: false })
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" SALTNITOR ")
                .style(Style::default().fg(Color::Red)),
        );
    f.render_widget(p, f.area());
}
