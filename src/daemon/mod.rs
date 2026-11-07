//! The always-on process. It owns the adapters and the store, and it serves the TUI over the
//! local socket. It drains the outbox, so sends survive a time offline.
//!
//! `events` merges what adapters report into the store. `outbox` queues and retries sends.
//! `handler` answers IPC requests from the TUI and the CLI. `supervisor` restarts adapters.

mod deleted;
mod events;
mod handler;
mod logout;
mod merge;
mod outbox;
mod own;
mod prune;
mod receipts;
mod supervisor;
#[cfg(test)]
mod tests;
mod watchdog;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    io::{Seek as _, Write as _},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Result, anyhow};
use futures::FutureExt as _;
use indexmap::IndexMap;
use tokio::{
    signal::unix::SignalKind,
    sync::{Notify, RwLock, broadcast, mpsc, oneshot, watch},
};

pub use logout::remove_account_dirs;
pub use prune::replace_backups;
use supervisor::{Builder, Supervised};

use crate::{
    adapter::{AdapterContext, AdapterEvent, AdapterHandle, Command, Control},
    adapters,
    config::{Config, ReadReceipts},
    ipc::{self, AccountPush, Push, Pushed, Request, Response},
    model::{Account, ConnState},
    paths::Paths,
    store::Store,
};

pub struct Daemon {
    /// Itself, for work that outlives a request (a block the network finishes late).
    this: Weak<Self>,
    store: Store,
    adapters: BTreeMap<String, AdapterHandle>,
    /// In config.toml order.
    accounts: RwLock<IndexMap<String, Account>>,
    paths: Paths,
    read_receipts: ReadReceipts,
    /// Cap for the media cache, enforced daily by `prune`.
    media_cache_mb: u64,
    bcast: broadcast::Sender<Pushed>,
    shutdown: Notify,
    /// One wake-up handle per account for the outbox worker.
    outbox_wake: HashMap<String, Arc<Wake>>,
    /// Conversations whose stored row changed. `flush_touched` pushes them.
    touched: tokio::sync::Mutex<HashSet<crate::model::ConvId>>,
    touched_notify: Notify,
    /// Accounts whose stale conversations a background task deletes now.
    sweeping: Arc<std::sync::Mutex<HashSet<String>>>,
    /// Pinned or drafted chats that the network no longer lists, each logged once per run.
    kept_logged: Arc<std::sync::Mutex<HashSet<crate::model::ConvId>>>,
    /// Per account, the network ids that mean us (`Event::Identity`).
    own_ids: RwLock<HashMap<String, BTreeSet<String>>>,
    /// Conversations that the user blocked. The daemon drops all that an adapter still says
    /// about them.
    blocked: RwLock<HashSet<crate::model::ConvId>>,
    /// Chats that the user deleted, with the time that the delete reaches up to. The daemon
    /// drops older content from the network. A newer message brings the chat back
    /// (`deleted.rs`).
    deleted: RwLock<HashMap<crate::model::ConvId, i64>>,
    /// The latest announcement of a deleted chat that is not back. After the chat comes back,
    /// it becomes the row of the chat.
    parked: tokio::sync::Mutex<HashMap<crate::model::ConvId, crate::model::Conversation>>,
    /// Merges (`from`, `into`) that the store holds and whose pushes did not go out yet. A
    /// retry after a busy store finds nothing to merge and still owes them (`merge.rs`).
    merges_due: tokio::sync::Mutex<HashSet<(crate::model::ConvId, crate::model::ConvId)>>,
    /// Receipts that came before their message, oldest first, by message id (`events.rs`).
    early_receipts: std::sync::Mutex<IndexMap<String, crate::model::Delivery>>,
    /// Accounts that the user logged out in this run. The daemon drops events still queued from
    /// their adapter until `Request::ResumeAccount` starts it again.
    logged_out: RwLock<HashSet<String>>,
    /// Runs the core tasks. When one of them is gone, the daemon stops.
    watchdog: Arc<watchdog::Watchdog>,
}

/// What wakes an account's outbox worker, and whether it owes a pass over read receipts.
struct Wake {
    notify: Notify,
    /// Set at start and on every reconnect: the worker re-sends owed read receipts once.
    receipts_due: AtomicBool,
}

impl Wake {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            notify: Notify::new(),
            receipts_due: AtomicBool::new(true),
        })
    }
}

