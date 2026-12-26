//! Key routing. The precedence is the one `main.rs` had at v0.2.0 (its `Event::Key` arm):
//! pending kill confirm, the F2-F4 and F7 screens, inspectors, console (hot-swap deck vs input line), help,
//! search, dashboard.
use super::action::Action;
use super::disruption;
use super::modes::{console, dashboard, help, hotswap, inspectors, models, runtime, search, tuner};
use super::state::{App, Screen};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Offline: only quitting works (nothing can be sent). Then the F-keys (REQ-TUI-003), the F7
/// screen's own keys, and the v0.2 precedence below.
pub fn route_key(app: &mut App, key: &KeyEvent) -> Option<Action> {
    if app.offline.is_some() {
        let ctrl_c =
            key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::Char('q') || ctrl_c {
            app.should_quit = true;
        }
        return None;
    }
    if let Some(held) = app.pending_disruption.take() {
        return disruption::answer(app, held, key);
    }
    if app.pending_kill.is_none() {
        match key.code {
            KeyCode::F(1) => {
                app.screen = Screen::Overview;
                app.show_gpu_inspector = false;
                app.show_sys_inspector = false;
                return None;
            }
            KeyCode::F(2) => return Some(app.open_screen(Screen::Runtime)),
            KeyCode::F(3) => return Some(app.open_screen(Screen::Models)),
            KeyCode::F(4) => return Some(app.open_screen(Screen::Tuner)),
            KeyCode::F(6) => {
                app.screen = Screen::Processes;
                app.show_sys_inspector = true;
                app.show_gpu_inspector = false;
                return None;
            }
            KeyCode::F(7) => {
                app.screen = Screen::Logs;
                return None;
            }
            _ => {}
        }
        if app.screen == Screen::Logs {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => app.screen = Screen::Overview,
                KeyCode::PageUp | KeyCode::Up => app.scroll_logs_up(),
                KeyCode::PageDown | KeyCode::Down => app.scroll_logs_down(),
                _ => {}
            }
            return None;
        }
        let own = match app.screen {
            Screen::Runtime => Some(runtime::keys::on_key(app, key)),
            Screen::Models => Some(models::keys::on_key(app, key)),
            Screen::Tuner => Some(tuner::keys::on_key(app, key)),
            Screen::Overview | Screen::Processes | Screen::Logs => None,
        };
        if let Some(action) = own {
            return action.map(|a| disruption::hold(app, a));
        }
    }
    let action = route_v02(app, key);
    if app.screen == Screen::Processes && !app.show_gpu_inspector && !app.show_sys_inspector {
        app.screen = Screen::Overview;
    }
    action.map(|a| disruption::hold(app, a))
}

fn route_v02(app: &mut App, key: &KeyEvent) -> Option<Action> {
    if let Some(target) = app.pending_kill.take() {
        // --- SIGKILL confirmation: only `y` proceeds (REQ-PROC-003/AC2) ---
        app.confirm_line = None;
        if key.code == KeyCode::Char('y') {
            return Some(Action::ConfirmKill(target));
        }
        app.add_log(">>> PROCESS: kill cancelled".to_string());
        None
    } else if app.show_gpu_inspector || app.show_sys_inspector {
        inspectors::keys::on_key(app, key)
    } else if app.console_focused {
        if app.bottom_tab_mode == 1 {
            hotswap::keys::on_key(app, key)
        } else {
            console::keys::on_key(app, key)
        }
    } else if app.show_help {
        help::keys::on_key(app, key)
    } else if app.is_searching {
        search::keys::on_key(app, key)
    } else {
        dashboard::keys::on_key(app, key)
    }
}

#[cfg(test)]
mod tests {
    // tests may unwrap: a panic is the failure signal (REQ-CI-007 scopes the deny to non-test code)
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::events::{Event, ViewReply};
    use crate::process::ProcessInfo;
    use crate::tui::action::{Fetch, ServiceVerb};
    use crate::tui::events::apply_event;
    use crate::ui::tests::{tuner_fixture, tuner_view};
    use crossterm::event::KeyModifiers;

    /// Same constructor values as `ui::tests::fixture`; history is reset because `App::new`
    /// reads it from XDG state.
    fn app() -> App {
        let mut app = App::new(
            "Fixture CPU 8-Core".into(),
            16,
            32.0,
            "Fixture GPU 12GB".into(),
            12.0,
            true,
            "127.0.0.1".into(),
            8080,
            "llama-router".into(),
            33,
            8192,
        );
        app.console_history = Vec::new();
        app.history_index = 0;
        app.available_models = vec!["A_STD".into(), "A_FOCUS".into(), "B".into()];
        app.active_model = "A_STD".into();
        app.hot_swap_state.select(Some(0));
        app
    }

