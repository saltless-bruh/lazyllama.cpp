//! Help overlay keys.
use crate::tui::action::Action;
use crate::tui::state::App;
use crossterm::event::{KeyCode, KeyEvent};

pub fn on_key(app: &mut App, key: &KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Esc | KeyCode::Char('h') | KeyCode::Char('q') => app.show_help = false,
        _ => {}
    }
    None
}
