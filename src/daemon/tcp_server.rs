//! The server of the loopback TCP listener: a cap on open connections, a time limit for each
//! request head and one for an idle kept-alive connection (§6 `listener.*`, CR-20, CR-22; see
//! `head_timer`). HTTP/1 only: the limits are hyper's HTTP/1 ones. It
//! also closes the connection of a client that takes no data (`StallGuard`, `ClientCut`).
use super::head_timer::{HeadClock, HeadTimer, Watched};
use crate::config::{CLIENT_STALL_MS, IDLE_CONNECTION_MS, MAX_CONNECTIONS, REQUEST_HEAD_MS};
use crate::proxy::{ClientCut, ConnectionSignals};
use axum::Router;
use axum::extract::ConnectInfo;
use axum::serve::Listener;
use hyper::body::Body as _;
use hyper::server::conn::http1;
use hyper::service::{Service, service_fn};
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use std::io::{self, IoSlice};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::Sleep;

/// The limits of the listener (§6 `listener.*`, `proxy.client_stall_ms`).
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) max_connections: usize,
    /// For a request head: from the open of a new connection, from the first byte of a later one.
    pub(crate) head_time: Duration,
    /// For the first byte of the next request on a kept-alive connection.
    pub(crate) idle_time: Duration,
    pub(crate) stall_time: Duration,
}

impl Limits {
    /// What the daemon runs with.
    pub(crate) const FIXED: Limits = Limits {
        max_connections: MAX_CONNECTIONS,
        head_time: Duration::from_millis(REQUEST_HEAD_MS),
        idle_time: Duration::from_millis(IDLE_CONNECTION_MS),
        stall_time: Duration::from_millis(CLIENT_STALL_MS),
    };
}

/// Serve `app` on `listener` until `stop` is set, then until the last connection has closed.
/// Above `max_connections` nothing is accepted: clients wait in the backlog of the kernel.
pub(crate) async fn serve(
    mut listener: TcpListener,
    app: Router,
    limits: Limits,
    stop: watch::Receiver<bool>,
) {
    let slots = Arc::new(Semaphore::new(limits.max_connections));
    // each connection holds a receiver, so the channel closes with the last one
    let (open, watched) = watch::channel(());
    let mut stopped = std::pin::pin!(super::shutdown::stopped(stop.clone()));
    loop {
        let next = async {
            let slot = slots.clone().acquire_owned().await;
            // `Listener::accept` of axum: it waits 1 s after an error such as EMFILE
            (slot, Listener::accept(&mut listener).await)
        };
        let (slot, (io, peer)) = tokio::select! {
            () = &mut stopped => break,
            next = next => next,
        };
        // the semaphore is never closed
        let Ok(slot) = slot else { break };
        let conn = Connection {
            io,
            peer,
            limits,
            stop: stop.clone(),
        };
        let held = (slot, watched.clone());
        tokio::spawn(conn.serve(app.clone(), held));
    }
    drop(listener);
    drop(watched);
    open.closed().await;
}

struct Connection {
    io: TcpStream,
    peer: SocketAddr,
    limits: Limits,
    stop: watch::Receiver<bool>,
}

impl Connection {
    /// `held` is the slot under the cap and the mark that the connection is open.
    async fn serve(self, app: Router, held: (OwnedSemaphorePermit, watch::Receiver<()>)) {
        let peer = self.peer;
        let asked = Arc::new(AtomicBool::new(false));
        let asks = asked.clone();
        let app = TowerToHyperService::new(app);
        let signals = Arc::new(ConnectionSignals::default());
        let wire = signals.clone();
        let clock = HeadClock::new(self.limits.head_time);
        let heads = clock.clone();
        let service = service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
            asks.store(true, Ordering::SeqCst);
            heads.asked(!req.body().is_end_stream());
            req.extensions_mut().insert(ConnectInfo(peer));
            let clock = heads.clone();
            let answer = app.call(req.map(|body| Watched { body, clock }));
            let wire = wire.clone();
            async move {
                let answer = answer.await;
                if let Ok(Some(client)) = answer.as_ref().map(|a| a.extensions().get::<ClientCut>())
                {
                    client.wire(wire);
                }
                answer
            }
        });
        let io = StallGuard {
            io: self.io,
            stall_time: self.limits.stall_time,
            waiting: None,
            signals: signals.clone(),
            clock: clock.clone(),
        };
        let mut conn = std::pin::pin!(
            http1::Builder::new()
                .timer(HeadTimer(clock))
                .header_read_timeout(self.limits.idle_time)
                .serve_connection(TokioIo::new(io), service)
        );
        // ignored (both): the error of one connection (a reset, a head that was too slow) has no
        // one to go to; hyper has already closed it
        tokio::select! {
            _ = conn.as_mut() => {}
            () = signals.cut.notified() => {}
            () = super::shutdown::stopped(self.stop) => {
                // hyper counts a connection without a first head as busy and would wait the
                // head time for it: nothing is in flight there, so it is dropped
                if asked.load(Ordering::SeqCst) {
                    conn.as_mut().graceful_shutdown();
                    tokio::select! {
                        _ = conn => {}
                        () = signals.cut.notified() => {}
                    }
                }
            }
        }
        drop(held);
    }
}

