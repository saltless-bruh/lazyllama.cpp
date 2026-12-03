//! Key classification for the process inspectors (REQ-TUI-010/AC1): `x`/`Delete` terminate
//! (SIGTERM), `X` kills after confirmation (SIGKILL). Found at G1 D3: terminals may report
//! Shift+x either as the uppercase `X` or as `x` with a SHIFT modifier — both mean kill.
use crate::process::Target;
use crate::tui::action::Action;
use crate::tui::state::{App, ProcPane};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcKey {
    Up,
    Down,
    /// SIGTERM the selected PID (`x` or `Delete`).
    Terminate,
    /// Arm the SIGKILL confirmation (`X`, or `x` + SHIFT).
    Kill,
    /// Close the inspector (`Esc`, `q`, or the pane's own toggle letter).
    Close,
    Other,
}

/// `close_char` is the letter that toggled this pane open (`g` for GPU, `c` for CPU).
pub fn classify(key: &KeyEvent, close_char: char) -> ProcKey {
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let ctrl_or_alt = key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    match key.code {
        KeyCode::Up => ProcKey::Up,
        KeyCode::Down => ProcKey::Down,
        KeyCode::Esc => ProcKey::Close,
        KeyCode::Char('X') if !ctrl_or_alt => ProcKey::Kill,
        KeyCode::Char('x') if shift && !ctrl_or_alt => ProcKey::Kill,
        KeyCode::Char('x') if !ctrl_or_alt => ProcKey::Terminate,
        KeyCode::Delete => ProcKey::Terminate,
        KeyCode::Char('q') => ProcKey::Close,
        KeyCode::Char(c) if c == close_char && !ctrl_or_alt => ProcKey::Close,
        _ => ProcKey::Other,
    }
}

/// Keys while the GPU or CPU/RAM inspector is open (v0.2.0 `main.rs` key arm). `X` only arms
/// the SIGKILL confirmation; `x`/Delete become `Action::Terminate`.
pub fn on_key(app: &mut App, key: &KeyEvent) -> Option<Action> {
    let (pane, close_char) = if app.show_gpu_inspector {
        (ProcPane::Gpu, 'g')
    } else {
        (ProcPane::Sys, 'c')
    };
    match classify(key, close_char) {
        ProcKey::Close => {
            if app.show_gpu_inspector {
                app.show_gpu_inspector = false;
            } else {
                app.show_sys_inspector = false;
            }
        }
        ProcKey::Up => app.move_proc_cursor(pane, false),
        ProcKey::Down => app.move_proc_cursor(pane, true),
        ProcKey::Terminate => {
            // the PID the operator selected, found in the current rows (not a list index)
            return app.selected_proc(pane).cloned().map(Action::Terminate);
        }
        ProcKey::Kill => {
            if let Some(info) = app.selected_proc(pane).cloned() {
                app.confirm_line = Some(format!("SIGKILL {} ({})? [y/N]", info.pid, info.name));
                app.pending_kill = Some(Target::select(&info));
            }
        }
        ProcKey::Other => {}
    }
    None
}
