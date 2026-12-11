//! Snapshot tests for the TUI. The module path crate::ui::tests pins the .snap file names (insta names files <module>__<name>.snap); rendering lives in crate::tui.
pub use crate::tui::draw;
#[cfg(test)]
use crate::tui::modes::inspectors::panel::{process_bottom_line, process_row};

#[cfg(test)]
pub(crate) mod tests {
    // tests may unwrap: a panic is the failure signal (REQ-CI-007 scopes the deny to non-test code)
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::{draw, process_bottom_line, process_row};
    use crate::app::App;
    use crate::process::ProcessInfo;
    use ratatui::widgets::ListState;
    use ratatui::{Terminal, backend::TestBackend};
    use std::collections::HashMap;

    /// Fixed data; every host-dependent field is overwritten (history is read from XDG state in App::new).
    pub(crate) fn fixture() -> App {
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
        app.vram_used = 6.5;
        app.ram_used = 12.25;
        app.cpu_history = (0..100).map(|i| (i * 7 % 100) as u64).collect();
        app.cpu_cores = (0..16).map(|i| (i * 6) as f32).collect();
        app.gpu_measured = true;
        app.gpu_temp = 55;
        app.gpu_power = "120W".into();
        app.gpu_util = "40%".into();
        app.vram_util = "54%".into();
        app.gpu_fan = "30%".into();
        app.gpu_clocks = "1800 MHz".into();
        let llama = ProcessInfo {
            pid: 4242,
            name: "llama-server".into(),
            memory_bytes: 9_500_000_000,
            gpu_memory_bytes: Some(6_100_000_000),
            gpu_memory_reason: None,
            command: Some("llama-server --port 8080".into()),
            start_time_ticks: 1,
            uid: 1000,
        };
        let me = ProcessInfo {
            pid: 4300,
            name: "lazyllama".into(),
            memory_bytes: 100_000_000,
            gpu_memory_bytes: None,
            gpu_memory_reason: Some("not a GPU process".into()),
            command: None,
            start_time_ticks: 2,
            uid: 1000,
        };
        app.gpu_processes = vec![llama.clone()];
        app.sys_processes = vec![llama, me];
        app.users = HashMap::from([(1000, "operator".to_string())]);
        app.swap_used = 0.5;
        app.swap_total = 8.0;
        app.sys_uptime = 3661;
        app.port_status = "Port 8080: LISTENING".into();
        app.available_models = vec!["A_STD".into(), "A_FOCUS".into(), "B".into()];
        app.active_model = "A_STD".into();
        app.hot_swap_state.select(Some(0));
        for line in ["router started", "model A_STD loaded", "request served"] {
            app.add_log(line.to_string());
        }
        app
    }

    /// Verifies: REQ-TUI-006/AC1, INV-18 — unmeasured GPU telemetry renders `n/a`, not zeros
    #[test]
    fn unmeasured_gpu_telemetry_renders_na_not_zero() {
        let mut app = fixture();
        app.gpu_measured = false;
        app.vram_used = 0.0;
        app.gpu_temp = 0;
        let screen = render(&mut app, 120, 40);
        assert!(screen.contains("n/a"), "GPU values must read n/a");
        assert!(!screen.contains("0.00 /"), "no fabricated 0.00 GB VRAM");
        assert!(!screen.contains("0°C"), "no fabricated 0 C");
    }

