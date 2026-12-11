//! The managed runtime's output, kept line by line (REQ-DMN-011/AC1).
use std::collections::VecDeque;
use std::sync::Mutex;

/// REQ-DMN-011/AC1: at least 1 000 lines.
pub const LOG_RING_LINES: usize = 1_000;

pub struct LogRing {
    lines: Mutex<VecDeque<String>>,
    cap: usize,
}

impl LogRing {
    pub fn with_capacity(cap: usize) -> LogRing {
        LogRing {
            lines: Mutex::new(VecDeque::with_capacity(cap)),
            cap,
        }
    }

    pub fn push(&self, line: String) {
        let mut l = self.lines.lock().unwrap_or_else(|p| p.into_inner());
        if l.len() == self.cap {
            l.pop_front();
        }
        l.push_back(line);
    }

    /// The last `n` lines, oldest first.
    pub fn tail(&self, n: usize) -> Vec<String> {
        let l = self.lines.lock().unwrap_or_else(|p| p.into_inner());
        l.iter().skip(l.len().saturating_sub(n)).cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.lines.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies: REQ-DMN-011/AC1
    #[test]
    fn ring_keeps_the_last_thousand_lines() {
        let r = LogRing::with_capacity(LOG_RING_LINES);
        for i in 0..1_200 {
            r.push(format!("line {i}"));
        }
        assert_eq!(r.len(), 1_000);
        assert_eq!(r.tail(1_000)[0], "line 200");
        assert_eq!(r.tail(2), vec!["line 1198", "line 1199"]);
    }
}