pub async fn run(paths: Paths, cfg: Config) -> Result<()> {
    let build: Builder = Arc::new(|account, cfg, paths| Some(adapters::build(account, cfg, paths)));
    serve(paths, cfg, &build, load_contacts()).await
}

/// The first load of macOS Contacts. `serve` starts the watched reload after it.
async fn load_contacts() -> Arc<adapters::contacts::Contacts> {
    let contacts = first_contacts_load(adapters::contacts::Contacts::load()).await;
    tracing::info!(
        "contacts: {} phone/e-mail entries from macOS Contacts",
        contacts.entries()
    );
    Arc::new(contacts)
}

/// A corrupt Contacts database must not stop the daemon at each start. A panicking first load
/// gives an empty book, and the reload tries again at its next check.
async fn first_contacts_load(
    load: impl Future<Output = adapters::contacts::Contacts>,
) -> adapters::contacts::Contacts {
    std::panic::AssertUnwindSafe(load)
        .catch_unwind()
        .await
        .unwrap_or_else(|panic| {
            tracing::error!(
                "contacts: the first load panicked: {}. The daemon starts without Contacts names \
                 and tries again at the next check.",
                watchdog::panic_text(panic.as_ref())
            );
            adapters::contacts::Contacts::default()
        })
}

/// The daemon's life from lock to shutdown. The caller gives the adapter builder and the
/// contacts, so tests run it without networks and without the real address book.
async fn serve(
    paths: Paths,
    cfg: Config,
    build: &Builder,
    contacts: impl Future<Output = Arc<adapters::contacts::Contacts>>,
) -> Result<()> {
    paths.ensure_dirs()?;
    let _lock = single_instance(&paths).await?;
    let store = open_store(&paths).await?;
    let blocked = store.blocked_conversations().await?.into_iter().collect();
    let deleted = store.deleted_conversations().await?.into_iter().collect();
    let own_ids = stored_own_ids(&store, &cfg).await?;
    let (ev_tx, ev_rx) = mpsc::channel::<AdapterEvent>(8192);
    let (bcast, _) = broadcast::channel::<Pushed>(8192);
    let contacts = contacts.await;
    let stored = stored_chats(&store, &cfg).await?;
    let watchdog = Arc::new(watchdog::Watchdog::default());
    watchdog.spawn(
        "the contacts reload",
        reload_contacts(Arc::clone(&contacts)),
    );
    let shared = Shared {
        events: &ev_tx,
        contacts: &contacts,
        stored: &stored,
    };
    let wired = build_accounts(&cfg, &paths, &shared, build, &watchdog);
    drop(ev_tx);

    let daemon = Arc::new_cyclic(|this| Daemon {
        this: Weak::clone(this),
        store,
        adapters: wired.adapters,
        accounts: RwLock::new(wired.accounts),
        paths: paths.clone(),
        read_receipts: cfg.read_receipts,
        media_cache_mb: cfg.media_cache_mb,
        bcast,
        shutdown: Notify::new(),
        outbox_wake: wired.outbox_wake,
        touched: tokio::sync::Mutex::default(),
        touched_notify: Notify::new(),
        sweeping: Arc::default(),
        kept_logged: Arc::default(),
        own_ids: RwLock::new(own_ids),
        blocked: RwLock::new(blocked),
        deleted: RwLock::new(deleted),
        parked: tokio::sync::Mutex::default(),
        merges_due: tokio::sync::Mutex::default(),
        early_receipts: std::sync::Mutex::default(),
        logged_out: RwLock::default(),
        watchdog,
    });
    let dispatcher = spawn_background(&daemon, ev_rx);
    let (sd_tx, sd_rx) = watch::channel(false);
    let server = serve_ipc(&daemon, sd_rx)?;

    wait_for_shutdown(&daemon).await;
    let failed = daemon.watchdog.reason().map(str::to_owned);
    let tasks = BackgroundTasks {
        supervisors: wired.supervisors,
        server,
        dispatcher,
    };
    shutdown(&daemon, sd_tx, tasks).await;
    // A non-zero exit. The TUI's reconnect starts a fresh daemon.
    failed.map_or(Ok(()), |reason| Err(anyhow!("stopped: {reason}")))
}

