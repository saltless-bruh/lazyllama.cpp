//! Confirmation of disruptive actions (REQ-TUI-013): a key that would interrupt or delay the
//! active requests only arms the action. The prompt shows the daemon's active and queued counts,
//! and only `y` carries the action out, once the counts are on screen (or could not be had).
use super::action::{Action, ServiceVerb};
use super::modes::hotswap;
use super::state::App;
use super::widgets::popup::centered_rect_absolute;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    style::{Color, Modifier, Style},
    widgets::{Block, Borders, Clear, Paragraph},
};

/// Popup size in cells; it fits the minimum 80x16 terminal.
const WIDTH: u16 = 60;
const HEIGHT: u16 = 7;

/// What the action does to requests, or `None` when it does nothing to them.
fn effect(action: &Action) -> Option<&'static str> {
    match action {
        Action::Service(ServiceVerb::Restart) => Some("Restart the runtime"),
        Action::Service(ServiceVerb::Stop) => Some("Stop the runtime"),
        Action::KillSwitch => Some("Emergency stop"),
        Action::HotSwap(_) => Some("Reload: swap the resident model"),
        Action::ApplyTuner {
            resident: Some(true),
            restart: false,
            ..
        } => Some("Apply and reload the model (waits for requests)"),
        Action::ApplyTuner {
            resident: Some(true),
            restart: true,
            ..
        } => Some("Apply and restart the runtime (waits for requests)"),
        Action::ApplyTuner { resident: None, .. } => {
            Some("Apply: may reload the model or restart the runtime")
        }
        Action::ApplyTuner { .. } => Some("Write the profile (no running model changes)"),
        Action::Service(ServiceVerb::Start)
        | Action::Terminate(_)
        | Action::ConfirmKill(_)
        | Action::Interrogate(_)
        | Action::CrashDump
        | Action::DeriveBaseline { .. }
        | Action::Fetch(_)
        | Action::AskRequests(_) => None,
    }
}

/// Hold a disruptive action until it is confirmed, and ask the daemon for the counts instead.
pub fn hold(app: &mut App, action: Action) -> Action {
    if effect(&action).is_none() {
        return action;
    }
    app.requests = None;
    app.prompt_stopped = false;
    app.prompt_mark = None;
    app.pending_disruption = Some(action);
    app.prompt += 1;
    Action::AskRequests(app.prompt)
}

/// The key that answers the prompt: `y` gives the held action back, anything else drops it.
pub fn answer(app: &mut App, held: Action, key: &KeyEvent) -> Option<Action> {
    if key.code != KeyCode::Char('y') {
        app.add_log(">>> CONFIRM: cancelled, nothing was changed".to_string());
        return None;
    }
    if app.requests.is_none() {
        // not answered yet: the operator has not seen what `y` would interrupt
        app.pending_disruption = Some(held);
        return None;
    }
    if let Action::HotSwap(model) = &held {
        hotswap::keys::lock_selection(app, model);
    }
    if let Action::ApplyTuner { profile, .. } = &held {
        app.panels.tuner.waiting = Some(profile.clone());
        app.panels.tuner.say(Vec::new());
    }
    Some(held)
}

