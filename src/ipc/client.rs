use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow};
use interprocess::local_socket::{
    GenericFilePath,
    tokio::{Stream, prelude::*},
};
use tokio::{
    io::AsyncRead,
    sync::{Mutex, mpsc, mpsc::error::TrySendError, oneshot},
    task::JoinHandle,
};

use super::Pushed;
use super::{Frame, Request, Response, read_frame, write_frame};
use crate::adapters::common::AbortOnDrop;

/// Pushes that wait for the UI thread. Past that count, the reader drops them for a `Resync`.
const PUSH_QUEUE: usize = 1024;
/// How long a request waits for its answer.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// A pause waits until a stuck adapter stops (a Signal import). It stays under the 10 minutes of
/// the supervisor (`daemon::supervisor`, `control`), so a login reads its own timeout, never a
/// refusal of the supervisor, and stops.
const PAUSE_TIMEOUT: Duration = Duration::from_mins(5);
/// A logout revokes (up to 30 s), holds the adapter stopped (up to the 10 minutes of the
/// supervisor), then deletes every row of the account. It waits longer than all of that, so the client always
/// reads the real end and deletes the Keychain items only after a done logout.
const LOGOUT_TIMEOUT: Duration = Duration::from_mins(15);
/// A download of a large file runs for minutes (Slack alone allows 10 minutes and more).
const DOWNLOAD_TIMEOUT: Duration = Duration::from_mins(30);

/// The daemon closed the connection after the request went out and before its reply. A
/// `Shutdown` can end so, and `schnattr daemon stop` tells it apart by this type.
#[derive(Debug)]
pub(crate) struct Closed;

impl std::fmt::Display for Closed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("daemon connection closed")
    }
}

impl std::error::Error for Closed {}

/// The daemon answered the request with an error, so a caller tells a refusal apart from a
/// timeout or a closed connection.
#[derive(Debug)]
pub(crate) struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "daemon: {}", self.0)
    }
}

impl std::error::Error for Refused {}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Response>>>>;

pub(crate) struct Client {
    /// The socket for writes. The reader task holds the other `Arc`, and the lock keeps frames
    /// whole.
    send: Mutex<Arc<Stream>>,
    pending: Pending,
    next_id: AtomicU64,
    pushes: Option<mpsc::Receiver<Pushed>>,
    /// The reader task. It goes with the client, so its `Arc` drops and the daemon reads EOF.
    _reader: AbortOnDrop,
}

impl Client {
    pub(crate) async fn connect(path: &Path) -> Result<Self> {
        let name = path.to_fs_name::<GenericFilePath>()?;
        let conn = Stream::connect(name)
            .await
            .with_context(|| format!("connect to daemon socket {}", path.display()))?;
        let conn = Arc::new(conn);
        let pending: Pending = Arc::default();
        let (push_tx, push_rx) = mpsc::channel::<Pushed>(PUSH_QUEUE);
        let (recv, waiters) = (Arc::clone(&conn), Arc::clone(&pending));
        let reader = tokio::spawn(async move { read_frames(&*recv, waiters, push_tx).await });

        Ok(Self {
            send: Mutex::new(conn),
            pending,
            next_id: AtomicU64::new(1),
            pushes: Some(push_rx),
            _reader: AbortOnDrop(reader),
        })
    }

    pub(crate) const fn take_pushes(&mut self) -> Option<mpsc::Receiver<Pushed>> {
        self.pushes.take()
    }

    pub(crate) async fn request(&self, req: Request) -> Result<Response> {
        let timeout = timeout_of(&req);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        let written = {
            let send = self.send.lock().await;
            write_frame(&mut &**send, &Frame { id, payload: req }).await
        };
        if let Err(e) = written {
            self.pending.lock().await.remove(&id);
            return Err(e);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Response::Error(e))) => Err(Refused(e).into()),
            Ok(Ok(resp)) => Ok(resp),
            Ok(Err(_)) => Err(Closed.into()),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(anyhow!("daemon request timed out"))
            }
        }
    }
}

/// How long `req` waits for its answer: the slow requests get more time.
const fn timeout_of(req: &Request) -> Duration {
    match req {
        Request::Logout { .. } => LOGOUT_TIMEOUT,
        Request::PauseAccount { .. } => PAUSE_TIMEOUT,
        Request::Download { .. } => DOWNLOAD_TIMEOUT,
        _ => REQUEST_TIMEOUT,
    }
}

