//! Telegram through grammers (`MTProto`) as a regular user client. Telegram explicitly allows
//! third-party clients. Each user registers their own `api_id/api_hash` at my.telegram.org.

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
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow};
use grammers_client::{
    Client, SenderPool, client::UpdateStream, sender::SenderPoolFatHandle,
    sender::UpdatesConfiguration,
};
use tokio::{sync::mpsc, task::JoinHandle, time::Sleep};

use crate::{
    adapter::{AdapterContext, BlockMessages, Command, Event, MarkRead, React, SendFile, SendText},
    adapters::common::{self, Commands, Reply, Run},
    model::{Attachment, ConnState, ConvId, Message},
};

pub(crate) use login::login;
pub(crate) use session::FileSession;
use updates::Seen;

/// How often the adapter saves the session while updates arrive.
const FLUSH_EVERY: Duration = Duration::from_secs(10);
/// The count of messages that the import fetches per chat at startup (the newest). The
/// backfill fetches the rest.
const IMPORT_PER_CHAT: usize = 60;
/// The import fetches photos up to this size. Larger ones come on demand.
const IMPORT_PHOTO_LIMIT: u64 = 2 * 1024 * 1024;
/// The adapter fetches live documents up to this size at once. Larger ones come on demand.
const LIVE_DOCUMENT_LIMIT: u64 = 20 * 1024 * 1024;

pub(crate) struct TelegramAdapter {
    pub session_path: PathBuf,
    pub api_id: i32,
}

/// Per-account runtime state shared by the update stream and the command loop.
struct State {
    ctx: AdapterContext,
    session: Arc<FileSession>,
    seen: StdMutex<HashMap<i64, BTreeMap<i32, Seen>>>,
    /// Chat titles by dialog id, for senders that grammers cannot resolve.
    titles: StdMutex<HashMap<i64, String>>,
    /// Sender names by user id, for reactors: reaction updates name no one.
    names: common::NameCache,
    known: StdMutex<HashSet<i64>>,
    /// Members that this run fetched: names of small groups, counts of channels and supergroups
    /// (dialogs do not carry them).
    members: StdMutex<HashMap<i64, common::Members>>,
    /// Small groups whose members the paced pass after the import fetches.
    members_queue: StdMutex<Vec<names::Due>>,
    /// Our own user id, for grammers' "self" placeholder peer id.
    me: i64,
    /// How far the history backfill got per chat, persisted beside the session.
    backfill: StdMutex<import::Backfill>,
    /// The attachment ids that download now (`Downloading`).
    downloading: StdMutex<HashSet<String>>,
}

impl State {
    async fn new(ctx: AdapterContext, session: Arc<FileSession>, client: &Client) -> Result<Self> {
        let me = client
            .get_me()
            .await
            .context("get_me")?
            .id()
            .bot_api_dialog_id()
            .context("get_me: no user id")?;
        Ok(Self::with_me(ctx, session, me))
    }

    /// Empty caches for the account whose own user id is `me`.
    fn with_me(ctx: AdapterContext, session: Arc<FileSession>, me: i64) -> Self {
        let backfill = StdMutex::new(import::Backfill::load(&session.backfill_path()));
        Self {
            ctx,
            session,
            seen: StdMutex::default(),
            titles: StdMutex::default(),
            names: common::NameCache::default(),
            known: StdMutex::default(),
            members: StdMutex::default(),
            members_queue: StdMutex::default(),
            me,
            backfill,
            downloading: StdMutex::default(),
        }
    }
}

/// The answer to a second download of an attachment while the first runs. Both stream into
/// the same cache path, and the first answer can open a file that the second cut short.
const STILL_DOWNLOADING: &str = "This attachment is still downloading.";

/// Holds an attachment id in `State::downloading` until its download ends.
struct Downloading {
    state: Arc<State>,
    id: String,
}

impl Downloading {
    /// The hold on `id`, or `None` while another download of it runs.
    fn start(state: &Arc<State>, id: &str) -> Option<Self> {
        common::lock(&state.downloading)
            .insert(id.to_owned())
            .then(|| Self {
                state: Arc::clone(state),
                id: id.to_owned(),
            })
    }
}

impl Drop for Downloading {
    /// An ended or failed download frees its id.
    fn drop(&mut self) {
        common::lock(&self.state.downloading).remove(&self.id);
    }
}

/// The command side of the connection. The client is a cheap handle onto the sender pool.
struct Handler {
    state: Arc<State>,
    client: Client,
}

impl Commands for Handler {
    async fn send_text(&mut self, text: SendText) -> Result<()> {
        let SendText {
            conv,
            body,
            reply_to,
            key,
            ..
        } = text;
        self.state
            .send_text(&self.client, &conv, body, reply_to, key)
            .await
    }

