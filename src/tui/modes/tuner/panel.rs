//! The F4 tuner screen: pages, one row per control with its value and scope, and what the
//! daemon said. A param the profile does not set shows `default`, never a number (INV-18).
use crate::model::controls::PAGES;
use crate::model::views::{ControlView, TunerView};
use crate::tui::state::{App, TunerState};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
};
use serde_json::Value;

/// Lines the area under the rows takes: what the last action said, and the keys.
const MESSAGE_LINES: u16 = 7;
const KEY_LINES: u16 = 4;

fn bold(color: Color) -> Style {
    Style::default().fg(color).add_modifier(Modifier::BOLD)
}

pub fn render(f: &mut Frame, app: &App) {
    let tuner = &app.panels.tuner;
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(0),
            Constraint::Length(MESSAGE_LINES),
            Constraint::Length(KEY_LINES),
        ])
        .split(f.area());
    let (title, body) = match &tuner.view {
        None => (
            " F4 Tuner ".to_string(),
            vec![Line::from("asking the daemon...")],
        ),
        Some(Err(e)) => (" F4 Tuner ".to_string(), vec![Line::from(e.as_str())]),
        Some(Ok(v)) => (title(v), body(tuner, v)),
    };
    f.render_widget(boxed(title, body), rows[0]);
    let mut said: Vec<Line> = tuner
        .messages
        .iter()
        .map(|m| Line::from(m.as_str()))
        .collect();
    if let Some(name) = &tuner.naming {
        said.insert(
            0,
            Line::from(Span::styled(
                format!("New baseline profile ID: {name}_  (Enter derives, Esc cancels)"),
                bold(Color::Yellow),
            )),
        );
    }
    f.render_widget(boxed(" Messages ".to_string(), said), rows[1]);
    let keys = vec![
        Line::from("[Tab] page  [Up/Dn] field  [Left/Right] change  [Del] default  [Enter] apply"),
        Line::from("[b] derive baseline  [p] next profile  [r] refresh  [Esc/t] back"),
    ];
    f.render_widget(boxed(String::new(), keys), rows[2]);
}

fn boxed(title: String, lines: Vec<Line<'_>>) -> Paragraph<'_> {
    Paragraph::new(lines).wrap(Wrap { trim: false }).block(
        Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan)),
    )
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

fn body<'a>(tuner: &'a TunerState, view: &'a TunerView) -> Vec<Line<'a>> {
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
    let mut lines = vec![Line::from(tabs), Line::from("")];
    if let Some(why) = &view.read_only {
        lines.push(Line::from(Span::styled(why.as_str(), bold(Color::Yellow))));
        lines.push(Line::from(""));
    }
    for (i, c) in tuner.page_controls().into_iter().enumerate() {
        lines.extend(row(tuner, c, i == tuner.selected));
    }
    lines
}

fn shown(value: Option<&Value>) -> String {
    match value {
        None => "default".to_string(),
        Some(Value::Bool(true)) => "on".to_string(),
        Some(Value::Bool(false)) => "off (writes no flag)".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| shown(Some(v)))
            .collect::<Vec<_>>()
            .join(","),
        Some(other) => other.to_string(),
    }
}

/// One control, and the reason under it when it cannot be used.
fn row<'a>(tuner: &TunerState, c: &ControlView, selected: bool) -> Vec<Line<'a>> {
    let mark = if tuner.edits.contains_key(&c.param) {
        "*"
    } else {
        " "
    };
    let cursor = if selected { ">" } else { " " };
    let scope = c.scope.replace('_', " ");
    let text = format!(
        "{cursor}{mark}{:<18} {:<48} [{scope}]",
        c.param,
        shown(tuner.value(c))
    );
    let style = match (selected, c.enabled) {
        (true, _) => bold(Color::Black).bg(Color::Yellow),
        (false, true) => Style::default().fg(Color::Gray),
        (false, false) => Style::default().fg(Color::DarkGray),
    };
    let mut out = vec![Line::from(Span::styled(text, style))];
    if let Some(why) = &c.reason {
        out.push(Line::from(Span::styled(
            format!("      disabled: {why}"),
            Style::default().fg(Color::DarkGray),
        )));
    }
    out
}
