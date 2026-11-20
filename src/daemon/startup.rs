//! The start of the daemon: the lock, the store, one supervised adapter per account, the
//! background tasks and the IPC server, until the shutdown.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, Weak},
};

use anyhow::{Result, anyhow};
use indexmap::IndexMap;
use tokio::sync::{Notify, RwLock, broadcast, mpsc, watch};

use super::{
    Daemon, Wake,
    contacts::{load_contacts, reload_contacts},
    lock::single_instance,
    shutdown::{shutdown, wait_for_shutdown},
    supervisor::{Builder, Supervised},
    watchdog,
};
use crate::{
    adapter::{AdapterContext, AdapterEvent, AdapterHandle, Command, Control},
    adapters,
    config::Config,
    ipc::{self, Pushed},
    model::{Account, ConnState},
    paths::Paths,
    store::Store,
};

pub(crate) async fn run(paths: Paths, cfg: Config) -> Result<()> {
    let build: Builder = Arc::new(|account, cfg, paths| Some(adapters::build(account, cfg, paths)));
    serve(paths, cfg, &build, load_contacts()).await
}

/// The daemon's life from lock to shutdown. The caller gives the adapter builder and the
/// contacts, so tests run it without networks and without the real address book.
pub(super) async fn serve(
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
pub(super) async fn open_store(paths: &Paths) -> Result<Store> {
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

pub(super) fn serve_ipc(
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

/// What `build_accounts` wires up per configured account.
pub(super) struct Wired {
    pub(super) adapters: BTreeMap<String, AdapterHandle>,
    pub(super) accounts: IndexMap<String, Account>,
    pub(super) outbox_wake: HashMap<String, Arc<Wake>>,
    pub(super) supervisors: Vec<tokio::task::JoinHandle<Option<()>>>,
}

/// What each adapter context shares: the event channel, macOS Contacts, and the chats that the
/// store holds for each account.
pub(super) struct Shared<'a> {
    pub(super) events: &'a mpsc::Sender<AdapterEvent>,
    pub(super) contacts: &'a Arc<adapters::contacts::Contacts>,
    pub(super) stored: &'a HashMap<String, Arc<[String]>>,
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
pub(super) async fn stored_own_ids(
    store: &Store,
    cfg: &Config,
) -> Result<HashMap<String, BTreeSet<String>>> {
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
pub(super) fn build_accounts(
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

/// Start the watched background tasks: the event dispatcher, the debounced conversation push,
/// housekeeping and one outbox worker per account. Return the dispatcher. It ends after every
/// adapter drops its sender.
pub(super) fn spawn_background(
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

pub(super) struct BackgroundTasks {
    pub(super) supervisors: Vec<tokio::task::JoinHandle<Option<()>>>,
    pub(super) server: tokio::task::JoinHandle<Option<Result<()>>>,
    pub(super) dispatcher: tokio::task::JoinHandle<Option<()>>,
}
