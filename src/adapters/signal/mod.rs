//! Signal through presage as a linked device. presage futures are not `Send`, so the whole
//! adapter lives on its own thread with a current-thread runtime and a `LocalSet`.

mod commands;
mod convert;
mod ids;
mod import;
mod login;
mod media;
mod names;
mod send;
mod session;
#[cfg(test)]
mod tests;
mod updates;

use std::{
    any::Any,
    cell::RefCell,
    collections::HashSet,
    convert::Infallible,
    panic::AssertUnwindSafe,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result, anyhow};
use futures::FutureExt as _;
use presage::{
    Manager,
    libsignal_service::{prelude::Uuid, protocol::ServiceId, push_service::ServiceIds},
    manager::Registered,
    store::Store as _,
};
use presage_store_sqlite::SqliteStore;
use tokio::{
    sync::{mpsc, oneshot},
    task::{JoinHandle, JoinSet},
};

use crate::{
    adapter::{
        Adapter, AdapterContext, BlockMessages, Command, Event, MarkRead, React, SendFile,
        SendText, Vote,
    },
    adapters::common::{self, Commands, Reply},
    model::{Attachment, ConnState, ConvId, Message},
};

pub(crate) use login::link;
use names::Names;
use send::{OneAtATime, Transport};
use session::open_store;

type Mgr = Manager<SqliteStore, Registered>;

/// A receive session that lived this long was a good one: the backoff starts again after it.
const STABLE: Duration = Duration::from_secs(60);

/// The failure count after a session that lived `monotonic` on the tokio clock and `wall` on
/// the wall clock. On macOS, the tokio clock stops while the Mac sleeps. A session that slept
/// through the night and dropped at the wake was a good one too.
fn failures_after(failures: u32, monotonic: Duration, wall: Duration) -> u32 {
    if monotonic.max(wall) >= STABLE {
        1
    } else {
        failures + 1
    }
}

/// The account needs `schnattr login`. `id` is the account id that the command takes.
fn not_linked_text(id: &str) -> String {
    format!("The Signal account is not linked. Run `schnattr login {id}`.")
}

pub(crate) struct SignalAdapter {
    pub store_path: PathBuf,
}

impl Adapter for SignalAdapter {
    fn start(
        self: Box<Self>,
        ctx: AdapterContext,
        cmds: mpsc::Receiver<Command>,
    ) -> oneshot::Receiver<Result<()>> {
        let (tx, rx) = oneshot::channel();
        let spawned = std::thread::Builder::new()
            .name("signal".into())
            .spawn(move || {
                #[expect(clippy::let_underscore_must_use, reason = "the supervisor drops the receiver when it abandons a stuck adapter, and then nobody waits for the result")]
                let _ = tx.send(run_on_this_thread(*self, ctx, cmds));
            });
        if let Err(e) = spawned {
            // Rust drops the closure (and with it `tx`): the daemon sees a stopped adapter.
            tracing::error!("spawn signal thread: {e}");
        }
        rx
    }
}

/// Run the adapter on a runtime of this thread and report how it stopped. A panic outside
/// `reconnect_forever` (the import, a command) is a failure too: without the report, the TUI
/// keeps "Connected" until the restart.
fn run_on_this_thread(
    this: SignalAdapter,
    ctx: AdapterContext,
    cmds: mpsc::Receiver<Command>,
) -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("signal runtime")?;
    let local = tokio::task::LocalSet::new();
    let reporter = ctx.clone();
    let res = without_panic(|| local.block_on(&rt, run(this, ctx, cmds)));
    // The local tasks that still run (after a panic) end here, before the report.
    drop(local);
    rt.block_on(common::report_stopped(&reporter, &res));
    res
}

/// The result of `body`, with a panic as an error: the thread must report, not end in silence.
fn without_panic(body: impl FnOnce() -> Result<()>) -> Result<()> {
    std::panic::catch_unwind(AssertUnwindSafe(body))
        .unwrap_or_else(|panic| Err(anyhow!("panicked: {}", panic_message(&*panic))))
}