    fn render(app: &mut App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| draw(f, app)).unwrap();
        // Debug form = text lines + style runs (fg/bg/modifier), so color-only meaning is pinned too;
        // the Display form would capture text only.
        format!("{:?}", t.backend().buffer())
    }

    /// Verifies: REQ-MIG-005/AC1, REQ-TUI-009/AC1, REQ-MIG-007/AC3
    #[test]
    fn dashboard_with_interrogator_deck() {
        insta::assert_snapshot!("dashboard", render(&mut fixture(), 100, 30));
    }

    /// Verifies: REQ-MIG-005/AC1, REQ-TUI-009/AC1, REQ-MIG-007/AC3
    #[test]
    fn hot_swap_deck() {
        let mut app = fixture();
        app.bottom_tab_mode = 1;
        insta::assert_snapshot!("deck_hot_swap", render(&mut app, 100, 30));
    }

    /// Verifies: REQ-MIG-005/AC1, REQ-TUI-009/AC1, REQ-MIG-007/AC3
    #[test]
    fn tuner_pages() {
        for page in 0..3 {
            let mut app = fixture();
            app.show_tuner = true;
            app.tuner_page = page;
            let name = format!("tuner_page_{}", page + 1);
            insta::assert_snapshot!(name.as_str(), render(&mut app, 100, 30));
        }
    }

    /// Verifies: REQ-MIG-005/AC1, REQ-TUI-009/AC1, REQ-MIG-007/AC3
    #[test]
    fn gpu_and_cpu_inspectors() {
        let mut app = fixture();
        app.show_gpu_inspector = true;
        insta::assert_snapshot!("gpu_inspector", render(&mut app, 100, 30));
        let mut app = fixture();
        app.show_sys_inspector = true;
        insta::assert_snapshot!("cpu_inspector", render(&mut app, 100, 30));
    }

    /// Verifies: REQ-TUI-010/AC1, REQ-PROC-003/AC2
    #[test]
    fn cpu_inspector_confirm() {
        let mut app = fixture();
        app.show_sys_inspector = true;
        app.sys_proc_state.select(Some(0));
        app.confirm_line = Some("SIGKILL 4242 (llama-server)? [y/N]".into());
        insta::assert_snapshot!("cpu_inspector_confirm", render(&mut app, 100, 30));
    }

    /// Verifies: REQ-TUI-010/AC1
    #[test]
    fn footer_shows_confirm_then_command_then_keys() {
        let mut app = fixture();
        let mut state = ListState::default();
        let rows = app.sys_processes.clone();
        assert_eq!(
            process_bottom_line(&app, &rows, &state),
            "[Up/Dn] Target | [x] Term | [X] Kill"
        );
        state.select(Some(0));
        assert_eq!(
            process_bottom_line(&app, &rows, &state),
            "llama-server --port 8080"
        );
        state.select(Some(1)); // no command known
        assert_eq!(
            process_bottom_line(&app, &rows, &state),
            "[Up/Dn] Target | [x] Term | [X] Kill"
        );
        app.confirm_line = Some("SIGKILL 4242 (llama-server)? [y/N]".into());
        assert_eq!(
            process_bottom_line(&app, &rows, &state),
            "SIGKILL 4242 (llama-server)? [y/N]"
        );
    }

    /// Verifies: REQ-TUI-010/AC1, INV-18 — an unmeasured VRAM column reads `n/a`, never 0
    #[test]
    fn row_shows_pid_user_ram_and_vram_or_na() {
        let app = fixture();
        let row = process_row(&app.sys_processes[0], &app.users);
        assert!(
            row.contains("4242")
                && row.contains("operator")
                && row.contains("8.8G")
                && row.contains("5.7G"),
            "{row}"
        );
        let row = process_row(&app.sys_processes[1], &app.users);
        assert!(row.ends_with("   n/a"), "{row}");
        let unknown = process_row(&app.sys_processes[1], &HashMap::new());
        assert!(unknown.contains("1000"), "{unknown}");
    }

    /// Verifies: REQ-MIG-005/AC1, REQ-TUI-009/AC1, REQ-MIG-007/AC3
    #[test]
    fn help_and_search() {
        let mut app = fixture();
        app.show_help = true;
        insta::assert_snapshot!("help", render(&mut app, 100, 30));
        let mut app = fixture();
        app.is_searching = true;
        app.search_query = "loaded".into();
        insta::assert_snapshot!("search", render(&mut app, 100, 30));
    }

    /// Verifies: REQ-ERR-005/AC1
    #[test]
    fn dashboard_with_error() {
        let mut app = fixture();
        app.last_error = Some("control_api: bind 127.0.0.1:8765 failed".into());
        insta::assert_snapshot!("dashboard_with_error", render(&mut app, 100, 30));
    }

    /// Verifies: REQ-MIG-005/AC1, REQ-TUI-009/AC1, REQ-MIG-007/AC4, REQ-TUI-008/AC1
    #[test]
    fn too_small_terminal_is_refused() {
        insta::assert_snapshot!("too_small_79x16", render(&mut fixture(), 79, 16));
        insta::assert_snapshot!("too_small_80x15", render(&mut fixture(), 80, 15));
    }
}
