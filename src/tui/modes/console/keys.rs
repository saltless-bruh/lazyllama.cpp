//! Interrogator input-line keys.
use crate::tui::action::Action;
use crate::tui::state::App;
use crossterm::event::{KeyCode, KeyEvent};

pub fn on_key(app: &mut App, key: &KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Esc => app.console_focused = false, // Exit insert mode
        KeyCode::Left if app.console_cursor > 0 => {
            app.console_cursor -= 1;
        }
        KeyCode::Right if app.console_cursor < app.console_input.chars().count() => {
            app.console_cursor += 1;
        }
        KeyCode::Up if !app.console_history.is_empty() && app.history_index > 0 => {
            app.history_index -= 1;
            app.console_input = app.console_history[app.history_index].clone();
            app.console_cursor = app.console_input.chars().count();
        }
        KeyCode::Down if app.history_index < app.console_history.len() => {
            app.history_index += 1;
            if app.history_index == app.console_history.len() {
                app.console_input = String::new();
            } else {
                app.console_input = app.console_history[app.history_index].clone();
            }
            app.console_cursor = app.console_input.chars().count();
        }
        KeyCode::Char(c) => {
            let mut chars: Vec<char> = app.console_input.chars().collect();
            chars.insert(app.console_cursor, c);
            app.console_input = chars.into_iter().collect();
            app.console_cursor += 1;
        }
        KeyCode::Backspace if app.console_cursor > 0 => {
            let mut chars: Vec<char> = app.console_input.chars().collect();
            chars.remove(app.console_cursor - 1);
            app.console_input = chars.into_iter().collect();
            app.console_cursor -= 1;
        }
        KeyCode::Delete => {
            let mut chars: Vec<char> = app.console_input.chars().collect();
            if app.console_cursor < chars.len() {
                chars.remove(app.console_cursor);
                app.console_input = chars.into_iter().collect();
            }
        }
        KeyCode::Enter => return send(app),
        _ => {}
    }
    None
}

/// Enter: record history and mark the deck as sending (v0.2.0 `main.rs` key arm); the request
/// is `dispatch`'s job.
fn send(app: &mut App) -> Option<Action> {
    if !app.console_input.trim().is_empty() {
        if app.console_history.is_empty() || app.console_history.last() != Some(&app.console_input)
        {
            app.console_history.push(app.console_input.clone());
            if app.console_history.len() > 10 {
                app.console_history.remove(0);
            }
        }
        app.history_index = app.console_history.len();
    }

    app.last_api_result = "Sending payload...".to_string();
    app.last_ttft = 0;
    Some(Action::Interrogate(app.console_input.clone()))
}
