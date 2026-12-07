//! Start-up import: every conversation we are a member of (DMs, group DMs, channels) with its
//! newest page, and every member of the workspace as a DM chat, empty until written to. Then
//! the backfill (`backfill.rs`) walks every conversation back. Every fresh Socket Mode
//! connection wakes the catch-up of what the socket missed, with the same newest-page and gap
//! logic.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Result, anyhow};
use serde::Deserialize;

use super::{
    FIRST_PAGE, State,
    convert::{Convert, MessageJson, to_message},
    ids::{is_user_id, ms_to_ts, remote_of_listed, thread_parent, ts_key},
    limiter::Priority,
    media::FileJson,
    names::{ChannelJson, UserJson, is_member, with_cursor},
    session::{Cursor, Progress, is_connection_error, none_readable, readable},
};
use crate::{
    adapter::Event,
    adapters::common::{self, lock},
    model::{ConvId, Message, MsgKind, now_ms},
};

/// Messages per backfill page. Internal apps can ask for up to 999, and 200 keeps answers small.
pub(super) const PAGE: usize = 200;
/// What `users.conversations` lists: DMs, group DMs and both kinds of channels.
const TYPES: &str = "im,mpim,public_channel,private_channel";
/// Conversations that a catch-up asks at user pace, the most recently active. The rest come at
/// the pace of the backfill.
const CATCH_UP_URGENT: usize = 20;

/// How much of a page's media is fetched with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Media {
    /// Live messages: every file up to the live limit.
    Live,
    /// Start-up and catch-up pages: small pictures, the rest on demand.
    Page,
    /// Backfilled history: everything on demand.
    Later,
}

/// A page of `users.conversations`. The channels stay raw, so the listing counts them before
/// [`readable`] drops the ones that do not parse.
#[derive(Default, Deserialize)]
#[serde(default)]
struct ChannelPage {
    channels: Vec<serde_json::Value>,
    response_metadata: Cursor,
}

/// A page of `conversations.history` (newest first) or `conversations.replies` (oldest first).
#[derive(Debug, Default, Deserialize)]
#[serde(from = "RawHistoryPage")]
pub(super) struct HistoryPage {
    pub(super) messages: Vec<MessageJson>,
    /// The `ts` of every item on the page, also of an item that does not parse. A page where
    /// no message parses thus keeps its bounds, and the walk goes on below it.
    pub(super) listed_ts: Vec<String>,
    pub(super) has_more: bool,
    pub(super) response_metadata: Cursor,
}

/// A history page as Slack sends it, before [`readable`] drops the messages that do not parse.
#[derive(Default, Deserialize)]
#[serde(default)]
struct RawHistoryPage {
    messages: Vec<serde_json::Value>,
    has_more: bool,
    response_metadata: Cursor,
}

impl From<RawHistoryPage> for HistoryPage {
    fn from(raw: RawHistoryPage) -> Self {
        let listed_ts = raw
            .messages
            .iter()
            .filter_map(|m| m.get("ts")?.as_str().map(str::to_owned))
            .collect();
        Self {
            messages: readable(raw.messages),
            listed_ts,
            has_more: raw.has_more,
            response_metadata: raw.response_metadata,
        }
    }
}

impl HistoryPage {
    /// The newest and the oldest `ts` on the page, whatever its order.
    pub(super) fn bounds(&self) -> Option<(String, String)> {
        let ts = || self.listed_ts.iter().map(String::as_str);
        let newest = ts().max_by_key(|ts| ts_key(ts))?;
        let oldest = ts().min_by_key(|ts| ts_key(ts))?;
        Some((newest.to_owned(), oldest.to_owned()))
    }

    /// Thread parents on the page.
    pub(super) fn parents(&self) -> impl Iterator<Item = &str> {
        self.messages
            .iter()
            .filter(|m| m.has_replies())
            .map(|m| m.ts.as_str())
    }
}

/// The workspace members to show as DM chats beside the listed conversations: people only
/// ([`is_member`]), without those whose DM is listed already.
pub(super) fn people<'a>(
    members: &'a [UserJson],
    listed: &[ChannelJson],
    me: &str,
) -> Vec<&'a UserJson> {
    let with_dm: BTreeSet<&str> = listed
        .iter()
        .filter(|ch| ch.is_im)
        .map(|ch| ch.user.as_str())
        .collect();
    members
        .iter()
        .filter(|user| is_member(user, me) && !with_dm.contains(user.id.as_str()))
        .collect()
}

/// Import order of a kind: DMs, group DMs, private channels, public channels.
pub(super) const fn rank(ch: &ChannelJson) -> u8 {
    if ch.is_im {
        0
    } else if ch.is_mpim {
        1
    } else if ch.is_private {
        2
    } else {
        3
    }
}

