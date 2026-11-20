//! The always-on process. It owns the adapters and the store, and it serves the TUI over the
//! local socket. It drains the outbox, so sends survive a time offline.
//!
//! `events` merges what adapters report into the store. `outbox` queues and retries sends.
//! `handler` answers IPC requests from the TUI and the CLI. `supervisor` restarts adapters.
//! `startup` starts the daemon, and `shutdown` stops it. `lock` keeps one daemon per data
//! directory. `contacts` loads macOS Contacts.

mod contacts;
mod deleted;
mod events;
mod handler;
mod lock;
mod logout;
mod merge;
mod outbox;
mod own;
mod prune;
mod receipts;
mod shutdown;
mod startup;
mod supervisor;
#[cfg(test)]
mod tests;
mod watchdog;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Result, anyhow};
use indexmap::IndexMap;
use tokio::sync::{Notify, RwLock, broadcast, oneshot};

pub(crate) use lock::{lock_holder, lock_is_held, single_instance};
pub(crate) use logout::remove_account_dirs;
pub(crate) use prune::replace_backups;
pub(crate) use startup::run;

use crate::{
    adapter::{AdapterHandle, Command},
    config::ReadReceipts,
    ipc::{AccountPush, Push, Pushed},
    model::{Account, ConnState},
    paths::Paths,
    store::Store,
};

pub(crate) struct Daemon {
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

impl Daemon {
    /// Push to every connected client. A push without a listener is fine.
    pub(super) fn broadcast(&self, account: impl Into<String>, push: Push) {
        let account = account.into();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a broadcast fails without a connected client, and a push without a listener is fine"
        )]
        let _ = self
            .bcast
            .send(Pushed::Account(AccountPush { account, push }));
    }

    /// Tell every connected client to reload everything.
    pub(super) fn broadcast_resync(&self) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a broadcast fails without a connected client, and a push without a listener is fine"
        )]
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
