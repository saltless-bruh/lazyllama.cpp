//! The F-key screens added in P3 (REQ-TUI-003): F6 Processes (today's two inspectors as one
//! screen) and F7 Logs (the log pane, full height). F1 Overview is today's dashboard.
use super::modes::{dashboard, inspectors};
use super::state::App;
use super::widgets::footer;
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout},
};

pub fn render_processes(f: &mut Frame, app: &mut App) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(50),
            Constraint::Min(0),
            Constraint::Length(3),
        ])
        .split(f.area());
    inspectors::panel::render_cpu(f, rows[0], app);
    inspectors::panel::render_gpu(f, rows[1], app);
    footer::render(f, rows[2]);
}

pub fn render_logs(f: &mut Frame, app: &mut App) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(0), Constraint::Length(3)])
        .split(f.area());
    dashboard::panel::render_logs(f, rows[0], app);
    footer::render(f, rows[1]);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::super::keys::route_key;
    use super::super::state::Screen;
    use crate::ui::tests::fixture;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::{Terminal, backend::TestBackend};

    fn render(app: &mut crate::app::App) -> String {
        let mut t = Terminal::new(TestBackend::new(100, 30)).unwrap();
        t.draw(|f| crate::tui::draw(f, app)).unwrap();
        format!("{}", t.backend())
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// Verifies: REQ-TUI-001/AC2, REQ-DMN-007/AC2, REQ-TUI-009/AC1
    #[test]
    fn offline_screen_lists_endpoints() {
        let mut app = fixture();
        app.offline = Some(vec![
            "unix:/run/user/1000/lazyllama/lazyllama.sock".into(),
            "http://127.0.0.1:8765".into(),
        ]);
        insta::assert_snapshot!(render(&mut app));
    }

    /// Verifies: REQ-TUI-001/AC2
    #[test]
    fn offline_screen_does_not_say_to_start_a_daemon_that_is_there() {
        let mut app = fixture();
        for said in [
            "the daemon at unix:/s did not answer within 10 s",
            "the answer of the daemon at unix:/s could not be read: cut",
        ] {
            app.offline = Some(vec![said.into()]);
            let screen = render(&mut app);
            assert!(!screen.contains("Start it with"), "{screen}");
            assert!(
                screen.contains("journalctl --user -u lazyllama"),
                "{screen}"
            );
        }
    }

    /// Verifies: REQ-TUI-003/AC1, REQ-TUI-009/AC1
    #[test]
    fn f6_processes_screen() {
        let mut app = fixture();
        route_key(&mut app, &key(KeyCode::F(6)));
        insta::assert_snapshot!(render(&mut app));
    }

    /// Verifies: REQ-TUI-003/AC1, REQ-TUI-009/AC1
    #[test]
    fn f7_logs_screen() {
        let mut app = fixture();
        for i in 0..40 {
            app.add_log(format!(">>> line {i}"));
        }
        route_key(&mut app, &key(KeyCode::F(7)));
        insta::assert_snapshot!(render(&mut app));
    }

    /// Verifies: REQ-TUI-005/AC1
    #[test]
    fn fkeys_switch_screens() {
        let mut app = fixture();
        route_key(&mut app, &key(KeyCode::F(6)));
        assert_eq!(app.screen, Screen::Processes);
        route_key(&mut app, &key(KeyCode::F(7)));
        assert_eq!(app.screen, Screen::Logs);
        route_key(&mut app, &key(KeyCode::Esc));
        assert_eq!(app.screen, Screen::Overview);
        route_key(&mut app, &key(KeyCode::F(6)));
        route_key(&mut app, &key(KeyCode::F(1)));
        assert_eq!(app.screen, Screen::Overview);
        assert!(!app.show_gpu_inspector && !app.show_sys_inspector);
        assert!(!app.should_quit);
    }

    /// Verifies: REQ-TUI-001/AC2
    #[test]
    fn offline_tui_only_quits() {
        let mut app = fixture();
        app.offline = Some(vec!["x".into()]);
        assert!(
            route_key(
                &mut app,
                &KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL)
            )
            .is_none()
        );
        assert!(route_key(&mut app, &key(KeyCode::Char('q'))).is_none());
        assert!(app.should_quit);
    }
}
