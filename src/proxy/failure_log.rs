//! Which authentication failures are logged: one line per peer per second (REQ-SEC-011/AC1).
//! A peer chooses its source address, so an entry is kept only while it can hold a line back.
use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct FailureLog {
    last: HashMap<IpAddr, Instant>,
    swept: Option<Instant>,
}

impl FailureLog {
    /// `true` when the failure of `ip` at `now` gets a line.
    pub(super) fn admit(&mut self, ip: IpAddr, now: Instant) -> bool {
        // once per window, not on every failure: a flood of new peers stays cheap
        if self.swept.is_none_or(|t| now.duration_since(t) >= WINDOW) {
            self.last.retain(|_, t| now.duration_since(*t) < WINDOW);
            self.swept = Some(now);
        }
        if self
            .last
            .get(&ip)
            .is_some_and(|t| now.duration_since(*t) < WINDOW)
        {
            return false;
        }
        self.last.insert(ip, now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(n: u8) -> IpAddr {
        IpAddr::from([127, 0, 0, n])
    }

    /// Verifies: REQ-SEC-011/AC1
    #[test]
    fn a_peer_gets_one_line_per_second_and_is_forgotten_after_it() {
        let mut log = FailureLog::default();
        let start = Instant::now();
        assert!(log.admit(ip(1), start));
        assert!(!log.admit(ip(1), start + WINDOW / 2));
        for n in 2..100 {
            assert!(log.admit(ip(n), start + WINDOW / 2));
        }
        assert_eq!(log.last.len(), 99);
        assert!(log.admit(ip(1), start + WINDOW * 2));
        assert_eq!(log.last.len(), 1, "expired peers are removed");
    }
}
