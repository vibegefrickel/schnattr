//! The daemon's rules against a real (temporary) store and fake adapters.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use tokio::{
    sync::{broadcast, mpsc, oneshot, watch},
    time::Instant,
};

use super::{
    Daemon,
    handler::pages::{Keep, fit_page, page_response},
    lock::lock_within,
    shutdown::shutdown,
    single_instance,
    startup::{
        BackgroundTasks, Shared, build_accounts, open_store, serve, serve_ipc, spawn_background,
        stored_own_ids,
    },
    supervisor::{Builder, Supervised, restart_backoff},
};
use crate::{
    adapter::{
        Adapter, AdapterContext, AdapterEvent, AdapterHandle, BlockMessages, Command, Control,
        Event, MarkRead, SendText, permanent,
    },
    config::{AccountConfig, ReadReceipts},
    ipc::{
        self, AccountPush, NetworkDelete, Push, Pushed, Request, Response, server::Handler as _,
    },
    model::{
        Attachment, Author, ConnState, ConvId, ConvKind, Conversation, Delivery, ME, Message,
        MsgKind, Network, Poll, PollVote, Reaction, Receipt, SearchScope, fixtures, fixtures::conv,
    },
    paths::Paths,
    store::{NewSend, OutboxKind, Store},
};

mod actions;
mod blocks;
mod chat_state;
mod deleted;
mod events;
mod lifecycle;
mod logout;
mod merges;
mod messages;
mod outbox;
mod receipts;
mod requests;
mod supervision;

struct Harness {
    dir: tempfile::TempDir,
    daemon: Arc<Daemon>,
    pushes: broadcast::Receiver<Pushed>,
    /// The command inbox of the fake Signal adapter. The harness drops the inboxes of other
    /// accounts.
    commands: mpsc::Receiver<Command>,
    /// The fake Signal supervisor's inbox: a test that pauses answers it from here.
    control: mpsc::Receiver<Control>,
}

/// A Signal account with a live fake adapter plus `extra` accounts whose command channels are
/// closed (they exist for listing only).
async fn harness_with(read_receipts: ReadReceipts, extra: &[(&str, Network)]) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths {
        config_dir: dir.path().join("config"),
        data_dir: dir.path().join("data"),
        cache_dir: dir.path().join("cache"),
        downloads_dir: dir.path().join("downloads"),
    };
    let store = Store::open(&dir.path().join("t.db")).await.unwrap();
    let (tx, commands) = mpsc::channel(8);
    let (control_tx, control) = mpsc::channel(1);
    let mut adapters = BTreeMap::new();
    adapters.insert(
        "signal".to_owned(),
        AdapterHandle {
            network: Network::Signal,
            cmds: tx,
            control: control_tx,
        },
    );
    for (id, network) in extra {
        let (tx, _closed) = mpsc::channel(1);
        adapters.insert(
            (*id).to_owned(),
            AdapterHandle {
                network: *network,
                cmds: tx,
                control: mpsc::channel(1).0,
            },
        );
    }
    let daemon = Daemon::for_test(store, paths, adapters, read_receipts);
    let pushes = daemon.subscribe();
    Harness {
        dir,
        daemon,
        pushes,
        commands,
        control,
    }
}

async fn harness() -> Harness {
    harness_with(ReadReceipts::OnOpen, &[]).await
}

/// A daemon whose store waits `wait` for a lock, and a second connection to hold that lock.
async fn impatient_daemon(
    dir: &std::path::Path,
    wait: Duration,
) -> (Arc<Daemon>, sqlx::SqliteConnection) {
    impatient_daemon_with(dir, wait, BTreeMap::new()).await
}

/// [`impatient_daemon`] with `adapters`.
async fn impatient_daemon_with(
    dir: &std::path::Path,
    wait: Duration,
    adapters: BTreeMap<String, AdapterHandle>,
) -> (Arc<Daemon>, sqlx::SqliteConnection) {
    use sqlx::ConnectOptions as _;
    let path = dir.join("t.db");
    let paths = Paths {
        config_dir: dir.join("config"),
        data_dir: dir.join("data"),
        cache_dir: dir.join("cache"),
        downloads_dir: dir.join("downloads"),
    };
    let store = Store::open_impatient(&path, wait).await.unwrap();
    let daemon = Daemon::for_test(store, paths, adapters, ReadReceipts::OnOpen);
    let writer = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&path)
        .connect()
        .await
        .unwrap();
    (daemon, writer)
}