/// Which conversations are complete up to now. A page fetched while the socket was up and
/// still is leaves its conversation `current`: the live events carry on from there. Anything
/// else is `stale` until the catch-up after the next fresh connection, which turns every
/// conversation stale first. Conversations in neither still wait for their start-up page.
#[derive(Debug, Default)]
pub(super) struct Coverage {
    current: BTreeSet<String>,
    stale: BTreeSet<String>,
    /// The connection now up (fresh ones counted), `None` while there is none.
    link: Option<u64>,
    links: u64,
}

impl Coverage {
    /// The connection now up, to hand to [`Coverage::covered`] once a page is fetched.
    pub(super) const fn link(&self) -> Option<u64> {
        self.link
    }

    /// `channel`'s newest messages are here, from a fetch started while `link` was up: current
    /// when that connection still is, stale otherwise. Whether it is current.
    pub(super) fn covered(&mut self, channel: &str, link: Option<u64>) -> bool {
        let current = link.is_some() && link == self.link;
        let (to, from) = if current {
            (&mut self.current, &mut self.stale)
        } else {
            (&mut self.stale, &mut self.current)
        };
        from.remove(channel);
        to.insert(channel.to_owned());
        current
    }

    /// A fresh connection is up: whatever was current can have missed events. The result is the
    /// conversations to catch up.
    pub(super) fn connected(&mut self) -> BTreeSet<String> {
        self.links += 1;
        self.link = Some(self.links);
        self.stale.append(&mut self.current);
        self.stale.clone()
    }

    /// The connection is gone: pages fetched from now on can miss what follows them.
    pub(super) const fn disconnected(&mut self) {
        self.link = None;
    }

    /// The conversations that a catch-up still has to ask. There are none while no connection
    /// is up.
    pub(super) fn due(&self) -> BTreeSet<String> {
        if self.link.is_some() {
            self.stale.clone()
        } else {
            BTreeSet::new()
        }
    }

    /// Whether `channel` still waits for a catch-up to a connection that is up.
    pub(super) fn is_due(&self, channel: &str) -> bool {
        self.link.is_some() && self.stale.contains(channel)
    }

    /// Whether live events of `channel` move its newest message: only while no gap lies
    /// before them.
    pub(super) fn is_current(&self, channel: &str) -> bool {
        self.current.contains(channel)
    }

    /// We left `channel`.
    pub(super) fn forget(&mut self, channel: &str) {
        self.current.remove(channel);
        self.stale.remove(channel);
    }
}

/// The order a catch-up asks the `stale` conversations in: the most recently active first.
pub(super) fn catch_up_order(
    progress: &BTreeMap<String, Progress>,
    stale: &BTreeSet<String>,
) -> Vec<String> {
    let mut order: Vec<&String> = stale.iter().collect();
    order.sort_by_key(|channel| Reverse(progress.get(*channel).map_or(0, |p| p.last_activity)));
    order.into_iter().cloned().collect()
}

/// Whether a read of `m` in Slack moves the `last_read` of its channel. A thread reply does
/// not, so the read poll would ask for it forever. A reply sent to the channel too does.
fn moves_last_read(m: &MessageJson) -> bool {
    thread_parent(&m.ts, &m.thread_ts).is_none() || m.subtype == "thread_broadcast"
}

/// What `m` shows: the new version of an edit; `None` for deletions.
pub(super) fn content_of(m: &MessageJson) -> Option<&MessageJson> {
    match m.subtype.as_str() {
        "message_changed" => m.message.as_deref(),
        "message_deleted" | "tombstone" => None,
        _ => Some(m),
    }
}

impl State {
    /// Names, the conversation list, every member as a chat and every conversation's newest
    /// page.
    pub(super) async fn import(&self) -> Result<()> {
        let (listed, listed_whole) = self.list_conversations().await?;
        let listed: Vec<ChannelJson> = listed
            .into_iter()
            .filter(|ch| !self.is_self_dm(ch) && !ch.is_archived)
            .collect();
        for ch in listed.iter().filter(|ch| ch.is_im && is_user_id(&ch.user)) {
            self.remember_im(&ch.user, &ch.id);
        }
        let chosen = self.in_import_order(listed);
        // The list shows before the member pages are in (a large workspace takes a while):
        // channels with their names, DMs under the user id until the second announce below
        // brings the names and the people.
        self.announce(&chosen, &[], false).await;
        let (members, whole) = self.load_members().await;
        self.load_emoji().await;
        self.announce(&chosen, &members, whole && listed_whole)
            .await;

        let mut imported = 0;
        for ch in &chosen {
            imported += self.import_conversation(ch).await;
        }
        let account = &self.ctx.account;
        self.ctx
            .emit(Event::Log(format!(
                "{account}: imported {imported} messages from {} chats",
                chosen.len()
            )))
            .await;
        Ok(())
    }

