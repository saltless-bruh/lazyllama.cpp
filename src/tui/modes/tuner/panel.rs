//! Deep tuner popup and its VRAM estimate.
use crate::tui::state::App;
use crate::tui::widgets::popup::centered_rect_absolute;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};

pub fn render(f: &mut Frame, screen: Rect, app: &mut App) {
    let area = centered_rect_absolute(60, 20, screen);
    f.render_widget(Clear, area);

    let page_title = match app.tuner_page {
        0 => "COMPUTE & MEMORY",
        1 => "CONTEXT & SPECULATION",
        _ => "ORCHESTRATION & SECURITY",
    };

    let mut list_items = vec![
        Line::from(""),
        Line::from(vec![
            Span::styled(
                " --- [ PAGE ",
                Style::default()
                    .fg(Color::Magenta)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{}: {} ] --- ", app.tuner_page + 1, page_title),
                Style::default()
                    .fg(Color::Magenta)
                    .add_modifier(Modifier::BOLD),
            ),
        ])
        .alignment(ratatui::layout::Alignment::Center),
        Line::from(""),
    ];

    let cache_types = [
        "f16", "f32", "bf16", "q8_0", "q4_0", "q4_1", "iq4_nl", "q5_0", "q5_1",
    ];

    let items: Vec<(&str, String)> = match app.tuner_page {
        0 => vec![
            ("GPU Layers (ngl)", app.current_ngl.to_string()),
            ("Context Size (ctx)", app.current_ctx.to_string()),
            ("CPU Threads (threads)", app.current_threads.to_string()),
            ("Batch Size (n_batch)", app.current_batch.to_string()),
            ("Parallel Slots (np)", app.current_parallel.to_string()),
            (
                "Flash Attention",
                if app.flash_attn {
                    "ON".to_string()
                } else {
                    "OFF".to_string()
                },
            ),
            (
                "Memory Lock (mlock)",
                if app.mlock {
                    "ON".to_string()
                } else {
                    "OFF".to_string()
                },
            ),
            (
                "No Mem Map (no_mmap)",
                if app.no_mmap {
                    "ON".to_string()
                } else {
                    "OFF".to_string()
                },
            ),
            (
                "KV Cache (K-Type)",
                cache_types[app.cache_k_idx].to_string(),
            ),
            (
                "KV Cache (V-Type)",
                cache_types[app.cache_v_idx].to_string(),
            ),
        ],
        1 => {
            let draft_model_str = if app.draft_model_idx == 0 || app.available_models.is_empty() {
                "None".to_string()
            } else {
                let m = &app.available_models[app.draft_model_idx.saturating_sub(1)];
                if m.len() > 18 {
                    format!("{}...", &m[..15])
                } else {
                    m.clone()
                }
            };
            vec![
                ("RoPE Base", app.rope_base.to_string()),
                ("RoPE Scale", format!("{:.1}", app.rope_scale)),
                ("Defrag Threshold", format!("{:.1}", app.defrag_thold)),
                ("Draft Max", app.draft_max.to_string()),
                ("Draft Min", app.draft_min.to_string()),
                ("Draft Model (-md)", draft_model_str),
            ]
        }
        _ => vec![
            ("Threads per Batch", app.threads_batch.to_string()),
            ("U-Batch Size", app.ubatch_size.to_string()),
            (
                "Continuous Batching",
                if app.cont_batching {
                    "ON".to_string()
                } else {
                    "OFF".to_string()
                },
            ),
            (
                "Context Shift",
                if app.ctx_shift {
                    "ON".to_string()
                } else {
                    "OFF".to_string()
                },
            ),
            (
                "Metrics",
                if app.metrics {
                    "ON".to_string()
                } else {
                    "OFF".to_string()
                },
            ),
            (
                "API Key",
                if app.api_key {
                    "ON".to_string()
                } else {
                    "OFF".to_string()
                },
            ),
        ],
    };

    for (i, (label, val)) in items.iter().enumerate() {
        let style = if i == app.tuner_selected {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Gray)
        };

        // Format layout so the values perfectly align like in your screenshot
        let pad = 24usize.saturating_sub(label.len());
        let pad_str = " ".repeat(pad);
        let val_pad = 10usize.saturating_sub(val.len());
        let val_pad_str = " ".repeat(val_pad);

        let line_str = format!("  {}:{}{}{}[< / >]  ", label, pad_str, val, val_pad_str);
        list_items.push(
            Line::from(Span::styled(line_str, style)).alignment(ratatui::layout::Alignment::Center),
        );
    }

    let bottom_text = Line::from(vec![Span::raw(
        "[TAB] Next Page    |    [ENTER] Apply    |    [ESC] Cancel",
    )])
    .alignment(ratatui::layout::Alignment::Center);

    let tuner_block = Paragraph::new(list_items)
        .block(
            Block::default()
                .title(format!(
                    " router.ini Tuner [Page {}/3] ",
                    app.tuner_page + 1
                ))
                .title_bottom(bottom_text)
                .borders(Borders::ALL)
                .style(Style::default().fg(Color::Cyan)),
        )
        .alignment(ratatui::layout::Alignment::Center);

    f.render_widget(tuner_block, area);
}

/// The VRAM Oracle Math Engine (Heuristic Estimator)
pub fn estimate_vram(model: &str, ctx: i32) -> Option<f64> {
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