/// Open the store and repair what a previous run left behind.
async fn open_store(paths: &Paths) -> Result<Store> {
    let store = Store::open(&paths.store_db()).await?;
    let emptied = store.delete_empty_conversations().await?;
    if emptied > 0 {
        tracing::info!("dropped {emptied} empty placeholder conversations");
    }
    let recovered = store.outbox_recover().await?;
    if recovered > 0 {
        tracing::info!("outbox: {recovered} interrupted sends re-queued");
    }
    Ok(store)
}

fn serve_ipc(
    daemon: &Arc<Daemon>,
    shutdown: watch::Receiver<bool>,
) -> Result<tokio::task::JoinHandle<Option<Result<()>>>> {
    let socket = daemon.paths.socket();
    let listener = ipc::server::bind(&socket)?;
    tracing::info!(
        "daemon pid {} listening on {}",
        std::process::id(),
        socket.display()
    );
    let handler: Arc<dyn ipc::server::Handler> = Arc::<Daemon>::clone(daemon);
    let watchdog = Arc::clone(&daemon.watchdog);
    Ok(daemon.watchdog.spawn("the ipc server", async move {
        let served = ipc::server::serve(listener, handler, shutdown).await;
        if let Err(e) = &served {
            watchdog.fail(format!("the ipc server stopped: {e:#}"));
        }
        served
    }))
}

async fn wait_for_shutdown(daemon: &Daemon) {
    let reason = tokio::select! {
        _ = tokio::signal::ctrl_c() => "ctrl-c",
        () = signalled(SignalKind::terminate()) => "sigterm",
        // The daemon has its own session, so a hangup comes only from a sender who means it.
        () = signalled(SignalKind::hangup()) => "sighup",
        () = daemon.shutdown.notified() => "shutdown requested over ipc",
        () = daemon.watchdog.failed() => "a core task is gone",
    };
    tracing::info!("{reason}");
}

/// Resolves on the signal `kind` (SIGTERM from the TUI, launchctl bootout or kickstart -k,
/// SIGHUP), so adapters still stop cleanly.
async fn signalled(kind: SignalKind) {
    match tokio::signal::unix::signal(kind) {
        Ok(mut received) => {
            received.recv().await;
        }
        Err(_) => std::future::pending().await,
    }
}

/// What `build_accounts` wires up per configured account.
struct Wired {
    adapters: BTreeMap<String, AdapterHandle>,
    accounts: IndexMap<String, Account>,
    outbox_wake: HashMap<String, Arc<Wake>>,
    supervisors: Vec<tokio::task::JoinHandle<Option<()>>>,
}

/// What each adapter context shares: the event channel, macOS Contacts, and the chats that the
/// store holds for each account.
struct Shared<'a> {
    events: &'a mpsc::Sender<AdapterEvent>,
    contacts: &'a Arc<adapters::contacts::Contacts>,
    stored: &'a HashMap<String, Arc<[String]>>,
}

/// The remotes of the stored chats of each configured account, for the adapter contexts.
async fn stored_chats(store: &Store, cfg: &Config) -> Result<HashMap<String, Arc<[String]>>> {
    let mut stored = HashMap::new();
    for account in cfg.accounts.keys() {
        let ids = store.conversation_ids(account).await?;
        let remotes: Vec<String> = ids.into_iter().map(|id| id.remote).collect();
        stored.insert(account.clone(), Arc::from(remotes));
    }
    Ok(stored)
}

/// The own ids that each configured account reported before. So the daemon files content under
/// `ME` from the first event on, before the adapter reports its ids again.
async fn stored_own_ids(store: &Store, cfg: &Config) -> Result<HashMap<String, BTreeSet<String>>> {
    let mut own = HashMap::new();
    for account in cfg.accounts.keys() {
        let ids = store.own_ids(account).await?;
        if !ids.is_empty() {
            own.insert(account.clone(), ids.into_iter().collect());
        }
    }
    Ok(own)
}

