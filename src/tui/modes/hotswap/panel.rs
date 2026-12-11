//! Hot-swap deck (bottom deck, `bottom_tab_mode != 0`).
use crate::tui::modes::tuner::panel::estimate_vram;
use crate::tui::state::App;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem},
};

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    // --- Auto-Tuning Hot-Swap ---
    let mut items = Vec::new();
    let selected_idx = app.hot_swap_state.selected();

    for (i, model) in app.available_models.iter().enumerate() {
        let mut line_spans = vec![Span::raw(format!("  {:<50} ", model))];

        // Inject VRAM Oracle directly inline for the highlighted model!
        if Some(i) == selected_idx
            && app.console_focused
            && let Some(est) = estimate_vram(model, app.current_ctx)
        {
            if app.vram_total > 0.0 && est > app.vram_total {
                line_spans.push(Span::styled(
                    format!(
                        "[Oracle: {:.1} GB / {:.1} GB - HYBRID]",
                        est, app.vram_total
                    ),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                ));
            } else {
                line_spans.push(Span::styled(
                    format!("[Oracle: {:.1} GB / {:.1} GB - SAFE]", est, app.vram_total),
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                ));
            }
        }
        items.push(ListItem::new(Line::from(line_spans)));
    }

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
                " [Enter] Swap ",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "| [Esc] Cancel Focus ",
                Style::default().fg(Color::DarkGray),
            ),
        ])
        .alignment(ratatui::layout::Alignment::Right)
    } else {
        Line::from(vec![
            Span::styled(" [Tab] Interrogator ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                "| [Press 'i' to focus] ",
                Style::default().fg(Color::DarkGray),
            ),
        ])
        .alignment(ratatui::layout::Alignment::Right)
    };

    let border_color = if app.console_focused {
        Color::Cyan
    } else {
        Color::DarkGray
    };
    let list = List::new(items)
        .block(
            Block::default()
                .title(" Auto-Tuning Hot-Swap ")
                .title(title_target)
                .title_bottom(title_mode)
                .borders(Borders::ALL)
                .style(Style::default().fg(border_color)),
        )
        .highlight_style(
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::REVERSED),
        )
        .highlight_symbol("> ");
    f.render_stateful_widget(list, area, &mut app.hot_swap_state);
}
