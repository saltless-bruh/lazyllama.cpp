//! The F4 tuner screen: pages, one row per control with its value and scope, and what the
//! daemon said. A param the profile does not set shows `default`, never a number (INV-18).
use crate::model::controls::PAGES;
use crate::model::views::{ControlView, TunerView};
use crate::tui::state::{App, TunerState};
use crate::tui::widgets::wrap::{fit, wrap};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use serde_json::Value;

/// Below this height the screen gives the rows the space of the borders and messages.
const SHORT: u16 = 24;
/// Widest value column; the row also holds the cursor, the name and the scope.
const VALUE_WIDTH: usize = 48;
const ROW_FIXED: usize = 39;

fn bold(color: Color) -> Style {
    Style::default().fg(color).add_modifier(Modifier::BOLD)
}

pub fn render(f: &mut Frame, app: &mut App) {
    let tuner = &mut app.panels.tuner;
    let short = f.area().height < SHORT;
    let (message_rows, key_rows) = if short { (4, 2) } else { (7, 4) };
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(0),
            Constraint::Length(message_rows),
            Constraint::Length(key_rows),
        ])
        .split(f.area());
    let width = usize::from(rows[0].width.saturating_sub(2));
    let height = usize::from(rows[0].height.saturating_sub(2));
    let (title, body) = match &tuner.view {
        None => (
            " F4 Tuner ".to_string(),
            vec![Line::from("asking the daemon...")],
        ),
        Some(Err(e)) => (
            " F4 Tuner ".to_string(),
            wrap(e, width).into_iter().map(Line::from).collect(),
        ),
        Some(Ok(v)) => (title(v), body(tuner, v, width, height, short)),
    };
    f.render_widget(boxed(title, body), rows[0]);
    messages(f, rows[1], tuner);
    let keys = vec![
        Line::from("[Tab] page  [Up/Dn] field  [Left/Right] change  [Del] default  [Enter] apply"),
        Line::from("[b] baseline  [p] next profile  [r] refresh  [PgUp/Dn] messages  [Esc/t] back"),
    ];
    let keys = Paragraph::new(keys);
    let keys = if short {
        keys
    } else {
        keys.block(border(String::new()))
    };
    f.render_widget(keys, rows[2]);
}

fn border(title: String) -> Block<'static> {
    Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
}