    /// Every conversation we are a member of, without archived ones (Slack's sidebar hides
    /// them too), all pages. A stored archived channel goes as stale at the next start.
    /// A listing where no channel parses fails, so the unlisted sweep never sees it as empty.
    /// The flag says whether every channel parsed: a dropped one must not count as unlisted.
    async fn list_conversations(&self) -> Result<(Vec<ChannelJson>, bool)> {
        let mut listed = Vec::new();
        let mut items = 0;
        let mut cursor = String::new();
        let limit = PAGE.to_string();
        loop {
            let base = [
                ("types", TYPES),
                ("exclude_archived", "true"),
                ("limit", limit.as_str()),
            ];
            let params = with_cursor(&base, &cursor);
            let page: ChannelPage = self
                .ask(Priority::User, "users.conversations", &params)
                .await?;
            items += page.channels.len();
            listed.extend(readable::<ChannelJson>(page.channels));
            cursor = page.response_metadata.next_cursor;
            if cursor.is_empty() {
                if none_readable(items, listed.len()) {
                    return Err(anyhow!(
                        "Slack users.conversations: none of the {items} listed chats is readable"
                    ));
                }
                let whole = items == listed.len();
                return Ok((listed, whole));
            }
        }
    }

    /// DMs, group DMs, private and public channels, each kind most recently active first.
    pub(super) fn in_import_order(&self, mut chosen: Vec<ChannelJson>) -> Vec<ChannelJson> {
        let file = lock(&self.file);
        let activity = |ch: &ChannelJson| {
            file.conversations
                .get(&ch.id)
                .map_or(0, |p| p.last_activity)
        };
        chosen.sort_by_key(|ch| (rank(ch), Reverse(activity(ch))));
        chosen
    }

    /// Note to self is out of scope: Slack's DM with ourselves.
    pub(super) fn is_self_dm(&self, ch: &ChannelJson) -> bool {
        ch.is_im && ch.user == self.me
    }

    /// Announce the conversations and the people without a DM, then the complete list (only
    /// when the channel and member lists came `whole`: a partial one drops chats). The function drops the
    /// progress of conversations that the list no longer holds.
    async fn announce(&self, chosen: &[ChannelJson], members: &[UserJson], whole: bool) {
        for ch in chosen {
            if !ch.is_im && !ch.is_mpim {
                self.names.remember_channel(&ch.id, &ch.name);
            }
            self.ctx
                .emit(Event::Conversation(self.conversation(ch)))
                .await;
        }
        let mut ids: Vec<ConvId> = chosen
            .iter()
            .map(|ch| ConvId::new(&self.ctx.account, remote_of_listed(ch)))
            .collect();
        let people = people(members, chosen, &self.me);
        for user in &people {
            self.ctx.emit(Event::Conversation(self.person(user))).await;
            ids.push(ConvId::new(&self.ctx.account, &user.id));
        }
        // Conversations met live in the meantime stay, also in the completeness list.
        let known = {
            let mut known = lock(&self.known);
            known.extend(chosen.iter().map(|ch| ch.id.clone()));
            known.clone()
        };
        lock(&self.file)
            .conversations
            .retain(|channel, _| known.contains(channel));
        if whole {
            let listed: BTreeSet<&str> = chosen.iter().map(|ch| ch.id.as_str()).collect();
            for channel in known.iter().filter(|c| !listed.contains(c.as_str())) {
                ids.push(ConvId::new(&self.ctx.account, self.remote_of(channel)));
            }
            self.ctx.emit(Event::ConversationsComplete { ids }).await;
        }
    }