    fn proc(pid: u32, name: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            name: name.into(),
            memory_bytes: 1,
            gpu_memory_bytes: None,
            gpu_memory_reason: None,
            command: None,
            start_time_ticks: 1,
            uid: 1000,
        }
    }

    fn press(app: &mut App, code: KeyCode) -> Option<Action> {
        route_key(app, &KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn ctrl(app: &mut App, c: char) -> Option<Action> {
        route_key(app, &KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
    }

    /// GPU inspector open with row 4242 selected.
    fn inspector_app() -> App {
        let mut app = app();
        app.gpu_processes = vec![proc(4242, "llama-server")];
        app.show_gpu_inspector = true;
        app.move_proc_cursor(crate::tui::state::ProcPane::Gpu, true);
        app
    }

    /// Verifies: REQ-ARCH-007/AC1 — 5a04cbe main.rs:607-611 (`q` on the dashboard quits)
    #[test]
    fn route_key_dashboard_q_quits() {
        let mut app = app();
        assert!(press(&mut app, KeyCode::Char('q')).is_none());
        assert!(app.should_quit);
    }

    /// A disruptive key arms the action; `y` carries it out (REQ-TUI-013).
    fn confirmed(app: &mut App, asked: Option<Action>) -> Option<Action> {
        let Some(Action::AskRequests(prompt)) = asked else {
            panic!("the action did not ask first");
        };
        let counts = Some(crate::proxy::RequestCounts {
            active: 0,
            queued: 0,
        });
        let reply = crate::events::Event::Requests { prompt, counts };
        crate::tui::events::apply_event(app, reply);
        press(app, KeyCode::Char('y'))
    }

    /// Verifies: REQ-ARCH-007/AC1 — 5a04cbe main.rs:627 (`X` with nothing open stops the service)
    #[test]
    fn route_key_dashboard_upper_x_stops_service() {
        let mut app = app();
        let asked = press(&mut app, KeyCode::Char('X'));
        assert!(matches!(
            confirmed(&mut app, asked),
            Some(Action::Service(ServiceVerb::Stop))
        ));
    }

    /// Verifies: REQ-ARCH-007/AC1 — 5a04cbe main.rs:370-372 (inspector `X` arms SIGKILL)
    #[test]
    fn route_key_inspector_upper_x_arms_kill_not_service_stop() {
        let mut app = inspector_app();
        assert!(press(&mut app, KeyCode::Char('X')).is_none());
        assert_eq!(
            app.confirm_line.as_deref(),
            Some("SIGKILL 4242 (llama-server)? [y/N]")
        );
        assert!(app.pending_kill.is_some());
    }

    /// Verifies: REQ-ARCH-007/AC1 — 5a04cbe main.rs:359-362 (`y` confirms the pending kill)
    #[test]
    fn route_key_pending_kill_y_confirms() {
        let mut app = inspector_app();
        press(&mut app, KeyCode::Char('X'));
        assert!(matches!(
            press(&mut app, KeyCode::Char('y')),
            Some(Action::ConfirmKill(_))
        ));
        assert!(app.pending_kill.is_none());
        assert!(app.confirm_line.is_none());
    }

    /// Verifies: REQ-ARCH-007/AC1 — 5a04cbe main.rs:362-363 (any other key cancels the kill)
    #[test]
    fn route_key_pending_kill_other_key_cancels() {
        let mut app = inspector_app();
        press(&mut app, KeyCode::Char('X'));
        assert!(press(&mut app, KeyCode::Char('n')).is_none());
        assert!(app.pending_kill.is_none());
        assert!(app.confirm_line.is_none());
        assert!(app.logs.back().unwrap().contains("kill cancelled"));
    }

    /// Verifies: REQ-ARCH-007/AC1 — 5a04cbe main.rs:366-368 (`x` terminates the selected PID)
    #[test]
    fn route_key_inspector_x_terminates_selected() {
        let mut app = inspector_app();
        match press(&mut app, KeyCode::Char('x')) {
            Some(Action::Terminate(p)) => assert_eq!(p.pid, 4242),
            _ => panic!("expected Terminate"),
        }
    }

    /// Verifies: REQ-ARCH-007/AC1 — 5a04cbe main.rs:594-597 (`q` closes help, does not quit)
    #[test]
    fn route_key_help_q_closes_help_without_quitting() {
        let mut app = app();
        app.show_help = true;
        assert!(press(&mut app, KeyCode::Char('q')).is_none());
        assert!(!app.show_help);
        assert!(!app.should_quit);
    }

    /// Verifies: REQ-TUI-005/AC1, REQ-TUI-004/AC4
    #[test]
    fn route_key_tuner_tab_cycles_pages_and_resets_selection() {
        let mut app = tuner_fixture(None);
        app.panels.tuner.page = 3;
        app.panels.tuner.selected = 2;
        press(&mut app, KeyCode::Tab);
        assert_eq!((app.panels.tuner.page, app.panels.tuner.selected), (0, 0));
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.panels.tuner.page, 1);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::Overview);
    }

    /// Verifies: REQ-TUI-004/AC3, REQ-TUI-013/AC1
    #[test]
    fn route_key_tuner_enter_applies_only_the_changed_params_after_y() {
        let mut app = tuner_fixture(None);
        assert!(press(&mut app, KeyCode::Enter).is_none(), "nothing changed");
        press(&mut app, KeyCode::Right); // ngl 33 -> 34
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Delete); // ctx_size -> default
        let asked = press(&mut app, KeyCode::Enter);
        match confirmed(&mut app, asked) {
            Some(Action::ApplyTuner {
                profile,
                params,
                resident,
            }) => {
                assert_eq!((profile.as_str(), resident), ("A_STD", true));
                let got: Vec<_> = params.into_iter().collect();
                assert_eq!(
                    got,
                    [
                        ("ctx_size".to_string(), None),
                        ("ngl".to_string(), Some(34.into()))
                    ]
                );
            }
            _ => panic!("expected ApplyTuner"),
        }
    }

    /// Verifies: REQ-TUI-004/AC3
    #[test]
    fn route_key_tuner_read_only_refuses_every_change_with_the_reason() {
        let why = "read-only: a v1 config; run `lazyllama config migrate` first";
        let mut app = tuner_fixture(Some(why));
        for code in [
            KeyCode::Right,
            KeyCode::Delete,
            KeyCode::Enter,
            KeyCode::Char('b'),
        ] {
            app.panels.tuner.messages.clear();
            assert!(press(&mut app, code).is_none(), "{code:?}");
            assert_eq!(app.panels.tuner.messages, [why], "{code:?}");
        }
        assert!(app.panels.tuner.edits.is_empty());
        assert!(app.panels.tuner.naming.is_none());
        assert!(app.pending_disruption.is_none());
    }

    /// Verifies: REQ-TUI-004/AC2
    #[test]
    fn route_key_tuner_a_disabled_control_does_not_change() {
        let mut app = tuner_fixture(None);
        app.panels.tuner.page = 2; // draft_model is first and not supported
        press(&mut app, KeyCode::Right);
        assert!(app.panels.tuner.edits.is_empty());
        assert!(app.panels.tuner.messages[0].contains("draft_model capability"));
    }

    /// Verifies: REQ-PROF-006/AC1, REQ-PROF-006/AC2
    #[test]
    fn route_key_tuner_derives_a_baseline_and_lists_what_stayed_on() {
        let mut app = tuner_fixture(None);
        press(&mut app, KeyCode::Char('b'));
        for c in "A-bx".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        press(&mut app, KeyCode::Backspace);
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            Some(Action::DeriveBaseline { profile, new_id })
                if profile == "A_STD" && new_id == "A-b"
        ));
        app.apply_view(ViewReply::Derived(Ok(serde_json::json!({
            "profile": "A_STD", "derived": "A-b",
            "not_expressed": [{ "param": "async_cpu", "reason": "not listed" }],
        }))));
        let said = app.panels.tuner.messages.join("\n");
        assert!(said.contains("NOT switched off"), "{said}");
        assert!(said.contains("async_cpu: not listed"), "{said}");
    }

    /// Verifies: REQ-TUI-003/AC1, REQ-TUI-005/AC1
    #[test]
    fn the_screens_fetch_when_opened_on_r_and_when_something_changed() {
        let mut app = app();
        for (code, screen, what) in [
            (KeyCode::F(2), Screen::Runtime, Fetch::Runtimes),
            (KeyCode::F(3), Screen::Models, Fetch::Models),
            (
                KeyCode::F(4),
                Screen::Tuner,
                Fetch::Tuner(Some("A_STD".into())),
            ),
        ] {
            for key in [code, KeyCode::Char('r')] {
                assert!(matches!(press(&mut app, key), Some(Action::Fetch(f)) if f == what));
                assert_eq!(app.screen, screen);
            }
            assert_eq!(app.take_refetch(), None, "nothing changed yet");
            apply_event(&mut app, Event::LogLine("a line".into()));
            assert_eq!(app.take_refetch(), None);
            apply_event(
                &mut app,
                Event::LogLine("config reloaded: revision 2".into()),
            );
            assert_eq!(app.take_refetch(), Some(what));
        }
        press(&mut app, KeyCode::F(1));
        apply_event(&mut app, Event::ActiveModelSet("B".into()));
        assert_eq!(app.take_refetch(), None, "the dashboard fetches nothing");
        assert!(matches!(
            press(&mut app, KeyCode::Char('t')),
            Some(Action::Fetch(Fetch::Tuner(_)))
        ));
        assert_eq!(app.screen, Screen::Tuner);
    }

    /// Verifies: REQ-TUI-004/AC3, REQ-ERR-005/AC1
    #[test]
    fn a_refused_apply_is_shown_and_logged_and_a_late_view_is_dropped() {
        let mut app = tuner_fixture(None);
        press(&mut app, KeyCode::Right);
        app.apply_view(ViewReply::Applied(Err("written but NOT applied".into())));
        assert_eq!(app.panels.tuner.messages, ["written but NOT applied"]);
        assert!(app.logs.back().unwrap().contains("TUNER ERROR: written"));
        assert_eq!(app.panels.tuner.edits.len(), 1, "the edit is kept");
        press(&mut app, KeyCode::Char('p')); // now asks for B
        app.apply_view(ViewReply::Tuner {
            asked: Some("A_STD".into()),
            result: Ok(tuner_view(None)),
        });
        assert!(app.panels.tuner.view.is_none(), "a late answer for A_STD");
    }

    /// Verifies: REQ-ARCH-007/AC1 — 5a04cbe main.rs:573-583 (Enter sends, history capped at 10)
    #[test]
    fn route_key_console_enter_sends_payload_and_records_history() {
        let mut app = app();
        app.console_focused = true;
        app.bottom_tab_mode = 0;
        for i in 0..12 {
            app.console_input = format!("payload {i}");
            match press(&mut app, KeyCode::Enter) {
                Some(Action::Interrogate(p)) => assert_eq!(p, format!("payload {i}")),
                _ => panic!("expected Interrogate"),
            }
        }
        assert_eq!(app.console_history.len(), 10);
        assert_eq!(app.console_history.last().unwrap(), "payload 11");
        assert_eq!(app.history_index, 10);
        assert_eq!(app.last_api_result, "Sending payload...");
    }

    /// Verifies: REQ-ARCH-007/AC1 — 5a04cbe main.rs:487-531 (hot-swap Enter picks the selected model)
    #[test]
    fn route_key_hotswap_enter_hot_swaps_selected_model() {
        let mut app = app();
        app.console_focused = true;
        app.bottom_tab_mode = 1;
        press(&mut app, KeyCode::Down);
        let asked = press(&mut app, KeyCode::Enter);
        match confirmed(&mut app, asked) {
            Some(Action::HotSwap(m)) => assert_eq!(m, "A_FOCUS"),
            _ => panic!("expected HotSwap"),
        }
        assert_eq!(app.active_model, "A_FOCUS");
        assert_eq!(app.current_ngl, 99);
        assert!(!app.console_focused);
    }

    /// Verifies: REQ-ARCH-007/AC1 — 5a04cbe main.rs:598-604 (typing and Backspace edit the query)
    #[test]
    fn route_key_search_typing_and_backspace_edit_query() {
        let mut app = app();
        press(&mut app, KeyCode::Char('/'));
        assert!(app.is_searching);
        press(&mut app, KeyCode::Char('a'));
        press(&mut app, KeyCode::Char('b'));
        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.search_query, "a");
        press(&mut app, KeyCode::Enter);
        assert!(!app.is_searching);
    }

    /// Verifies: REQ-ARCH-007/AC1 — 5a04cbe main.rs:639,648 (Ctrl+K kill-switch, Ctrl+D crash dump)
    #[test]
    fn route_key_ctrl_k_is_kill_switch_and_ctrl_d_is_crash_dump() {
        let mut app = app();
        let asked = ctrl(&mut app, 'k');
        assert!(matches!(
            confirmed(&mut app, asked),
            Some(Action::KillSwitch)
        ));
        assert!(matches!(ctrl(&mut app, 'd'), Some(Action::CrashDump)));
    }
}
