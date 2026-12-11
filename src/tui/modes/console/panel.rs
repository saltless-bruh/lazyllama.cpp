//! Interrogator deck (bottom deck, `bottom_tab_mode == 0`).
use crate::tui::state::App;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    // --- API Interrogator ---
    let console_border_color = if app.console_focused {
        Color::Cyan
    } else {
        Color::DarkGray
    };
    let title_target = Line::from(vec![
        Span::raw("[Target: "),
        Span::styled(
            &app.active_model,
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("] "),
    ])
    .alignment(ratatui::layout::Alignment::Right);

    let title_mode = if app.console_focused {
        Line::from(vec![
            Span::styled(
                " [INSERT MODE] ",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "[Press 'Esc' to exit] ",
                Style::default().fg(Color::DarkGray),
            ),
        ])
        .alignment(ratatui::layout::Alignment::Right)
    } else {
        Line::from(vec![
            Span::styled(" [Tab] Hot-Swap ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                "| [Press 'i' to focus] ",
                Style::default().fg(Color::DarkGray),
            ),
        ])
        .alignment(ratatui::layout::Alignment::Right)
    };

    let chars: Vec<char> = app.console_input.chars().collect();
    let before: String = chars.iter().take(app.console_cursor).collect();
    let cursor_char: String = chars.iter().skip(app.console_cursor).take(1).collect();
    let after: String = chars.iter().skip(app.console_cursor + 1).collect();

    let mut input_line = vec![
        Span::styled(
            "> ",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(before),
    ];
    if app.console_focused {
        if cursor_char.is_empty() {
            input_line.push(Span::styled(
                " ",
                Style::default().add_modifier(Modifier::REVERSED),
            ));
        } else {
            input_line.push(Span::styled(
                cursor_char,
                Style::default().add_modifier(Modifier::REVERSED),
            ));
        }
        input_line.push(Span::raw(after));
    } else {
        input_line.push(Span::raw(cursor_char));
        input_line.push(Span::raw(after));
    }

    let (ttft, pp, tg) = crate::model::interrogate::render(&app.last_metrics); // invariants: allow tui-boundary — pure text formatter, no I/O
    let console_text = vec![
        Line::from(input_line),
        Line::from(vec![
            Span::styled(
                format!("{ttft} | "),
                Style::default()
                    .fg(Color::Magenta)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{pp} | {tg} "),
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(&app.last_api_result, Style::default().fg(Color::Gray)),
        ]),
    ];

    let console_block = Paragraph::new(console_text)
        .block(
            Block::default()
                .title(" API Interrogator ")
                .title(title_target)
                .title_bottom(title_mode)
                .borders(Borders::ALL)
                .style(Style::default().fg(console_border_color)),
        )
        .wrap(ratatui::widgets::Wrap { trim: true });
    f.render_widget(console_block, area);
}