/// Load the link, start receiving, then serve commands until the daemon stops the adapter.
async fn run(
    this: SignalAdapter,
    ctx: AdapterContext,
    cmds: mpsc::Receiver<Command>,
) -> Result<()> {
    ctx.emit(Event::State(ConnState::Connecting)).await;
    let Some(manager) = load_manager(&this.store_path).await? else {
        return common::not_linked(&ctx, cmds, &not_linked_text(&ctx.account)).await;
    };
    let me = manager.registration_data().service_ids.aci;
    ctx.emit(identity(&manager.registration_data().service_ids))
        .await;
    // Note to Self is out of scope. A thread with ourselves holds only misfiled messages.
    ctx.emit(Event::ConversationRemoved {
        conv: ConvId::new(
            ctx.account.clone(),
            ServiceId::Aci(me.into()).service_id_string(),
        ),
    })
    .await;
    // Ask the primary device for contacts and groups. The names arrive as Received::Contacts.
    let mut sync = manager.clone();
    if let Err(e) = sync.request_contacts().await {
        tracing::warn!("signal: request contacts sync: {e}");
    }
    let receiving = common::AbortOnDrop(start_receiving(manager.clone(), ctx.clone(), me).await);
    let mut handler = Handler::new(manager, ctx.clone(), me);
    // Emit Connected only once the loop serves commands. See AGENTS.md, "`Connected` means
    // serving".
    ctx.emit(Event::State(ConnState::Connected)).await;
    common::run_commands(cmds, &mut handler).await?;

    // Stop the receive task and its manager clone first. Then the store closes its
    // connections before the thread ends, not in detached workers at process exit.
    drop(receiving);
    handler.finish_transfers().await;
    close_store(handler.manager.inner.store()).await;
    ctx.emit(Event::State(ConnState::Disconnected)).await;
    Ok(())
}

/// Closes the pool before the thread ends, so no `SQLCipher` connection races the exit.
async fn close_store(store: &SqliteStore) {
    if let Err(e) = store.close().await {
        tracing::warn!("signal: store close failed: {e}");
    }
}

/// Our ACI, and the PNI once the account has one, as presage writes sender ids.
fn identity(ids: &ServiceIds) -> Event {
    let mut own = vec![ServiceId::Aci(ids.aci.into()).service_id_string()];
    if !ids.pni.is_nil() {
        own.push(ServiceId::Pni(ids.pni.into()).service_id_string());
    }
    Event::Identity { ids: own }
}

/// Whether the store at `store_path` holds a registration (`schnattr doctor`).
pub(crate) async fn is_linked(store_path: &Path) -> Result<bool> {
    session::is_linked(store_path).await
}

/// If the account has no link, the result is `None`: no store, or a store without a registration.
pub(super) async fn load_manager(store_path: &Path) -> Result<Option<Mgr>> {
    if !store_path.exists() {
        return Ok(None);
    }
    let store = open_store(store_path).await?;
    match Manager::load_registered(store).await {
        Ok(m) => Ok(Some(m)),
        Err(e) => {
            tracing::warn!("signal: not registered: {e}");
            Ok(None)
        }
    }
}

/// Import stored history, then receive on the `LocalSet` of this thread until shutdown.
async fn start_receiving(manager: Mgr, ctx: AdapterContext, me: Uuid) -> JoinHandle<()> {
    // A failed import leaves stored history behind, but it must not stop live messages.
    let names = Names::default();
    if let Err(e) = import::import(&manager, &ctx, &names, me).await {
        tracing::warn!("signal: import failed: {e:#}");
    }
    tokio::task::spawn_local(async move {
        receive_until_shutdown(manager, ctx, names, me).await;
    })
}

/// Reconnect after each stream failure or close. When the caller aborts the task, or when the
/// shutdown drops the `LocalSet`, the task ends. Names and announced threads stay, so nothing
/// needs a new description.
async fn receive_until_shutdown(manager: Mgr, ctx: AdapterContext, names: Names, me: Uuid) -> ! {
    reconnect_forever(&ctx, || {
        updates::receive_loop(manager.clone(), &ctx, &names, me)
    })
    .await
}

