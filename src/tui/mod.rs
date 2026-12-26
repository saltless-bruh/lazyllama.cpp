//! Terminal UI: state, panels, keys and dispatch (extracted in T2.7).
pub mod action;
pub mod bridge;
pub mod dispatch;
pub mod disruption;
pub mod events;
pub mod input;
pub mod keys;
pub mod modes;
pub mod offline;
pub mod run;
pub mod screens;
pub mod state;
pub mod widgets;

use modes::{console, dashboard, help, hotswap, inspectors, models, runtime, tuner};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    widgets::{Block, Borders, Paragraph},
};
use state::App;

pub use run::run;

pub fn draw(f: &mut Frame, app: &mut App) {
    // --- NEW: Minimum height lowered to 16 since we don't stack popups ---
    if f.area().width < 80 || f.area().height < 16 {
        let warning = Paragraph::new(
            "\n\n[!] TERMINAL FOOTPRINT TOO SMALL [!]\n\nPlease expand window to at least 80x16.",
        )
        .alignment(ratatui::layout::Alignment::Center)
        .style(
            Style::default()
                .fg(Color::Red)
                .add_modifier(Modifier::BOLD | Modifier::RAPID_BLINK),
        )
        .block(
            Block::default()
                .borders(Borders::ALL)
                .style(Style::default().fg(Color::Red)),
        );
        f.render_widget(warning, f.area());
        return;
    }

    if let Some(tried) = app.offline.clone() {
        offline::draw(f, &tried);
        return;
    }
    match app.screen {
        state::Screen::Processes => return screens::render_processes(f, app),
        state::Screen::Logs => return screens::render_logs(f, app),
        state::Screen::Runtime => return runtime::panel::render(f, app),
        state::Screen::Models => return models::panel::render(f, app),
        state::Screen::Tuner => {
            tuner::panel::render(f, app);
            return disruption::render(f, app);
        }
        state::Screen::Overview => {}
    }

    // 1. Dynamic Master Layout
    let top_height = if app.show_gpu_inspector || app.show_sys_inspector {
        7
    } else {
        6
    };
    let main_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(top_height), // Dynamic Telemetry area
            Constraint::Min(0),             // Logs expand to fill middle
            Constraint::Length(5),          // Dynamic Bottom Deck
            Constraint::Length(3),          // Hotkeys
        ])
        .split(f.area());

    // 2. Dynamic Top Deck Rendering
    if app.show_gpu_inspector {
        inspectors::panel::render_gpu(f, main_chunks[0], app);
    } else if app.show_sys_inspector {
        inspectors::panel::render_cpu(f, main_chunks[0], app);
    } else {
        dashboard::panel::render_telemetry(f, main_chunks[0], app);
    }

    // 3. Intelligent Log Analyzer
    dashboard::panel::render_logs(f, main_chunks[1], app);

    // 4. DYNAMIC BOTTOM DECK (Interrogator vs Hot-Swap)
    if app.bottom_tab_mode == 0 {
        console::panel::render(f, main_chunks[2], app);
    } else {
        hotswap::panel::render(f, main_chunks[2], app);
    }

    // 5. Hotkeys
    widgets::footer::render(f, main_chunks[3]);

    // 6. Interactive Help Overlay
    if app.show_help {
        help::panel::render(f, f.area(), app);
    }

    // 7. Confirmation of a disruptive action (REQ-TUI-013)
    disruption::render(f, app);
}
