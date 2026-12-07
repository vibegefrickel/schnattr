use std::{
    os::unix::fs::PermissionsExt, panic::AssertUnwindSafe, path::Path, pin::Pin, sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result};
use futures::FutureExt as _;
use interprocess::local_socket::{
    GenericFilePath, ListenerOptions,
    tokio::{Listener, Stream, prelude::*},
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, broadcast, mpsc, watch},
    task::JoinSet,
};

use tokio::io::AsyncWriteExt as _;

use super::Pushed;
use super::peer::Peer;
use super::{Frame, Request, Response, encode_frame, read_frame};

pub(crate) trait Handler: Send + Sync + 'static {
    fn handle(&self, req: Request) -> Pin<Box<dyn Future<Output = Response> + Send + '_>>;
    fn subscribe(&self) -> broadcast::Receiver<Pushed>;
}

pub(crate) fn bind(path: &Path) -> Result<Listener> {
    std::fs::create_dir_all(path.parent().context("socket path has no parent")?)?;
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the socket file of an earlier daemon can be absent, and the bind below reports a real problem"
    )]
    let _ = std::fs::remove_file(path);
    let name = path.to_fs_name::<GenericFilePath>()?;
    let listener = ListenerOptions::new().name(name).create_tokio()?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Accept connections until `shutdown` turns true, then close the ones still open. A client
/// must learn at once that the daemon is gone, and not wait on a reply that never comes.
pub(crate) async fn serve(
    listener: Listener,
    handler: Arc<dyn Handler>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let mut connections = JoinSet::new();
    let mut errors = AcceptErrors::default();
    loop {
        tokio::select! {
            res = listener.accept() => {
                let conn = match res {
                    Ok(conn) => conn,
                    Err(e) => {
                        errors.record(e).await?;
                        continue;
                    }
                };
                errors.reset();
                let h = Arc::clone(&handler);
                connections.spawn(async move {
                    if let Err(e) = handle_conn(conn, h).await {
                        tracing::debug!("ipc connection ended: {e:#}");
                    }
                });
            }
            // Reap finished connections so a long-lived daemon does not collect handles.
            Some(done) = connections.join_next(), if !connections.is_empty() => {
                if let Err(e) = done {
                    tracing::warn!("ipc connection task panicked: {e}");
                }
            }
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
        }
    }
    connections.shutdown().await;
    Ok(())
}

/// Accept errors in a row after which the server gives up.
const ACCEPT_ERRORS: u32 = 10;

/// Accept errors in a row. A short burst (no file descriptors left) passes. A listener that
/// keeps failing ends the server and the daemon.
#[derive(Default)]
struct AcceptErrors(u32);

impl AcceptErrors {
    /// Log the error and wait 100 ms. Return `Err` at the tenth error in a row.
    async fn record(&mut self, e: std::io::Error) -> Result<()> {
        self.0 += 1;
        if self.0 >= ACCEPT_ERRORS {
            return Err(e).context(format!("accept failed {ACCEPT_ERRORS} times in a row"));
        }
        tracing::warn!("ipc accept failed ({} in a row): {e}", self.0);
        tokio::time::sleep(Duration::from_millis(100)).await;
        Ok(())
    }

    const fn reset(&mut self) {
        self.0 = 0;
    }
}

/// Requests of one connection that run or wait for the writer at once. A client that sends
/// and does not read then holds at most this many finished replies, not one per request.
const REQUESTS_IN_FLIGHT: usize = 16;

/// The answer to a request whose handler panicked. The log has the panic.
const HANDLER_PANICKED: &str = "the daemon failed on this request, see the log";

/// One frame for the writer. A reply carries its permit, so the permit goes back after the
/// write, not at the time that the reply waits in the queue.
struct Outgoing {
    frame: Frame<Response>,
    _permit: Option<OwnedSemaphorePermit>,
}

impl Outgoing {
    /// A frame outside the request limit (pushes, the subscribe and shutdown answers).
    const fn unlimited(frame: Frame<Response>) -> Self {
        Self {
            frame,
            _permit: None,
        }
    }
}