/// The socket of a connection, with a limit on the wait for a client that takes no data (§6
/// `proxy.client_stall_ms`). The wait starts when a write is `Pending` and ends with the next
/// progress, so a connection with nothing to send never waits. At the limit the write fails and
/// hyper gives the connection up. The socket of a client that is given up, here or by the relay
/// (`ClientCut`), is reset when it closes: what has arrived cannot pass for a whole answer,
/// whatever its framing. It also tells the head clock when bytes arrive.
struct StallGuard {
    io: TcpStream,
    stall_time: Duration,
    waiting: Option<Pin<Box<Sleep>>>,
    signals: Arc<ConnectionSignals>,
    clock: Arc<HeadClock>,
}

impl StallGuard {
    fn watch<T>(&mut self, cx: &mut Context<'_>, step: Poll<io::Result<T>>) -> Poll<io::Result<T>> {
        if step.is_ready() {
            self.waiting = None;
            return step;
        }
        let stall_time = self.stall_time;
        let waiting = self
            .waiting
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(stall_time)));
        if waiting.as_mut().poll(cx).is_pending() {
            return Poll::Pending;
        }
        // before the failure: it leads to the drop of the body, where the relay asks
        self.signals.write_stalled.store(true, Ordering::SeqCst);
        self.signals.reset.store(true, Ordering::SeqCst);
        Poll::Ready(Err(io::ErrorKind::TimedOut.into()))
    }
}

impl Drop for StallGuard {
    fn drop(&mut self) {
        if self.signals.reset.load(Ordering::SeqCst) {
            // ignored: without it the close is an orderly one, and the connection ends all the same
            let _ = self.io.set_zero_linger();
        }
    }
}

impl AsyncRead for StallGuard {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let step = Pin::new(&mut self.io).poll_read(cx, buf);
        if buf.filled().len() > before {
            self.clock.received();
        }
        step
    }
}

impl AsyncWrite for StallGuard {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let step = Pin::new(&mut self.io).poll_write(cx, buf);
        self.watch(cx, step)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let step = Pin::new(&mut self.io).poll_write_vectored(cx, bufs);
        self.watch(cx, step)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let step = Pin::new(&mut self.io).poll_flush(cx);
        self.watch(cx, step)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;
    use axum::routing::get;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::sync::Notify;
    use tokio::task::JoinHandle;

    /// Long enough that a test which waits for it fails.
    const NEVER: Duration = Duration::from_secs(3600);
    /// A guard against a hang, far above what the awaited event takes.
    const GUARD: Duration = Duration::from_secs(10);

    struct Rig {
        addr: SocketAddr,
        stop: watch::Sender<bool>,
        server: JoinHandle<()>,
        /// `/slow` says that it began, and answers when it is told to.
        began: Arc<Notify>,
        release: Arc<Notify>,
    }

    /// An answer far larger than the socket buffers, whole in the server's memory.
    const HUGE: usize = 32 << 20;

    /// Limits that no test waits for, unless it sets one.
    fn lax(max_connections: usize) -> Limits {
        Limits {
            max_connections,
            head_time: NEVER,
            idle_time: NEVER,
            stall_time: NEVER,
        }
    }

    async fn rig(max_connections: usize, head_time: Duration) -> Rig {
        let limits = Limits {
            head_time,
            ..lax(max_connections)
        };
        rig_with(limits, Router::new()).await
    }

    async fn rig_timed(head_ms: u64, idle_ms: u64) -> Rig {
        let limits = Limits {
            head_time: Duration::from_millis(head_ms),
            idle_time: Duration::from_millis(idle_ms),
            ..lax(4)
        };
        rig_with(limits, Router::new()).await
    }