/// Start one supervised adapter per account. List networks without an adapter as errors, so
/// the TUI can say why they are missing.
fn build_accounts(
    cfg: &Config,
    paths: &Paths,
    shared: &Shared<'_>,
    build: &Builder,
    watchdog: &Arc<watchdog::Watchdog>,
) -> Wired {
    let mut built = Wired {
        adapters: BTreeMap::new(),
        accounts: IndexMap::new(),
        outbox_wake: HashMap::new(),
        supervisors: Vec::new(),
    };
    for (id, acc_cfg) in &cfg.accounts {
        let network = acc_cfg.network();
        let label = acc_cfg.label().map_or_else(|| id.clone(), str::to_owned);
        let state = match build(id, acc_cfg, paths) {
            Some(adapter) => {
                let (cmd_tx, cmd_rx) = mpsc::channel::<Command>(64);
                let (control_tx, control_rx) = mpsc::channel::<Control>(4);
                let supervised = Supervised {
                    account: id.clone(),
                    cfg: acc_cfg.clone(),
                    paths: paths.clone(),
                    build: Arc::clone(build),
                    ctx: AdapterContext {
                        account: id.clone(),
                        network,
                        media_dir: paths.media_dir(id),
                        events: shared.events.clone(),
                        contacts: Arc::clone(shared.contacts),
                        stored_chats: shared.stored.get(id).cloned().unwrap_or_default(),
                    },
                };
                built.supervisors.push(watchdog.spawn(
                    format!("the {id} supervisor"),
                    supervised.run(adapter, cmd_rx, control_rx),
                ));
                built.adapters.insert(
                    id.clone(),
                    AdapterHandle {
                        network,
                        cmds: cmd_tx,
                        control: control_tx,
                    },
                );
                built.outbox_wake.insert(id.clone(), Wake::new());
                ConnState::Connecting
            }
            None => ConnState::Error("adapter not implemented yet".into()),
        };
        built.accounts.insert(
            id.clone(),
            Account {
                id: id.clone(),
                network,
                label,
                state,
            },
        );
    }
    built
}

/// New contacts show up without a daemon restart. The databases change rarely, so a slow
/// mtime check is enough.
async fn reload_contacts(contacts: Arc<adapters::contacts::Contacts>) {
    run_contacts_checks(CONTACTS_CHECK, || {
        let contacts = Arc::clone(&contacts);
        async move {
            if contacts.stale() {
                contacts.reload().await;
                tracing::info!("contacts: reloaded, {} entries", contacts.entries());
            }
        }
    })
    .await;
}

/// How often the contacts reload looks at the modification times of the databases.
const CONTACTS_CHECK: Duration = Duration::from_secs(300);

/// Run `step` after each `period`. Log a panicking step (a corrupt Contacts database), and let
/// the next period try again. So only a panic of the loop itself reaches the watchdog.
#[expect(clippy::infinite_loop, reason = "runs for the daemon's lifetime")]
async fn run_contacts_checks<F, Step>(period: Duration, mut step: F)
where
    F: FnMut() -> Step,
    Step: Future<Output = ()>,
{
    let mut ticks = tokio::time::interval(period);
    ticks.tick().await;
    let mut last_panic = None;
    loop {
        ticks.tick().await;
        let outcome = std::panic::AssertUnwindSafe(step()).catch_unwind().await;
        let panic = outcome.err();
        report_reload_panic(&mut last_panic, panic.as_deref().map(watchdog::panic_text));
    }
}

/// A database that panics at each check must not fill the log. A new panic text logs at
/// `error`, the same text again at `debug`, and a good check forgets the text.
fn report_reload_panic(last: &mut Option<String>, panic: Option<&str>) {
    let Some(text) = panic else {
        *last = None;
        return;
    };
    if last.as_deref() == Some(text) {
        tracing::debug!("contacts: the reload panicked again: {text}");
    } else {
        tracing::error!("contacts: the reload panicked: {text}. The next check tries again.");
        *last = Some(text.to_owned());
    }
}

/// Start the watched background tasks: the event dispatcher, the debounced conversation push,
/// housekeeping and one outbox worker per account. Return the dispatcher. It ends after every
/// adapter drops its sender.
fn spawn_background(
    daemon: &Arc<Daemon>,
    mut ev_rx: mpsc::Receiver<AdapterEvent>,
) -> tokio::task::JoinHandle<Option<()>> {
    let watchdog = &daemon.watchdog;
    watchdog.spawn("the conversation push", Arc::clone(daemon).flush_touched());
    watchdog.spawn("housekeeping", Arc::clone(daemon).housekeeping_loop());
    for account in daemon.outbox_wake.keys().cloned() {
        let d = Arc::clone(daemon);
        watchdog.spawn(format!("the {account} outbox"), async move {
            d.outbox_worker(account).await;
        });
    }
    let d = Arc::clone(daemon);
    watchdog.spawn("the event dispatcher", async move {
        while let Some(ev) = ev_rx.recv().await {
            d.dispatch_retrying(ev).await;
        }
    })
}