    fn send_file(&mut self, file: SendFile) -> impl Future<Output = Reply<()>> {
        let state = Arc::clone(&self.state);
        let client = self.client.clone();
        std::future::ready(Reply::spawn(async move {
            common::within_send_budget("telegram", state.send_file(&client, file)).await
        }))
    }

    /// On a task of its own: a large document must not hold reads and sends back.
    fn download(&mut self, attachment: Attachment) -> impl Future<Output = Reply<PathBuf>> {
        let Some(hold) = Downloading::start(&self.state, &attachment.id) else {
            return std::future::ready(Reply::Now(Err(anyhow!(STILL_DOWNLOADING))));
        };
        let client = self.client.clone();
        std::future::ready(Reply::spawn(async move {
            hold.state.download(&client, &attachment).await
        }))
    }

    /// Telegram's read state is the sync and the receipt in one, so `notify_senders` cannot
    /// hold it back: the read goes out bounded to `receipts` (`State::mark_read`).
    async fn mark_read(&mut self, read: MarkRead) -> Result<()> {
        let sent = self
            .state
            .mark_read(&self.client, &read.conv, &read.receipts);
        sent.await
    }

    async fn react(&mut self, reaction: React) -> Result<()> {
        let React {
            conv,
            message_id,
            emoji,
            remove,
            ..
        } = reaction;
        self.state
            .react(&self.client, &conv, message_id, emoji, remove)
            .await
    }

    async fn edit(&mut self, conv: ConvId, message_id: String, body: String) -> Result<()> {
        self.state.edit(&self.client, &conv, message_id, body).await
    }

    async fn delete(&mut self, conv: ConvId, message_id: String) -> Result<()> {
        self.state.delete(&self.client, &conv, message_id).await
    }

    async fn block(&mut self, conv: ConvId, _messages: BlockMessages) -> Result<bool> {
        self.state.block(&self.client, &conv).await.map(|()| true)
    }

    async fn unblock(&mut self, conv: ConvId) -> Result<bool> {
        self.state.unblock(&self.client, &conv).await
    }

    async fn delete_conversation(&mut self, conv: ConvId, newest: Vec<Message>) -> Result<bool> {
        self.state
            .delete_chat(&self.client, &conv, newest.first())
            .await
    }

    async fn set_muted(&mut self, conv: ConvId, muted: bool) -> Result<()> {
        self.state.set_muted(&self.client, &conv, muted).await
    }

    /// `auth.logOut` ends this session on Telegram's side. After it, the adapter deletes the
    /// session file.
    async fn logout(&mut self) -> Result<String> {
        self.client
            .sign_out()
            .await
            .map(|_| "ended this session".to_owned())
            .map_err(|e| anyhow!("sign out: {e}"))
    }
}

/// A signed-in grammers connection. The sender pool runs as its own task, and the code must
/// quit it explicitly. If not, the pool outlives the adapter.
struct Connection {
    client: Client,
    handle: SenderPoolFatHandle,
    stream: UpdateStream,
    pool_task: JoinHandle<()>,
}

impl Connection {
    /// If the session holds no authorization, the result is `None`, and the code quits the pool
    /// again.
    async fn open(session: Arc<FileSession>, api_id: i32) -> Result<Option<Self>> {
        let SenderPool {
            runner,
            updates,
            handle,
        } = SenderPool::new(session, api_id);
        let client = Client::new(handle.clone());
        let pool_task = tokio::spawn(runner.run());
        if !client
            .is_authorized()
            .await
            .context("check authorization")?
        {
            handle.thin.quit();
            return Ok(None);
        }
        let stream = client
            .stream_updates(updates, UpdatesConfiguration { catch_up: true })
            .await
            .map_err(|e| anyhow!("telegram updates: {e}"))?;
        Ok(Some(Self {
            client,
            handle,
            stream,
            pool_task,
        }))
    }

    /// Store what the update stream learned. Then stop the pool.
    async fn close(self, session: &Arc<FileSession>) {
        persist(&self.stream, session).await;
        self.handle.thin.quit();
        if let Err(e) = self.pool_task.await {
            tracing::debug!("telegram: sender pool task: {e}");
        }
    }
}

/// Write the update state into the session, and the session to disk. grammers writes its
/// `pts` only here, so a session file without it catches up from an old position.
async fn persist(stream: &UpdateStream, session: &Arc<FileSession>) {
    if let Err(e) = stream.sync_update_state().await {
        tracing::debug!("telegram: sync update state: {e}");
    }
    flush_session(Arc::clone(session)).await;
}

/// The pause after update stream errors. While it runs, commands keep flowing. Only `next()`
/// waits.
struct Backoff {
    errors: u32,
    active: bool,
    retry: Pin<Box<Sleep>>,
}

