//! Start-up import: every dialog as a conversation with its newest page of messages. Then a
//! paced background backfill walks every chat back to its first message, newest chats first.
//! It keeps its progress next to the session, so a restart resumes where it stopped.
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    time::Duration,
};

use anyhow::Result;
use grammers_client::{
    Client, InvocationError,
    client::{DialogIter, MessageIter},
    message::Message as GrammersMessage,
    peer::Dialog,
    tl,
};
use grammers_session::types::PeerRef;
use serde::{Deserialize, Serialize};

use super::{IMPORT_PER_CHAT, State, convert::to_message, ids::is_saved_messages};
use crate::{
    adapter::Event,
    adapters::common::{self, lock},
    model::{ConvId, Message},
};

/// The import asks for a dialogs page this often before it gives up the listing.
const DIALOG_RETRIES: u32 = 3;
/// Messages per backfill request, Telegram's maximum for one history page.
pub(super) const BACKFILL_PAGE: usize = 100;
/// Pause between backfill pages: Telegram rate-limits history requests per account.
const BACKFILL_PAUSE: Duration = Duration::from_millis(1500);
/// How often a finished backfill looks for chats that appeared since.
const BACKFILL_IDLE: Duration = Duration::from_mins(5);
/// Pause between the imports of two chats: Telegram rate-limits history requests per account.
const IMPORT_PAUSE: Duration = Duration::from_millis(150);
/// Pause before the import asks for a failed dialogs page again.
const DIALOGS_RETRY_PAUSE: Duration = Duration::from_secs(2);
/// Pause after a network failure before the backfill asks for the same page again.
pub(super) const NETWORK_PAUSE: Duration = Duration::from_secs(30);
/// Network failures in a row before the backfill leaves a chat for the next pass.
const NETWORK_RETRIES: u32 = 3;
/// History errors of a chat that we left, lost or never could read.
const GONE: &[&str] = &["CHANNEL_PRIVATE", "CHANNEL_INVALID", "PEER_ID_INVALID"];

/// A listing that Telegram hands out page by page (dialogs, history). The import reads it item
/// by item, so tests can stand in for the client here.
pub(super) trait Listing<T> {
    async fn next_item(&mut self) -> Result<Option<T>, InvocationError>;
}

impl Listing<Dialog> for DialogIter {
    async fn next_item(&mut self) -> Result<Option<Dialog>, InvocationError> {
        self.next().await
    }
}

impl Listing<GrammersMessage> for MessageIter {
    async fn next_item(&mut self) -> Result<Option<GrammersMessage>, InvocationError> {
        self.next().await
    }
}

impl State {
    pub(super) async fn import(&self, client: &Client) -> Result<()> {
        self.import_from(client, client.iter_dialogs()).await
    }

    /// Import every dialog of the listing. Only a complete listing prunes stored chats.
    pub(super) async fn import_from(
        &self,
        client: &Client,
        mut dialogs: impl Listing<Dialog>,
    ) -> Result<()> {
        let mut failures = 0u32;
        let mut chats = 0usize;
        let mut imported = 0usize;
        let complete = loop {
            let Ok(next) = next_dialog(&mut dialogs, &mut failures).await else {
                break false;
            };
            let Some(dialog) = next else { break true };
            if is_saved_messages(dialog.peer()) {
                continue;
            }
            chats += 1;
            imported += self.import_dialog(client, &dialog).await;
        };
        // Only a full listing can prune: `ConversationsComplete` deletes every chat that it does
        // not name. `known` also holds chats that announced themselves through live updates.
        if complete {
            let known = lock(&self.known).clone();
            // A chat that we left fails each backfill pass, so its progress goes too.
            lock(&self.backfill)
                .chats
                .retain(|chat, _| known.contains(chat));
            let ids = known.iter().map(|&chat| self.conv_id(chat)).collect();
            self.ctx.emit(Event::ConversationsComplete { ids }).await;
        }
        self.save_backfill().await;
        self.ctx
            .emit(Event::Log(format!(
                "telegram: imported {imported} messages from {chats} chats"
            )))
            .await;
        Ok(())
    }

