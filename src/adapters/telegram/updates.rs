//! Live updates: new, edited and deleted messages, reactions and read syncs. Also the
//! bookkeeping of the read state per chat (`Seen`) that the import and the updates share.
use grammers_client::{
    Client,
    media::{Document, Media},
    message::Message as GrammersMessage,
    peer::Peer,
    tl,
    update::Update,
};
use grammers_session::types::{PeerId, PeerKind};

use std::collections::{BTreeMap, HashMap};

use super::{
    State,
    convert::{TelegramMedia, TelegramMsg, describe_action, reactions_of, to_message},
    ids::{is_saved_messages, remote_of},
};
use crate::{
    adapter::Event,
    adapters::common::lock,
    model::{Author, Delivery, Message, now_ms},
};

impl State {
    pub(super) fn extract(&self, m: &GrammersMessage) -> TelegramMsg {
        let chat = self.chat_of(m.peer_id());
        let media = match m.media() {
            Some(Media::Photo(p)) => Some(TelegramMedia::Photo {
                size: p.size().map(|s| s as u64),
            }),
            Some(Media::Sticker(s)) => {
                let (width, height) = resolution_of(&s.document);
                Some(TelegramMedia::Sticker {
                    emoji: s.emoji().to_owned(),
                    mime: s.document.mime_type().map(str::to_owned),
                    size: s.document.size().map(|s| s as u64),
                    width,
                    height,
                })
            }
            Some(Media::Document(d)) => {
                let (width, height) = resolution_of(&d);
                Some(TelegramMedia::Document {
                    name: d.name().filter(|n| !n.is_empty()).map(str::to_owned),
                    mime: d.mime_type().map(str::to_owned),
                    // A negative size stays too large to load, as the old wrap made it.
                    size: d.size().map(|s| u64::try_from(s).unwrap_or(u64::MAX)),
                    width,
                    height,
                    duration_ms: d.duration().map(duration_ms),
                    animated: d.is_animated(),
                })
            }
            Some(Media::WebPage(_)) | None => None,
            Some(Media::Contact(_)) => Some(TelegramMedia::Other("contact")),
            Some(Media::Poll(_)) => Some(TelegramMedia::Other("poll")),
            Some(Media::Geo(_) | Media::GeoLive(_) | Media::Venue(_)) => {
                Some(TelegramMedia::Other("location"))
            }
            Some(Media::Dice(_)) => Some(TelegramMedia::Other("dice")),
            Some(_) => Some(TelegramMedia::Other("media")),
        };
        let sender_id = m.sender_id().map_or_default(remote_of);
        let sender_name = if let Some(p) = m.sender() {
            let name = self.user_name(p);
            self.names.remember(&sender_id, &name);
            name
        } else {
            self.unresolved_sender(&sender_id, chat)
        };
        TelegramMsg {
            chat,
            id: m.id(),
            date_ms: m.date().as_millisecond(),
            outgoing: m.outgoing(),
            sender_name,
            sender_id,
            text: m.text().to_owned(),
            reply_to: m.reply_to_message_id(),
            edited_ms: m.edit_date().map(jiff_grammers::Timestamp::as_millisecond),
            media,
            action: m.action().map(describe_action),
        }
    }

    /// A sender that the update carries no user for (short updates of basic groups). The result is
    /// a name that we saw before, else the chat with them, never the title of the group.
    fn unresolved_sender(&self, sender_id: &str, chat: i64) -> String {
        if sender_id.is_empty() {
            return self.title_of(chat);
        }
        self.names
            .get(sender_id)
            .or_else(|| {
                sender_id
                    .parse()
                    .ok()
                    .map(|id| self.title_of(id))
                    .filter(|t| !t.is_empty())
            })
            .unwrap_or_else(|| "Telegram user".into())
    }

    /// The cached chat title. If the adapter did not see the chat yet, the title is empty.
    pub(super) fn title_of(&self, chat: i64) -> String {
        lock(&self.titles).get(&chat).cloned().unwrap_or_default()
    }

    /// Remember a message for read state and deletions. The adapter never takes a read flag back.
    pub(super) fn remember(&self, t: &TelegramMsg, read_by_them: bool) {
        let mut seen = lock(&self.seen);
        let chat = seen.entry(t.chat).or_default();
        let read = read_by_them || chat.get(&t.id).is_some_and(|s| s.read_by_them);
        chat.insert(
            t.id,
            Seen {
                date_ms: t.date_ms,
                outgoing: t.outgoing,
                read_by_them: read,
            },
        );
        while chat.len() > SEEN_PER_CHAT {
            chat.pop_first();
        }
    }

    /// Convert and emit one message. `live` ones announce their chat first and fetch documents.
    /// `stored` ones can already be in the store (edits). See [`Self::emit_reactions`].
    pub(super) async fn emit_message(
        &self,
        client: &Client,
        m: &GrammersMessage,
        live: bool,
        stored: bool,
    ) {
        if live && let Some(p) = m.peer() {
            if is_saved_messages(p) {
                return;
            }
            self.announce(p).await;
        }
        let t = self.extract(m);
        self.remember(&t, false);
        if !stored && is_channel(t.chat) {
            lock(&self.backfill).arrived(t.chat, t.id);
        }
        if let Some(msg) = to_message(&self.ctx.account, &t, None) {
            let msg = self.with_media(client, m, msg, live).await;
            self.ctx.emit(Event::Message(msg)).await;
            self.emit_reactions(m, stored).await;
        }
    }