/// Serve one client. The writer and the push forwarders live in a `JoinSet` that dies with
/// this future. An abort of the future (server shutdown) thus closes the socket. Request handlers
/// run detached to completion, because half-done store writes are worse than lost replies.
/// The server reads the peer once, before the first request. A foreign peer gets an error reply
/// for the requests of `Peer::refusal`.
async fn handle_conn(conn: Stream, handler: Arc<dyn Handler>) -> Result<()> {
    let peer = Peer::of(&conn);
    let conn = Arc::new(conn);
    let (out_tx, out_rx) = mpsc::channel::<Outgoing>(1024);
    let mut owned = JoinSet::new();
    owned.spawn(write_frames(Arc::clone(&conn), out_rx));

    let permits = Arc::new(Semaphore::new(REQUESTS_IN_FLIGHT));
    let mut recv = &*conn;
    let mut subscribed = false;
    while let Some(frame) = read_frame::<_, Frame<Request>>(&mut recv).await? {
        let Frame { id, payload } = frame;
        if let Some(refusal) = peer.refusal(&payload) {
            let reply = Frame {
                id,
                payload: refusal,
            };
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the writer task ends when the client disconnects, and then the reply has no reader"
            )]
            let _ = out_tx.send(Outgoing::unlimited(reply)).await;
            continue;
        }
        match payload {
            Request::Subscribe => {
                // A second forwarder delivers every push twice.
                if !std::mem::replace(&mut subscribed, true) {
                    owned.spawn(forward_pushes(handler.subscribe(), out_tx.clone()));
                }
                let reply = Frame {
                    id,
                    payload: Response::Ok,
                };
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the writer task ends when the client disconnects, and then the reply has no reader"
                )]
                let _ = out_tx.send(Outgoing::unlimited(reply)).await;
            }
            // No permit, so the server does not refuse a Shutdown while handlers run. It still
            // waits until the reader gets to it, behind a blocked acquire of an earlier request.
            // A Download waits on the network for minutes, so slow downloads never hold back a
            // send of the same client.
            req @ (Request::Shutdown | Request::Download { .. }) => {
                tokio::spawn(answer(Arc::clone(&handler), id, req, None, out_tx.clone()));
            }
            req => {
                let permit = Arc::clone(&permits).acquire_owned().await?;
                tokio::spawn(answer(
                    Arc::clone(&handler),
                    id,
                    req,
                    Some(permit),
                    out_tx.clone(),
                ));
            }
        }
    }
    Ok(())
}

/// Write the queued frames until the connection or the queue closes.
async fn write_frames(conn: Arc<Stream>, mut queue: mpsc::Receiver<Outgoing>) {
    let mut send = &*conn;
    while let Some(outgoing) = queue.recv().await {
        let Some(bytes) = encode_reply(&outgoing.frame) else {
            continue;
        };
        if send.write_all(&bytes).await.is_err() || send.flush().await.is_err() {
            break;
        }
    }
}

/// Run one request and queue its reply with its permit.
async fn answer(
    handler: Arc<dyn Handler>,
    id: u64,
    req: Request,
    permit: Option<OwnedSemaphorePermit>,
    out: mpsc::Sender<Outgoing>,
) {
    let payload = handle_or_report(handler.as_ref(), req).await;
    let frame = Frame { id, payload };
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the writer task ends when the client disconnects, and then the reply has no reader"
    )]
    let _ = out
        .send(Outgoing {
            frame,
            _permit: permit,
        })
        .await;
}

/// The reply of the handler, or an error reply after a panic. The client then learns of the
/// failure at once, not after its request timeout.
async fn handle_or_report(handler: &dyn Handler, req: Request) -> Response {
    let kind = req.kind();
    let handled = AssertUnwindSafe(async move { handler.handle(req).await })
        .catch_unwind()
        .await;
    handled.unwrap_or_else(|_| {
        tracing::error!("ipc: the handler panicked on a {kind} request");
        Response::Error(HANDLER_PANICKED.into())
    })
}

/// The bytes of the frame. A reply too large for one frame becomes an error reply with the
/// same id. The client then learns why and does not wait on a dead writer. The server drops a
/// push (id 0) that does not fit.
fn encode_reply(frame: &Frame<Response>) -> Option<Vec<u8>> {
    match encode_frame(frame) {
        Ok(bytes) => Some(bytes),
        Err(e) if frame.id == 0 => {
            tracing::warn!("ipc: dropping a push: {e:#}");
            None
        }
        Err(e) => {
            tracing::warn!("ipc: reply {} does not fit a frame: {e:#}", frame.id);
            let error = Frame {
                id: frame.id,
                payload: Response::Error(format!("reply too large for the socket: {e}")),
            };
            encode_frame(&error).ok()
        }
    }
}

