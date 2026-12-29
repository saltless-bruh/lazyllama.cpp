//! The wait for a request head on one connection: §6 `listener.request_head_ms` and
//! `listener.idle_connection_ms` (CR-22).
//!
//! hyper has one time for a head, and it runs from the moment hyper starts to wait for one, also
//! on an idle kept-alive connection. So hyper gets the idle time, and the timer that hyper asks
//! for ends sooner once the head has begun: at the head time after its first byte. hyper asks
//! for the timer only while it waits for a head, so no answer and no request body is under it.
//!
//! The bytes of a request body are not the start of a head. The body has ended when the app has
//! read it to its end (`Watched`), and at the latest when hyper asks for the next timer: by
//! then it has read or thrown away what was left.
use hyper::body::{Body, Frame, SizeHint};
use hyper::rt::{Sleep, Timer};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

/// What one connection knows of its next request head.
#[derive(Debug)]
pub(super) struct HeadClock {
    head_time: Duration,
    head: Mutex<Head>,
}

#[derive(Debug)]
struct Head {
    /// When the next head began: the open of a new connection, later its first byte.
    begun: Option<Instant>,
    /// The bytes that arrive now are those of a request body.
    in_body: bool,
}

impl HeadClock {
    /// For a connection that opens now: its first head has begun.
    pub(super) fn new(head_time: Duration) -> Arc<Self> {
        Arc::new(Self {
            head_time,
            head: Mutex::new(Head {
                begun: Some(now()),
                in_body: false,
            }),
        })
    }

    fn head(&self) -> MutexGuard<'_, Head> {
        // two plain values: a panic elsewhere cannot leave them half written
        self.head.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Bytes came from the socket.
    pub(super) fn received(&self) {
        let mut head = self.head();
        if !head.in_body {
            head.begun.get_or_insert_with(now);
        }
    }

    /// A head is complete. `has_body`: what follows it belongs to this request.
    pub(super) fn asked(&self, has_body: bool) {
        let mut head = self.head();
        head.begun = None;
        head.in_body = has_body;
    }

    /// What arrives from now on is the next request.
    fn body_ended(&self) {
        self.head().in_body = false;
    }

    /// When a wait that began at `waits_from` ends. A head that hyper had already read in part
    /// (a pipelined request) has the head time from the start of the wait.
    fn deadline(&self, waits_from: Instant, idle_end: Instant) -> Instant {
        match self.head().begun {
            Some(begun) => idle_end.min(begun.max(waits_from) + self.head_time),
            None => idle_end,
        }
    }
}

fn now() -> Instant {
    tokio::time::Instant::now().into_std()
}

/// The `Timer` that hyper asks for the time of a head.
pub(super) struct HeadTimer(pub(super) Arc<HeadClock>);

impl Timer for HeadTimer {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Sleep>> {
        self.sleep_until(now() + duration)
    }

    /// `idle_end` is hyper's own deadline.
    fn sleep_until(&self, idle_end: Instant) -> Pin<Box<dyn Sleep>> {
        // hyper asks before it reads for the head
        self.0.body_ended();
        Box::pin(HeadSleep {
            clock: self.0.clone(),
            waits_from: now(),
            idle_end,
            sleep: Box::pin(tokio::time::sleep_until(idle_end.into())),
        })
    }

    fn now(&self) -> Instant {
        now()
    }
}

struct HeadSleep {
    clock: Arc<HeadClock>,
    waits_from: Instant,
    idle_end: Instant,
    sleep: Pin<Box<tokio::time::Sleep>>,
}

impl Future for HeadSleep {
    type Output = ();

    /// hyper reads before it polls this, so a head that has just begun is seen.
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let end = self.clock.deadline(self.waits_from, self.idle_end).into();
        if self.sleep.deadline() != end {
            self.sleep.as_mut().reset(end);
        }
        self.sleep.as_mut().poll(cx)
    }
}

impl Sleep for HeadSleep {}

/// A request body that tells the head clock when its last data has been read.
pub(super) struct Watched<B> {
    pub(super) body: B,
    pub(super) clock: Arc<HeadClock>,
}

impl<B: Body + Unpin> Body for Watched<B> {
    type Data = B::Data;
    type Error = B::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<B::Data>, B::Error>>> {
        let next = Pin::new(&mut self.body).poll_frame(cx);
        // by its length, or the end that a chunked body reports
        if matches!(next, Poll::Ready(None)) || self.body.is_end_stream() {
            self.clock.body_ended();
        }
        next
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}