    /// Announce one dialog and import its newest page, however old. The result is the count of
    /// those messages. The backfill takes the chat from there.
    pub(super) async fn import_dialog(&self, client: &Client, dialog: &Dialog) -> usize {
        let peer = dialog.peer();
        let peer_ref = dialog.peer_ref();
        let (read_in, read_out, muted) = dialog_info(&dialog.raw);
        let mut conv = self.conversation(peer, muted);
        self.members_for(peer, &peer_ref, &conv);
        if conv.avatar.is_none() {
            conv.avatar = self.fetch_avatar(client, peer, &peer_ref).await;
        }
        conv.last_activity = dialog
            .last_message
            .as_ref()
            .map_or(0, |m| m.date().as_millisecond());
        let chat = self.chat_of(peer.id());
        lock(&self.known).insert(chat);
        self.ctx.emit(Event::Conversation(conv.clone())).await;
        let page = page(client.iter_messages(peer_ref).limit(IMPORT_PER_CHAT)).await;
        if let Some(e) = &page.error {
            tracing::warn!("telegram: history of {}: {e}", conv.id);
        }
        let imported = self
            .import_history(client, &conv.id, &page.messages, read_in, read_out)
            .await;
        let progress = Progress {
            oldest: page.messages.first().map_or(0, GrammersMessage::id),
            newest: page.messages.last().map_or(0, GrammersMessage::id),
            gap: None,
            // A short page without an error is the whole history already.
            complete: page.error.is_none() && page.messages.len() < IMPORT_PER_CHAT,
            last_activity: conv.last_activity,
            read_in,
            read_out,
        };
        lock(&self.backfill).imported(chat, progress);
        tokio::time::sleep(IMPORT_PAUSE).await;
        imported
    }

    /// Emit the messages with small photos fetched. Remember them for read state. Move our read
    /// marker to the newest incoming one that the phone already read.
    pub(super) async fn import_history(
        &self,
        client: &Client,
        conv: &ConvId,
        history: &[GrammersMessage],
        read_in: i32,
        read_out: i32,
    ) -> usize {
        for m in history {
            let t = self.extract(m);
            self.remember(&t, t.outgoing && t.id <= read_out);
        }
        let (converted, read_ts) = self.convert_history(history, read_in, read_out);
        let imported = converted.len();
        for (m, msg) in converted {
            let msg = self.with_media(client, m, msg, false).await;
            self.ctx.emit(Event::Message(msg)).await;
            self.emit_reactions(m, true).await;
        }
        self.emit_read(conv, read_ts).await;
        imported
    }