    /// The reactions a message carries, after the message itself. The adapter emits a `stored`
    /// one (start-up import, edits) without any as an empty list. So we learn of a removal from
    /// the time that we were offline. The daemon stores and pushes only a list that differs.
    /// New messages have nothing to replace.
    pub(super) async fn emit_reactions(&self, m: &GrammersMessage, stored: bool) {
        let tl::enums::Message::Message(message) = &m.raw else {
            return;
        };
        let empty = tl::types::MessageReactions {
            min: false,
            can_see_list: false,
            reactions_as_tags: false,
            results: Vec::new(),
            recent_reactions: None,
            top_reactors: None,
        };
        let raw = match &message.reactions {
            Some(tl::enums::MessageReactions::Reactions(raw)) => raw,
            None if stored => &empty,
            None => return,
        };
        let chat = self.chat_of(m.peer_id());
        let event = self.reactions_event(chat, m.id(), raw, m.date().as_millisecond());
        self.ctx.emit(event).await;
    }

    /// Someone reacted, changed or took back a reaction: Telegram sends the message's whole
    /// state, which replaces the stored one.
    async fn on_reactions(&self, u: tl::types::UpdateMessageReactions) {
        let chat = self.chat_of(PeerId::from(u.peer));
        if chat == self.me {
            return;
        }
        let tl::enums::MessageReactions::Reactions(raw) = u.reactions;
        let ts = self
            .seen_of(chat, u.msg_id)
            .map_or_else(now_ms, |s| s.date_ms);
        let event = self.reactions_event(chat, u.msg_id, &raw, ts);
        self.ctx.emit(event).await;
    }

    /// Telegram's complete reactions on message `id`. A `min` list does not say which is ours.
    fn reactions_event(
        &self,
        chat: i64,
        id: i32,
        raw: &tl::types::MessageReactions,
        ts: i64,
    ) -> Event {
        Event::Reactions {
            conv: self.conv_id(chat),
            message_id: self.message_id(chat, id),
            reactions: reactions_of(raw, self.me, ts, |user| self.reactor_name(user)),
            keep_own: raw.min,
        }
    }

    /// A reactor's name: a sender that we saw, else the private chat with them.
    fn reactor_name(&self, user: i64) -> Option<String> {
        self.names
            .get(&user.to_string())
            .or_else(|| Some(self.title_of(user)).filter(|t| !t.is_empty()))
    }

    pub(super) async fn on_update(&self, client: &Client, update: Update) {
        match update {
            Update::NewMessage(m) => self.emit_message(client, &m, true, false).await,
            Update::MessageEdited(m) => self.emit_message(client, &m, true, true).await,
            Update::MessageDeleted(d) => {
                let channel = d
                    .channel_id()
                    .and_then(PeerId::channel)
                    .map(|p| self.chat_of(p));
                // The daemon looks up the ids of one batch together: a clear of a long chat
                // names thousands of them.
                let mut unplaced = Vec::new();
                for id in d.messages() {
                    match self.deleted(channel, *id) {
                        Some(tombstone) => self.ctx.emit(tombstone).await,
                        None => unplaced.push(id.to_string()),
                    }
                }
                if !unplaced.is_empty() {
                    let event = Event::DeletedSomewhere {
                        network_ids: unplaced,
                        in_chat: shares_message_ids,
                    };
                    self.ctx.emit(event).await;
                }
            }
            Update::Raw(raw) => self.on_raw(raw.raw).await,
            _ => {}
        }
    }

    /// The tombstone of a deleted message. Telegram names no sender for a deletion, so the
    /// daemon keeps the stored author. A delete without a channel names no chat either. Unless
    /// we remember the message, this gives `None`, and the daemon finds its chat.
    pub(super) fn deleted(&self, channel: Option<i64>, id: i32) -> Option<Event> {
        let (chat, seen) = deleted_in(&lock(&self.seen), channel, id)?;
        // Without a memory, a time after any chat delete: `past_delete` then asks the store.
        let (ts, outgoing) = seen.map_or_else(|| (now_ms(), false), |s| (s.date_ms, s.outgoing));
        Some(Event::Message(Message::tombstone(
            self.message_id(chat, id),
            self.conv_id(chat),
            ts,
            Author::of(outgoing, "", ""),
        )))
    }