    /// Describe one conversation, take over its read position and import its newest page. The
    /// result is how many messages that were.
    async fn import_conversation(&self, ch: &ChannelJson) -> usize {
        let (conv, last_read) = self.describe(ch).await;
        self.ctx.emit(Event::Conversation(conv)).await;
        // There before the page, so a failed one leaves the newest page to the backfill.
        let (newest, was_unreadable) = {
            let mut file = lock(&self.file);
            let progress = file.conversations.entry(ch.id.clone()).or_default();
            (progress.newest.clone(), progress.unreadable)
        };
        let link = lock(&self.coverage).link();
        let page = match self
            .history(&ch.id, &newest, "", FIRST_PAGE, Priority::User)
            .await
        {
            Ok(page) => page,
            Err(e) => {
                // A chat that a start before marked unreadable (the Slackbot DM) answers the
                // same on each start: that is no news.
                let unreadable = self.mark_unreadable(&ch.id, &e);
                if unreadable && was_unreadable {
                    tracing::debug!("{}: history of {}: {e:#}", self.ctx.account, ch.id);
                } else {
                    tracing::warn!("{}: history of {}: {e:#}", self.ctx.account, ch.id);
                }
                if !unreadable {
                    self.missed_until_now(&ch.id);
                }
                lock(&self.coverage).covered(&ch.id, None);
                return 0;
            }
        };
        let mut imported = self
            .emit_page(&ch.id, &page.messages, Priority::User, Media::Page)
            .await;
        self.update(&ch.id, |p| p.imported(&page));
        let current = lock(&self.coverage).covered(&ch.id, link);
        self.save_progress();
        // The socket came up while the page was on its way: the moment between is fetched now,
        // the catch-up of that connection had not known the conversation yet.
        if !current && lock(&self.coverage).link().is_some() {
            imported += self.catch_up_conversation(&ch.id, Priority::User).await;
        }
        self.observe_read(&ch.id, &last_read).await;
        imported
    }

    /// Convert and emit `messages` (emitted oldest first), their authors' names looked up first.
    /// The result is how many became messages.
    pub(super) async fn emit_page(
        &self,
        channel: &str,
        messages: &[MessageJson],
        priority: Priority,
        media: Media,
    ) -> usize {
        let new = messages.iter().flat_map(|m| self.new_users(m)).collect();
        self.ensure_users(new, priority).await;
        let mut sorted: Vec<&MessageJson> = messages.iter().collect();
        sorted.sort_by_key(|m| ts_key(&m.ts));
        let remote = self.remote_of(channel);
        let cx = Convert {
            account: &self.ctx.account,
            remote: &remote,
            me: &self.me,
            names: &self.names,
        };
        let mut emitted = 0;
        for m in sorted {
            let shown = content_of(m);
            if let Some(shown) = shown {
                self.track_thread(channel, shown);
            }
            let Some(msg) = to_message(&cx, m) else {
                continue;
            };
            if !msg.from_me
                && msg.kind != MsgKind::Deleted
                && shown.is_some_and(moves_last_read)
                && let Some(ts) = common::network_id(&msg.id)
            {
                lock(&self.read).incoming(channel, ts);
            }
            let files = shown.map_or(&[][..], |c| c.files.as_slice());
            self.emit_with_media(msg, files, media).await;
            emitted += 1;
        }
        emitted
    }

    /// Emit a message with its files fetched as `media` says. A live message with files goes
    /// out at once with its pointers and again with the paths from a side task, so the event
    /// worker never waits a download out. Without a shared self (tests) the fetch is inline.
    async fn emit_with_media(&self, msg: Message, files: &[FileJson], media: Media) {
        let this = lock(&self.this).upgrade();
        match (media, this) {
            (Media::Later, _) => self.ctx.emit(Event::Message(msg)).await,
            (Media::Live, Some(this)) if !msg.attachments.is_empty() => {
                self.ctx.emit(Event::Message(msg.clone())).await;
                let files = files.to_vec();
                let mut fetches = lock(&self.fetches);
                // Finished fetches leave their empty results until they are taken.
                while fetches.try_join_next().is_some() {}
                fetches.spawn(async move {
                    let _slot = this.media_slots.acquire().await;
                    let fetched = this.with_media(msg, &files, true).await;
                    this.ctx.emit(Event::Message(fetched)).await;
                });
            }
            (live, _) => {
                let msg = self.with_media(msg, files, live == Media::Live).await;
                self.ctx.emit(Event::Message(msg)).await;
            }
        }
    }

    /// Remember which thread `m` belongs to (replies to it go there) and how recently each
    /// thread was active (re-checked after time away).
    fn track_thread(&self, channel: &str, m: &MessageJson) {
        if !m.thread_ts.is_empty() {
            lock(&self.threads).remember(channel, &m.ts, &m.thread_ts);
        }
        if let Some(parent) = thread_parent(&m.ts, &m.thread_ts) {
            self.update(channel, |p| p.thread_activity(parent, &m.ts));
        } else if m.has_replies() && !m.latest_reply.is_empty() {
            self.update(channel, |p| p.thread_activity(&m.ts, &m.latest_reply));
        }
    }