    /// `history` (oldest first) as stored, not live, messages next to their source, and the
    /// date of the newest incoming one at or below `read_in`.
    pub(super) fn convert_history<'m>(
        &self,
        history: &'m [GrammersMessage],
        read_in: i32,
        read_out: i32,
    ) -> (Vec<(&'m GrammersMessage, Message)>, Option<i64>) {
        let mut read_ts = None;
        let mut converted = Vec::with_capacity(history.len());
        for m in history {
            let t = self.extract(m);
            if !t.outgoing && t.id <= read_in {
                read_ts = Some(t.date_ms);
            }
            if let Some(msg) = to_message(&self.ctx.account, &t, Some(read_out)) {
                converted.push((m, msg));
            }
        }
        (converted, read_ts)
    }

    /// Our read marker up to `read_ts`. The daemon never moves a marker backwards.
    async fn emit_read(&self, conv: &ConvId, read_ts: Option<i64>) {
        if let Some(upto_ts) = read_ts {
            let conv = conv.clone();
            self.ctx.emit(Event::Read { conv, upto_ts }).await;
        }
    }

    /// Walk every chat back to its first message, newest chats first, one paced page at a
    /// time. It runs until the adapter stops, and it picks up chats that appear later.
    #[expect(clippy::infinite_loop, reason = "aborted with the connection")]
    pub(super) async fn backfill(&self, client: &Client) {
        loop {
            let listing = |peer: PeerRef, offset: i32| {
                client
                    .iter_messages(peer)
                    .offset_id(offset)
                    .limit(BACKFILL_PAGE)
            };
            let pass = self.backfill_pass(listing).await;
            if pass.pages > 0 {
                tracing::info!(
                    "telegram: backfill pass done: {} older messages, {} chats complete, {} left",
                    pass.messages,
                    pass.completed,
                    lock(&self.backfill).remaining()
                );
            }
            tokio::time::sleep(BACKFILL_IDLE).await;
        }
    }

    /// Fill the gaps and fetch older pages until every chat is done or left for the next pass.
    pub(super) async fn backfill_pass<L: Listing<GrammersMessage>>(
        &self,
        mut listing: impl FnMut(PeerRef, i32) -> L,
    ) -> Pass {
        let mut pass = Pass::default();
        loop {
            let next = lock(&self.backfill).next_chat(&pass.skipped);
            let Some((chat, progress)) = next else {
                return pass;
            };
            let Ok(peer) = self.peer_ref(&chat.to_string()).await else {
                pass.skipped.insert(chat);
                continue;
            };
            let offset = progress.gap.map_or(progress.oldest, |g| g.before);
            let page = page(listing(peer, offset)).await;
            let pause = if let Some(e) = &page.error {
                self.backfill_failed(&mut pass, chat, e).await
            } else {
                pass.failures = 0;
                self.backfilled(&mut pass, chat, progress, &page.messages)
                    .await;
                Some(BACKFILL_PAUSE)
            };
            if let Some(pause) = pause {
                tokio::time::sleep(pause).await;
            }
        }
    }

    /// A chat that we left or lost fails every pass, so the backfill forgets it. A later
    /// import or live update brings it back. Other failures go to the pass.
    async fn backfill_failed(
        &self,
        pass: &mut Pass,
        chat: i64,
        e: &InvocationError,
    ) -> Option<Duration> {
        if !GONE.iter().any(|name| e.is(name)) {
            return pass.failed(chat, e);
        }
        tracing::info!("telegram: backfill of {chat}: {e}; stopping for this chat");
        lock(&self.backfill).chats.remove(&chat);
        self.save_backfill().await;
        None
    }

    /// Emit one older page of `chat` (oldest first). Record how far the chat got.
    async fn backfilled(
        &self,
        pass: &mut Pass,
        chat: i64,
        progress: Progress,
        page: &[GrammersMessage],
    ) {
        let conv = self.conv_id(chat);
        // A page into a gap reaches below it: the messages at or below its floor are stored.
        let floor = progress.gap.map_or(0, |g| g.after);
        let messages = &page[page.partition_point(|m| m.id() <= floor)..];
        // Gap messages are recent: deletes and read syncs find them only in `seen`.
        if progress.gap.is_some() {
            for m in messages {
                let t = self.extract(m);
                self.remember(&t, t.outgoing && t.id <= progress.read_out);
            }
        }
        let (converted, read_ts) =
            self.convert_history(messages, progress.read_in, progress.read_out);
        pass.pages += 1;
        pass.messages += converted.len();
        // Attachments stay pointer-only: the adapter fetches old media on demand, not into the
        // cache.
        for (m, msg) in converted {
            self.ctx.emit(Event::Message(msg)).await;
            self.emit_reactions(m, false).await;
        }
        self.emit_read(&conv, read_ts).await;
        let oldest = page.first().map(GrammersMessage::id);
        if let Some(gap) = progress.gap {
            lock(&self.backfill).gap_filled(chat, gap, oldest, page.len());
            self.save_backfill().await;
            return;
        }
        let complete = lock(&self.backfill).advanced(chat, oldest, page.len());
        self.save_backfill().await;
        if complete {
            pass.completed += 1;
            tracing::info!("telegram: backfill of {conv} reached the first message");
        }
    }

    /// Write the backfill progress off the runtime threads. A failure costs pages that the
    /// backfill fetches again.
    pub(super) async fn save_backfill(&self) {
        let snapshot = lock(&self.backfill).clone();
        let path = self.session.backfill_path();
        common::blocking_or_warn("telegram: save backfill progress", move || {
            snapshot.save(&path)
        })
        .await;
    }
}

/// The next dialog. The function asks for a failed page again, `DIALOG_RETRIES` times over the
/// whole listing.
/// `Err` means the listing stays incomplete.
pub(super) async fn next_dialog(
    dialogs: &mut impl Listing<Dialog>,
    failures: &mut u32,
) -> Result<Option<Dialog>> {
    loop {
        match dialogs.next_item().await {
            Ok(dialog) => return Ok(dialog),
            Err(e) if *failures < DIALOG_RETRIES => {
                *failures += 1;
                tracing::warn!("telegram: dialogs page: {e}; retrying");
                tokio::time::sleep(DIALOGS_RETRY_PAUSE).await;
            }
            Err(e) => {
                tracing::warn!("telegram: dialogs page: {e}; keeping stored conversations");
                return Err(e.into());
            }
        }
    }
}

/// Messages of one listing (the caller sets its limit), oldest first, and the error that cut
/// it short. The messages from before the error stay.
pub(super) struct Page {
    pub(super) messages: Vec<GrammersMessage>,
    pub(super) error: Option<InvocationError>,
}

