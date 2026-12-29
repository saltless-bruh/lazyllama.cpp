//! F3 Models: each profile with its availability, the reason when it has none, and the oracle's
//! forecast. All of it is the daemon's; nothing is computed here.
use crate::model::views::ModelRow;
use crate::tui::state::App;
use ratatui::{
    Frame,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph},
};

pub fn render(f: &mut Frame, app: &App) {
    let block = Block::default()
        .title(" F3 Models ")
        .title_bottom(" [Up/Dn] move  [r] refresh  [Esc] back ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));
    let rows = match &app.panels.models {
        Some(Ok(rows)) if !rows.is_empty() => rows,
        other => {
            let text = match other {
                None => "asking the daemon...".to_string(),
                Some(Err(e)) => e.clone(),
                Some(Ok(_)) => "no profile is configured".to_string(),
            };
            f.render_widget(Paragraph::new(text).block(block), f.area());
            return;
        }
    };
    let list = List::new(rows.iter().map(item))
        .block(block)
        .highlight_style(Style::default().add_modifier(Modifier::BOLD))
        .highlight_symbol("> ");
    let mut state = ListState::default().with_selected(Some(app.panels.model_row));
    f.render_stateful_widget(list, f.area(), &mut state);
}

fn forecast(r: &ModelRow) -> String {
    match &r.oracle {
        None => format!(
            "oracle: n/a: {}",
            r.oracle_note.as_deref().unwrap_or("not measured")
        ),
        Some(v) => format!(
            "oracle: {}  VRAM {:.1} of {:.1} GB, RAM {:.1} of {:.1} GB",
            if v.ok { "fits" } else { "REJECTED" },
            v.need_vram_gb,
            v.total_vram_gb,
            v.need_ram_gb,
            v.total_ram_gb
        ),
    }
}

fn item(r: &ModelRow) -> ListItem<'_> {
    let (state, color) = if r.available {
        ("available", Color::Green)
    } else {
        ("UNAVAILABLE", Color::Red)
    };
    let served = if r.serve { "" } else { ", not served" };
    let mut lines = vec![
        Line::from(vec![
            Span::raw(format!("{}  ({}{served})  ", r.id, r.runtime)),
            Span::styled(state, Style::default().fg(color)),
        ]),
        Line::from(format!("    {}", r.model)),
        Line::from(format!("    {}", forecast(r))),
    ];
    if let Some(reason) = &r.reason {
        let code = r.code.as_deref().unwrap_or("n/a");
        lines.push(Line::from(Span::styled(
            format!("    {code}: {reason}"),
            Style::default().fg(Color::Red),
        )));
    }
    ListItem::new(lines)
}