struct BackgroundTasks {
    supervisors: Vec<tokio::task::JoinHandle<Option<()>>>,
    server: tokio::task::JoinHandle<Option<Result<()>>>,
    dispatcher: tokio::task::JoinHandle<Option<()>>,
}

/// Stop adapters first, so presage and `WhatsApp` finish their store writes before we exit.
/// Abandon a stuck adapter after five seconds, so it does not block the shutdown.
async fn shutdown(daemon: &Daemon, sd_tx: watch::Sender<bool>, tasks: BackgroundTasks) {
    for a in daemon.adapters.values() {
        let _ = a.cmds.send(Command::Shutdown).await;
    }
    let _ = sd_tx.send(true);
    let all_stopped = tokio::time::timeout(Duration::from_secs(5), async {
        for s in tasks.supervisors {
            if let Err(e) = s.await {
                tracing::warn!("adapter supervisor panicked: {e}");
            }
        }
        // The watchdog reported a panic or an error already.
        if let Err(e) = tasks.server.await {
            tracing::warn!("ipc server: {e}");
        }
        let _ = tasks.dispatcher.await;
    })
    .await;
    if all_stopped.is_err() {
        tracing::warn!("shutdown timed out. Some adapter did not stop in time.");
    }
    daemon.store.close().await;
    let _ = std::fs::remove_file(daemon.paths.socket());
}

/// How long a starting daemon waits for the lock of a daemon on its way out. The old process
/// keeps `daemon.lock` while its adapters stop, after its socket is already gone.
const LOCK_WAIT: Duration = Duration::from_secs(10);

/// Refuse to start next to a running daemon: two of them both open the protocol stores
/// and the second silently takes over the socket. The returned file holds an exclusive
/// `flock` for the life of the process.
pub(crate) async fn single_instance(paths: &Paths) -> Result<std::fs::File> {
    if let Ok(c) = ipc::client::Client::connect(&paths.socket()).await
        && let Ok(Response::Hello { pid, .. }) = c.request(Request::Hello).await
    {
        anyhow::bail!("another daemon is already running (pid {pid})");
    }
    lock_within(paths, LOCK_WAIT).await
}