/// The reader: responses to their waiters, pushes to the queue of the UI, until the socket
/// closes.
async fn read_frames<R: AsyncRead + Unpin>(
    mut recv: R,
    pending: Pending,
    push_tx: mpsc::Sender<Pushed>,
) {
    let mut pushes = PushQueue {
        tx: push_tx,
        resync: None,
    };
    loop {
        match read_frame::<_, Frame<Response>>(&mut recv).await {
            Ok(Some(frame)) if frame.id == 0 => {
                if let Response::Push(push) = frame.payload
                    && !pushes.push(push)
                {
                    break;
                }
            }
            Ok(Some(frame)) => {
                // Take the waiter out first, so that the answer does not hold the lock.
                let waiter = pending.lock().await.remove(&frame.id);
                if let Some(tx) = waiter {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the caller can stop waiting (a timeout) and drop its receiver"
                    )]
                    let _ = tx.send(frame.payload);
                }
            }
            Ok(None) => break,
            Err(e) => {
                tracing::warn!("ipc read error: {e:#}");
                break;
            }
        }
    }
    // The drop of the senders of the map wakes every waiting request with an error.
    pending.lock().await.clear();
}

/// Pushes never block the reader: a response must get through while the UI is busy (the first
/// load waits for one without draining pushes). A full queue drops the push and owes the UI one
/// `Resync`. The reader delivers it as soon as there is room. It owes one at a time, for any
/// count of dropped pushes.
struct PushQueue {
    tx: mpsc::Sender<Pushed>,
    resync: Option<JoinHandle<()>>,
}

impl PushQueue {
    /// False once the UI is gone.
    fn push(&mut self, push: Pushed) -> bool {
        match self.tx.try_send(push) {
            Ok(()) => true,
            Err(TrySendError::Closed(_)) => false,
            Err(TrySendError::Full(_)) => {
                self.owe_resync();
                true
            }
        }
    }

