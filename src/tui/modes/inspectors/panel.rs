//! GPU and CPU inspector panes (top deck while an inspector is open).
use crate::process::ProcessInfo;
use crate::tui::state::App;
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{BarChart, Block, Borders, Gauge, List, ListItem, ListState, Paragraph},
};
use std::collections::HashMap;

pub fn render_gpu(f: &mut Frame, area: Rect, app: &mut App) {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);
    let left_block = Block::default()
        .title(format!(" {} Architecture ", app.gpu_name))
        .borders(Borders::ALL)
        .style(Style::default().fg(Color::Green));
    let right_block = Block::default()
        .title(" Active VRAM Processes ")
        .title_bottom(process_bottom_line(
            app,
            &app.gpu_processes,
            &app.gpu_proc_state,
        ))
        .borders(Borders::ALL)
        .style(Style::default().fg(Color::Cyan));

    let left_inner = left_block.inner(chunks[0]);
    let right_inner = right_block.inner(chunks[1]);
    f.render_widget(left_block, chunks[0]);
    f.render_widget(right_block, chunks[1]);

    render_gpu_stats(f, left_inner, app);
    render_gpu_processes(f, right_inner, app);
}

/// Left half of the GPU inspector: stat lines and the two gauges.
fn render_gpu_stats(f: &mut Frame, left_inner: Rect, app: &App) {
    let l_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Length(3)])
        .split(left_inner);
    // Unmeasured GPU values are `n/a`, never 0 (INV-18, REQ-TUI-006/AC1).
    let measured = app.gpu_measured;
    let na = || "n/a".to_string();
    let temp_color = if !measured {
        Color::DarkGray
    } else if app.gpu_temp > 80 {
        Color::Red
    } else if app.gpu_temp > 70 {
        Color::Yellow
    } else {
        Color::Green
    };

    let stats_text = vec![
        Line::from(vec![
            Span::raw(" Core Temp:  "),
            Span::styled(
                if measured {
                    format!("{:<15}°C", app.gpu_temp)
                } else {
                    format!("{:<17}", na())
                },
                Style::default().fg(temp_color).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" Fan Speed:  "),
            Span::styled(
                if measured {
                    format!("{}%", app.gpu_fan)
                } else {
                    na()
                },
                Style::default().fg(Color::White),
            ),
        ]),
        Line::from(vec![
            Span::raw(" Power Draw: "),
            Span::styled(
                format!(
                    "{:<15}",
                    if measured {
                        app.gpu_power.clone()
                    } else {
                        na()
                    }
                ),
                Style::default().fg(Color::Yellow),
            ),
            Span::raw(" Clocks:     "),
            Span::styled(
                if measured {
                    app.gpu_clocks.clone()
                } else {
                    na()
                },
                Style::default().fg(Color::Magenta),
            ),
        ]),
    ];
    f.render_widget(Paragraph::new(stats_text), l_chunks[0]);

    render_gpu_gauges(f, l_chunks[1], app);
}

/// Compute and VRAM gauges.
fn render_gpu_gauges(f: &mut Frame, area: Rect, app: &App) {
    let measured = app.gpu_measured;
    let na = || "n/a".to_string();
    let gauge_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1)])
        .split(area);

    let gpu_u_val = if measured {
        app.gpu_util.trim().parse::<f64>().unwrap_or(0.0) / 100.0
    } else {
        0.0
    };
    // --- Use actual VRAM Capacity math, not Bandwidth utilization ---
    let vram_ratio = if app.vram_total > 0.0 && measured {
        (app.vram_used / app.vram_total).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let vram_percent = (vram_ratio * 100.0) as u32;

    // --- Horizontal Splits for 1-Line Gauges ---
    let g_row = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(19), Constraint::Min(0)])
        .split(gauge_chunks[0]);
    f.render_widget(Paragraph::new("[GPU Core Compute] "), g_row[0]);
    let g_gauge = Gauge::default()
        .gauge_style(Style::default().fg(Color::Cyan))
        .ratio(gpu_u_val.clamp(0.0, 1.0))
        .label(if measured {
            format!("{}%", app.gpu_util.trim())
        } else {
            na()
        });
    f.render_widget(g_gauge, g_row[1]);

    let v_row = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(19), Constraint::Min(0)])
        .split(gauge_chunks[1]);
    f.render_widget(Paragraph::new("[VRAM Allocation ] "), v_row[0]);
    let v_gauge = Gauge::default()
        .gauge_style(Style::default().fg(Color::LightBlue))
        .ratio(vram_ratio)
        .label(if measured {
            format!("{}%", vram_percent)
        } else {
            na()
        });
    f.render_widget(v_gauge, v_row[1]);
}

