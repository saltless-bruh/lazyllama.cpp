//! The shipped unit files must let the daemon drain. With systemd's default
//! `KillMode=control-group`, `systemctl stop` sends SIGTERM to the runtime too, so llama-server
//! dies before the daemon can finish the streams in flight (found by the G3 falsifier).
//! `KillMode=mixed` sends SIGTERM to the daemon only; the final SIGKILL still reaches every
//! process in the unit.
#![allow(clippy::unwrap_used, clippy::expect_used)]

fn service_keys(unit: &str) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(format!(
        "{}/examples/systemd/{unit}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    let mut in_service = false;
    let mut out = vec![];
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_service = line == "[Service]";
        } else if in_service
            && !line.starts_with('#')
            && let Some((k, v)) = line.split_once('=')
        {
            out.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    out
}

/// Verifies: REQ-DMN-009/AC1
#[test]
fn unit_stop_signals_only_the_daemon_so_it_can_drain() {
    for unit in ["lazyllama.service", "lazyllama-system.service"] {
        let keys = service_keys(unit);
        assert!(
            keys.contains(&("KillMode".into(), "mixed".into())),
            "{unit}: [Service] needs KillMode=mixed, found {keys:?}"
        );
    }
}