    /// One `conversations.history` page between `oldest` and `latest` (both exclusive, empty
    /// for no bound), newest first.
    pub(super) async fn history(
        &self,
        channel: &str,
        oldest: &str,
        latest: &str,
        limit: usize,
        priority: Priority,
    ) -> Result<HistoryPage> {
        let limit = limit.to_string();
        let mut params = vec![("channel", channel), ("limit", limit.as_str())];
        if !oldest.is_empty() {
            params.push(("oldest", oldest));
        }
        if !latest.is_empty() {
            params.push(("latest", latest));
        }
        self.ask(priority, "conversations.history", &params).await
    }

    /// Catch up after every fresh connection, beside the live events. A reconnect while it
    /// runs adds to its work instead of starting it over.
    #[expect(clippy::infinite_loop, reason = "aborted with the session")]
    pub(super) async fn catching_up(self: Arc<Self>) {
        loop {
            self.reconnected.notified().await;
            self.catch_up().await;
        }
    }

    /// Each stale conversation's messages since the newest one seen, the most recently active
    /// first and those at user pace, round after round while reconnects leave some stale. It
    /// stops while no connection is up. What one page does not reach is a gap for the
    /// backfill, which also takes the threads to ask again. The catch-up does not revisit edits
    /// and deletions of older messages while we were away: Socket Mode replays nothing, and no
    /// history page after the newest message seen lists them.
    pub(super) async fn catch_up(&self) {
        let (mut asked, mut caught) = (0, 0);
        while let Some(order) = self.catch_up_due() {
            for (i, channel) in order.iter().enumerate() {
                if !lock(&self.coverage).is_due(channel) {
                    continue;
                }
                let priority = if i < CATCH_UP_URGENT {
                    Priority::User
                } else {
                    Priority::Background
                };
                caught += self.catch_up_conversation(channel, priority).await;
                asked += 1;
            }
        }
        if asked == 0 {
            return;
        }
        self.save_progress();
        self.wake.notify_one();
        tracing::info!(
            "{}: caught up {caught} messages in {asked} conversations",
            self.ctx.account
        );
    }

    /// The conversations still to catch up, in order. It is `None` when there are none or no
    /// connection is up.
    fn catch_up_due(&self) -> Option<Vec<String>> {
        let due = lock(&self.coverage).due();
        let order = catch_up_order(&lock(&self.file).conversations, &due);
        (!order.is_empty()).then_some(order)
    }

    /// The newest page after `channel`'s newest message seen, which no live event moved since
    /// the connection was lost. The result is how many messages it brought. An unreadable
    /// conversation counts as covered without a request.
    pub(super) async fn catch_up_conversation(&self, channel: &str, priority: Priority) -> usize {
        let link = lock(&self.coverage).link();
        let progress = self.progress_of(channel);
        if progress.unreadable {
            lock(&self.coverage).covered(channel, link);
            return 0;
        }
        let cursor = progress.newest;
        let caught = match self.catch_up_page(channel, &cursor, priority).await {
            Ok(page) => {
                let caught = self
                    .emit_page(channel, &page.messages, priority, Media::Page)
                    .await;
                self.update(channel, |p| p.imported(&page));
                caught
            }
            Err(e) => {
                self.catch_up_failed(channel, &e);
                0
            }
        };
        lock(&self.coverage).covered(channel, link);
        caught
    }

    /// A catch-up page of `channel` failed: an unreadable conversation waits for the next start,
    /// other failures leave a gap up to now for the backfill.
    fn catch_up_failed(&self, channel: &str, e: &anyhow::Error) {
        let account = &self.ctx.account;
        if self.mark_unreadable(channel, e) {
            tracing::warn!("{account}: catch-up of {channel}: {e:#}; skipped until the next start");
            return;
        }
        tracing::warn!("{account}: catch-up of {channel}: {e:#}");
        self.missed_until_now(channel);
    }

    /// A page after the newest message seen failed: the backfill fills the gap up to now, so
    /// the chat does not wait for the next reconnect.
    fn missed_until_now(&self, channel: &str) {
        let now = ms_to_ts(now_ms());
        self.update(channel, |p| p.missed(&now));
        self.save_progress();
    }

    /// The newest page after `cursor`, asked once more after a broken connection: after a wake
    /// from sleep, the first request often meets a pooled connection that died.
    async fn catch_up_page(
        &self,
        channel: &str,
        cursor: &str,
        priority: Priority,
    ) -> Result<HistoryPage> {
        match self
            .history(channel, cursor, "", FIRST_PAGE, priority)
            .await
        {
            Err(e) if is_connection_error(&e) => {
                tracing::debug!(
                    "{}: catch-up of {channel}: {e:#}; asking again",
                    self.ctx.account
                );
                self.history(channel, cursor, "", FIRST_PAGE, priority)
                    .await
            }
            page => page,
        }
    }
}