    pub(super) async fn on_raw(&self, raw: tl::enums::Update) {
        use tl::enums::Update as U;
        let (chat, max_id, inbox) = match raw {
            U::ReadHistoryInbox(u) => (self.chat_of(PeerId::from(u.peer)), u.max_id, true),
            U::ReadChannelInbox(u) => match PeerId::channel(u.channel_id) {
                Some(p) => (self.chat_of(p), u.max_id, true),
                None => return,
            },
            U::ReadHistoryOutbox(u) => (self.chat_of(PeerId::from(u.peer)), u.max_id, false),
            U::ReadChannelOutbox(u) => match PeerId::channel(u.channel_id) {
                Some(p) => (self.chat_of(p), u.max_id, false),
                None => return,
            },
            U::MessageReactions(u) => {
                self.on_reactions(u).await;
                return;
            }
            U::NotifySettings(u) => {
                self.on_notify_settings(u).await;
                return;
            }
            _ => return,
        };
        let conv = self.conv_id(chat);
        if inbox {
            // Read on another device: move our marker.
            let ts = lock(&self.seen)
                .get(&chat)
                .and_then(|m| read_upto(m, max_id));
            if let Some(ts) = ts {
                self.ctx.emit(Event::Read { conv, upto_ts: ts }).await;
            }
        } else {
            // The other side read our messages.
            let ids = lock(&self.seen)
                .get_mut(&chat)
                .map_or_default(|m| outbox_read(m, max_id));
            for id in ids {
                self.ctx
                    .emit(Event::Receipt {
                        conv: conv.clone(),
                        message_id: self.message_id(chat, id),
                        delivery: Delivery::Read,
                    })
                    .await;
            }
        }
    }

    /// A chat that the user muted or unmuted on another device. The defaults per chat kind do
    /// not belong to a chat.
    async fn on_notify_settings(&self, u: tl::types::UpdateNotifySettings) {
        let tl::enums::NotifyPeer::Peer(p) = u.peer else {
            return;
        };
        let chat = self.chat_of(PeerId::from(p.peer));
        if chat == self.me {
            return;
        }
        let muted = super::import::muted_now(&u.notify_settings);
        let conv = self.conv_id(chat);
        self.ctx.emit(Event::Muted { conv, muted }).await;
    }

    pub(super) async fn announce(&self, p: &Peer) {
        let chat = self.chat_of(p.id());
        let first = lock(&self.known).insert(chat);
        if first {
            if chat != self.me {
                let now = now_ms();
                lock(&self.backfill).discovered(chat, now);
            }
            self.ctx
                .emit(Event::Conversation(self.conversation(p, None)))
                .await;
        }
    }
}

/// The newest messages that we remember in each chat: the older ones drop out.
const SEEN_PER_CHAT: usize = 2000;

/// The chat and the remembered state of a deleted message. A channel names its chat, and each
/// channel counts its own ids. Private chats and small groups share one message id space, so
/// without a channel only a remembered message outside the channels can name its chat.
pub(super) fn deleted_in(
    seen: &HashMap<i64, BTreeMap<i32, Seen>>,
    channel: Option<i64>,
    id: i32,
) -> Option<(i64, Option<Seen>)> {
    match channel {
        Some(c) => Some((c, seen.get(&c).and_then(|m| m.get(&id)).copied())),
        None => seen
            .iter()
            .filter(|(c, _)| !is_channel(**c))
            .find_map(|(c, m)| m.get(&id).map(|s| (*c, Some(*s)))),
    }
}

/// A chat of the message id space that private chats and small groups share.
pub(super) fn shares_message_ids(remote: &str) -> bool {
    remote.parse().is_ok_and(|chat| !is_channel(chat))
}

/// A channel or a supergroup: each counts its own message ids.
pub(super) fn is_channel(chat: i64) -> bool {
    PeerId::from_bot_api_dialog_id(chat).is_some_and(|p| p.kind() == PeerKind::Channel)
}

/// What we remember about a message for read state and deletions.
#[derive(Clone, Copy, Debug)]
pub(super) struct Seen {
    pub(super) date_ms: i64,
    pub(super) outgoing: bool,
    pub(super) read_by_them: bool,
}

/// Newest incoming message with id <= `max_id`: the timestamp that our read marker moves to.
pub(super) fn read_upto(seen: &BTreeMap<i32, Seen>, max_id: i32) -> Option<i64> {
    seen.range(..=max_id)
        .rev()
        .find(|(_, s)| !s.outgoing)
        .map(|(_, s)| s.date_ms)
}

/// Our own messages with id <= `max_id` that the other side did not mark read yet. This
/// function marks them.
pub(super) fn outbox_read(seen: &mut BTreeMap<i32, Seen>, max_id: i32) -> Vec<i32> {
    let mut ids = Vec::new();
    for (id, s) in seen.range_mut(..=max_id) {
        if s.outgoing && !s.read_by_them {
            s.read_by_them = true;
            ids.push(*id);
        }
    }
    ids
}

/// A length in seconds as milliseconds.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the float cast saturates: a negative length gives 0, a length above 49 days the maximum"
)]
fn duration_ms(seconds: f64) -> u32 {
    (seconds * 1000.0) as u32
}

/// A document's pixel size, so the timeline can reserve the picture's room before it loads.
fn resolution_of(d: &Document) -> (Option<u32>, Option<u32>) {
    d.resolution().map_or((None, None), |(w, h)| {
        (
            Some(u32::try_from(w).unwrap_or(0)),
            Some(u32::try_from(h).unwrap_or(0)),
        )
    })
}
