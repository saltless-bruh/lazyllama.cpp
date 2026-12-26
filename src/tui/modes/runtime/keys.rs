//! F2 keys: scroll, refresh, back.
use crate::tui::action::{Action, Fetch};
use crate::tui::state::{App, Screen};
use crossterm::event::{KeyCode, KeyEvent};

pub fn on_key(app: &mut App, key: &KeyEvent) -> Option<Action> {
    let scroll = &mut app.panels.runtime_scroll;
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => app.screen = Screen::Overview,
        KeyCode::Up | KeyCode::PageUp => *scroll = scroll.saturating_sub(1),
        KeyCode::Down | KeyCode::PageDown => *scroll = scroll.saturating_add(1),
        KeyCode::Char('r') => return Some(Action::Fetch(Fetch::Runtimes)),
        _ => {}
    }
    None
}
