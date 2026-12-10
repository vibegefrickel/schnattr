//! The command methods of the Telegram adapter: sends, reads, reactions, edits, deletes, blocks
//! and mutes. They build their requests with the helpers of `send.rs`.
use anyhow::{Result, anyhow};
use grammers_client::{
    Client, InvocationError,
    message::{InputMessage, InputReactions, Message as GrammersMessage},
    tl,
};
use grammers_session::types::{PeerKind, PeerRef};

use super::{
    State,
    send::{
        Sent, edited_message, file_media, file_payload, mention_entity, message_of,
        notify_settings, random_id_of, reply_id, rpc_error, send_media_request,
        send_message_request, send_result, sent_message, text_message, upload_error, voice_media,
    },
    updates::Seen,
};
use crate::{
    adapter::{Event, SendFile, SendText, permanent},
    adapters::common::{self, Container, lock},
    model::{ConvId, Mention, Message, Receipt, now_ms},
};

/// The newest Telegram message id among `receipts` of `conv`. The function ignores ids of other
/// chats.
pub(super) fn newest_read_id(conv: &ConvId, receipts: &[Receipt]) -> Option<i32> {
    receipts
        .iter()
        .filter_map(|r| target(conv, &r.message_id).ok())
        .map(|(_, id)| id)
        .max()
}

/// The Telegram message id behind `telegram:<chat>:<id>`, which must belong to `conv`.
pub(super) fn target(conv: &ConvId, message_id: &str) -> Result<(i64, i32)> {
    let chat = conv
        .remote
        .parse::<i64>()
        .ok()
        .ok_or_else(|| permanent(anyhow!("not a Telegram chat id: {}", conv.remote)))?;
    let id = common::network_id_of(conv, message_id)?
        .parse::<i32>()
        .ok()
        .ok_or_else(|| permanent(anyhow!("not a message of this chat: {message_id}")))?;

    Ok((chat, id))
}

/// Leave errors that mean we are out already: not a member any more (left elsewhere, kicked)
/// or, for channels, banned from it.
const ALREADY_LEFT: &[&str] = &["USER_NOT_PARTICIPANT", "CHANNEL_PRIVATE"];

/// A leave that failed because we are no longer a member is done, not an error.
pub(super) fn leave_result(res: Result<(), InvocationError>) -> Result<()> {
    match res {
        Err(e) if !ALREADY_LEFT.iter().any(|name| e.is(name)) => Err(rpc_error("leave", &e)),
        _ => Ok(()),
    }
}

/// Block a user or bot, or leave a group or channel. This code does not use grammers'
/// `delete_dialog` for that. On a legacy group that we already left, it fails, and then
/// nothing can hide the chat.
async fn cut_off(client: &Client, peer: PeerRef) -> Result<()> {
    match peer.id.kind() {
        PeerKind::User => {
            let block = tl::functions::contacts::Block {
                my_stories_from: false,
                id: peer.into(),
            };
            client
                .invoke(&block)
                .await
                .map(drop)
                .map_err(|e| rpc_error("block", &e))
        }
        PeerKind::Chat => {
            let leave = tl::functions::messages::DeleteChatUser {
                chat_id: peer.into(),
                user_id: tl::enums::InputUser::UserSelf,
                revoke_history: false,
            };
            leave_result(client.invoke(&leave).await.map(drop))
        }
        PeerKind::Channel => {
            let leave = tl::functions::channels::LeaveChannel {
                channel: peer.into(),
            };
            leave_result(client.invoke(&leave).await.map(drop))
        }
    }
}

/// Removes the dialog of a user or a legacy group from our chat list, on every device.
fn delete_history(peer: PeerRef) -> tl::functions::messages::DeleteHistory {
    tl::functions::messages::DeleteHistory {
        just_clear: false,
        revoke: false,
        peer: peer.into(),
        max_id: 0,
        min_date: None,
        max_date: None,
    }
}

/// One chat's notification settings, not the defaults of a chat kind.
fn notify_peer(peer: PeerRef) -> tl::enums::InputNotifyPeer {
    tl::types::InputNotifyPeer { peer: peer.into() }.into()
}

impl State {
    /// The entities that link the mentions of `body` whose member has a known access hash. The
    /// others stay plain text, and so does a mention inside the linked one before it.
    pub(super) async fn mention_entities(
        &self,
        body: &str,
        mentions: &[Mention],
    ) -> Vec<tl::enums::MessageEntity> {
        let mut entities = Vec::new();
        let mut done = 0;
        for mention in mentions {
            let Some((_, end)) = common::mention_span(body, done, mention) else {
                continue;
            };
            let Some(user) = self.known_user(&mention.member.id).await else {
                continue;
            };
            let Some(entity) = mention_entity(body, mention, user) else {
                continue;
            };
            entities.push(entity);
            done = end;
        }
        entities
    }

