//! Hot-swap deck keys.
use crate::tui::action::Action;
use crate::tui::state::App;
use crossterm::event::{KeyCode, KeyEvent};

pub fn on_key(app: &mut App, key: &KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Esc => app.console_focused = false,
        KeyCode::Up => {
            let i = match app.hot_swap_state.selected() {
                Some(i) => {
                    if i == 0 {
                        app.available_models.len().saturating_sub(1)
                    } else {
                        i - 1
                    }
                }
                None => 0,
            };
            app.hot_swap_state.select(Some(i));
        }
        KeyCode::Down => {
            let i = match app.hot_swap_state.selected() {
                Some(i) => {
                    if i >= app.available_models.len().saturating_sub(1) {
                        0
                    } else {
                        i + 1
                    }
                }
                None => 0,
            };
            app.hot_swap_state.select(Some(i));
        }
        KeyCode::Enter => return choose(app),
        _ => {}
    }
    None
}

/// Enter: pick the selected model. The swap reloads the model, so it waits for confirmation
/// (REQ-TUI-013); the UI state follows only then (`lock_selection`).
fn choose(app: &mut App) -> Option<Action> {
    let i = app.hot_swap_state.selected()?;
    let chosen_model = app.available_models.get(i).cloned()?;
    app.console_focused = false;
    Some(Action::HotSwap(chosen_model))
}

/// Lock the confirmed model into the UI state (v0.2.0 `main.rs` key arm); the warm-load
/// request is `dispatch`'s job.
pub fn lock_selection(app: &mut App, chosen_model: &str) {
    // 1. Calculate NGL
    let mut auto_ngl = 99;
    let model_upper = chosen_model.to_uppercase();
    for word in model_upper
        .replace("-", " ")
        .replace("_", " ")
        .split_whitespace()
    {
        if word.ends_with("B")
            && let Ok(p) = word.trim_end_matches('B').parse::<f64>()
            && p > 14.0
        {
            auto_ngl = 24;
        }
    }

    // 2. Lock State
    app.current_ngl = auto_ngl;
    app.active_model = chosen_model.to_string();
    app.console_input = format!(
        r#"{{"model": "{}", "messages": [{{"role": "user", "content": "ping"}}]}}"#,
        chosen_model
    );
    app.console_cursor = app.console_input.chars().count();
}