/// Read the listing to its end or to its first error.
pub(super) async fn page(mut listing: impl Listing<GrammersMessage>) -> Page {
    let mut messages = Vec::new();
    let error = loop {
        match listing.next_item().await {
            Ok(Some(m)) => messages.push(m),
            Ok(None) => break None,
            Err(e) => break Some(e),
        }
    };
    messages.reverse();
    Page { messages, error }
}

/// Backfill progress of one chat.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Progress {
    /// The oldest message id that the backfill reached. It is 0 before the first page, which
    /// Telegram reads as "newest".
    pub(super) oldest: i32,
    pub(super) complete: bool,
    /// Last activity in unix milliseconds: the backfill walks recent chats first.
    pub(super) last_activity: i64,
    /// The dialog's read positions, for delivery state and the read marker of older pages.
    pub(super) read_in: i32,
    pub(super) read_out: i32,
    /// The newest message id that the adapter saw in the chat, 0 before the first.
    #[serde(default)]
    pub(super) newest: i32,
    /// Messages that the adapter missed above `oldest`, after a sleep or an outage.
    #[serde(default)]
    pub(super) gap: Option<Gap>,
}

/// The message ids between `after` and `before`, both excluded, that the backfill fills.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Gap {
    pub(super) after: i32,
    pub(super) before: i32,
}

impl Progress {
    /// Whether the backfill has pages to fetch for the chat.
    const fn has_work(&self) -> bool {
        !self.complete || self.gap.is_some()
    }

    /// A new gap joins the open one.
    // shortcut: one range per chat, so two gaps far apart refetch the stored rows between them.
    // Keep a list of gaps, as Slack does, when the log shows long gap passes.
    fn widen(&mut self, after: i32, before: i32) {
        self.gap = Some(self.gap.map_or(Gap { after, before }, |g| Gap {
            after: g.after.min(after),
            before: g.before.max(before),
        }));
    }
}

/// Backfill progress per chat id, persisted as `telegram-backfill.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Backfill {
    pub(super) chats: BTreeMap<i64, Progress>,
}

impl Backfill {
    /// The stored progress. A missing or unreadable file starts over (a second fetch does no
    /// harm).
    pub(super) fn load(path: &Path) -> Self {
        common::read_json(path)
            .unwrap_or_else(|e| {
                tracing::warn!("telegram: backfill progress: {e:#}");
                None
            })
            .unwrap_or_default()
    }

    /// Owner-only and atomic, like the session file.
    pub(super) fn save(&self, path: &Path) -> Result<()> {
        common::write_json(path, self)
    }

    /// What the start-up import saw of `chat`. This call refreshes read positions and activity.
    /// It keeps the progress from an earlier run.
    pub(super) fn imported(&mut self, chat: i64, seen: Progress) {
        let p = self.chats.entry(chat).or_insert(seen);
        p.last_activity = seen.last_activity;
        p.read_in = seen.read_in;
        p.read_out = seen.read_out;
        if !p.complete && p.oldest == 0 {
            p.oldest = seen.oldest;
            p.complete = seen.complete;
        }
        // The import fetches only the newest page. Below a full page, older messages can be
        // missing down to the newest one of the earlier run.
        if seen.newest > p.newest {
            if p.newest > 0 && !seen.complete && seen.oldest > p.newest + 1 {
                p.widen(p.newest, seen.oldest);
            }
            p.newest = seen.newest;
        }
    }

    /// A new message `id` in the channel or supergroup `chat`, live or sent. A channel counts
    /// its own ids, so a jump leaves a gap. Private chats and basic groups share one id space,
    /// and a jump there says nothing. Only the import moves their `newest`, so a live message
    /// during the import does not hide a hole from it.
    // shortcut: a DM or a basic group with 60 or more messages in the last run gets a gap at the
    // next start, which costs one page of stored rows. Record the newest id of the import apart
    // from the live one when starts become frequent.
    pub(super) fn arrived(&mut self, chat: i64, id: i32) {
        let Some(p) = self.chats.get_mut(&chat) else {
            return;
        };
        if p.newest > 0 && id > p.newest + 1 {
            p.widen(p.newest, id);
        }
        p.newest = p.newest.max(id);
    }