    /// Send text under the `random_id` of its key, so a repeated send does not land twice. The
    /// text keeps the "@" of each mention, as the user typed it.
    pub(super) async fn send_text(&self, client: &Client, text: SendText) -> Result<()> {
        let SendText {
            conv,
            body,
            reply_to,
            key,
            mentions,
        } = text;
        let peer = self.known_peer(client, &conv.remote).await?;
        let random_id = random_id_of(&conv, key, &body);
        let input = text_message(body.clone(), reply_to.as_deref());
        let entities = self.mention_entities(&body, &mentions).await;
        let request = send_message_request(
            peer,
            body,
            entities,
            reply_id(reply_to.as_deref()),
            random_id,
        );
        let Some(updates) = send_result(client.invoke(&request).await)? else {
            tracing::info!(
                "telegram: send to {} landed before, not sent again",
                conv.remote
            );
            return Ok(());
        };
        self.emit_sent(client, peer, sent_message(updates, random_id), input)
            .await;
        Ok(())
    }

    /// Upload and send a file under the `random_id` of its key, as [`Self::send_text`].
    pub(super) async fn send_file(&self, client: &Client, file: SendFile) -> Result<()> {
        let peer = self.known_peer(client, &file.conv.remote).await?;
        let voice =
            common::voice_send(&file.path, file.voice, Container::OggOpus, "telegram").await;
        let uploaded = client
            .upload_file(&file.path)
            .await
            .map_err(|e| upload_error(&file.path, &e))?;
        let size = tokio::fs::metadata(&file.path).await.map_or(0, |m| m.len());
        let random_id = random_id_of(&file.conv, file.key, &file_payload(&file));
        let reply_to = reply_id(file.reply_to.as_deref());
        let caption = file.caption.unwrap_or_default();
        let input = InputMessage::new().text(caption.clone()).reply_to(reply_to);
        let media = match &voice {
            Some(info) => voice_media(uploaded, info),
            None => file_media(uploaded, &file.path, size),
        };
        let request = send_media_request(peer, media, caption, reply_to, random_id);
        let Some(updates) = send_result(client.invoke(&request).await)? else {
            tracing::info!(
                "telegram: file to {} landed before, not sent again",
                file.conv.remote
            );
            return Ok(());
        };
        self.emit_sent(client, peer, sent_message(updates, random_id), input)
            .await;
        Ok(())
    }

    /// The echo of a send: the message of the answer, else the one that we fetch by its id. A send
    /// whose answer names no message comes back with the next catch-up.
    pub(super) async fn emit_sent(
        &self,
        client: &Client,
        peer: PeerRef,
        sent: Sent,
        input: InputMessage,
    ) {
        let m = match sent {
            Sent::Short(short) => {
                GrammersMessage::from_raw_short_updates(client, *short, input, peer)
            }
            Sent::Full(raw) => message_of(client, *raw, peer),
            Sent::Missing(Some(id)) => {
                let fetched = client.get_messages_by_id(peer, &[id]).await;
                let Some(m) = fetched.ok().and_then(|mut got| got.pop().flatten()) else {
                    tracing::warn!("telegram: the sent message {id} cannot be fetched");
                    return;
                };
                m
            }
            Sent::Missing(None) => {
                tracing::warn!("telegram: the answer to a send names no message");
                return;
            }
        };
        self.emit_message(client, &m, false, false).await;
    }

    /// Tell Telegram that the user read the chat up to the newest of `receipts`, never further.
    /// Our other devices and the senders see exactly what the user read here. Telegram has no
    /// separate own-device sync, so this goes out under every `read_receipts` policy. Without
    /// receipts, or in a chat that we cannot resolve, there is nothing to mark.
    pub(super) async fn mark_read(
        &self,
        client: &Client,
        conv: &ConvId,
        receipts: &[Receipt],
    ) -> Result<()> {
        let Some(max_id) = newest_read_id(conv, receipts) else {
            return Ok(());
        };
        // A failed look-up of the chat is transient: the receipt stays owed and goes out again
        // later. A chat that stays unknown after a successful look-up gives the receipt up.
        let peer = self.known_peer(client, &conv.remote).await?;
        let res = if peer.id.kind() == PeerKind::Channel {
            let read = tl::functions::channels::ReadHistory {
                channel: peer.into(),
                max_id,
            };
            client.invoke(&read).await.map(drop)
        } else {
            let read = tl::functions::messages::ReadHistory {
                peer: peer.into(),
                max_id,
            };
            client.invoke(&read).await.map(drop)
        };
        res.map_err(|e| rpc_error("mark read", &e))?;
        clear_unread_mark(client, peer).await;
        Ok(())
    }

