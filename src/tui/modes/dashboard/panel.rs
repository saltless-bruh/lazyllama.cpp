//! Default telemetry deck and the log pane.
use crate::tui::state::App;
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Gauge, List, ListItem, Sparkline},
};

pub fn render_telemetry(f: &mut Frame, area: Rect, app: &mut App) {
    // --- Standard Default Telemetry ---
    let top_chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);
    let gauge_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Length(3)])
        .split(top_chunks[0]);

    let vram_ratio = if app.vram_total > 0.0 && app.gpu_measured {
        (app.vram_used / app.vram_total).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let vram_color = if vram_ratio >= 0.95 {
        Color::Red
    } else if vram_ratio >= 0.80 {
        Color::Yellow
    } else {
        Color::Green
    };
    let vram_title_left = if app.has_nvidia {
        format!(" {} VRAM Saturation ", app.gpu_name)
    } else {
        " [!] NO GPU DETECTED ".to_string()
    };
    let vram_title_right = Line::from(if app.has_nvidia && app.gpu_measured {
        format!(" {:.2} / {:.1} GB ", app.vram_used, app.vram_total)
    } else {
        " n/a ".to_string()
    })
    .alignment(ratatui::layout::Alignment::Right);
    let vram_gauge = Gauge::default()
        .block(
            Block::default()
                .title(vram_title_left)
                .title(vram_title_right)
                .borders(Borders::ALL),
        )
        .gauge_style(Style::default().fg(vram_color).add_modifier(Modifier::BOLD))
        .ratio(vram_ratio)
        .label("");
    f.render_widget(vram_gauge, gauge_chunks[0]);

    let ram_ratio = if app.ram_total > 0.0 {
        (app.ram_used / app.ram_total).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let ram_title_right = Line::from(format!(" {:.2} / {:.1} GB ", app.ram_used, app.ram_total))
        .alignment(ratatui::layout::Alignment::Right);
    let ram_gauge = Gauge::default()
        .block(
            Block::default()
                .title(" DDR5 System RAM Spillover ")
                .title(ram_title_right)
                .borders(Borders::ALL),
        )
        .gauge_style(Style::default().fg(Color::Cyan))
        .ratio(ram_ratio)
        .label("");
    f.render_widget(ram_gauge, gauge_chunks[1]);

    let current_cpu_load = app.cpu_history.last().copied().unwrap_or(0);
    let cpu_title = format!(" {} (Current Load: {}%) ", app.cpu_name, current_cpu_load);
    let cpu_sparkline = Sparkline::default()
        .block(Block::default().title(cpu_title).borders(Borders::ALL))
        .data(&app.cpu_history)
        .style(Style::default().fg(Color::Magenta))
        .max(100);
    f.render_widget(cpu_sparkline, top_chunks[1]);
}

pub fn render_logs(f: &mut Frame, area: Rect, app: &mut App) {
    // 3. Intelligent Log Analyzer
    let filtered_logs: Vec<&String> = app
        .logs
        .iter()
        .filter(|log| {
            if app.search_query.is_empty() {
                true
            } else {
                log.to_lowercase()
                    .contains(&app.search_query.to_lowercase())
            }
        })
        .collect();

    let log_items: Vec<ListItem> = filtered_logs
        .into_iter()
        .map(|log| {
            let style = if log.contains("OOM") || log.contains("Failed") || log.contains("error") {
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
            } else if log.contains("Loading Model") || log.contains("Hot-swap") {
                Style::default().fg(Color::Yellow)
            } else if log.contains("llama_") {
                Style::default().fg(Color::Blue)
            } else {
                Style::default().fg(Color::Gray)
            };
            ListItem::new(Line::from(Span::styled(log.clone(), style)))
        })
        .collect();

    let port_style = if app.port_status.contains("ZOMBIE") {
        Style::default()
            .fg(Color::Red)
            .add_modifier(Modifier::BOLD)
            .add_modifier(Modifier::RAPID_BLINK)
    } else if app.port_status.contains("SECURE") {
        Style::default().fg(Color::Green)
    } else {
        Style::default().fg(Color::DarkGray)
    };

    let logs_title = if app.is_searching {
        Line::from(vec![
            Span::styled(
                " Log Search: ",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{}█", app.search_query),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::RAPID_BLINK),
            ),
        ])
    } else if !app.search_query.is_empty() {
        Line::from(Span::styled(
            format!(
                " Logs (Filtered: {}) - Press '/' to edit ",
                app.search_query
            ),
            Style::default().fg(Color::Yellow),
        ))
    } else {
        Line::from(Span::styled(
            " Intelligent Log Analyzer ",
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ))
    };
    let port_title = Line::from(vec![
        Span::raw(" [Port: "),
        Span::styled(&app.port_status, port_style),
        Span::raw("] "),
    ])
    .alignment(ratatui::layout::Alignment::Right);
    let error_title = app.last_error.as_ref().map(|e| {
        Line::from(Span::styled(
            format!(" ⚠ {e} "),
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ))
        .alignment(ratatui::layout::Alignment::Center)
    });
    let mut logs_block = Block::default()
        .title(logs_title)
        .title(port_title)
        .borders(Borders::ALL);
    if let Some(t) = error_title {
        logs_block = logs_block.title(t);
    }
    let logs_list = List::new(log_items)
        .block(logs_block.borders(Borders::ALL))
        .highlight_style(
            Style::default()
                .add_modifier(Modifier::REVERSED)
                .fg(Color::Cyan),
        )
        .highlight_symbol(">> ");
    f.render_stateful_widget(logs_list, area, &mut app.log_state);
}