    async fn rig_with(limits: Limits, extra: Router) -> Rig {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (began, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let (b, r) = (began.clone(), release.clone());
        let app = extra
            .route("/huge", get(|| async { vec![b'x'; HUGE] }))
            .route("/echo", axum::routing::post(|body: String| async { body }))
            .route(
                "/peer",
                get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.to_string() }),
            )
            .route(
                "/slow",
                get(move || async move {
                    b.notify_one();
                    r.notified().await;
                    "slow"
                }),
            );
        let (stop, stopping) = watch::channel(false);
        let server = tokio::spawn(serve(listener, app, limits, stopping));
        Rig {
            addr,
            stop,
            server,
            began,
            release,
        }
    }

    async fn send(rig: &Rig, bytes: &str) -> TcpStream {
        let mut s = TcpStream::connect(rig.addr).await.unwrap();
        s.write_all(bytes.as_bytes()).await.unwrap();
        s
    }

    fn request(path: &str) -> String {
        format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n")
    }

    /// The answer up to the end of `body_end`.
    async fn answer(s: &mut TcpStream, body_end: &str) -> String {
        let mut seen = Vec::new();
        let mut buf = [0u8; 1024];
        tokio::time::timeout(GUARD, async {
            // at least one read, so that an empty `body_end` returns what has arrived
            while seen.is_empty() || !String::from_utf8_lossy(&seen).ends_with(body_end) {
                let n = s.read(&mut buf).await.unwrap();
                assert!(n > 0, "closed: {}", String::from_utf8_lossy(&seen));
                seen.extend_from_slice(&buf[..n]);
            }
        })
        .await
        .expect("no answer");
        String::from_utf8_lossy(&seen).into_owned()
    }

    /// What the server sends before it closes the connection.
    async fn closed(s: &mut TcpStream) -> String {
        let mut rest = Vec::new();
        // a reset is a close as well
        let _ = tokio::time::timeout(GUARD, s.read_to_end(&mut rest))
            .await
            .expect("the connection stays open");
        String::from_utf8_lossy(&rest).into_owned()
    }

    #[tokio::test]
    async fn the_handler_gets_the_address_of_the_client() {
        let rig = rig(4, NEVER).await;
        let mut s = send(&rig, &request("/peer")).await;
        let me = s.local_addr().unwrap().to_string();
        assert!(answer(&mut s, &me).await.starts_with("HTTP/1.1 200"));
    }

    #[tokio::test]
    async fn a_request_head_that_does_not_arrive_in_time_closes_the_connection() {
        let rig = rig(4, Duration::from_millis(200)).await;
        for partial in ["", "GET /peer HTTP/1.1\r\nHo"] {
            let mut s = send(&rig, partial).await;
            assert_eq!(closed(&mut s).await, "", "{partial:?}");
        }
    }

    #[test]
    fn the_daemons_limits_are_the_fixed_ones() {
        let fixed = Limits::FIXED;
        assert_eq!(fixed.max_connections, 256);
        assert_eq!(fixed.head_time, Duration::from_secs(10));
        assert_eq!(fixed.idle_time, Duration::from_secs(120));
        assert_eq!(fixed.stall_time, Duration::from_secs(300));
    }

    /// One request and its answer, on the open connection.
    async fn ask(s: &mut TcpStream) {
        s.write_all(request("/peer").as_bytes()).await.unwrap();
        let me = s.local_addr().unwrap().to_string();
        answer(s, &me).await;
    }

    #[tokio::test]
    async fn an_idle_kept_alive_connection_outlives_the_head_time_and_not_the_idle_time() {
        let rig = rig_timed(200, 1500).await;
        let mut s = TcpStream::connect(rig.addr).await.unwrap();
        ask(&mut s).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        ask(&mut s).await;
        let idle = tokio::time::Instant::now();
        assert_eq!(closed(&mut s).await, "");
        assert!(
            idle.elapsed() >= Duration::from_secs(1),
            "{:?}",
            idle.elapsed()
        );
    }

    /// The idle time is for a connection on which nothing has started.
    #[tokio::test]
    async fn a_later_head_that_stops_has_the_head_time() {
        let rig = rig_timed(200, 3_600_000).await;
        let mut s = TcpStream::connect(rig.addr).await.unwrap();
        ask(&mut s).await;
        // later than the head time: it runs from the first byte, not from the answer
        tokio::time::sleep(Duration::from_millis(400)).await;
        s.write_all(b"GET /peer HT").await.unwrap();
        let began = tokio::time::Instant::now();
        assert_eq!(closed(&mut s).await, "");
        assert!(
            began.elapsed() >= Duration::from_millis(150),
            "{:?}",
            began.elapsed()
        );
    }

    #[tokio::test]
    async fn a_later_head_that_arrives_within_the_head_time_is_answered() {
        let rig = rig_timed(1_000, 3_600_000).await;
        let mut s = TcpStream::connect(rig.addr).await.unwrap();
        ask(&mut s).await;
        tokio::time::sleep(Duration::from_millis(1_200)).await;
        let text = request("/peer");
        let (first, rest) = text.split_at(10);
        s.write_all(first.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        s.write_all(rest.as_bytes()).await.unwrap();
        let me = s.local_addr().unwrap().to_string();
        answer(&mut s, &me).await;
    }

    /// A body that is longer on its way than both times, after a first answer.
    #[tokio::test]
    async fn a_request_body_is_not_under_the_head_or_idle_time() {
        let rig = rig_timed(100, 200).await;
        let mut s = TcpStream::connect(rig.addr).await.unwrap();
        ask(&mut s).await;
        let head = "POST /echo HTTP/1.1\r\nHost: x\r\nContent-Length: 8\r\n\r\n";
        s.write_all(head.as_bytes()).await.unwrap();
        for piece in ["ab", "cd", "ef", "gh"] {
            tokio::time::sleep(Duration::from_millis(150)).await;
            s.write_all(piece.as_bytes()).await.unwrap();
        }
        answer(&mut s, "abcdefgh").await;
    }

    #[tokio::test]
    async fn pipelined_requests_are_all_answered() {
        let rig = rig_timed(200, 3_600_000).await;
        // two in one write, then one that arrives while the answer before it is in the making
        let both = format!("{}{}", request("/peer"), request("/slow"));
        let mut s = send(&rig, &both).await;
        rig.began.notified().await;
        s.write_all(request("/peer").as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        rig.release.notify_one();
        let me = s.local_addr().unwrap().to_string();
        let mut all = String::new();
        // the first answer, the slow one, the third one
        while all.matches("HTTP/1.1 200").count() < 3 || !all.ends_with(&me) {
            all.push_str(&answer(&mut s, "").await);
        }
    }

    /// A head that hyper has read ahead of its turn is a head that has started.
    #[tokio::test]
    async fn a_head_begun_during_an_answer_has_the_head_time_after_it() {
        for finish in [true, false] {
            let rig = rig_timed(500, 3_600_000).await;
            let mut s = send(&rig, &request("/slow")).await;
            rig.began.notified().await;
            let text = request("/peer");
            let (first, rest) = text.split_at(10);
            s.write_all(first.as_bytes()).await.unwrap();
            // the answer takes longer than the head time
            tokio::time::sleep(Duration::from_millis(800)).await;
            rig.release.notify_one();
            answer(&mut s, "slow").await;
            if finish {
                s.write_all(rest.as_bytes()).await.unwrap();
                let me = s.local_addr().unwrap().to_string();
                answer(&mut s, &me).await;
            } else {
                assert_eq!(closed(&mut s).await, "");
            }
        }
    }

    /// The next head begins while the handler of a request with a body still works: the head
    /// time runs from the end of the answer.
    #[tokio::test]
    async fn a_head_begun_after_a_body_has_the_head_time_after_the_answer() {
        let (began, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let (b, r) = (began.clone(), release.clone());
        let work = move |body: String| async move {
            b.notify_one();
            r.notified().await;
            body
        };
        let extra = Router::new().route("/work", axum::routing::post(work));
        let limits = Limits {
            head_time: Duration::from_millis(500),
            idle_time: NEVER,
            ..lax(4)
        };
        let rig = rig_with(limits, extra).await;
        let head = "POST /work HTTP/1.1\r\nHost: x\r\nContent-Length: 4\r\n\r\nbody";
        let mut s = send(&rig, head).await;
        began.notified().await;
        s.write_all(b"GET /peer ").await.unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
        release.notify_one();
        answer(&mut s, "body").await;
        assert_eq!(closed(&mut s).await, "");
    }

    /// A body that is read after its request has the answer is not the start of a next head.
    /// (A body that is dropped instead, before it arrived, makes hyper close the connection.)
    #[tokio::test]
    async fn a_body_read_after_the_answer_leaves_the_idle_time() {
        let read = Arc::new(Notify::new());
        let done = read.clone();
        let early = move |req: axum::extract::Request| async move {
            tokio::spawn(async move {
                // to its length: after an answer, hyper reports no further end
                let (mut body, mut got) = (req.into_body(), 0);
                while !body.is_end_stream() {
                    let frame = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx));
                    let frame = frame.await.unwrap().unwrap();
                    got += frame.into_data().unwrap().len();
                }
                assert_eq!(got, 8);
                done.notify_one();
            });
            "early"
        };
        let extra = Router::new().route("/early", axum::routing::post(early));
        let limits = Limits {
            head_time: Duration::from_millis(200),
            idle_time: NEVER,
            ..lax(4)
        };
        let rig = rig_with(limits, extra).await;
        let head = "POST /early HTTP/1.1\r\nHost: x\r\nContent-Length: 8\r\n\r\n";
        let mut s = send(&rig, head).await;
        answer(&mut s, "early").await;
        s.write_all(b"abcdefgh").await.unwrap();
        tokio::time::timeout(GUARD, read.notified()).await.unwrap();
        // longer than the head time
        tokio::time::sleep(Duration::from_millis(600)).await;
        ask(&mut s).await;
    }

    /// Neither time bounds a request in flight.
    #[tokio::test]
    async fn a_request_in_flight_for_longer_than_both_times_is_answered() {
        let rig = rig_timed(100, 200).await;
        let mut s = TcpStream::connect(rig.addr).await.unwrap();
        ask(&mut s).await;
        s.write_all(request("/slow").as_bytes()).await.unwrap();
        rig.began.notified().await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        rig.release.notify_one();
        answer(&mut s, "slow").await;
    }

    /// An answer that is still on its way when the head and idle times end is not cut.
    #[tokio::test]
    async fn an_answer_read_late_arrives_whole() {
        let rig = rig_timed(100, 200).await;
        let mut s = send(&rig, &request("/huge")).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        let mut rest = Vec::new();
        tokio::time::timeout(GUARD, s.read_to_end(&mut rest))
            .await
            .expect("the connection stays open")
            .unwrap();
        assert!(rest.len() > HUGE, "cut off after {} bytes", rest.len());
    }

    /// The head time does not bound the answer.
    #[tokio::test]
    async fn a_request_that_takes_longer_than_the_head_time_is_answered() {
        let rig = rig(4, Duration::from_millis(100)).await;
        let mut s = send(&rig, &request("/slow")).await;
        rig.began.notified().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        rig.release.notify_one();
        answer(&mut s, "slow").await;
    }

    #[tokio::test]
    async fn a_connection_above_the_cap_waits_until_one_closes() {
        let rig = rig(2, NEVER).await;
        let mut held = Vec::new();
        for _ in 0..2 {
            let mut s = send(&rig, &request("/peer")).await;
            let me = s.local_addr().unwrap().to_string();
            answer(&mut s, &me).await;
            held.push(s);
        }
        let mut third = send(&rig, &request("/peer")).await;
        let me = third.local_addr().unwrap().to_string();
        // that nothing happens can only be seen for a while
        let early = tokio::time::timeout(Duration::from_millis(300), third.read_u8()).await;
        assert!(early.is_err(), "served above the cap: {early:?}");
        held.pop();
        assert!(answer(&mut third, &me).await.starts_with("HTTP/1.1 200"));
    }

    /// An idle connection and one that never sent a head close at once; a request in flight
    /// finishes; `serve` returns after the last one.
    #[tokio::test]
    async fn a_stop_lets_the_request_in_flight_finish_and_closes_the_rest() {
        let mut rig = rig(8, NEVER).await;
        let mut silent = TcpStream::connect(rig.addr).await.unwrap();
        let mut idle = send(&rig, &request("/peer")).await;
        let me = idle.local_addr().unwrap().to_string();
        answer(&mut idle, &me).await;
        let mut busy = send(&rig, &request("/slow")).await;
        rig.began.notified().await;
        rig.stop.send_replace(true);
        assert_eq!(closed(&mut idle).await, "");
        assert_eq!(closed(&mut silent).await, "");
        let early = tokio::time::timeout(Duration::from_millis(200), &mut rig.server).await;
        assert!(early.is_err(), "ended with a request in flight");
        rig.release.notify_one();
        answer(&mut busy, "slow").await;
        tokio::time::timeout(GUARD, rig.server)
            .await
            .expect("serve did not return")
            .unwrap();
        assert!(
            TcpStream::connect(rig.addr).await.is_err(),
            "still listening"
        );
    }

    /// The head time of HTTP/1 would not bound an HTTP/2 connection.
    #[tokio::test]
    async fn a_client_of_http_2_without_tls_is_not_served() {
        let rig = rig(4, NEVER).await;
        let client = reqwest::Client::builder()
            .http2_prior_knowledge()
            .build()
            .unwrap();
        let answer = client.get(format!("http://{}/peer", rig.addr)).send().await;
        assert!(answer.is_err(), "{answer:?}");
    }

    /// A second client of a server with a cap of 1: answered only once the first one's
    /// connection is gone.
    async fn second_is_served(rig: &Rig) {
        let mut second = send(rig, &request("/peer")).await;
        let me = second.local_addr().unwrap().to_string();
        answer(&mut second, &me).await;
    }

    /// A finished answer that its client never reads. hyper starts to wait for the next head as
    /// soon as the answer is buffered; the end of that wait does not end the connection either.
    #[tokio::test]
    async fn a_client_that_reads_nothing_of_a_finished_answer_is_cut_off() {
        for head_time in [NEVER, Duration::from_millis(100)] {
            let limits = Limits {
                head_time,
                idle_time: head_time,
                stall_time: Duration::from_millis(500),
                ..lax(1)
            };
            let rig = rig_with(limits, Router::new()).await;
            let mut silent = send(&rig, &request("/huge")).await;
            second_is_served(&rig).await;
            // a reset, so that no framing can take what has arrived for the whole answer
            let mut got = Vec::new();
            let read = tokio::time::timeout(GUARD, silent.read_to_end(&mut got)).await;
            assert!(read.unwrap().is_err(), "{head_time:?}: {} bytes", got.len());
        }
    }

    #[tokio::test]
    async fn a_slow_client_that_still_reads_gets_the_whole_answer() {
        let limits = Limits {
            stall_time: Duration::from_secs(1),
            ..lax(1)
        };
        let rig = rig_with(limits, Router::new()).await;
        let mut slow = send(
            &rig,
            "GET /huge HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await;
        let mut piece = vec![0u8; 2 << 20];
        let mut got = 0;
        // about 16 pieces 200 ms apart: far longer than the stall time in all
        loop {
            let mut filled = 0;
            while filled < piece.len() {
                let n = slow.read(&mut piece[filled..]).await.unwrap();
                if n == 0 {
                    break;
                }
                filled += n;
            }
            got += filled;
            if filled < piece.len() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert!(got > HUGE, "cut off after {got} bytes");
    }

    /// The daemon's own event stream with nothing to say has no write that waits.
    #[tokio::test]
    async fn a_silent_event_stream_stays_past_the_stall_time() {
        let (events, _) = tokio::sync::broadcast::channel(8);
        let feed = events.clone();
        let route = Router::new().route(
            "/events",
            get(move || async move { crate::daemon::events::sse(feed.subscribe(), || false) }),
        );
        let limits = Limits {
            stall_time: Duration::from_millis(200),
            ..lax(2)
        };
        let rig = rig_with(limits, route).await;
        let mut client = send(&rig, &request("/events")).await;
        answer(&mut client, "\r\n\r\n").await;
        tokio::time::sleep(Duration::from_millis(800)).await;
        events
            .send(crate::daemon::wire::WireEvent::Log {
                line: "still here".into(),
            })
            .unwrap();
        let mut seen = Vec::new();
        let mut buf = [0u8; 256];
        while !String::from_utf8_lossy(&seen).contains("still here") {
            let n = tokio::time::timeout(GUARD, client.read(&mut buf))
                .await
                .expect("no event")
                .unwrap();
            assert!(n > 0, "closed");
            seen.extend_from_slice(&buf[..n]);
        }
    }

    #[tokio::test]
    async fn vectored_writes_stay_vectored() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let io = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let vectored = io.is_write_vectored();
        let guard = StallGuard {
            io,
            stall_time: NEVER,
            waiting: None,
            signals: Arc::default(),
            clock: HeadClock::new(NEVER),
        };
        assert!(vectored);
        assert_eq!(guard.is_write_vectored(), vectored);
    }
}