    /// Set or (with `remove`) clear our reaction. Telegram keeps one reaction per user here.
    pub(super) async fn react(
        &self,
        client: &Client,
        conv: &ConvId,
        message_id: String,
        emoji: String,
        remove: bool,
    ) -> Result<()> {
        let (_, id, peer) = self.resolve(client, conv, &message_id).await?;
        let reactions = if remove {
            InputReactions::remove()
        } else {
            InputReactions::emoticon(telegram_emoticon(&emoji))
        };
        client
            .send_reactions(peer, id, reactions)
            .await
            .map_err(|e| rpc_error("reaction", &e))?;
        self.emit_reaction(conv, message_id, emoji, remove).await;
        Ok(())
    }

    /// Our reaction after Telegram accepted it.
    pub(super) async fn emit_reaction(
        &self,
        conv: &ConvId,
        message_id: String,
        emoji: String,
        remove: bool,
    ) {
        let event = Event::own_reaction(conv.clone(), message_id, emoji, remove, now_ms());
        self.ctx.emit(event).await;
    }

    /// Replace the text of our message. We fetch the echo back, so media and reply survive.
    pub(super) async fn edit(
        &self,
        client: &Client,
        conv: &ConvId,
        message_id: String,
        body: String,
        mentions: Vec<Mention>,
    ) -> Result<()> {
        let (chat, id, peer) = self.resolve(client, conv, &message_id).await?;
        let request = self.edit_request(peer, id, body.clone(), &mentions).await;
        client
            .invoke(&request)
            .await
            .map_err(|e| rpc_error("edit", &e))?;
        let fetched = client.get_messages_by_id(peer, &[id]).await;
        self.emit_edited(client, chat, id, fetched, body).await;
        Ok(())
    }

    /// `messages.editMessage` with the mention entities of a send, so an edit keeps its links.
    /// It sets the fields that grammers `edit_message` sets for a plain text.
    pub(super) async fn edit_request(
        &self,
        peer: PeerRef,
        id: i32,
        body: String,
        mentions: &[Mention],
    ) -> tl::functions::messages::EditMessage {
        let entities = self.mention_entities(&body, mentions).await;
        tl::functions::messages::EditMessage {
            no_webpage: true,
            invert_media: false,
            peer: peer.into(),
            id,
            message: Some(body).filter(|text| !text.is_empty()),
            media: None,
            reply_markup: None,
            entities: (!entities.is_empty()).then_some(entities),
            schedule_date: None,
            schedule_repeat_period: None,
            quick_reply_shortcut_id: None,
            rich_message: None,
        }
    }

    /// The edited message. If Telegram hands a copy back, the result is that copy. Else we
    /// rebuild the message from memory.
    pub(super) async fn emit_edited(
        &self,
        client: &Client,
        chat: i64,
        id: i32,
        fetched: Result<Vec<Option<GrammersMessage>>, InvocationError>,
        body: String,
    ) {
        match fetched {
            Ok(mut got) if got.first().is_some_and(Option::is_some) => {
                if let Some(m) = got.swap_remove(0) {
                    self.emit_message(client, &m, false, true).await;
                }
            }
            got => {
                if let Err(e) = got {
                    tracing::debug!("telegram: fetch edited message: {e}");
                }
                let seen = self.seen_of(chat, id);
                if let Some(msg) = edited_message(&self.ctx.account, chat, id, seen, body) {
                    self.ctx.emit(Event::Message(msg)).await;
                }
            }
        }
    }

    /// Delete our message for everyone. Leave a tombstone in the timeline.
    pub(super) async fn delete(
        &self,
        client: &Client,
        conv: &ConvId,
        message_id: String,
    ) -> Result<()> {
        let (chat, id, peer) = self.resolve(client, conv, &message_id).await?;
        client
            .delete_messages(peer, &[id])
            .await
            .map_err(|e| rpc_error("delete", &e))?;
        self.emit_deleted(conv, message_id, chat, id).await;
        Ok(())
    }

    /// The tombstone of a message that we deleted. When we remember the message, the tombstone
    /// gets its date.
    pub(super) async fn emit_deleted(&self, conv: &ConvId, message_id: String, chat: i64, id: i32) {
        let ts = self.seen_of(chat, id).map_or_else(now_ms, |s| s.date_ms);
        self.ctx
            .emit(Event::own_tombstone(conv.clone(), message_id, ts))
            .await;
    }

    /// Report the chat as spam. Block a user or bot, or leave a group or channel. Then delete the
    /// dialog. A refused report does not stop the block. After the block or the leave, a failed
    /// delete only leaves the dialog on other devices, so a retry never stalls on it.
    pub(super) async fn block(&self, client: &Client, conv: &ConvId) -> Result<()> {
        let peer = self.known_peer(client, &conv.remote).await?;
        let report = tl::functions::messages::ReportSpam { peer: peer.into() };
        if let Err(e) = client.invoke(&report).await {
            tracing::warn!("telegram: report spam {}: {e}", conv.remote);
        }
        cut_off(client, peer).await?;
        // A leave of a channel removes its dialog. Users and legacy groups keep one until a delete.
        if peer.id.kind() != PeerKind::Channel
            && let Err(e) = client.invoke(&delete_history(peer)).await
        {
            tracing::warn!("telegram: delete chat {}: {e}", conv.remote);
        }
        Ok(())
    }