/// Forward broadcast pushes to one subscribed client until it goes away.
async fn forward_pushes(mut rx: broadcast::Receiver<Pushed>, tx: mpsc::Sender<Outgoing>) {
    loop {
        let push = match rx.recv().await {
            Ok(ev) => ev,
            Err(broadcast::error::RecvError::Lagged(n)) => {
                // The server cannot replay dropped pushes. Tell the client to reload.
                tracing::warn!("ipc subscriber lagged by {n} pushes");
                Pushed::Resync
            }
            Err(broadcast::error::RecvError::Closed) => return,
        };
        let frame = Frame {
            id: 0,
            payload: Response::Push(push),
        };
        if tx.send(Outgoing::unlimited(frame)).await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::timeout;

    use super::*;
    use crate::ipc::{AccountPush, PROTOCOL_VERSION, Push, client::Client};

    const TICK: Duration = Duration::from_millis(500);

    /// Answers `Hello`, turns `Search` into an error and delays `History` by `limit`
    /// milliseconds (so responses come back out of order). It answers `Retry` with a page too
    /// large for a frame, panics on `Login` and lets tests broadcast pushes.
    struct Fake {
        bcast: broadcast::Sender<Pushed>,
    }

    impl Handler for Fake {
        fn handle(&self, req: Request) -> Pin<Box<dyn Future<Output = Response> + Send + '_>> {
            Box::pin(async move {
                match req {
                    Request::Hello => Response::Hello {
                        protocol: PROTOCOL_VERSION,
                        version: "test".into(),
                        build: "b".into(),
                        pid: 42,
                    },
                    Request::Search { query, .. } => Response::Error(query),
                    Request::History { limit, .. } => {
                        tokio::time::sleep(Duration::from_millis(u64::from(limit))).await;
                        Response::Count(u64::from(limit))
                    }
                    Request::Retry { .. } => Response::Messages {
                        more: false,
                        messages: vec![crate::model::fixtures::message(
                            "slack.acme:C1:1",
                            "slack.acme:C1",
                            1,
                            false,
                            &"x".repeat(super::super::MAX_FRAME as usize + 1),
                        )],
                    },
                    Request::Login { .. } => panic!("the handler fails"),
                    _ => Response::Ok,
                }
            })
        }

        fn subscribe(&self) -> broadcast::Receiver<Pushed> {
            self.bcast.subscribe()
        }
    }

    /// Counts the requests that it starts, holds each one until `open` turns true and then
    /// answers with an error of `reply` bytes.
    struct Gate {
        started: std::sync::atomic::AtomicUsize,
        open: watch::Receiver<bool>,
        reply: usize,
    }

    impl Gate {
        /// The requests that the handler started so far.
        fn started(&self) -> usize {
            self.started.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    /// A server with a `Gate` handler and one raw client connection that never reads.
    async fn serve_gate(
        open: watch::Receiver<bool>,
        reply: usize,
    ) -> (tempfile::TempDir, Arc<Gate>, Stream) {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        let listener = bind(&socket).unwrap();
        let gate = Arc::new(Gate {
            started: 0.into(),
            open,
            reply,
        });
        let handler: Arc<dyn Handler> = Arc::<Gate>::clone(&gate);
        let (shutdown, rx) = watch::channel(false);
        tokio::spawn(async move {
            let _keep_open = shutdown;
            serve(listener, handler, rx).await
        });
        let name = socket.to_fs_name::<GenericFilePath>().unwrap();
        let stream = Stream::connect(name).await.unwrap();
        (dir, gate, stream)
    }

    /// Write one request frame per id and read nothing.
    async fn send_unread(stream: &mut Stream, ids: std::ops::RangeInclusive<u64>, req: &Request) {
        for id in ids {
            let frame = Frame {
                id,
                payload: req.clone(),
            };
            super::super::write_frame(stream, &frame).await.unwrap();
        }
    }

    impl Handler for Gate {
        fn handle(&self, _req: Request) -> Pin<Box<dyn Future<Output = Response> + Send + '_>> {
            Box::pin(async move {
                self.started
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut open = self.open.clone();
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the test opens the gate or ends, and both let the request go on"
                )]
                let _ = open.wait_for(|open| *open).await;
                Response::Error("x".repeat(self.reply))
            })
        }

        fn subscribe(&self) -> broadcast::Receiver<Pushed> {
            broadcast::channel(1).1
        }
    }

    struct Server {
        _dir: tempfile::TempDir,
        socket: std::path::PathBuf,
        bcast: broadcast::Sender<Pushed>,
        shutdown: watch::Sender<bool>,
        task: tokio::task::JoinHandle<Result<()>>,
    }

    fn start(capacity: usize) -> Server {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        let listener = bind(&socket).unwrap();
        let (bcast, _) = broadcast::channel(capacity);
        let handler: Arc<dyn Handler> = Arc::new(Fake {
            bcast: bcast.clone(),
        });
        let (shutdown, rx) = watch::channel(false);
        let task = tokio::spawn(serve(listener, handler, rx));
        Server {
            _dir: dir,
            socket,
            bcast,
            shutdown,
            task,
        }
    }

    fn log_push(account: &str) -> Pushed {
        Pushed::Account(AccountPush {
            account: account.into(),
            push: Push::Log("hi".into()),
        })
    }

    #[tokio::test]
    async fn bind_makes_an_owner_only_socket_and_replaces_a_stale_one() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("nested").join("s");
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        std::fs::write(&socket, b"stale").unwrap();
        let _listener = bind(&socket).unwrap();
        let meta = std::fs::metadata(&socket).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert!(!meta.is_file(), "the stale regular file was replaced");
    }

    #[tokio::test]
    async fn hello_round_trips_over_the_socket() {
        let server = start(16);
        let client = timeout(TICK, Client::connect(&server.socket))
            .await
            .unwrap()
            .unwrap();
        let reply = timeout(TICK, client.request(Request::Hello))
            .await
            .unwrap()
            .unwrap();
        let Response::Hello { version, pid, .. } = reply else {
            panic!("unexpected reply {reply:?}");
        };
        assert_eq!((version.as_str(), pid), ("test", 42));
    }

    #[tokio::test]
    async fn the_same_binary_may_log_out_and_stop_the_daemon() {
        let server = start(16);
        let client = Client::connect(&server.socket).await.unwrap();
        let logout = Request::Logout {
            account: "signal".into(),
        };
        for req in [logout, Request::Shutdown] {
            let reply = timeout(TICK, client.request(req)).await.unwrap().unwrap();
            assert!(matches!(reply, Response::Ok), "{reply:?}");
        }
    }

    /// One `Logout` frame through `nc`: another executable than this test binary.
    #[tokio::test]
    async fn another_binary_is_refused_a_logout_and_keeps_its_hello() {
        let server = start(16);
        let mut nc = tokio::process::Command::new("/usr/bin/nc")
            .arg("-U")
            .arg(&server.socket)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut stdin = nc.stdin.take().unwrap();
        let mut stdout = nc.stdout.take().unwrap();
        let mut ask = async |id, payload| {
            let bytes = encode_frame(&Frame { id, payload }).unwrap();
            stdin.write_all(&bytes).await.unwrap();
            stdin.flush().await.unwrap();
            let read = read_frame::<_, Frame<Response>>(&mut stdout);
            timeout(Duration::from_secs(5), read)
                .await
                .unwrap()
                .unwrap()
                .unwrap()
        };
        let logout = Request::Logout {
            account: "signal".into(),
        };
        let refused = ask(1, logout).await;
        assert_eq!(refused.id, 1);
        assert!(
            matches!(&refused.payload, Response::Error(e) if e == super::super::peer::REFUSED),
            "{:?}",
            refused.payload
        );
        let hello = ask(2, Request::Hello).await;
        assert!(matches!(hello.payload, Response::Hello { pid: 42, .. }));
    }

    #[tokio::test]
    async fn error_responses_surface_as_request_errors() {
        let server = start(16);
        let client = Client::connect(&server.socket).await.unwrap();
        let err = timeout(
            TICK,
            client.request(Request::Search {
                query: "nope".into(),
                limit: 1,
                scope: crate::model::SearchScope::All,
            }),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err.to_string(), "daemon: nope");
    }

    #[tokio::test]
    async fn responses_correlate_by_request_id_under_concurrency() {
        let server = start(16);
        let client = Client::connect(&server.socket).await.unwrap();
        let conv: crate::model::ConvId = "signal:x".parse().unwrap();
        let history = |limit: u32| {
            client.request(Request::History {
                conv: conv.clone(),
                before_ts: None,
                after_ts: None,
                limit,
            })
        };
        let (slow, fast, medium) = timeout(
            TICK,
            futures::future::join3(history(40), history(1), history(20)),
        )
        .await
        .unwrap();
        assert!(matches!(slow.unwrap(), Response::Count(40)));
        assert!(matches!(fast.unwrap(), Response::Count(1)));
        assert!(matches!(medium.unwrap(), Response::Count(20)));
    }

    #[tokio::test]
    async fn a_panicking_handler_answers_with_an_error() {
        let server = start(16);
        let client = Client::connect(&server.socket).await.unwrap();
        let login = Request::Login {
            account: "signal".into(),
        };
        let err = timeout(TICK, client.request(login))
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(err.to_string(), format!("daemon: {HANDLER_PANICKED}"));
        let hello = timeout(TICK, client.request(Request::Hello)).await.unwrap();
        assert!(
            matches!(hello.unwrap(), Response::Hello { pid: 42, .. }),
            "the connection serves on after the panic"
        );
    }

    #[tokio::test]
    async fn a_connection_runs_at_most_sixteen_requests_at_once() {
        let (open, gate_open) = watch::channel(false);
        let (_dir, gate, mut stream) = serve_gate(gate_open, 0).await;
        send_unread(&mut stream, 1..=40, &Request::Accounts).await;
        send_unread(&mut stream, 41..=41, &Request::Shutdown).await;
        tokio::time::sleep(TICK).await;
        assert_eq!(
            gate.started(),
            REQUESTS_IN_FLIGHT,
            "the reader waits for a permit, and Shutdown waits behind it"
        );

        open.send(true).unwrap();
        timeout(TICK * 4, async {
            while gate.started() < 41 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("every request runs once the handlers finish");
    }

    #[tokio::test]
    async fn slow_downloads_take_no_permit_and_block_no_other_request() {
        let (_open, gate_open) = watch::channel(false);
        let (_dir, gate, mut stream) = serve_gate(gate_open, 0).await;
        let download = Request::Download {
            message_id: "signal:+49:1".into(),
            attachment_id: "signal:+49:1:a0".into(),
        };
        send_unread(&mut stream, 1..=20, &download).await;
        send_unread(&mut stream, 21..=21, &Request::Accounts).await;
        tokio::time::sleep(TICK).await;
        assert_eq!(
            gate.started(),
            21,
            "the Accounts request runs beside 20 downloads"
        );
    }

    #[tokio::test]
    async fn a_client_that_does_not_read_holds_at_most_sixteen_finished_replies() {
        // Far above the socket buffer, so the writer blocks inside the first reply.
        const REPLY: usize = 1 << 20;
        let (_open, gate_open) = watch::channel(true);
        let (_dir, gate, mut stream) = serve_gate(gate_open, REPLY).await;
        send_unread(&mut stream, 1..=40, &Request::Accounts).await;
        tokio::time::sleep(TICK).await;
        let started = gate.started();
        assert!(
            (REQUESTS_IN_FLIGHT..=REQUESTS_IN_FLIGHT + 1).contains(&started),
            "a permit goes back only after the write of its reply, {started} started"
        );
    }

    #[tokio::test]
    async fn two_clients_are_served_at_once() {
        let server = start(16);
        let a = Client::connect(&server.socket).await.unwrap();
        let b = Client::connect(&server.socket).await.unwrap();
        let (ra, rb) = timeout(
            TICK,
            futures::future::join(a.request(Request::Hello), b.request(Request::Accounts)),
        )
        .await
        .unwrap();
        assert!(matches!(ra.unwrap(), Response::Hello { pid: 42, .. }));
        assert!(matches!(rb.unwrap(), Response::Ok));
    }

    #[tokio::test]
    async fn a_dropped_client_ends_its_connection() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        let listener = bind(&socket).unwrap();
        let handler: Arc<dyn Handler> = Arc::new(Fake {
            bcast: broadcast::channel(16).0,
        });
        let (client, conn) =
            futures::future::join(Client::connect(&socket), listener.accept()).await;
        let (client, conn) = (client.unwrap(), conn.unwrap());
        let served = tokio::spawn(handle_conn(conn, handler));
        let hello = timeout(TICK, client.request(Request::Hello)).await.unwrap();
        assert!(matches!(hello.unwrap(), Response::Hello { pid: 42, .. }));

        drop(client);
        let ended = timeout(TICK, served).await;
        assert!(
            ended.is_ok_and(|r| r.is_ok_and(|r| r.is_ok())),
            "the daemon reads EOF from a dropped client"
        );
    }

    #[tokio::test]
    async fn subscribed_clients_receive_broadcast_pushes_and_others_do_not() {
        let server = start(16);
        let mut subscribed = Client::connect(&server.socket).await.unwrap();
        let mut silent = Client::connect(&server.socket).await.unwrap();
        let ack = timeout(TICK, subscribed.request(Request::Subscribe))
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(ack, Response::Ok));
        let mut pushes = subscribed.take_pushes().unwrap();
        assert!(
            subscribed.take_pushes().is_none(),
            "pushes can be taken once"
        );
        server.bcast.send(log_push("signal")).unwrap();
        let Some(Pushed::Account(got)) = timeout(TICK, pushes.recv()).await.unwrap() else {
            panic!("expected an account push");
        };
        assert_eq!(got.account, "signal");
        assert!(matches!(got.push, Push::Log(s) if s == "hi"));

        let mut none = silent.take_pushes().unwrap();
        assert!(
            timeout(Duration::from_millis(20), none.recv())
                .await
                .is_err(),
            "no pushes without Subscribe"
        );
    }

    #[tokio::test]
    async fn a_second_subscribe_does_not_double_the_pushes() {
        let server = start(16);
        let mut client = Client::connect(&server.socket).await.unwrap();
        for _ in 0..2 {
            timeout(TICK, client.request(Request::Subscribe))
                .await
                .unwrap()
                .unwrap();
        }
        let mut pushes = client.take_pushes().unwrap();
        server.bcast.send(log_push("signal")).unwrap();
        server.bcast.send(log_push("telegram")).unwrap();
        let mut accounts = Vec::new();
        while let Ok(Some(Pushed::Account(got))) =
            timeout(Duration::from_millis(100), pushes.recv()).await
        {
            accounts.push(got.account);
        }
        assert_eq!(accounts, ["signal", "telegram"]);
    }

    #[tokio::test]
    async fn a_push_too_large_for_a_frame_is_dropped_and_the_next_one_arrives() {
        let server = start(16);
        let mut client = Client::connect(&server.socket).await.unwrap();
        timeout(TICK, client.request(Request::Subscribe))
            .await
            .unwrap()
            .unwrap();
        let mut pushes = client.take_pushes().unwrap();
        let huge = Pushed::Account(AccountPush {
            account: "signal".into(),
            push: Push::Log("x".repeat(super::super::MAX_FRAME as usize + 1)),
        });
        server.bcast.send(huge).unwrap();
        server.bcast.send(log_push("telegram")).unwrap();
        let Some(Pushed::Account(got)) = timeout(Duration::from_secs(10), pushes.recv())
            .await
            .unwrap()
        else {
            panic!("expected an account push");
        };
        assert_eq!(got.account, "telegram", "the oversized push never arrives");
    }

    #[tokio::test]
    async fn a_lagging_subscriber_is_told_to_resync() {
        let server = start(2);
        let mut client = Client::connect(&server.socket).await.unwrap();
        client.request(Request::Subscribe).await.unwrap();
        let mut pushes = client.take_pushes().unwrap();
        // The current-thread runtime cannot forward while this task floods the channel.
        for i in 0..10 {
            server.bcast.send(log_push(&format!("a{i}"))).unwrap();
        }
        let mut saw_resync = false;
        while let Ok(Some(ev)) = timeout(Duration::from_millis(100), pushes.recv()).await {
            if matches!(ev, Pushed::Resync) {
                saw_resync = true;
                break;
            }
        }
        assert!(saw_resync);
    }

    #[tokio::test]
    async fn a_reply_too_large_for_a_frame_comes_back_as_an_error() {
        let server = start(16);
        let client = Client::connect(&server.socket).await.unwrap();
        let err = timeout(
            Duration::from_secs(5),
            client.request(Request::Retry {
                message_id: "slack.acme:C1:1".into(),
            }),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(
            err.to_string().contains("reply too large for the socket"),
            "{err:#}"
        );
        // The writer survived: the connection still answers.
        let reply = timeout(TICK, client.request(Request::Hello))
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(reply, Response::Hello { pid: 42, .. }));
    }

    #[tokio::test]
    async fn shutdown_stops_accepting_connections() {
        let server = start(16);
        let client = Client::connect(&server.socket).await.unwrap();
        client.request(Request::Hello).await.unwrap();
        server.shutdown.send(true).unwrap();
        timeout(TICK, server.task).await.unwrap().unwrap().unwrap();
        let refused = timeout(TICK, Client::connect(&server.socket))
            .await
            .unwrap();
        assert!(refused.is_err(), "nobody accepts after shutdown");
    }

    #[tokio::test]
    async fn shutdown_closes_connected_clients_and_fails_their_pending_requests() {
        let server = start(16);
        let client = Client::connect(&server.socket).await.unwrap();
        client.request(Request::Hello).await.unwrap();
        // The fake answers History after `limit` ms. The shutdown comes first.
        let pending = tokio::spawn(async move {
            client
                .request(Request::History {
                    conv: "signal:x".parse().unwrap(),
                    before_ts: None,
                    after_ts: None,
                    limit: 400,
                })
                .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        server.shutdown.send(true).unwrap();
        timeout(TICK, server.task).await.unwrap().unwrap().unwrap();
        let err = timeout(TICK, pending).await.unwrap().unwrap().unwrap_err();
        assert_eq!(err.to_string(), "daemon connection closed");
    }

    #[tokio::test]
    async fn a_dropped_server_connection_fails_pending_requests() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        let listener = bind(&socket).unwrap();
        let client = Client::connect(&socket).await.unwrap();
        let conn = timeout(TICK, listener.accept()).await.unwrap().unwrap();
        let pending = tokio::spawn(async move { client.request(Request::Hello).await });
        tokio::task::yield_now().await;
        drop(conn);
        let err = timeout(TICK, pending).await.unwrap().unwrap().unwrap_err();
        assert_eq!(err.to_string(), "daemon connection closed");
    }

    #[tokio::test]
    async fn connect_fails_without_a_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let Err(err) = Client::connect(&dir.path().join("missing")).await else {
            panic!("connected to nothing");
        };
        assert!(
            err.to_string().contains("connect to daemon socket"),
            "{err:#}"
        );
    }

    #[test]
    fn a_push_that_does_not_fit_is_dropped_and_a_reply_becomes_an_error() {
        let too_large = || Response::Error("x".repeat(super::super::MAX_FRAME as usize + 1));
        let push = Frame {
            id: 0,
            payload: too_large(),
        };
        assert!(encode_reply(&push).is_none(), "a push has no id to answer");

        let reply = Frame {
            id: 7,
            payload: too_large(),
        };
        let bytes = encode_reply(&reply).expect("an error reply instead");
        assert!(bytes.len() < 1024);
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("reply too large for the socket"), "{text}");
    }

    #[tokio::test]
    async fn forwarding_ends_when_the_daemon_or_the_client_is_gone() {
        let (bcast, rx) = broadcast::channel(4);
        let (tx, mut frames) = mpsc::channel(4);
        let forward = tokio::spawn(forward_pushes(rx, tx));
        bcast.send(log_push("signal")).unwrap();
        let outgoing = timeout(TICK, frames.recv()).await.unwrap().unwrap();
        assert_eq!(outgoing.frame.id, 0);
        drop(bcast);
        timeout(TICK, forward).await.unwrap().unwrap();

        let (bcast, rx) = broadcast::channel(4);
        let (tx, frames) = mpsc::channel(4);
        drop(frames);
        let forward = tokio::spawn(forward_pushes(rx, tx));
        bcast.send(log_push("signal")).unwrap();
        timeout(TICK, forward).await.unwrap().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn accept_errors_pass_until_ten_in_a_row() {
        let failure = || std::io::Error::other("too many open files");
        let mut errors = AcceptErrors::default();
        let started = tokio::time::Instant::now();
        for _ in 0..9 {
            errors.record(failure()).await.unwrap();
        }
        assert_eq!(
            started.elapsed(),
            Duration::from_millis(900),
            "100 ms after each"
        );
        errors.reset();
        for _ in 0..9 {
            errors.record(failure()).await.unwrap();
        }
        let err = errors.record(failure()).await.unwrap_err();
        assert!(format!("{err:#}").contains("10 times in a row"), "{err:#}");
    }
}