    fn owe_resync(&mut self) {
        if self.resync.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        tracing::warn!("push queue full, dropping pushes for a resync");
        let tx = self.tx.clone();
        self.resync = Some(tokio::spawn(async move {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the TUI drops the receiver only when it quits, and then nobody needs the resync"
            )]
            let _ = tx.send(Pushed::Resync).await;
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::{AccountPush, Push};

    fn push_frame() -> Frame<Response> {
        Frame {
            id: 0,
            payload: Response::Push(Pushed::Account(AccountPush {
                account: "signal".into(),
                push: Push::Linked,
            })),
        }
    }

    #[tokio::test]
    async fn a_request_that_cannot_be_written_leaves_no_waiter() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        let _listener = crate::ipc::server::bind(&socket).unwrap();
        let client = Client::connect(&socket).await.unwrap();
        let too_large = Request::SendText {
            conv: "signal:x".parse().unwrap(),
            body: "x".repeat(crate::ipc::MAX_FRAME as usize + 1),
            reply_to: None,
        };
        client.request(too_large).await.unwrap_err();
        assert!(client.pending.lock().await.is_empty());
    }

    #[test]
    fn the_slow_requests_wait_longer_than_the_others() {
        let download = Request::Download {
            message_id: "m".into(),
            attachment_id: "a".into(),
        };
        assert!(timeout_of(&download) > Duration::from_mins(11));
        // The supervisor answers a pause within 10 minutes. A logout waits past that, and a
        // pause gives up before it.
        let supervisor = Duration::from_mins(10);
        let account = || "signal".to_owned();
        assert!(timeout_of(&Request::Logout { account: account() }) > supervisor);
        let pause = timeout_of(&Request::PauseAccount { account: account() });
        assert!(REQUEST_TIMEOUT < pause && pause < supervisor);
        assert_eq!(timeout_of(&Request::Accounts), REQUEST_TIMEOUT);
    }

    #[tokio::test]
    async fn a_full_push_queue_never_delays_a_response_and_owes_one_resync() {
        let (mut daemon, tui) = tokio::io::duplex(1 << 20);
        let pending: Pending = Arc::default();
        let (push_tx, mut push_rx) = mpsc::channel(4);
        let reader = tokio::spawn(read_frames(tui, Arc::clone(&pending), push_tx));
        let (tx, rx) = oneshot::channel();
        pending.lock().await.insert(7, tx);
        // Far more pushes than the queue holds, with nobody draining it, then the response.
        for _ in 0..40 {
            write_frame(&mut daemon, &push_frame()).await.unwrap();
        }
        write_frame(
            &mut daemon,
            &Frame {
                id: 7,
                payload: Response::Ok,
            },
        )
        .await
        .unwrap();
        let resp = tokio::time::timeout(Duration::from_secs(5), rx)
            .await
            .expect("the response is not stuck behind the pushes")
            .unwrap();
        assert!(matches!(resp, Response::Ok));

        // Drain: the kept pushes, then exactly one Resync for everything dropped.
        drop(daemon);
        reader.await.unwrap();
        let mut got = Vec::new();
        while let Some(ev) = push_rx.recv().await {
            got.push(ev);
        }
        let resyncs = got.iter().filter(|e| matches!(e, Pushed::Resync)).count();
        let kept = got
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    Pushed::Account(AccountPush {
                        push: Push::Linked,
                        ..
                    })
                )
            })
            .count();
        assert_eq!(resyncs, 1, "{got:?}");
        assert!((4..40).contains(&kept), "{kept} kept of 40");
    }

    #[tokio::test]
    async fn a_second_overflow_owes_another_resync_once_the_first_was_delivered() {
        let (mut daemon, tui) = tokio::io::duplex(1 << 20);
        let (push_tx, mut push_rx) = mpsc::channel(2);
        let reader = tokio::spawn(read_frames(tui, Arc::default(), push_tx));
        for _ in 0..10 {
            write_frame(&mut daemon, &push_frame()).await.unwrap();
        }
        // Let the reader overflow, then make room so the owed Resync arrives.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut got = Vec::new();
        for _ in 0..3 {
            got.push(push_rx.recv().await.unwrap());
        }
        assert_eq!(
            got.iter().filter(|e| matches!(e, Pushed::Resync)).count(),
            1,
            "{got:?}"
        );
        for _ in 0..10 {
            write_frame(&mut daemon, &push_frame()).await.unwrap();
        }
        drop(daemon);
        reader.await.unwrap();
        while let Some(ev) = push_rx.recv().await {
            got.push(ev);
        }
        assert_eq!(
            got.iter().filter(|e| matches!(e, Pushed::Resync)).count(),
            2,
            "{got:?}"
        );
    }

    #[tokio::test]
    async fn the_reader_ends_when_the_ui_is_gone() {
        let (mut daemon, tui) = tokio::io::duplex(1 << 16);
        let (push_tx, push_rx) = mpsc::channel(4);
        let reader = tokio::spawn(read_frames(tui, Arc::default(), push_tx));
        drop(push_rx);
        write_frame(&mut daemon, &push_frame()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), reader)
            .await
            .expect("the reader stops with nobody to push to")
            .unwrap();
    }

    #[tokio::test]
    async fn a_broken_frame_ends_the_reader_and_wakes_waiting_requests() {
        let (mut daemon, tui) = tokio::io::duplex(1 << 16);
        let pending: Pending = Arc::default();
        let (push_tx, _push_rx) = mpsc::channel(4);
        let (tx, rx) = oneshot::channel();
        pending.lock().await.insert(3, tx);
        let reader = tokio::spawn(read_frames(tui, Arc::clone(&pending), push_tx));
        // A length header far beyond the frame limit.
        tokio::io::AsyncWriteExt::write_all(&mut daemon, &u32::MAX.to_le_bytes())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), reader)
            .await
            .unwrap()
            .unwrap();
        assert!(
            rx.await.is_err(),
            "the waiting request learns the daemon is gone"
        );
    }

    #[tokio::test]
    async fn an_error_answer_is_a_refusal_with_the_text_of_the_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        let listener = crate::ipc::server::bind(&socket).unwrap();
        let client = Client::connect(&socket).await.unwrap();
        let mut daemon = listener.accept().await.unwrap();
        let answer = tokio::spawn(async move {
            let frame: Frame<Request> = read_frame(&mut daemon).await.unwrap().unwrap();
            let refusal = Frame {
                id: frame.id,
                payload: Response::Error("not linked".into()),
            };
            write_frame(&mut daemon, &refusal).await.unwrap();
            daemon
        });
        let err = client.request(Request::Hello).await.unwrap_err();
        let _daemon = answer.await.unwrap();
        assert!(err.is::<Refused>(), "{err:#}");
        assert_eq!(err.to_string(), "daemon: not linked");
    }

    #[tokio::test]
    async fn a_request_the_daemon_never_answers_times_out_and_is_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        let listener = crate::ipc::server::bind(&socket).unwrap();
        let client = Client::connect(&socket).await.unwrap();
        let _held = listener.accept().await.unwrap();
        tokio::time::pause();
        let err = client.request(Request::Hello).await.unwrap_err();
        tokio::time::resume();
        assert_eq!(err.to_string(), "daemon request timed out");
        assert!(client.pending.lock().await.is_empty());
    }
}