/// Right half of the GPU inspector: the VRAM process list.
fn render_gpu_processes(f: &mut Frame, right_inner: Rect, app: &mut App) {
    // --- GPU List Rendering ---
    let mut items = Vec::new();
    if app.gpu_processes.is_empty() {
        items.push(ListItem::new(Line::from(Span::styled(
            "  [No external processes dominating VRAM]",
            Style::default().fg(Color::DarkGray),
        ))));
    } else {
        for p in &app.gpu_processes {
            items.push(ListItem::new(Line::from(Span::raw(process_row(
                p, &app.users,
            )))));
        }
    }
    let list = List::new(items).highlight_style(
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::REVERSED)
            .add_modifier(Modifier::BOLD),
    );
    f.render_stateful_widget(list, right_inner, &mut app.gpu_proc_state);
}

pub fn render_cpu(f: &mut Frame, area: Rect, app: &mut App) {
    // --- Balanced 50/50 split: the right panel fits a full process row (REQ-TUI-010) ---
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);
    let left_block = Block::default()
        .title(format!(
            " {} ({}-Thread) & DDR5 ",
            app.cpu_name, app.cpu_core_count
        ))
        .borders(Borders::ALL)
        .style(Style::default().fg(Color::Cyan));
    let right_block = Block::default()
        .title(" Top RAM Culprits ")
        .title_bottom(process_bottom_line(
            app,
            &app.sys_processes,
            &app.sys_proc_state,
        ))
        .borders(Borders::ALL)
        .style(Style::default().fg(Color::Magenta));

    let left_inner = left_block.inner(chunks[0]);
    let right_inner = right_block.inner(chunks[1]);
    f.render_widget(left_block, chunks[0]);
    f.render_widget(right_block, chunks[1]);

    let l_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Min(0)])
        .split(left_inner);
    render_memory_lines(f, l_chunks[0], app);
    render_core_bars(f, l_chunks[1], app);
    render_ram_processes(f, right_inner, app);
}

/// RAM and swap gauges (left half of the CPU inspector).
fn render_memory_lines(f: &mut Frame, area: Rect, app: &App) {
    let swap_color = if app.swap_used > 1.0 {
        Color::Red
    } else {
        Color::Green
    };
    let hours = app.sys_uptime / 3600;
    let mins = (app.sys_uptime % 3600) / 60;

    let stat_lines = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1)])
        .split(area);

    // Line 1: Uptime & RAM Gauge
    let l1_split = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(18),
            Constraint::Length(22),
            Constraint::Min(0),
        ])
        .split(stat_lines[0]);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw(" Uptime: "),
            Span::styled(
                format!("{:02}h {:02}m", hours, mins),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
        ])),
        l1_split[0],
    );
    f.render_widget(
        Paragraph::new(format!(
            " [RAM] {:>6.2}/{:<4.1} GB ",
            app.ram_used, app.ram_total
        )),
        l1_split[1],
    );

    let ram_ratio = if app.ram_total > 0.0 {
        (app.ram_used / app.ram_total).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let ram_gauge = Gauge::default()
        .gauge_style(Style::default().fg(Color::Cyan))
        .ratio(ram_ratio)
        .label(format!("{:.0}%", ram_ratio * 100.0));
    f.render_widget(ram_gauge, l1_split[2]);

    // Line 2: Swap & SWP Gauge
    let l2_split = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(18),
            Constraint::Length(22),
            Constraint::Min(0),
        ])
        .split(stat_lines[1]);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw(" Swap:   "),
            Span::styled(
                format!("{:>5.2} GB", app.swap_used),
                Style::default().fg(swap_color).add_modifier(Modifier::BOLD),
            ),
        ])),
        l2_split[0],
    );
    f.render_widget(
        Paragraph::new(format!(
            " [SWP] {:>6.2}/{:<4.1} GB ",
            app.swap_used, app.swap_total
        )),
        l2_split[1],
    );

    let swp_ratio = if app.swap_total > 0.0 {
        (app.swap_used / app.swap_total).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let swp_gauge = Gauge::default()
        .gauge_style(Style::default().fg(Color::Magenta))
        .ratio(swp_ratio)
        .label(format!("{:.0}%", swp_ratio * 100.0));
    f.render_widget(swp_gauge, l2_split[2]);
}

