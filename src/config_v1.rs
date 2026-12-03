//! Moved to crate::config; this re-export keeps existing imports working.
pub use crate::config::*;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use crate::config::{ProfileV1, Timeouts, parse};
    use std::collections::HashMap;
    use std::path::Path;

    fn env<'a>(map: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            map.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    /// Verifies: REQ-TST-001/AC1 (config validation unit coverage)
    #[test]
    fn live_shape_fixture_loads_with_every_profile() {
        let text = include_str!("../tests/data/live-shape.toml");
        let cfg = parse(text, Path::new("live-shape.toml"), &env(&[("HOME", "/h")])).unwrap();
        assert_eq!(cfg.control_port, Some(8765));
        assert_eq!(cfg.profiles.len(), 3);
        assert_eq!(cfg.timeouts, Timeouts::default());
        let _: HashMap<String, ProfileV1> = cfg.profiles.clone().into_iter().collect();
    }
}