impl Backoff {
    fn new() -> Self {
        Self {
            errors: 0,
            active: false,
            retry: Box::pin(tokio::time::sleep(Duration::ZERO)),
        }
    }

    /// Arm the pause for one more consecutive error. The result is how long it lasts.
    fn start(&mut self) -> Duration {
        self.errors += 1;
        let wait = common::reconnect_backoff(self.errors);

        self.retry
            .as_mut()
            .reset(tokio::time::Instant::now() + wait);
        self.active = true;
        wait
    }
}

impl Run for TelegramAdapter {
    async fn run(self, ctx: AdapterContext, cmds: mpsc::Receiver<Command>) -> Result<()> {
        ctx.emit(Event::State(ConnState::Connecting)).await;
        if self.api_id == 0 || !self.session_path.exists() {
            return common::not_linked(&ctx, cmds).await;
        }
        let session = Arc::new(FileSession::open(&self.session_path)?);
        let Some(conn) = Connection::open(Arc::clone(&session), self.api_id).await? else {
            return common::not_linked(&ctx, cmds).await;
        };
        let state = Arc::new(State::new(ctx, session, &conn.client).await?);
        serve(state, conn, cmds).await
    }
}

/// Commands and live updates on a signed-in connection until shutdown. If the sender pool
/// dies, the result is an error, and the restart takes over the connection. The command loop
/// runs as its own task, and its end is the shutdown signal of `stream_loop`.
async fn serve(
    state: Arc<State>,
    mut conn: Connection,
    cmds: mpsc::Receiver<Command>,
) -> Result<()> {
    let ctx = &state.ctx;
    let ids = vec![state.me.to_string()];
    ctx.emit(Event::Identity { ids }).await;
    ctx.emit(Event::State(ConnState::Connected)).await;
    let _import = spawn_import(Arc::clone(&state), conn.client.clone());
    let mut handler = Handler {
        state: Arc::clone(&state),
        client: conn.client.clone(),
    };
    let mut commands = tokio::spawn(async move { common::run_commands(cmds, &mut handler).await });
    let served = stream_loop(
        &state,
        &conn.client,
        &mut conn.stream,
        &mut conn.pool_task,
        &mut commands,
    )
    .await;
    if served.is_err() {
        commands.abort();
        // No `close`: the pool task is already done. The update position must still reach disk.
        persist(&conn.stream, &state.session).await;
        return served;
    }
    conn.close(&state.session).await;
    ctx.emit(Event::State(ConnState::Disconnected)).await;
    Ok(())
}

/// The start-up import, then the history backfill beside the paced member pass of the small
/// groups. They run beside the event loop. Live updates and commands must not wait for them.
/// All stop with the connection.
fn spawn_import(state: Arc<State>, client: Client) -> common::AbortOnDrop {
    common::AbortOnDrop(tokio::spawn(async move {
        if let Err(e) = state.import(&client).await {
            tracing::warn!("telegram import: {e:#}");
        }
        tokio::join!(state.backfill(&client), state.fetch_queued_members(&client));
    }))
}

/// Serve the update stream until the command loop ends (shutdown, `Ok`) or the sender pool
/// dies (`Err`). The loop notices both only between updates: it finishes the update in
/// progress first, so it never stores its `pts` without its events.
async fn stream_loop(
    state: &State,
    client: &Client,
    stream: &mut UpdateStream,
    pool_task: &mut JoinHandle<()>,
    commands: &mut JoinHandle<Result<()>>,
) -> Result<()> {
    let mut flush = tokio::time::interval(FLUSH_EVERY);
    let mut backoff = Backoff::new();
    loop {
        // The flush comes after the stream: it runs only while no update waits in a buffer of
        // grammers, so the synced `pts` never runs ahead of the handled updates.
        tokio::select! {
            biased;
            res = &mut *pool_task => {
                return Err(anyhow!("telegram sender pool stopped: {res:?}"));
            }
            res = &mut *commands => {
                return res.map_err(|e| anyhow!("telegram command loop: {e}"))?;
            }
            update = stream.next(), if !backoff.active => match update {
                Ok(update) => {
                    backoff.errors = 0;
                    state.on_update(client, update).await;
                }
                Err(e) => {
                    let wait = backoff.start();
                    tracing::warn!("telegram update stream: {e}; retrying in {wait:?}");
                    state.ctx.emit(Event::State(ConnState::Connecting)).await;
                }
            },
            () = &mut backoff.retry, if backoff.active => {
                backoff.active = false;
                state.ctx.emit(Event::State(ConnState::Connected)).await;
            }
            _ = flush.tick() => persist(stream, &state.session).await,
        }
    }
}

/// The adapter writes the session file with fsync: keep the write off the runtime threads.
async fn flush_session(session: Arc<FileSession>) {
    common::blocking_or_warn("telegram: save session", move || session.flush()).await;
}