/// The prompt over the dashboard, while an action is held.
pub fn render(f: &mut Frame, app: &App) {
    let Some(what) = app.pending_disruption.as_ref().and_then(effect) else {
        return;
    };
    // a count the daemon has not reported is `n/a`, never 0 (INV-18)
    let count = |n: Option<usize>| n.map_or("n/a".to_string(), |n| n.to_string());
    let (stopped, extra) = if app.prompt_stopped {
        ("\nthe runtime is stopped", 1)
    } else {
        ("", 0)
    };
    let text = format!(
        "\n{what}?\nrequests: {} active, {} queued{stopped}\n\nProceed? [y/N]",
        count(app.requests.flatten().map(|r| r.active)),
        count(app.requests.flatten().map(|r| r.queued)),
    );
    let area = centered_rect_absolute(WIDTH, HEIGHT + extra, f.area());
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(text)
            .alignment(ratatui::layout::Alignment::Center)
            .block(
                Block::default()
                    .title(" CONFIRM ")
                    .borders(Borders::ALL)
                    .style(
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD),
                    ),
            ),
        area,
    );
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use crate::events::{Event, ViewReply};
    use crate::proxy::RequestCounts;
    use crate::tui::action::{Action, ServiceVerb};
    use crate::tui::events::apply_event;
    use crate::tui::keys::route_key;
    use crate::tui::state::{App, Screen};
    use crate::ui::tests::{fixture, tuner_view};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::{Terminal, backend::TestBackend};

    fn press(app: &mut App, code: KeyCode) -> Option<Action> {
        route_key(app, &KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn render(app: &mut App) -> String {
        let mut t = Terminal::new(TestBackend::new(100, 30)).unwrap();
        t.draw(|f| crate::tui::draw(f, app)).unwrap();
        format!("{}", t.backend())
    }

    fn runs(a: &Option<Action>) -> bool {
        matches!(
            a,
            Some(
                Action::Service(_)
                    | Action::KillSwitch
                    | Action::HotSwap(_)
                    | Action::ApplyTuner { .. }
            )
        )
    }

    fn counts(active: usize, queued: usize) -> RequestCounts {
        RequestCounts { active, queued }
    }

    /// The daemon's answer to the question `asked`.
    fn reply(app: &mut App, asked: &Option<Action>, counts: Option<RequestCounts>) {
        let Some(Action::AskRequests(prompt)) = asked else {
            panic!("no counts were asked for");
        };
        let prompt = *prompt;
        apply_event(app, Event::Requests { prompt, counts });
    }

    /// Verifies: REQ-TUI-013/AC1
    #[test]
    fn a_late_reply_never_fills_another_prompt() {
        let mut app = fixture();
        let first = press(&mut app, KeyCode::Char('R'));
        press(&mut app, KeyCode::Char('n'));
        let second = press(&mut app, KeyCode::Char('X'));
        reply(&mut app, &first, Some(counts(7, 7)));
        assert!(!render(&mut app).contains("7 active"), "a stale count");
        assert!(!runs(&press(&mut app, KeyCode::Char('y'))), "ran blind");
        reply(&mut app, &second, Some(counts(0, 0)));
        assert!(runs(&press(&mut app, KeyCode::Char('y'))));
    }

    /// Verifies: REQ-TUI-013/AC1
    #[test]
    fn y_runs_after_the_count_request_failed_and_the_prompt_says_n_a() {
        let mut app = fixture();
        let asked = press(&mut app, KeyCode::Char('R'));
        reply(&mut app, &asked, None);
        assert!(render(&mut app).contains("n/a active"));
        assert!(runs(&press(&mut app, KeyCode::Char('y'))));
    }

    /// Verifies: REQ-TUI-013/AC1
    #[test]
    fn disruptive_action_shows_counts_and_confirms() {
        let mut app = fixture();
        let asked = press(&mut app, KeyCode::Char('R'));
        assert!(!runs(&asked), "a restart must wait for the confirmation");
        reply(&mut app, &asked, Some(counts(2, 1)));
        let screen = render(&mut app);
        assert!(
            screen.contains("2 active") && screen.contains("1 queued"),
            "{screen}"
        );
        insta::assert_snapshot!(screen);
        assert!(matches!(
            press(&mut app, KeyCode::Char('y')),
            Some(Action::Service(ServiceVerb::Restart))
        ));
        assert!(!render(&mut app).contains("2 active"), "the prompt closes");
    }

    /// A disruptive key, with what brings the app to the place where it means that.
    type Case = (&'static str, fn(&mut App), KeyEvent);

    /// Verifies: REQ-TUI-013/AC1
    #[test]
    fn every_disruptive_key_asks_first_and_any_other_key_cancels() {
        let setups: [Case; 5] = [
            (
                "restart",
                |_| {},
                KeyEvent::new(KeyCode::Char('R'), KeyModifiers::NONE),
            ),
            (
                "stop",
                |_| {},
                KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE),
            ),
            (
                "emergency stop",
                |_| {},
                KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
            ),
            (
                "model reload",
                |a| {
                    a.console_focused = true;
                    a.bottom_tab_mode = 1;
                    a.hot_swap_state.select(Some(1));
                },
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            ),
            (
                "tuner apply",
                |a| {
                    a.open_screen(Screen::Tuner);
                    a.apply_view(ViewReply::Tuner {
                        asked: Some("A".into()),
                        result: Ok(tuner_view(None)),
                    });
                    a.panels.tuner.set("ctx_size", None);
                },
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            ),
        ];
        for (name, setup, key) in setups {
            let mut app = fixture();
            app.available_models = vec!["A".into(), "B".into()];
            app.active_model = "A".into();
            setup(&mut app);
            let asked = route_key(&mut app, &key);
            assert!(!runs(&asked), "{name} ran without confirmation");
            // counts not reported yet: shown as n/a, never as 0 (INV-18)
            let screen = render(&mut app);
            assert!(
                screen.contains("n/a active") && screen.contains("[y/N]"),
                "{name}: {screen}"
            );
            let after = press(&mut app, KeyCode::Char('n'));
            assert!(!runs(&after), "{name} ran after a cancel");
            assert_eq!(app.active_model, "A", "{name}: a cancel changes nothing");
            assert!(
                !render(&mut app).contains("[y/N]"),
                "{name}: the prompt closes"
            );
            assert!(
                !runs(&press(&mut app, KeyCode::Char('y'))),
                "{name}: y after cancel"
            );
        }
    }

    /// Verifies: REQ-TUI-013/AC1
    #[test]
    fn y_does_nothing_until_the_counts_are_shown() {
        let mut app = fixture();
        press(&mut app, KeyCode::Char('R'));
        assert!(!runs(&press(&mut app, KeyCode::Char('y'))), "ran blind");
        assert!(render(&mut app).contains("[y/N]"), "the prompt stays");
    }
}