/// Per-core load bar chart.
fn render_core_bars(f: &mut Frame, area: Rect, app: &App) {
    let labels: Vec<String> = (0..app.cpu_cores.len())
        .map(|i| format!("C{}", i))
        .collect();
    let mut barchart_data: Vec<(&str, u64)> = Vec::new();
    for (label, core) in labels.iter().zip(app.cpu_cores.iter()) {
        barchart_data.push((label, *core as u64));
    }

    // --- FIXED: Increased bar_gap to 2 to stretch the graph evenly ---
    let cpu_barchart = BarChart::default()
        .block(
            Block::default()
                .title(Span::styled(
                    format!("[{}-Thread Compute Load]", app.cpu_core_count),
                    Style::default().fg(Color::Magenta),
                ))
                .borders(Borders::NONE),
        )
        .data(&barchart_data)
        .bar_width(3)
        .bar_gap(2)
        .value_style(Style::default().fg(Color::White).bg(Color::Magenta))
        .bar_style(Style::default().fg(Color::Magenta));
    f.render_widget(cpu_barchart, area);
}

/// Right half of the CPU inspector: the top RAM process list.
fn render_ram_processes(f: &mut Frame, right_inner: Rect, app: &mut App) {
    // --- Right Panel: Expanded Process Width ---
    let mut items = Vec::new();
    if app.sys_processes.is_empty() {
        items.push(ListItem::new(Line::from(Span::styled(
            "  [No processes dominating RAM]",
            Style::default().fg(Color::DarkGray),
        ))));
    } else {
        for p in &app.sys_processes {
            items.push(ListItem::new(Line::from(Span::raw(process_row(
                p, &app.users,
            )))));
        }
    }
    let list = List::new(items).highlight_style(
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::REVERSED)
            .add_modifier(Modifier::BOLD),
    );
    f.render_stateful_widget(list, right_inner, &mut app.sys_proc_state);
}

/// One inspector row: PID, user, name, resident RAM and VRAM (`n/a` when nvidia-smi gave none).
pub fn process_row(p: &ProcessInfo, users: &HashMap<u32, String>) -> String {
    let user = users
        .get(&p.uid)
        .cloned()
        .unwrap_or_else(|| p.uid.to_string());
    let ram_gb = p.memory_bytes as f64 / 1_073_741_824.0;
    let vram = p.gpu_memory_bytes.map_or_else(
        || "n/a".to_string(),
        |b| format!("{:.1}G", b as f64 / 1_073_741_824.0),
    );
    format!(
        "  {:>6} {:<8.8} {:<14.14} {:>6.1}G {:>6}",
        p.pid, user, p.name, ram_gb, vram
    )
}

/// Inspector footer: the pending SIGKILL prompt, else the selected row's command line, else the keys.
pub fn process_bottom_line(app: &App, rows: &[ProcessInfo], state: &ListState) -> String {
    if let Some(confirm) = &app.confirm_line {
        return confirm.clone();
    }
    state
        .selected()
        .and_then(|i| rows.get(i))
        .and_then(|p| p.command.clone())
        .unwrap_or_else(|| "[Up/Dn] Target | [x] Term | [X] Kill".to_string())
}
