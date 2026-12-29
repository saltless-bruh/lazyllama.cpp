#![allow(clippy::unwrap_used)] // tests may unwrap: a panic is the failure signal
//! The check of a request body keeps only a string `model` (REQ-PRX-018/AC1): a `model` of
//! another type is refused without being built in memory.

use lazyllama::proxy::streaming::validate_chat_body;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static LIVE: Cell<usize> = const { Cell::new(0) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

/// Counts the bytes of the calling thread, so that nothing else in the process is measured.
struct Counting;

fn grew(by: usize) {
    let _ = LIVE.try_with(|l| {
        l.set(l.get() + by);
        let _ = PEAK.try_with(|p| p.set(p.get().max(l.get())));
    });
}

fn shrank(by: usize) {
    let _ = LIVE.try_with(|l| l.set(l.get().saturating_sub(by)));
}

// SAFETY: every call is passed to `System` as it came; the counters only observe the sizes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        // SAFETY: the caller's contract is that of `System::alloc`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        shrank(layout.size());
        // SAFETY: `ptr` came from `System.alloc` with this layout, as the caller guarantees.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// The answer and the most bytes held at once while the body was checked.
fn checked(body: &str) -> (String, usize) {
    let base = LIVE.get();
    PEAK.set(base);
    let answer = match validate_chat_body(body.as_bytes()) {
        Ok(v) => v.model,
        Err(e) => format!("{e:?}"),
    };
    (answer, PEAK.get() - base)
}

/// Verifies: REQ-PRX-018/AC1
#[test]
fn a_model_that_is_not_a_string_is_not_built_in_memory() {
    let wide = "0,".repeat(1 << 18);
    for body in [
        format!("{{\"model\":[{wide}0]}}"),
        format!("{{\"model\":{{\"a\":[{wide}0]}}}}"),
    ] {
        let (answer, peak) = checked(&body);
        assert!(
            answer.contains("'model' must be a non-empty string"),
            "{answer}"
        );
        assert!(
            peak < 16 * 1024,
            "{peak} bytes for a body of {}",
            body.len()
        );
    }
}

/// Verifies: REQ-PRX-018/AC1
#[test]
fn every_type_of_model_gets_the_same_answer_as_before() {
    for other in [
        "null", "true", "-1", "1", "1.5", "[]", "{}", "[\"a\"]", "\"\"",
    ] {
        let (answer, _) = checked(&format!("{{\"model\":{other}}}"));
        assert!(
            answer.contains("'model' must be a non-empty string"),
            "{other}: {answer}"
        );
    }
    let (answer, _) = checked("{}");
    assert!(answer.contains("missing 'model'"), "{answer}");
    // as before, a bad value inside `model` is a bad body, and the last `model` counts
    for bad in ["1e400", "[1e400]", &"[".repeat(200)] {
        let (answer, _) = checked(&format!("{{\"model\":{bad}}}"));
        assert!(answer.contains("body must be a JSON object"), "{answer}");
    }
    assert_eq!(checked("{\"model\":[1],\"model\":\"a\\nb\"}").0, "a\nb");
}
