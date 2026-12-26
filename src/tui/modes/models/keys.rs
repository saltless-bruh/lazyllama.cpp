//! F3 keys: move, refresh, back.
use crate::tui::action::{Action, Fetch};
use crate::tui::state::{App, Screen};
use crossterm::event::{KeyCode, KeyEvent};

pub fn on_key(app: &mut App, key: &KeyEvent) -> Option<Action> {
    let last = match &app.panels.models {
        Some(Ok(rows)) => rows.len().saturating_sub(1),
        _ => 0,
    };
    let row = &mut app.panels.model_row;
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => app.screen = Screen::Overview,
        KeyCode::Up => *row = row.saturating_sub(1),
        KeyCode::Down => *row = (*row + 1).min(last),
        KeyCode::Char('r') => return Some(Action::Fetch(Fetch::Models)),
        _ => {}
    }
    None
}
