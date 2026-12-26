//! F2 Runtime: backend, branch, commit, features, binary and its hash, CUDA, health, and
//! whether the running build is the configured one. A value that the daemon does not have is
//! `n/a` with the reason (INV-18).
use crate::tui::state::App;
use ratatui::{
    Frame,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
};
use serde_json::Value;

pub fn render(f: &mut Frame, app: &App) {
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
    let text = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((app.panels.runtime_scroll, 0))
        .block(block);
    f.render_widget(text, f.area());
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
    out.push(field("backend", text(&r["type"])));
    out.push(field("binary", text(&r["server"])));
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
        Some(true) => format!(
            "DIFFERS from the configured build: {} (sha256 {}, commit {})",
            live["server"].as_str().unwrap_or("n/a"),
            live["binary_sha256"].as_str().unwrap_or("n/a"),
            live["commit"].as_str().unwrap_or("n/a"),
        ),
    }
}
