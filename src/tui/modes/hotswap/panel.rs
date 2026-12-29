//! Hot-swap deck (bottom deck, `bottom_tab_mode != 0`).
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

/// The deck's VRAM estimate from the model's name (heuristic).
fn estimate_vram(model: &str, ctx: i32) -> Option<f64> {
    let model_upper = model.to_uppercase();
    let mut params = 0.0;
    let mut param_found = false;

    // Parse parameter count (e.g., "30B", "8B", "70B")
    for word in model_upper
        .replace("-", " ")
        .replace("_", " ")
        .split_whitespace()
    {
        if word.ends_with("B")
            && let Ok(p) = word.trim_end_matches('B').parse::<f64>()
        {
            params = p;
            param_found = true;
            break;
        }
    }

    if !param_found {
        return None;
    }

    // Parse quantization bits
    let mut bits = 16.0; // Default to fp16
    if model_upper.contains("Q2") {
        bits = 2.5;
    } else if model_upper.contains("Q3") {
        bits = 3.5;
    } else if model_upper.contains("Q4") {
        bits = 4.5;
    } else if model_upper.contains("Q5") {
        bits = 5.5;
    } else if model_upper.contains("Q6") {
        bits = 6.5;
    } else if model_upper.contains("Q8") {
        bits = 8.5;
    }

    let file_vram = params * (bits / 8.0);
    let ctx_vram = (ctx as f64 / 1024.0) * 0.125; // Base context overhead
    Some(file_vram + ctx_vram)
}
