//! Main dashboard keys: open modes, scroll logs, service control, kill-switch, crash dump.
use crate::tui::action::{Action, ServiceVerb};
use crate::tui::state::{App, Screen};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

pub fn on_key(app: &mut App, key: &KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Char('q') => app.should_quit = true,
        KeyCode::Char('t') => return Some(app.open_screen(Screen::Tuner)),
        KeyCode::Char('i') => app.console_focused = true,
        KeyCode::Tab => app.bottom_tab_mode = (app.bottom_tab_mode + 1) % 2,
        KeyCode::Char('g') => {
            app.show_gpu_inspector = !app.show_gpu_inspector;
            app.show_sys_inspector = false;
        }
        KeyCode::Char('c') => {
            app.show_sys_inspector = !app.show_sys_inspector;
            app.show_gpu_inspector = false;
        }
        KeyCode::Char('/') => {
            app.is_searching = true;
            app.search_query.clear();
        }
        KeyCode::Char('h') => app.show_help = true,
        KeyCode::PageUp => app.scroll_logs_up(),
        KeyCode::PageDown => app.scroll_logs_down(),
        KeyCode::Esc => {
            app.show_gpu_inspector = false;
            app.show_sys_inspector = false;
        }

        KeyCode::Char('S') => return Some(Action::Service(ServiceVerb::Start)),
        KeyCode::Char('X') => return Some(Action::Service(ServiceVerb::Stop)),
        KeyCode::Char('R') => return Some(Action::Service(ServiceVerb::Restart)),
        KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            return Some(Action::KillSwitch);
        }
        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            return Some(Action::CrashDump);
        }

        _ => {}
    }
    None
}