fn incoming(id: &str, conv: &str, ts: i64, body: &str) -> Message {
    fixtures::message(id, conv, ts, false, body)
}

fn from(account: &str, event: Event) -> AdapterEvent {
    AdapterEvent {
        account: account.into(),
        event,
    }
}

/// Short forms of what nearly every test does. A failure fails the test.
impl Daemon {
    /// The adapter of `account` emitted `event`.
    async fn event(&self, account: &str, event: Event) {
        self.dispatch(from(account, event)).await.unwrap();
    }

    /// A stored chat row for `id`, as an earlier import left it.
    async fn put_conv(&self, id: &str) {
        self.put_row(&conv(id)).await;
    }

    async fn put_row(&self, c: &Conversation) {
        self.store.upsert_conversation(c).await.unwrap();
    }

    /// A stored message, written without the daemon's merge rules.
    async fn put_msg(&self, m: &Message) {
        self.store.upsert_message(m).await.unwrap();
    }

    /// The stored message `id`, which must exist.
    async fn stored_msg(&self, id: &str) -> Message {
        self.store.message(id).await.unwrap().unwrap()
    }

    /// The stored row of `id`, which must exist.
    async fn stored_row(&self, id: &ConvId) -> Conversation {
        self.store.conversation(id).await.unwrap().unwrap()
    }
}

/// Drain pushes until one matches, or fail.
fn expect_push(rx: &mut broadcast::Receiver<Pushed>, pred: impl Fn(&Push) -> bool) -> Push {
    while let Ok(ev) = rx.try_recv() {
        if let Pushed::Account(ev) = ev
            && pred(&ev.push)
        {
            return ev.push;
        }
    }
    panic!("expected push not broadcast");
}

/// `expect_push` for a push from background work. It waits up to five seconds.
async fn wait_push(rx: &mut broadcast::Receiver<Pushed>, pred: impl Fn(&Push) -> bool) -> Push {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let ev = rx.recv().await.expect("push stream open");
            if let Pushed::Account(ev) = ev
                && pred(&ev.push)
            {
                return ev.push;
            }
        }
    })
    .await
    .expect("expected push not broadcast")
}

/// Three incoming messages from Alice (ts 10, 20, 30) and one of ours (ts 25) in `signal:+49`.
async fn seed_thread(h: &Harness) -> ConvId {
    let id: ConvId = "signal:+49".parse().unwrap();
    h.daemon.put_conv("signal:+49").await;
    for (n, ts) in [(1, 10), (2, 20), (3, 30)] {
        let m = incoming(
            &format!("signal:+49:{n}"),
            "signal:+49",
            ts,
            &format!("alice {n}"),
        );
        h.daemon.put_msg(&m).await;
    }
    let mine = fixtures::message("signal:+49:4", "signal:+49", 25, true, "me");
    h.daemon.put_msg(&mine).await;
    h.daemon.store.touch_conversation(&id, 30).await.unwrap();
    id
}

fn messages(r: Response) -> Vec<Message> {
    page(r).0
}

/// A message page and its `more` flag.
fn page(r: Response) -> (Vec<Message>, bool) {
    let Response::Messages { messages, more } = r else {
        panic!("expected messages, got {r:?}");
    };
    (messages, more)
}

fn error(r: Response) -> String {
    let Response::Error(e) = r else {
        panic!("expected an error, got {r:?}");
    };
    e
}

fn no_command(rx: &mut mpsc::Receiver<Command>) {
    assert!(
        matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)),
        "no command reached the adapter"
    );
}

/// Answer the next React/Vote/Edit/Delete of the fake adapter with `result`. Returns what it
/// carried as (conversation, message id, one-line description).
fn answer_action(
    mut commands: mpsc::Receiver<Command>,
    result: anyhow::Result<()>,
) -> tokio::task::JoinHandle<(String, String, String)> {
    tokio::spawn(async move {
        let Some(cmd) = commands.recv().await else {
            panic!("adapter got no command");
        };
        let (conv, message_id, what, reply) = match cmd {
            Command::React(r, reply) => (
                r.conv,
                r.message_id,
                format!("react {} remove={} by={}", r.emoji, r.remove, r.sender_id),
                reply,
            ),
            Command::Vote(v, reply) => (
                v.conv,
                v.message_id,
                format!("vote {:?} count={} by={}", v.options, v.count, v.sender_id),
                reply,
            ),
            Command::Edit {
                conv,
                message_id,
                body,
                reply,
                ..
            } => (conv, message_id, format!("edit {body}"), reply),
            Command::Delete {
                conv,
                message_id,
                reply,
            } => (conv, message_id, "delete".to_owned(), reply),
            _ => panic!("unexpected command"),
        };
        reply.send(result).unwrap();
        (conv.to_string(), message_id, what)
    })
}

