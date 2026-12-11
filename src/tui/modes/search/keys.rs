//! Log-search keys: edit the query, Esc/Enter leave search.
use crate::tui::action::Action;
use crate::tui::state::App;
use crossterm::event::{KeyCode, KeyEvent};

pub fn on_key(app: &mut App, key: &KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Esc | KeyCode::Enter => app.is_searching = false,
        KeyCode::Backspace => {
            app.search_query.pop();
        }
        KeyCode::Char(c) => {
            app.search_query.push(c);
        }
        _ => {}
    }
    None
}