/// Run `session` again after each failure with `common::reconnect_backoff`. Tell the daemon
/// that the connection is gone. A panic counts as a failure: presage `expect`s on untrusted
/// content (a group master key of the wrong length). A receive task that ends in silence looks
/// connected but receives nothing.
async fn reconnect_forever<F, Fut>(ctx: &AdapterContext, mut session: F) -> !
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Infallible>>,
{
    let mut failures = 0;
    loop {
        let started = (tokio::time::Instant::now(), SystemTime::now());
        let Err(e) = AssertUnwindSafe(session())
            .catch_unwind()
            .await
            .unwrap_or_else(|panic| Err(anyhow!("panicked: {}", panic_message(&*panic))));
        let wall = SystemTime::now()
            .duration_since(started.1)
            .unwrap_or_default();
        failures = failures_after(failures, started.0.elapsed(), wall);
        let wait = common::reconnect_backoff(failures);
        tracing::warn!(
            "signal receive loop failed: {e:#}; reconnecting in {} s",
            wait.as_secs()
        );
        ctx.emit(Event::State(ConnState::Error(format!("{e:#}"))))
            .await;
        tokio::time::sleep(wait).await;
        ctx.emit(Event::State(ConnState::Connecting)).await;
    }
}

/// The text of a panic payload (`panic!` with a literal or a formatted message).
fn panic_message(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("unknown panic")
}

/// The sending side: one manager clone for outgoing traffic while the receive stream has its own.
/// `M` is the network side, a fake in tests.
struct Handler<M = Mgr> {
    manager: OneAtATime<M>,
    ctx: AdapterContext,
    me: Uuid,
    /// Uploads and downloads that answer later, so a large file does not hold the command loop.
    transfers: JoinSet<()>,
    /// The attachment ids that download now.
    downloading: Rc<RefCell<HashSet<String>>>,
}

/// How long a stop waits for the transfers that still run, below the four seconds that the
/// supervisor gives the whole stop. Then the stop cuts them, and the outbox sends again with
/// the same key.
const TRANSFERS_GRACE: Duration = Duration::from_secs(2);

/// The answer to a second download of an attachment while the first runs. Both write the same
/// cache path, and the first answer can open a file that the second cut short.
const STILL_DOWNLOADING: &str = "This attachment is still downloading.";

impl<M: Transport + Clone + 'static> Handler<M> {
    /// A handler without a transfer in flight: the transfer set is private to this module.
    fn new(manager: M, ctx: AdapterContext, me: Uuid) -> Self {
        Self {
            manager: OneAtATime::new(manager),
            ctx,
            me,
            transfers: JoinSet::new(),
            downloading: Rc::default(),
        }
    }

    /// The answer of `transfer`, run on the `LocalSet` of this thread: presage futures are not
    /// `Send`, so `Reply::spawn` cannot take them.
    fn later<T: Send + 'static>(
        &mut self,
        transfer: impl Future<Output = Result<T>> + 'static,
    ) -> Reply<T> {
        // Forget the transfers that ended, so the set does not grow over a long run.
        while self.transfers.try_join_next().is_some() {}
        let (tx, rx) = oneshot::channel();
        self.transfers.spawn_local(async move {
            #[expect(clippy::let_underscore_must_use, reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it")]
            let _ = tx.send(transfer.await);
        });
        Reply::Later(rx)
    }

    /// Give the transfers that still run `TRANSFERS_GRACE` to end. Then cut the rest, so the
    /// store closes after the last of them.
    async fn finish_transfers(&mut self) {
        let all_done = async { while self.transfers.join_next().await.is_some() {} };
        if tokio::time::timeout(TRANSFERS_GRACE, all_done)
            .await
            .is_err()
        {
            tracing::info!("signal: cut {} transfers at the stop", self.transfers.len());
        }
        self.transfers.shutdown().await;
    }
}

/// Holds an attachment id in `Handler::downloading` until its download ends.
struct Downloading {
    ids: Rc<RefCell<HashSet<String>>>,
    id: String,
}