/// A poll of Alice in the seeded thread, with `own` as our stored vote (`None`: not voted).
fn poll_message(id: &str, own: Option<PollVote>) -> Message {
    let mut m = incoming(id, "signal:+49", 40, "Pizza?");
    m.kind = MsgKind::Poll;
    let mut poll = Poll::new(vec!["yes".into(), "no".into(), "later".into()], false);
    poll.votes.extend(own);
    m.poll = Some(poll);
    m
}

async fn seed_thread_on(daemon: &Daemon) {
    daemon.put_conv("signal:+49").await;
    for (n, ts) in [(1, 10), (2, 20), (3, 30)] {
        let m = incoming(
            &format!("signal:+49:{n}"),
            "signal:+49",
            ts,
            &format!("alice {n}"),
        );
        daemon.put_msg(&m).await;
    }
    let mine = fixtures::message("signal:+49:4", "signal:+49", 25, true, "me");
    daemon.put_msg(&mine).await;
    let pending = fixtures::message("signal:local:7", "signal:+49", 26, true, "queued");
    daemon.put_msg(&pending).await;
}

/// What a fake adapter does once started.
#[derive(Clone, Copy)]
enum Behaviour {
    /// Dies after running this long.
    Fail(Duration),
    /// Stops cleanly on its own.
    Stop,
    /// Logs every command until `Shutdown`, then stops cleanly.
    Serve,
    /// Never stops, not even on `Shutdown`.
    Hang,
    /// Ignores `Shutdown` and stops on its own after this long.
    HangFor(Duration),
}

/// Starts and commands seen by fake adapters, with the (paused) time they happened.
type Log = mpsc::UnboundedSender<(&'static str, Instant)>;
type Seen = mpsc::UnboundedReceiver<(&'static str, Instant)>;

struct FakeAdapter {
    behaviour: Behaviour,
    log: Log,
}

impl Adapter for FakeAdapter {
    fn start(
        self: Box<Self>,
        _ctx: AdapterContext,
        mut cmds: mpsc::Receiver<Command>,
    ) -> oneshot::Receiver<anyhow::Result<()>> {
        let (done, stopped) = oneshot::channel();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the test can stop reading the log and the stop of the fake adapter, and the fake adapter goes on without them"
        )]
        let _ = self.log.send(("start", Instant::now()));
        tokio::spawn(async move {
            match self.behaviour {
                Behaviour::Fail(after) => {
                    tokio::time::sleep(after).await;
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the test can stop reading the log and the stop of the fake adapter, and the fake adapter goes on without them"
                    )]
                    let _ = done.send(Err(anyhow::anyhow!("connection lost")));
                }
                Behaviour::Stop => {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the test can stop reading the log and the stop of the fake adapter, and the fake adapter goes on without them"
                    )]
                    let _ = done.send(Ok(()));
                }
                Behaviour::Serve => {
                    while let Some(cmd) = cmds.recv().await {
                        let shutdown = matches!(cmd, Command::Shutdown);
                        let name = if shutdown { "shutdown" } else { "command" };
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "the test can stop reading the log and the stop of the fake adapter, and the fake adapter goes on without them"
                        )]
                        let _ = self.log.send((name, Instant::now()));
                        if shutdown {
                            break;
                        }
                    }
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the test can stop reading the log and the stop of the fake adapter, and the fake adapter goes on without them"
                    )]
                    let _ = done.send(Ok(()));
                }
                Behaviour::Hang => {
                    let _keep = (done, cmds);
                    std::future::pending::<()>().await;
                }
                Behaviour::HangFor(after) => {
                    let _keep = cmds;
                    tokio::time::sleep(after).await;
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the test can stop reading the log and the stop of the fake adapter, and the fake adapter goes on without them"
                    )]
                    let _ = done.send(Ok(()));
                }
            }
        });
        stopped
    }
}

fn fake(behaviour: Behaviour, log: &Log) -> Box<dyn Adapter> {
    Box::new(FakeAdapter {
        behaviour,
        log: log.clone(),
    })
}

