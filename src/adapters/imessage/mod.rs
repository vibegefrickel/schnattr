//! iMessage through `~/Library/Messages/chat.db` (read) and Messages.app `AppleScript` (send).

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
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Result;
use sqlx::sqlite::SqlitePool;
use tokio::sync::mpsc;

use super::common::{self, Commands, Reply, Run};
use crate::{
    adapter::{AdapterContext, Command, Event, SendFile, SendText},
    macos,
    model::{Attachment, ConnState},
};

pub(crate) use login::requirements;
use send::{Payload, deliver, send, sendable};
pub(crate) use session::open;
use session::{ChatRow, Marker};

const POLL: Duration = Duration::from_secs(2);

/// How often the adapter tries chat.db again while Full Disk Access is missing.
const ACCESS_PROBE: Duration = Duration::from_secs(30);

pub(crate) struct ImessageAdapter {
    /// `None`: the user's own chat.db ([`chat_db`]). Tests pass a stand-in.
    pub db_path: Option<PathBuf>,
}

/// The user's own chat.db, the only one schnattr reads.
pub(crate) fn chat_db() -> Result<PathBuf> {
    Ok(crate::paths::home_dir()?.join("Library/Messages/chat.db"))
}

/// Consecutive failed polls before the adapter gives up and lets the daemon reopen chat.db.
const MAX_POLL_FAILURES: u32 = 30;

/// What the poll loop carries between ticks.
struct State {
    ctx: AdapterContext,
    pool: SqlitePool,
    /// The photos that people share through iMessage, read once at the start.
    photos: names::SharedPhotos,
    chats: Vec<ChatRow>,
    /// chat.db chat rowid -> index into `chats`
    chat_by_rowid: HashMap<i64, usize>,
    /// Chats that have messages. When chats appear or are deleted, the set changes.
    live_ids: HashSet<i64>,
    /// The newest message rowid that the adapter processed already.
    last_rowid: i64,
    /// The newest edit or unsend timestamp (Apple epoch) that the adapter processed already.
    last_change: i64,
    /// The newest change per row that went out, for the changes inside `FULL_PASS_REACH` before
    /// `last_change`. Each poll reads its window again.
    changes_sent: HashMap<i64, i64>,
    /// Outgoing rows whose delivery state we still watch.
    watched: HashMap<i64, session::DeliveryState>,
    /// The highest read incoming date per chat that we reported already.
    read_marks: HashMap<i64, i64>,
    /// The Apple date after which the next poll looks for reads: the oldest incoming row that
    /// was unread at the last poll. If seven days back is older than that row, the date is seven
    /// days back. Zero asks for all rows.
    read_floor: i64,
    /// Cheap aggregates that change whenever the chat set or the read rows change.
    chats_marker: Marker,
    /// The marker of the unread incoming rows and `last_rowid`.
    reads_marker: (Marker, i64),
    /// When `changed_rows` runs its next pass without the date window.
    full_change_pass_at: std::time::Instant,
    /// Consecutive failed polls. chat.db is a live WAL, so a locked read now and then is normal.
    failures: u32,
}

impl Run for ImessageAdapter {
    async fn run(self, ctx: AdapterContext, mut cmds: mpsc::Receiver<Command>) -> Result<()> {
        ctx.emit(Event::State(ConnState::Connecting)).await;
        let db_path = match self.db_path {
            Some(path) => path,
            None => chat_db()?,
        };
        let Some(pool) = open_when_allowed(&ctx, &mut cmds, &db_path).await? else {
            return Ok(());
        };
        let nicknames = db_path.with_file_name("NickNameCache");
        let photos = names::SharedPhotos::load(&nicknames).await;
        let mut state = State::load(ctx.clone(), pool, photos).await?;
        state.import().await?;
        // See AGENTS.md, Adapters: `Connected` means serving.
        ctx.emit(Event::State(ConnState::Connected)).await;
        common::run_commands(cmds, &mut state).await?;

        ctx.emit(Event::State(ConnState::Disconnected)).await;
        Ok(())
    }
}

/// Open chat.db. Without Full Disk Access, say so once. Then wait until the user grants it,
/// instead of a restart loop that fails the same way. `None`: the adapter shut down during the
/// wait.
async fn open_when_allowed(
    ctx: &AdapterContext,
    cmds: &mut mpsc::Receiver<Command>,
    path: &Path,
) -> Result<Option<SqlitePool>> {
    match open(path).await {
        Ok(pool) => return Ok(Some(pool)),
        Err(e) if !macos::open_denied(&e, path) => return Err(e),
        Err(e) => tracing::warn!("imessage: {e:#}"),
    }
    let hint = macos::full_disk_access_hint("Messages data");
    ctx.emit(Event::Log(hint.clone())).await;
    ctx.emit(Event::State(ConnState::Error(hint.clone()))).await;
    if !common::unavailable_until(cmds, &hint, ACCESS_PROBE, || !macos::access_denied(path)).await {
        return Ok(None);
    }
    tracing::info!("imessage: chat.db is readable now");
    ctx.emit(Event::State(ConnState::Connecting)).await;
    open(path).await.map(Some)
}

impl Commands for State {
    fn tick_every(&self) -> Option<Duration> {
        Some(POLL)
    }

    async fn tick(&mut self) -> Result<()> {
        match self.poll().await {
            Ok(()) => self.failures = 0,
            Err(e) => {
                self.failures += 1;
                tracing::warn!("imessage: poll failed ({}): {e:#}", self.failures);
                if self.failures >= MAX_POLL_FAILURES {
                    return Err(e.context("chat.db polling kept failing"));
                }
            }
        }
        Ok(())
    }

    async fn send_text(&mut self, text: SendText) -> Result<()> {
        send(&self.chats, &text.conv, Payload::Text(text.body)).await
    }

    /// On a task of its own: Messages.app can take its time with a large file.
    fn send_file(&mut self, file: SendFile) -> impl Future<Output = Reply<()>> {
        std::future::ready(match sendable(&self.chats, &file.conv) {
            Ok(target) => Reply::spawn(deliver(target, Payload::File(file.path))),
            Err(e) => Reply::Now(Err(e)),
        })
    }

    /// On a task of its own: a large document takes a while to copy where the volume cannot
    /// clone it.
    fn download(&mut self, attachment: Attachment) -> impl Future<Output = Reply<PathBuf>> {
        let media_dir = self.ctx.media_dir.clone();
        std::future::ready(Reply::spawn(media::download(media_dir, attachment)))
    }
}
