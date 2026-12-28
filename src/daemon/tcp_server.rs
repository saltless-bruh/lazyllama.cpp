//! The server of the loopback TCP listener: a cap on open connections and a time limit for each
//! request head (§6 `listener.*`, CR-20). HTTP/1 only: the limits are hyper's HTTP/1 ones. It
//! also closes the connection of an answer whose client stopped reading (`ClientCut`).
use crate::proxy::ClientCut;
use axum::Router;
use axum::extract::ConnectInfo;
use axum::serve::Listener;
use hyper::server::conn::http1;
use hyper::service::{Service, service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, watch};

/// Serve `app` on `listener` until `stop` is set, then until the last connection has closed.
/// Above `max_connections` nothing is accepted: clients wait in the backlog of the kernel.
pub(crate) async fn serve(
    mut listener: TcpListener,
    app: Router,
    max_connections: usize,
    head_time: Duration,
    stop: watch::Receiver<bool>,
) {
    let slots = Arc::new(Semaphore::new(max_connections));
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
            head_time,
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
    head_time: Duration,
    stop: watch::Receiver<bool>,
}

impl Connection {
    /// `held` is the slot under the cap and the mark that the connection is open.
    async fn serve(self, app: Router, held: (OwnedSemaphorePermit, watch::Receiver<()>)) {
        let peer = self.peer;
        let asked = Arc::new(AtomicBool::new(false));
        let asks = asked.clone();
        let app = TowerToHyperService::new(app);
        // an answer whose client stopped reading asks for the close (see `ClientCut`)
        let cut = Arc::new(Notify::new());
        let wire = cut.clone();
        let service = service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
            asks.store(true, Ordering::SeqCst);
            req.extensions_mut().insert(ConnectInfo(peer));
            let answer = app.call(req);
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
        let mut conn = std::pin::pin!(
            http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(self.head_time)
                .serve_connection(TokioIo::new(self.io), service)
        );
        // ignored (both): the error of one connection (a reset, a head that was too slow) has no
        // one to go to; hyper has already closed it
        tokio::select! {
            _ = conn.as_mut() => {}
            () = cut.notified() => {}
            () = super::shutdown::stopped(self.stop) => {
                // hyper counts a connection without a first head as busy and would wait the
                // head time for it: nothing is in flight there, so it is dropped
                if asked.load(Ordering::SeqCst) {
                    conn.as_mut().graceful_shutdown();
                    tokio::select! {
                        _ = conn => {}
                        () = cut.notified() => {}
                    }
                }
            }
        }
        drop(held);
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

    async fn rig(max_connections: usize, head_time: Duration) -> Rig {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (began, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let (b, r) = (began.clone(), release.clone());
        let app = Router::new()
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
        let server = tokio::spawn(serve(listener, app, max_connections, head_time, stopping));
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
            while !String::from_utf8_lossy(&seen).ends_with(body_end) {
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

    /// The same time bounds the wait for the next head on a kept-alive connection.
    #[tokio::test]
    async fn an_idle_kept_alive_connection_is_closed_after_the_head_time() {
        let rig = rig(4, Duration::from_millis(200)).await;
        let mut s = send(&rig, &request("/peer")).await;
        let me = s.local_addr().unwrap().to_string();
        answer(&mut s, &me).await;
        assert_eq!(closed(&mut s).await, "");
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
}