    /// A page below `gap.before` arrived, with `fetched` messages and the oldest id `oldest`.
    /// The gap shrinks to what lies below the page, or it closes. A gap that a live message
    /// widened meanwhile stays, and the backfill fetches it again from its top.
    pub(super) fn gap_filled(&mut self, chat: i64, gap: Gap, oldest: Option<i32>, fetched: usize) {
        let Some(p) = self.chats.get_mut(&chat) else {
            return;
        };
        if p.gap != Some(gap) {
            return;
        }
        p.gap = match oldest {
            Some(id) if fetched >= BACKFILL_PAGE && id > gap.after + 1 && id < gap.before => {
                Some(Gap { before: id, ..gap })
            }
            _ => None,
        };
    }

    /// A chat that announced itself through a live update. The backfill walks it like the others.
    pub(super) fn discovered(&mut self, chat: i64, last_activity: i64) {
        self.chats.entry(chat).or_insert_with(|| Progress {
            last_activity,
            ..Progress::default()
        });
    }

    /// The chat to walk next: chats with a gap first, then the incomplete ones, most recent
    /// activity first. `skipped` stays out.
    pub(super) fn next_chat(&self, skipped: &HashSet<i64>) -> Option<(i64, Progress)> {
        self.chats
            .iter()
            .filter(|(chat, p)| p.has_work() && !skipped.contains(chat))
            .max_by_key(|(chat, p)| (p.gap.is_some(), p.last_activity, std::cmp::Reverse(**chat)))
            .map(|(chat, p)| (*chat, *p))
    }

    /// Record a fetched page of `fetched` messages whose oldest id is `oldest`. The result tells
    /// whether the chat is complete now. A short page, or one that brought nothing older, is the
    /// end.
    pub(super) fn advanced(&mut self, chat: i64, oldest: Option<i32>, fetched: usize) -> bool {
        let Some(p) = self.chats.get_mut(&chat) else {
            return true;
        };
        match oldest {
            Some(id) if p.oldest == 0 || id < p.oldest => {
                p.oldest = id;
                p.complete = fetched < BACKFILL_PAGE;
            }
            _ => p.complete = true,
        }
        p.complete
    }

    /// Chats that the backfill did not walk to their first message yet, or with a gap.
    pub(super) fn remaining(&self) -> usize {
        self.chats.values().filter(|p| p.has_work()).count()
    }
}

/// One backfill pass: chats left for the next pass, network failures in a row, and totals.
#[derive(Debug, Default)]
pub(super) struct Pass {
    pub(super) skipped: HashSet<i64>,
    pub(super) failures: u32,
    pub(super) pages: usize,
    pub(super) messages: usize,
    pub(super) completed: usize,
}

impl Pass {
    /// After a failed page of `chat`: how long to wait before the next request. If the pass
    /// leaves the chat for the next pass, the result is `None`. The pass honours flood waits and
    /// never counts them.
    pub(super) fn failed(&mut self, chat: i64, e: &InvocationError) -> Option<Duration> {
        match e {
            InvocationError::Rpc(r) if r.code == 420 => Some(flood_wait(r.value)),
            InvocationError::Io(_)
            | InvocationError::Dropped(_)
            | InvocationError::Transport(_)
                if self.failures < NETWORK_RETRIES =>
            {
                self.failures += 1;
                Some(NETWORK_PAUSE)
            }
            _ => {
                tracing::warn!("telegram: backfill of {chat}: {e}; trying again later");
                self.failures = 0;
                self.skipped.insert(chat);
                None
            }
        }
    }
}

/// Telegram's `FLOOD_WAIT` seconds plus one second of slack. Without a value, a minute.
pub(super) fn flood_wait(seconds: Option<u32>) -> Duration {
    Duration::from_secs(seconds.map_or(60, |s| u64::from(s) + 1))
}

/// (`read_inbox_max_id`, `read_outbox_max_id`, muted). A folder has no mute of its own.
pub(super) fn dialog_info(raw: &tl::enums::Dialog) -> (i32, i32, Option<bool>) {
    match raw {
        tl::enums::Dialog::Dialog(d) => (
            d.read_inbox_max_id,
            d.read_outbox_max_id,
            Some(muted_now(&d.notify_settings)),
        ),
        tl::enums::Dialog::Folder(_) | tl::enums::Dialog::Community(_) => (0, 0, None),
    }
}

/// A chat is muted while its `mute_until` lies ahead. A mute for a limited time counts until
/// it ends.
pub(super) fn muted_now(settings: &tl::enums::PeerNotifySettings) -> bool {
    let now = i32::try_from(crate::model::now_ms() / 1000).unwrap_or(i32::MAX);
    let tl::enums::PeerNotifySettings::Settings(s) = settings;
    s.mute_until.is_some_and(|until| until > now)
}