/// The exclusive lock on `daemon.lock`, retried for `wait`: a daemon shutting down holds it a
/// few seconds longer than its socket.
async fn lock_within(paths: &Paths, wait: Duration) -> Result<std::fs::File> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if let Some(file) = try_lock(&paths.lock_file())? {
            write_pid(&file)?;
            return Ok(file);
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "another daemon holds {} (a stale socket?)",
            paths.lock_file().display()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Write the pid of this process into the held lock file, so a TUI can stop a holder that
/// does not answer on the socket.
fn write_pid(mut file: &std::fs::File) -> Result<()> {
    file.set_len(0)?;
    file.seek(std::io::SeekFrom::Start(0))?;
    writeln!(file, "{}", std::process::id())?;
    file.flush()?;
    Ok(())
}

/// Whether a process holds `daemon.lock`: a daemon that starts, serves or stops, also while it
/// does not answer on the socket. The probe holds the lock only for this call, and it makes no
/// file: without one, no process holds the lock.
pub(crate) fn lock_is_held(paths: &Paths) -> Result<bool> {
    let path = paths.lock_file();
    match std::fs::File::open(&path) {
        Ok(file) => Ok(lock_file(file, &path)?.is_none()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(anyhow!("open {}: {e}", path.display())),
    }
}

/// The pid that the holder of `daemon.lock` wrote. An empty or unreadable file gives `None`.
/// The pid is current only while [`lock_is_held`]. A daemon of a build before this pid writes
/// nothing. It leaves the pid of an earlier daemon, which can name an unrelated process by now.
pub(crate) fn lock_holder(paths: &Paths) -> Option<u32> {
    std::fs::read_to_string(paths.lock_file())
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// `None` while another process holds the lock.
fn try_lock(path: &std::path::Path) -> Result<Option<std::fs::File>> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    lock_file(file, path)
}

/// `file` with its exclusive lock, `None` while another process holds it.
fn lock_file(file: std::fs::File, path: &std::path::Path) -> Result<Option<std::fs::File>> {
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(anyhow!("lock {}: {e}", path.display())),
    }
}

impl Daemon {
    /// Push to every connected client. A push without a listener is fine.
    pub(super) fn broadcast(&self, account: impl Into<String>, push: Push) {
        let account = account.into();
        let _ = self
            .bcast
            .send(Pushed::Account(AccountPush { account, push }));
    }

    /// Tell every connected client to reload everything.
    pub(super) fn broadcast_resync(&self) {
        let _ = self.bcast.send(Pushed::Resync);
    }

    /// Push the stored row of `conv` to every client. A row that is gone pushes nothing.
    pub(super) async fn push_conversation(&self, conv: &crate::model::ConvId) -> Result<()> {
        if let Some(c) = self.store.conversation(conv).await? {
            self.broadcast(conv.account.clone(), Push::Conversation(c));
        }
        Ok(())
    }

    pub(super) async fn connected(&self, account: &str) -> bool {
        matches!(
            self.accounts.read().await.get(account).map(|a| &a.state),
            Some(ConnState::Connected)
        )
    }

    pub(super) fn wake_outbox(&self, account: &str) {
        if let Some(w) = self.outbox_wake.get(account) {
            w.notify.notify_one();
        }
    }

    /// A reconnect: queued sends go out at once, and owed read receipts once more.
    pub(super) fn wake_after_reconnect(&self, account: &str) {
        if let Some(w) = self.outbox_wake.get(account) {
            w.receipts_due.store(true, Ordering::Relaxed);
            w.notify.notify_one();
        }
    }

    pub(super) async fn adapter_cmd<T>(
        &self,
        account: &str,
        make: impl FnOnce(oneshot::Sender<Result<T>>) -> Command,
    ) -> Result<T> {
        let rx = self.send_command(account, make).await?;
        answer(account, rx.await)
    }

    /// Hand a command to the account's adapter. The answer arrives on the returned channel.
    pub(super) async fn send_command<T>(
        &self,
        account: &str,
        make: impl FnOnce(oneshot::Sender<Result<T>>) -> Command,
    ) -> Result<oneshot::Receiver<Result<T>>> {
        let handle = self
            .adapters
            .get(account)
            .ok_or_else(|| anyhow!("no adapter for account {account}"))?;
        let (tx, rx) = oneshot::channel();
        handle
            .cmds
            .send(make(tx))
            .await
            .map_err(|e| anyhow!("adapter {account} is gone: {e}"))?;
        Ok(rx)
    }
}

/// An adapter's answer. A dropped reply channel (adapter stopped mid-request) is a failure.
fn answer<T>(account: &str, received: Result<Result<T>, oneshot::error::RecvError>) -> Result<T> {
    received.map_err(|e| anyhow!("adapter {account} dropped the request: {e}"))?
}

#[cfg(test)]
impl Daemon {
    /// A daemon without network: the store and whatever fake adapters a test wires in.
    pub(super) fn for_test(
        store: Store,
        paths: Paths,
        adapters: BTreeMap<String, AdapterHandle>,
        read_receipts: ReadReceipts,
    ) -> Arc<Self> {
        let accounts = adapters
            .iter()
            .map(|(id, h)| {
                (
                    id.clone(),
                    Account {
                        id: id.clone(),
                        network: h.network,
                        label: id.clone(),
                        state: ConnState::Connected,
                    },
                )
            })
            .collect();
        let outbox_wake = adapters
            .keys()
            .map(|id| (id.clone(), Wake::new()))
            .collect();
        let (bcast, _) = broadcast::channel(256);
        Arc::new_cyclic(|this| Self {
            this: Weak::clone(this),
            store,
            adapters,
            accounts: RwLock::new(accounts),
            paths,
            read_receipts,
            media_cache_mb: 2048,
            bcast,
            shutdown: Notify::new(),
            outbox_wake,
            touched: tokio::sync::Mutex::default(),
            touched_notify: Notify::new(),
            sweeping: Arc::default(),
            kept_logged: Arc::default(),
            own_ids: RwLock::default(),
            blocked: RwLock::default(),
            deleted: RwLock::default(),
            parked: tokio::sync::Mutex::default(),
            merges_due: tokio::sync::Mutex::default(),
            early_receipts: std::sync::Mutex::default(),
            logged_out: RwLock::default(),
            watchdog: Arc::default(),
        })
    }

    pub(super) fn subscribe_pushes(&self) -> broadcast::Receiver<Pushed> {
        self.bcast.subscribe()
    }
}
