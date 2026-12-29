//! Tuner keys: page and field moves, value changes, and the actions they ask for.
use crate::model::controls::{PAGES, Range, step_value};
use crate::model::params::Kind;
use crate::model::views::{ControlView, ValueKind};
use crate::tui::action::{Action, Fetch};
use crate::tui::state::{App, Screen};
use crossterm::event::{KeyCode, KeyEvent};

pub fn on_key(app: &mut App, key: &KeyEvent) -> Option<Action> {
    if app.panels.tuner.naming.is_some() {
        return name_key(app, key);
    }
    let tuner = &mut app.panels.tuner;
    match key.code {
        KeyCode::Esc | KeyCode::Char('t') | KeyCode::Char('q') => app.screen = Screen::Overview,
        KeyCode::Tab => {
            tuner.page = (tuner.page + 1) % PAGES.len();
            tuner.selected = 0;
        }
        KeyCode::Up => tuner.selected = tuner.selected.saturating_sub(1),
        KeyCode::Down => {
            let last = tuner.page_controls().len().saturating_sub(1);
            tuner.selected = (tuner.selected + 1).min(last);
        }
        KeyCode::Left => change(app, Some(false)),
        KeyCode::Right => change(app, Some(true)),
        KeyCode::Delete | KeyCode::Backspace => change(app, None),
        KeyCode::Enter => return apply(app),
        KeyCode::Char('b') => match blocked(app) {
            Some(why) => app.panels.tuner.say(vec![why]),
            None => app.panels.tuner.naming = Some(String::new()),
        },
        KeyCode::Char('p') => return next_profile(app),
        KeyCode::PageDown => {
            tuner.message_scroll = tuner.message_scroll.saturating_add(MESSAGE_PAGE)
        }
        KeyCode::PageUp => tuner.message_scroll = tuner.message_scroll.saturating_sub(MESSAGE_PAGE),
        KeyCode::Char('r') => return Some(Action::Fetch(Fetch::Tuner(tuner.wanted.clone()))),
        _ => {}
    }
    None
}

/// Lines one PgUp or PgDn moves the messages.
const MESSAGE_PAGE: usize = 2;

/// Why nothing can be changed now.
fn blocked(app: &App) -> Option<String> {
    match app.panels.tuner.view() {
        None => Some("no answer from the daemon yet".into()),
        Some(v) if v.profile.is_none() => Some("there is no profile to change".into()),
        Some(v) => v.read_only.clone(),
    }
}

fn kind_of(c: &ControlView) -> Kind {
    match c.kind {
        ValueKind::Int => Kind::Int {
            min: c.min.unwrap_or(0),
            max: c.max.unwrap_or(i64::MAX),
        },
        ValueKind::Float => Kind::Float,
        ValueKind::Bool => Kind::Bool,
        ValueKind::Enum => Kind::Enum,
        ValueKind::Path => Kind::Path,
        ValueKind::List => Kind::List,
    }
}

/// One step of the selected control; `None` sets it back to the default.
fn change(app: &mut App, up: Option<bool>) {
    if let Some(why) = blocked(app) {
        app.panels.tuner.say(vec![why]);
        return;
    }
    let tuner = &mut app.panels.tuner;
    let Some(c) = tuner.selected_control().cloned() else {
        return;
    };
    if !c.enabled {
        let why = c.reason.unwrap_or_else(|| "not supported".into());
        tuner.say(vec![format!("{}: {why}", c.param)]);
        return;
    }
    let range = Range {
        kind: kind_of(&c),
        step: c.step,
        choices: &c.choices,
    };
    let next = up.and_then(|up| step_value(range, tuner.value(&c), up));
    tuner.messages.clear();
    tuner.set(&c.param, next);
}

/// Enter: ask to apply the unsaved edits. The confirmation and the call are not made here.
fn apply(app: &mut App) -> Option<Action> {
    if let Some(why) = blocked(app) {
        app.panels.tuner.say(vec![why]);
        return None;
    }
    let tuner = &mut app.panels.tuner;
    if let Some(profile) = &tuner.waiting {
        let why = format!(
            "an apply of {profile} still waits for the daemon; press Enter again after its answer"
        );
        tuner.say(vec![why]);
        return None;
    }
    let params = tuner.to_send();
    if params.is_empty() {
        tuner.say(vec!["nothing changed".into()]);
        return None;
    }
    let view = tuner.view()?;
    let restart = view.restarts_on_change
        || view
            .controls
            .iter()
            .any(|c| params.contains_key(&c.param) && c.scope == "runtime_restart");
    Some(Action::ApplyTuner {
        profile: view.profile.clone()?,
        resident: view.resident,
        restart,
        params,
    })
}

/// `p`: the next profile. Unsaved edits belong to the one that is left.
fn next_profile(app: &mut App) -> Option<Action> {
    let tuner = &mut app.panels.tuner;
    let view = tuner.view()?;
    let at = view
        .profiles
        .iter()
        .position(|p| Some(p) == view.profile.as_ref())?;
    let next = view.profiles.get((at + 1) % view.profiles.len())?.clone();
    tuner.wanted = Some(next);
    tuner.edits.clear();
    tuner.messages.clear();
    tuner.view = None;
    Some(Action::Fetch(Fetch::Tuner(tuner.wanted.clone())))
}

/// Typing the ID of a derived baseline.
fn name_key(app: &mut App, key: &KeyEvent) -> Option<Action> {
    let tuner = &mut app.panels.tuner;
    let name = tuner.naming.as_mut()?;
    match key.code {
        KeyCode::Char(c) if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') => {
            name.push(c);
        }
        KeyCode::Backspace => {
            name.pop();
        }
        KeyCode::Esc => tuner.naming = None,
        KeyCode::Enter if !name.is_empty() => {
            let new_id = tuner.naming.take()?;
            let profile = tuner.view()?.profile.clone()?;
            return Some(Action::DeriveBaseline { profile, new_id });
        }
        _ => {}
    }
    None
}
