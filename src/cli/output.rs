//! Exit codes and output rules shared by every command (REQ-CLI-003, REQ-CLI-005).
use std::ffi::OsStr;

/// REQ-CLI-003/AC1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum Exit {
    Ok = 0,
    Error = 1,
    Usage = 2,
    Offline = 3,
    Unauthorized = 4,
    Rejected = 5,
    VerifyFailed = 6,
}

impl Exit {
    pub fn code(self) -> i32 {
        self as i32
    }
}

/// Color and cursor codes only on a terminal, and never when `NO_COLOR` is set (any value).
pub fn color_enabled(is_tty: bool, no_color: Option<&OsStr>) -> bool {
    is_tty && no_color.is_none()
}

/// REQ-CLI-001/AC2: a command whose feature is not built yet.
pub fn not_available(what: &str) -> Exit {
    eprintln!("saltnitor: `{what}` is not available in this version");
    Exit::Error
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies: REQ-CLI-005/AC1
    #[test]
    fn color_only_on_a_tty_without_no_color() {
        assert!(color_enabled(true, None));
        assert!(!color_enabled(true, Some(OsStr::new(""))));
        assert!(!color_enabled(true, Some(OsStr::new("1"))));
        assert!(!color_enabled(false, None));
    }

    /// Verifies: REQ-CLI-003/AC1
    #[test]
    fn exit_codes_match_the_spec() {
        let codes: Vec<i32> = [
            Exit::Ok,
            Exit::Error,
            Exit::Usage,
            Exit::Offline,
            Exit::Unauthorized,
            Exit::Rejected,
            Exit::VerifyFailed,
        ]
        .iter()
        .map(|e| e.code())
        .collect();
        assert_eq!(codes, vec![0, 1, 2, 3, 4, 5, 6]);
    }
}