impl Downloading {
    /// The hold on `id`, or `None` while another download of it runs.
    fn start(ids: &Rc<RefCell<HashSet<String>>>, id: &str) -> Option<Self> {
        ids.borrow_mut().insert(id.to_owned()).then(|| Self {
            ids: Rc::clone(ids),
            id: id.to_owned(),
        })
    }
}

impl Drop for Downloading {
    /// An ended or cut download frees its id.
    fn drop(&mut self) {
        self.ids.borrow_mut().remove(&self.id);
    }
}

impl<M: Transport + Clone + 'static> Commands for Handler<M> {
    async fn send_text(&mut self, text: SendText) -> Result<()> {
        commands::send(&mut self.manager, &self.ctx, text, Vec::new()).await
    }

    fn send_file(&mut self, file: SendFile) -> impl Future<Output = Reply<()>> {
        let (mut manager, ctx) = (self.manager.clone(), self.ctx.clone());
        let reply = self.later(async move { commands::send_file(&mut manager, &ctx, file).await });
        std::future::ready(reply)
    }

    fn download(&mut self, attachment: Attachment) -> impl Future<Output = Reply<PathBuf>> {
        let Some(hold) = Downloading::start(&self.downloading, &attachment.id) else {
            return std::future::ready(Reply::Now(Err(anyhow!(STILL_DOWNLOADING))));
        };
        let (manager, ctx) = (self.manager.clone(), self.ctx.clone());
        let reply = self.later(async move {
            let _hold = hold;
            manager.download(&ctx, &attachment).await
        });
        std::future::ready(reply)
    }

    async fn mark_read(&mut self, read: MarkRead) -> Result<()> {
        let (receipts, notify) = (read.receipts, read.notify_senders);
        let sent = send::send_read_receipts(&mut self.manager, self.me, receipts, notify);
        let res = sent.await;
        if let Err(e) = &res {
            tracing::warn!("signal: read receipts: {e:#}");
        }
        res
    }

    /// Block through a message-request sync: the primary device blocks the contact or
    /// group for the whole account. The adapter deletes nothing on the network. The daemon
    /// forgets the chat here.
    async fn block(&mut self, conv: ConvId, _messages: BlockMessages) -> Result<bool> {
        use presage::libsignal_service::proto::sync_message::message_request_response::Type;
        commands::message_request(&mut self.manager, self.me, &conv, Type::Block)
            .await
            .map(|()| true)
    }

    /// Accepting the message request again lifts the block on every device.
    async fn unblock(&mut self, conv: ConvId) -> Result<bool> {
        use presage::libsignal_service::proto::sync_message::message_request_response::Type;
        commands::message_request(&mut self.manager, self.me, &conv, Type::Accept)
            .await
            .map(|()| true)
    }

    /// A `DeleteForMe` sync: our other devices delete the conversation too.
    async fn delete_conversation(&mut self, conv: ConvId, newest: Vec<Message>) -> Result<bool> {
        commands::delete_for_me(&mut self.manager, self.me, &conv, &newest).await
    }

    /// A linked device can unlink itself. The list of linked devices on the phone loses it.
    async fn logout(&mut self) -> Result<String> {
        self.manager
            .unlink()
            .await
            .map(|()| "unlinked this device".to_owned())
    }

    async fn react(&mut self, reaction: React) -> Result<()> {
        commands::react(&mut self.manager, &self.ctx, self.me, reaction).await
    }

    async fn vote(&mut self, vote: Vote) -> Result<()> {
        commands::vote(&mut self.manager, &self.ctx, self.me, vote).await
    }

    async fn edit(&mut self, conv: ConvId, message_id: String, body: String) -> Result<()> {
        commands::edit(
            &mut self.manager,
            &self.ctx,
            self.me,
            conv,
            message_id,
            body,
        )
        .await
    }

    async fn delete(&mut self, conv: ConvId, message_id: String) -> Result<()> {
        commands::delete(&mut self.manager, &self.ctx, conv, message_id).await
    }
}
