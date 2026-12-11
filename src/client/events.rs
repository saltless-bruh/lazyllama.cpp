//! Reading `/admin/events`: SSE text in, `WireEvent`s out.
use crate::daemon::wire::WireEvent;

/// Take every complete SSE message (ended by a blank line) out of `buf` and decode its `data:`.
/// Comments (`:` keep-alives) and undecodable messages are skipped; an incomplete tail stays.
pub fn drain_messages(buf: &mut String) -> Vec<WireEvent> {
    let mut out = Vec::new();
    while let Some(end) = buf.find("\n\n") {
        let msg: String = buf.drain(..end + 2).collect();
        let data: Vec<&str> = msg
            .lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .map(|d| d.strip_prefix(' ').unwrap_or(d))
            .collect();
        if data.is_empty() {
            continue;
        }
        if let Ok(w) = serde_json::from_str::<WireEvent>(&data.join("\n")) {
            out.push(w);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies: REQ-TUI-001/AC1
    #[test]
    fn complete_messages_decode_and_a_partial_tail_waits() {
        let mut buf = String::from(
            ": keep-alive\n\nevent: log\ndata: {\"kind\":\"log\",\"line\":\"hello\"}\n\n\
             event: lagged\ndata: {\"kind\":\"lagged\",\"dropped\":3}\n\nevent: log\ndata: {\"ki",
        );
        let got = drain_messages(&mut buf);
        assert_eq!(
            got,
            vec![
                WireEvent::Log {
                    line: "hello".into()
                },
                WireEvent::Lagged { dropped: 3 }
            ]
        );
        assert_eq!(buf, "event: log\ndata: {\"ki");
    }
}
