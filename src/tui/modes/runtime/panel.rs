//! F2 Runtime: backend, branch, commit, features, binary and its hash, CUDA, health, and
//! whether the running build is the configured one. A value that the daemon does not have is
//! `n/a` with the reason (INV-18).
use crate::tui::state::App;
use crate::tui::widgets::wrap::wrap;
use ratatui::{
    Frame,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use serde_json::Value;

pub fn render(f: &mut Frame, app: &mut App) {
    let lines = match &app.panels.runtimes {
        None => vec![Line::from("asking the daemon...")],
        Some(Err(e)) => vec![Line::from(e.clone())],
        Some(Ok(v)) => lines(v),
    };
    let block = Block::default()
        .title(" F2 Runtime ")
        .title_bottom(" [Up/Dn] scroll  [r] refresh  [Esc] back ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));
    let width = usize::from(f.area().width.saturating_sub(2));
    let height = usize::from(f.area().height.saturating_sub(2));
    let lines = wrapped(lines, width);
    let last = u16::try_from(lines.len().saturating_sub(height)).unwrap_or(u16::MAX);
    app.panels.runtime_scroll = app.panels.runtime_scroll.min(last);
    let text = Paragraph::new(lines)
        .scroll((app.panels.runtime_scroll, 0))
        .block(block);
    f.render_widget(text, f.area());
}

/// The lines as the screen will show them, so that the scroll has an end.
fn wrapped(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .flat_map(|line| {
            let style = line.spans.first().map(|s| s.style).unwrap_or_default();
            wrap(&line.to_string(), width)
                .into_iter()
                .map(move |l| Line::from(Span::styled(l, style)))
        })
        .collect()
}

fn field(name: &str, value: String) -> Line<'static> {
    Line::from(format!("  {name:<10} {value}"))
}

/// A measured text, else `n/a` with why it is not there.
fn measured(value: &Value, why: &Value) -> String {
    match value.as_str() {
        Some(v) => v.to_string(),
        None => format!("n/a: {}", why.as_str().unwrap_or("not measured")),
    }
}

fn lines(v: &Value) -> Vec<Line<'static>> {
    let health = measured(&v["health"], &Value::from("no health probe yet"));
    let mut out = vec![Line::from(format!("health: {health}"))];
    if let Some(note) = v["note"].as_str() {
        out.push(Line::from(note.to_string()));
    }
    let rows = v["runtimes"].as_array().map_or(&[][..], Vec::as_slice);
    if rows.is_empty() {
        out.push(Line::from("no runtime is configured"));
    }
    for r in rows {
        out.push(Line::from(""));
        out.extend(runtime(r));
    }
    out
}

fn runtime(r: &Value) -> Vec<Line<'static>> {
    let text = |v: &Value| v.as_str().unwrap_or("n/a").to_string();
    let active = match r["active"].as_bool() {
        Some(true) => "active",
        Some(false) => "not active",
        None => "active: n/a, external mode",
    };
    let style = Style::default()
        .fg(Color::Magenta)
        .add_modifier(Modifier::BOLD);
    let mut out = vec![Line::from(Span::styled(
        format!("{} ({active})", text(&r["id"])),
        style,
    ))];
    let config = Value::from("not reported by the daemon");
    out.push(field("backend", measured(&r["type"], &config)));
    out.push(field("binary", measured(&r["server"], &config)));
    let f = &r["fingerprint"];
    if f.is_null() {
        let why = r["reason"].as_str().unwrap_or("not probed");
        out.push(field("probe", format!("n/a: {why}")));
    } else {
        for (name, key, source) in [
            ("branch", "branch", "branch_source"),
            ("commit", "commit", "commit_source"),
            ("sha256", "binary_sha256", "binary_sha256_source"),
            ("CUDA", "cuda_version", "cuda_source"),
        ] {
            out.push(field(name, measured(&f[key], &f[source])));
        }
        out.push(field("build", measured(&f["build"], &Value::Null)));
        let features: Vec<&str> = r["capabilities"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, c)| c["present"] == true)
            .map(|(name, _)| name.as_str())
            .collect();
        let none = || "none".to_string();
        let features = Some(features.join(", ")).filter(|f| !f.is_empty());
        out.push(field("features", features.unwrap_or_else(none)));
    }
    out.push(field("running", running(&r["running_build"])));
    out
}

fn running(live: &Value) -> String {
    match live["differs_from_configured"].as_bool() {
        None => "n/a: no process of this runtime is running".to_string(),
        Some(false) => "the configured build".to_string(),
        Some(true) => {
            let of = |key: &str| measured(&live[key], &live[&format!("{key}_source")]);
            format!(
                "DIFFERS from the configured build: {} (sha256 {}, commit {})",
                measured(&live["server"], &Value::from("not reported by the daemon")),
                of("binary_sha256"),
                of("commit"),
            )
        }
    }
}