    /// Delete the chat for us on every device. The other members keep their copy. For a user or a
    /// legacy group, delete the history in rounds until Telegram reports nothing left. For a
    /// supergroup, delete up to the newest message that we hold, and do not leave it. For a
    /// supergroup that we hold nothing of, the result is `false`: there is no message to delete up
    /// to.
    pub(super) async fn delete_chat(
        &self,
        client: &Client,
        conv: &ConvId,
        newest: Option<&Message>,
    ) -> Result<bool> {
        let peer = self.known_peer(client, &conv.remote).await?;
        if peer.id.kind() == PeerKind::Channel {
            let Some(m) = newest else {
                return Ok(false);
            };
            let clear = tl::functions::channels::DeleteHistory {
                for_everyone: false,
                channel: peer.into(),
                max_id: target(conv, &m.id)?.1,
            };
            return client
                .invoke(&clear)
                .await
                .map(|_| true)
                .map_err(|e| rpc_error("delete chat", &e));
        }
        loop {
            let tl::enums::messages::AffectedHistory::History(done) = client
                .invoke(&delete_history(peer))
                .await
                .map_err(|e| rpc_error("delete chat", &e))?;
            if done.offset <= 0 {
                return Ok(true);
            }
        }
    }

    /// Lift a block on a user (`contacts.unblock`). A group or channel that we left has no block
    /// to lift. It comes back with an invitation only.
    pub(super) async fn unblock(&self, client: &Client, conv: &ConvId) -> Result<bool> {
        let peer = self.known_peer(client, &conv.remote).await?;
        if peer.id.kind() != PeerKind::User {
            return Ok(false);
        }
        let unblock = tl::functions::contacts::Unblock {
            my_stories_from: false,
            id: peer.into(),
        };
        client
            .invoke(&unblock)
            .await
            .map(|_| true)
            .map_err(|e| rpc_error("unblock", &e))
    }

    /// Mute forever or unmute (`account.updateNotifySettings`). We read the other notification
    /// settings of the chat (previews, sound) first, and we send them back unchanged.
    pub(super) async fn set_muted(
        &self,
        client: &Client,
        conv: &ConvId,
        muted: bool,
    ) -> Result<()> {
        let peer = self.known_peer(client, &conv.remote).await?;
        let get = tl::functions::account::GetNotifySettings {
            peer: notify_peer(peer),
        };
        let current = client
            .invoke(&get)
            .await
            .map_err(|e| rpc_error("read notification settings", &e))?;
        let update = tl::functions::account::UpdateNotifySettings {
            peer: notify_peer(peer),
            settings: notify_settings(&current, muted),
        };
        client
            .invoke(&update)
            .await
            .map(drop)
            .map_err(|e| rpc_error(if muted { "mute" } else { "unmute" }, &e))
    }

    /// Chat, message id and peer of a message command. Only a failed look-up of the chat is a
    /// transient error.
    async fn resolve(
        &self,
        client: &Client,
        conv: &ConvId,
        message_id: &str,
    ) -> Result<(i64, i32, PeerRef)> {
        let (chat, id) = target(conv, message_id)?;
        let peer = self.known_peer(client, &conv.remote).await?;
        Ok((chat, id, peer))
    }

    pub(super) fn seen_of(&self, chat: i64, id: i32) -> Option<Seen> {
        lock(&self.seen)
            .get(&chat)
            .and_then(|m| m.get(&id))
            .copied()
    }
}

/// `emoji` as Telegram spells its reactions: without the variation selector U+FE0F (`❤`, not
/// `❤️`). The quick picks and other networks send it with the selector.
pub(super) fn telegram_emoticon(emoji: &str) -> String {
    emoji.chars().filter(|&c| c != '\u{FE0F}').collect()
}

/// Clear the "marked as unread" flag of a chat that we read, as the official apps do. A read
/// does not clear it, and the phone then shows a dot. A failure only leaves the dot.
async fn clear_unread_mark(client: &Client, peer: PeerRef) {
    let mark = tl::functions::messages::MarkDialogUnread {
        unread: false,
        parent_peer: None,
        peer: tl::types::InputDialogPeer { peer: peer.into() }.into(),
    };
    if let Err(e) = client.invoke(&mark).await {
        tracing::debug!("telegram: clear the unread mark of {:?}: {e}", peer.id);
    }
}