/// A builder handing out the given behaviours in order, then nothing.
fn builder(behaviours: &[Behaviour], log: &Log) -> Builder {
    let queue = std::sync::Mutex::new(
        behaviours
            .iter()
            .map(|b| fake(*b, log))
            .collect::<std::collections::VecDeque<_>>(),
    );
    Arc::new(move |_: &str, _: &AccountConfig, _: &Paths| queue.lock().unwrap().pop_front())
}

fn drain(seen: &mut Seen) -> Vec<(&'static str, Instant)> {
    std::iter::from_fn(|| seen.try_recv().ok()).collect()
}

fn names(seen: &mut Seen) -> Vec<&'static str> {
    drain(seen).into_iter().map(|e| e.0).collect()
}

/// Connect to the daemon's socket once it listens.
async fn connect(paths: &Paths) -> ipc::client::Client {
    for _ in 0..500 {
        if let Ok(c) = ipc::client::Client::connect(&paths.socket()).await {
            return c;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("daemon did not start listening");
}

/// What the fake adapter was asked to block: the conversation, the message to report and the
/// newest message the chat delete reaches.
type Blocked = (String, Option<String>, Option<String>);

/// Answer the fake adapter's next Block with `result`.
fn answer_block(
    mut commands: mpsc::Receiver<Command>,
    result: anyhow::Result<bool>,
) -> tokio::task::JoinHandle<Blocked> {
    tokio::spawn(async move {
        let Some(Command::Block {
            conv,
            messages,
            reply,
        }) = commands.recv().await
        else {
            panic!("expected a block");
        };
        reply.send(result).unwrap();
        let BlockMessages {
            last_incoming,
            newest,
        } = *messages;
        (
            conv.to_string(),
            last_incoming.map(|m| m.id),
            newest.map(|m| m.id),
        )
    })
}

fn set_draft(conv: &ConvId, body: &str, reply_to: Option<&str>) -> Request {
    Request::SetDraft {
        conv: conv.clone(),
        body: body.into(),
        reply_to: reply_to.map(Into::into),
    }
}

/// Every push broadcast so far.
fn drain_pushes(rx: &mut broadcast::Receiver<Pushed>) -> Vec<Push> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|p| match p {
            Pushed::Account(ev) => Some(ev.push),
            Pushed::Resync => None,
        })
        .collect()
}

/// Answer the next chat delete of the fake adapter with `result`. Returns the conversation and
/// the ids of the newest messages that it named.
fn answer_delete_conversation(
    mut commands: mpsc::Receiver<Command>,
    result: anyhow::Result<bool>,
) -> tokio::task::JoinHandle<(String, Vec<String>)> {
    tokio::spawn(async move {
        let Some(Command::DeleteConversation {
            conv,
            newest,
            reply,
        }) = commands.recv().await
        else {
            panic!("expected a chat delete");
        };
        reply.send(result).unwrap();
        (conv.to_string(), newest.into_iter().map(|m| m.id).collect())
    })
}

/// The seeded thread `signal:+49`, deleted with the network agreeing. This function drains the
/// pushes so far.
async fn deleted_thread(h: &mut Harness) -> ConvId {
    seed_thread_on(&h.daemon).await;
    let id: ConvId = "signal:+49".parse().unwrap();
    let commands = std::mem::replace(&mut h.commands, mpsc::channel(1).1);
    let answerer = answer_delete_conversation(commands, Ok(true));
    let r = h
        .daemon
        .handle(Request::DeleteConversation { conv: id.clone() })
        .await;
    assert!(matches!(r, Response::ConversationDeleted { .. }), "{r:?}");
    answerer.await.unwrap();
    while h.pushes.try_recv().is_ok() {}
    id
}

/// The log lines at `debug` and above, for the thread of the test, while the guard lives.
fn capture_logs() -> (tracing::subscriber::DefaultGuard, LogSink) {
    let sink = LogSink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .without_time()
        .with_target(false)
        .finish();
    (tracing::subscriber::set_default(subscriber), sink)
}

#[derive(Clone, Default)]
struct LogSink(Arc<std::sync::Mutex<Vec<u8>>>);

impl LogSink {
    /// The captured lines with `needle`.
    fn lines(&self, needle: &str) -> Vec<String> {
        String::from_utf8(self.0.lock().unwrap().clone())
            .unwrap()
            .lines()
            .filter(|line| line.contains(needle))
            .map(str::to_owned)
            .collect()
    }
}

impl std::io::Write for LogSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