fn boxed(title: String, lines: Vec<Line<'_>>) -> Paragraph<'_> {
    Paragraph::new(lines).block(border(title))
}

/// The waiting apply, the ID being typed, what was said and, when its row had to cut it, the
/// selected control's reason or note; scrolled by PgUp and PgDn, never past the end.
fn messages(f: &mut Frame, area: Rect, tuner: &mut TunerState) {
    let width = usize::from(area.width.saturating_sub(2));
    let height = usize::from(area.height.saturating_sub(2));
    let mut said = Vec::new();
    if let Some(name) = &tuner.naming {
        said.push(format!(
            "New baseline profile ID: {name}_  (Enter derives, Esc cancels)"
        ));
    }
    if let Some(profile) = &tuner.waiting {
        said.push(format!(
            "applying {profile}; the daemon waits for active requests"
        ));
    }
    said.extend(tuner.messages.iter().cloned());
    if let Some(c) = tuner.selected_control()
        && let Some(why) = under(c)
        && why.chars().count() > width
    {
        said.push(format!("{}: {}", c.param, why.trim()));
    }
    let lines: Vec<String> = said.iter().flat_map(|m| wrap(m, width)).collect();
    let last = lines.len().saturating_sub(height);
    tuner.message_scroll = tuner.message_scroll.min(last);
    let title = if last > 0 {
        format!(
            " Messages (PgUp/PgDn, {} of {}) ",
            tuner.message_scroll + 1,
            last + 1
        )
    } else {
        " Messages ".to_string()
    };
    let shown: Vec<Line> = lines
        .into_iter()
        .skip(tuner.message_scroll)
        .map(Line::from)
        .collect();
    f.render_widget(boxed(title, shown), area);
}

fn title(v: &TunerView) -> String {
    let resident = match v.resident {
        Some(true) => "resident",
        Some(false) => "not resident",
        None => "residency n/a",
    };
    match (&v.profile, &v.runtime) {
        (Some(p), Some(r)) => format!(" F4 Tuner: {p} (runtime {r}, {resident}) "),
        _ => " F4 Tuner: no profile ".to_string(),
    }
}

/// The page tabs and notices, then as many control rows as fit, the selected one among them.
fn body<'a>(
    tuner: &TunerState,
    view: &TunerView,
    width: usize,
    height: usize,
    short: bool,
) -> Vec<Line<'a>> {
    let tabs: Vec<Span> = PAGES
        .iter()
        .enumerate()
        .map(|(i, p)| {
            if i == tuner.page % PAGES.len() {
                Span::styled(format!("[{}] ", p.title()), bold(Color::Magenta))
            } else {
                Span::styled(
                    format!(" {}  ", p.title()),
                    Style::default().fg(Color::Gray),
                )
            }
        })
        .collect();
    let mut head = vec![Line::from(tabs)];
    if !short {
        head.push(Line::from(""));
    }
    let mut notices = Vec::new();
    notices.extend(view.read_only.clone());
    if let (None, Some(why)) = (view.resident, &view.resident_reason) {
        notices.push(format!("residency n/a: {why}"));
    }
    for notice in &notices {
        let style = bold(Color::Yellow);
        head.extend(
            wrap(notice, width)
                .into_iter()
                .map(|l| Line::from(Span::styled(l, style))),
        );
    }
    if !notices.is_empty() && !short {
        head.push(Line::from(""));
    }
    let mut rows = Vec::new();
    let mut selected_end = 0;
    for (i, c) in tuner.page_controls().into_iter().enumerate() {
        rows.extend(row(tuner, c, i == tuner.selected, width));
        if i == tuner.selected {
            selected_end = rows.len();
        }
    }
    let room = height.saturating_sub(head.len()).max(1);
    let first = selected_end.saturating_sub(room);
    head.extend(rows.into_iter().skip(first).take(room));
    head
}

fn shown(value: Option<&Value>) -> String {
    match value {
        None => "default".to_string(),
        Some(Value::Bool(true)) => "on".to_string(),
        Some(Value::Bool(false)) => "false (writes no flag)".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| shown(Some(v)))
            .collect::<Vec<_>>()
            .join(","),
        Some(other) => other.to_string(),
    }
}

/// The line under a control: why it cannot be used, or what to know about it.
fn under(c: &ControlView) -> Option<String> {
    match (&c.reason, &c.note) {
        (Some(why), _) => Some(format!("      disabled: {why}")),
        (None, Some(note)) => Some(format!("      note: {note}")),
        (None, None) => None,
    }
}

/// One control in one line, and the line under it.
fn row<'a>(tuner: &TunerState, c: &ControlView, selected: bool, width: usize) -> Vec<Line<'a>> {
    let mark = if tuner.edits.contains_key(&c.param) {
        "*"
    } else {
        " "
    };
    let cursor = if selected { ">" } else { " " };
    let scope = c.scope.replace('_', " ");
    let room = width.saturating_sub(ROW_FIXED).min(VALUE_WIDTH);
    let text = format!(
        "{cursor}{mark}{:<18} {:<room$} [{scope}]",
        c.param,
        fit(&shown(tuner.value(c)), room)
    );
    let style = match (selected, c.enabled) {
        (true, _) => bold(Color::Black).bg(Color::Yellow),
        (false, true) => Style::default().fg(Color::Gray),
        (false, false) => Style::default().fg(Color::DarkGray),
    };
    let mut out = vec![Line::from(Span::styled(text, style))];
    if let Some(why) = under(c) {
        out.push(Line::from(Span::styled(
            fit(&why, width),
            Style::default().fg(Color::DarkGray),
        )));
    }
    out
}
