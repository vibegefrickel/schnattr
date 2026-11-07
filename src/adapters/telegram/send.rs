//! Outgoing text and file messages, reactions, edits, deletes, blocks and mutes. The echo of a
//! send comes from the message that Telegram returns, so it goes through the same conversion as
//! every other message.
use std::{
    hash::{BuildHasher as _, RandomState},
    path::Path,
};

use anyhow::{Context as _, Result, anyhow};
use grammers_client::{
    Client, InvocationError,
    media::Uploaded,
    message::{InputMessage, InputReactions, Message as GrammersMessage},
    tl,
};
use grammers_session::types::{PeerKind, PeerRef};

use super::{State, convert::TelegramMsg, convert::to_message, updates::Seen};
use crate::{
    adapter::{Event, SendFile, permanent},
    adapters::common::{self, Container, VoiceInfo, lock},
    model::{ConvId, Message, Receipt, now_ms},
};

/// RPC errors that no retry will fix, with the text the TUI shows for them.
const PERMANENT_RPC: &[(&str, &str)] = &[
    (
        "MESSAGE_ID_INVALID",
        "the message no longer exists on Telegram",
    ),
    (
        "MESSAGE_AUTHOR_REQUIRED",
        "only the author can change this message",
    ),
    (
        "MESSAGE_EDIT_TIME_EXPIRED",
        "Telegram no longer allows editing this message",
    ),
    ("MESSAGE_NOT_MODIFIED", "the message text did not change"),
    (
        "MESSAGE_DELETE_FORBIDDEN",
        "Telegram does not allow deleting this message",
    ),
    ("MESSAGE_EMPTY", "Telegram rejects an empty message"),
    (
        "REACTION_INVALID",
        "this reaction is not allowed in this chat",
    ),
    (
        "REACTIONS_TOO_MANY",
        "Telegram allows no more reactions on this message",
    ),
    (
        "CHAT_WRITE_FORBIDDEN",
        "no permission to write in this chat",
    ),
    ("PEER_ID_INVALID", "unknown Telegram chat"),
    ("CHAT_ID_INVALID", "unknown Telegram chat"),
    ("CHANNEL_INVALID", "unknown Telegram channel"),
    (
        "CHANNEL_PRIVATE",
        "this channel is private or we are no longer in it",
    ),
    ("USER_BANNED_IN_CHANNEL", "we are banned in this channel"),
];

/// Permanent errors get their readable text. Every other error stays transient, and the outbox
/// tries it again.
pub(super) fn rpc_error(what: &str, err: &InvocationError) -> anyhow::Error {
    PERMANENT_RPC
        .iter()
        .find(|(name, _)| err.is(name))
        .map_or_else(
            || anyhow!("telegram {what}: {err}"),
            |(_, text)| permanent(anyhow!("{text}")),
        )
}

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

/// `current` with the mute set forever (Telegram's `i32::MAX`) or lifted (0).
pub(super) fn notify_settings(
    current: &tl::enums::PeerNotifySettings,
    muted: bool,
) -> tl::enums::InputPeerNotifySettings {
    let tl::enums::PeerNotifySettings::Settings(s) = current;
    tl::types::InputPeerNotifySettings {
        show_previews: s.show_previews,
        silent: s.silent,
        mute_until: Some(if muted { i32::MAX } else { 0 }),
        sound: s.other_sound.clone(),
        stories_muted: s.stories_muted,
        stories_hide_sender: s.stories_hide_sender,
        stories_sound: s.stories_other_sound.clone(),
    }
    .into()
}

/// When Telegram hands nothing back, rebuild the edited message from what we remember.
pub(super) fn edited_message(
    account: &str,
    chat: i64,
    id: i32,
    seen: Option<Seen>,
    body: String,
) -> Option<Message> {
    let now = now_ms();
    to_message(
        account,
        &TelegramMsg {
            chat,
            id,
            date_ms: seen.map_or(now, |s| s.date_ms),
            outgoing: true,
            text: body,
            edited_ms: Some(now),
            ..TelegramMsg::default()
        },
        None,
    )
}

/// If `reply_to` names a message, the Telegram message id of that message.
fn reply_id(reply_to: Option<&str>) -> Option<i32> {
    reply_to
        .and_then(common::network_id)
        .and_then(|s| s.parse::<i32>().ok())
}

/// A reply to a message of the same chat, as grammers builds it for `InputMessage::reply_to`.
fn input_reply_to(reply_to_msg_id: i32) -> tl::enums::InputReplyTo {
    tl::types::InputReplyToMessage {
        reply_to_msg_id,
        top_msg_id: None,
        reply_to_peer_id: None,
        quote_text: None,
        quote_entities: None,
        quote_offset: None,
        monoforum_peer_id: None,
        todo_item_id: None,
        poll_option: None,
    }
    .into()
}

/// A text message. When `reply_to` names a message, the text goes as a reply. This function
/// turns the short answer of a private chat into our message.
pub(super) fn text_message(body: String, reply_to: Option<&str>) -> InputMessage {
    InputMessage::new().text(body).reply_to(reply_id(reply_to))
}

/// The `random_id` of a queued send: the same on each retry of `key` with `payload` in `conv`.
/// So Telegram discards a send that the outbox repeats after a timeout. The payload separates
/// sends with the same key (the files of one picker batch). Key 0 (a send outside the outbox)
/// gets a fresh id, as grammers picks one.
pub(super) fn random_id_of(conv: &ConvId, key: i64, payload: &str) -> i64 {
    let hash = if key == 0 {
        RandomState::new().hash_one(now_ms())
    } else {
        common::fnv1a(format!("{conv}\0{key}\0{payload}").as_bytes())
    };
    hash.cast_signed()
}

/// The payload of a file send for [`random_id_of`]: its path and caption, the same on each retry.
pub(super) fn file_payload(file: &SendFile) -> String {
    let caption = file.caption.as_deref().unwrap_or_default();
    format!("{}\0{caption}", file.path.display())
}

/// An uploaded file as Telegram media: JPEG and PNG as photos, everything else as a document
/// under its file name.
pub(super) fn file_media(uploaded: Uploaded, path: &Path) -> tl::enums::InputMedia {
    let mime_type = common::mime_of_path(path);
    if matches!(mime_type.as_str(), "image/jpeg" | "image/png") {
        return tl::types::InputMediaUploadedPhoto {
            spoiler: false,
            file: uploaded.raw,
            stickers: None,
            ttl_seconds: None,
            live_photo: false,
            video: None,
        }
        .into();
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    tl::types::InputMediaUploadedDocument {
        nosound_video: false,
        force_file: false,
        spoiler: false,
        file: uploaded.raw,
        thumb: None,
        mime_type,
        attributes: vec![tl::types::DocumentAttributeFilename { file_name }.into()],
        stickers: None,
        ttl_seconds: None,
        video_cover: None,
        video_timestamp: None,
    }
    .into()
}

/// The mime type of a voice document, as the Telegram apps send their Ogg Opus recordings.
pub(super) const VOICE_MIME: &str = "audio/ogg";

/// An uploaded recording as a voice document. The audio attribute with the voice flag, the
/// duration and the packed waveform make the apps show a player. A voice document has no file
/// name attribute, as in the apps.
pub(super) fn voice_media(uploaded: Uploaded, info: &VoiceInfo) -> tl::enums::InputMedia {
    let audio = tl::types::DocumentAttributeAudio {
        voice: true,
        duration: i32::try_from(info.seconds()).unwrap_or(i32::MAX),
        title: None,
        performer: None,
        waveform: (!info.samples.is_empty()).then(|| common::waveform_telegram(&info.samples)),
    };
    tl::types::InputMediaUploadedDocument {
        nosound_video: false,
        force_file: false,
        spoiler: false,
        file: uploaded.raw,
        thumb: None,
        mime_type: VOICE_MIME.to_owned(),
        attributes: vec![audio.into()],
        stickers: None,
        ttl_seconds: None,
        video_cover: None,
        video_timestamp: None,
    }
    .into()
}

/// `messages.sendMessage` without link previews, named by `random_id`.
fn send_message_request(
    peer: PeerRef,
    message: String,
    reply_to: Option<i32>,
    random_id: i64,
) -> tl::functions::messages::SendMessage {
    tl::functions::messages::SendMessage {
        no_webpage: true,
        silent: false,
        background: false,
        clear_draft: false,
        peer: peer.into(),
        reply_to: reply_to.map(input_reply_to),
        message,
        random_id,
        reply_markup: None,
        entities: None,
        schedule_date: None,
        schedule_repeat_period: None,
        send_as: None,
        noforwards: false,
        update_stickersets_order: false,
        invert_media: false,
        quick_reply_shortcut: None,
        effect: None,
        allow_paid_floodskip: false,
        allow_paid_stars: None,
        suggested_post: None,
        rich_message: None,
    }
}

/// `messages.sendMedia` with `caption`, named by `random_id`. When `reply_to` names a message,
/// the media goes as a reply.
pub(super) fn send_media_request(
    peer: PeerRef,
    media: tl::enums::InputMedia,
    caption: String,
    reply_to: Option<i32>,
    random_id: i64,
) -> tl::functions::messages::SendMedia {
    tl::functions::messages::SendMedia {
        silent: false,
        background: false,
        clear_draft: false,
        peer: peer.into(),
        reply_to: reply_to.map(input_reply_to),
        media,
        message: caption,
        random_id,
        reply_markup: None,
        entities: None,
        schedule_date: None,
        schedule_repeat_period: None,
        send_as: None,
        noforwards: false,
        update_stickersets_order: false,
        invert_media: false,
        quick_reply_shortcut: None,
        effect: None,
        allow_paid_floodskip: false,
        allow_paid_stars: None,
        suggested_post: None,
    }
}

/// Our message in Telegram's answer to a send.
#[derive(Debug)]
pub(super) enum Sent {
    /// The short answer of a private chat: we rebuild the message from what we sent.
    Short(Box<tl::types::UpdateShortSentMessage>),
    /// The full message from the updates of the answer.
    Full(Box<tl::enums::Message>),
    /// No message in the answer. When the answer names an id, the variant holds it.
    Missing(Option<i32>),
}

/// Find the message that `random_id` names in the answer, as grammers does: through its
/// `UpdateMessageId`, else the only new message of the answer.
pub(super) fn sent_message(updates: tl::enums::Updates, random_id: i64) -> Sent {
    let updates = match updates {
        tl::enums::Updates::UpdateShortSentMessage(short) => return Sent::Short(Box::new(short)),
        tl::enums::Updates::Updates(u) => u.updates,
        tl::enums::Updates::Combined(u) => u.updates,
        _ => return Sent::Missing(None),
    };
    let id = updates.iter().find_map(|u| match u {
        tl::enums::Update::MessageId(u) if u.random_id == random_id => Some(u.id),
        _ => None,
    });
    let mut messages: Vec<_> = updates
        .into_iter()
        .filter_map(|u| match u {
            tl::enums::Update::NewMessage(u) => Some(u.message),
            tl::enums::Update::NewChannelMessage(u) => Some(u.message),
            _ => None,
        })
        .collect();
    let found = match id {
        Some(id) => messages.iter().position(|m| raw_id(m) == id),
        None if messages.len() == 1 => Some(0),
        None => None,
    };
    found.map_or(Sent::Missing(id), |i| {
        Sent::Full(Box::new(messages.swap_remove(i)))
    })
}

/// The id of a raw message of any kind.
fn raw_id(raw: &tl::enums::Message) -> i32 {
    match raw {
        tl::enums::Message::Empty(m) => m.id,
        tl::enums::Message::Message(m) => m.id,
        tl::enums::Message::Service(m) => m.id,
    }
}

/// A grammers message around `raw`. grammers builds its messages with the peers of the answer.
/// Outside the answer, code can build only the short form. Our own messages need no peers.
pub(super) fn message_of(
    client: &Client,
    raw: tl::enums::Message,
    peer: PeerRef,
) -> GrammersMessage {
    let shell = tl::types::UpdateShortSentMessage {
        out: true,
        id: raw_id(&raw),
        pts: 0,
        pts_count: 0,
        date: 0,
        media: None,
        entities: None,
        ttl_period: None,
    };
    let mut m = GrammersMessage::from_raw_short_updates(client, shell, InputMessage::new(), peer);
    m.raw = raw;
    m
}

/// The answer to a send. When Telegram already holds a message under its `random_id`, the
/// result is `None`: an earlier attempt landed, and we lost its answer. That message comes back
/// with the next catch-up.
pub(super) fn send_result(
    res: Result<tl::enums::Updates, InvocationError>,
) -> Result<Option<tl::enums::Updates>> {
    match res {
        Ok(updates) => Ok(Some(updates)),
        Err(e) if e.is("RANDOM_ID_DUPLICATE") => Ok(None),
        Err(e) => Err(rpc_error("send", &e)),
    }
}

impl State {
    /// Send text under the `random_id` of `key`, so a repeated send does not land twice.
    pub(super) async fn send_text(
        &self,
        client: &Client,
        conv: &ConvId,
        body: String,
        reply_to: Option<String>,
        key: i64,
    ) -> Result<()> {
        let peer = self
            .known_peer(client, &conv.remote)
            .await
            .map_err(permanent)?;
        let random_id = random_id_of(conv, key, &body);
        let input = text_message(body.clone(), reply_to.as_deref());
        let request = send_message_request(peer, body, reply_id(reply_to.as_deref()), random_id);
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
        let peer = self
            .known_peer(client, &file.conv.remote)
            .await
            .map_err(permanent)?;
        let voice =
            common::voice_send(&file.path, file.voice, Container::OggOpus, "telegram").await;
        let uploaded = client
            .upload_file(&file.path)
            .await
            .with_context(|| format!("upload {}", file.path.display()))?;
        let random_id = random_id_of(&file.conv, file.key, &file_payload(&file));
        let reply_to = reply_id(file.reply_to.as_deref());
        let caption = file.caption.unwrap_or_default();
        let input = InputMessage::new().text(caption.clone()).reply_to(reply_to);
        let media = match &voice {
            Some(info) => voice_media(uploaded, info),
            None => file_media(uploaded, &file.path),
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
        // An unknown chat is an error: the receipt stays owed and goes out again later.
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
    ) -> Result<()> {
        let (chat, id, peer) = self.resolve(client, conv, &message_id).await?;
        client
            .edit_message(peer, id, InputMessage::new().text(body.clone()))
            .await
            .map_err(|e| rpc_error("edit", &e))?;
        let fetched = client.get_messages_by_id(peer, &[id]).await;
        self.emit_edited(client, chat, id, fetched, body).await;
        Ok(())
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
        let peer = self
            .known_peer(client, &conv.remote)
            .await
            .map_err(permanent)?;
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
        let peer = self
            .known_peer(client, &conv.remote)
            .await
            .map_err(permanent)?;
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
        let peer = self
            .known_peer(client, &conv.remote)
            .await
            .map_err(permanent)?;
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
        let peer = self
            .known_peer(client, &conv.remote)
            .await
            .map_err(permanent)?;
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

    /// Chat, message id and peer of a message command. Anything that we cannot resolve is a
    /// permanent error.
    async fn resolve(
        &self,
        client: &Client,
        conv: &ConvId,
        message_id: &str,
    ) -> Result<(i64, i32, PeerRef)> {
        let (chat, id) = target(conv, message_id)?;
        let peer = self
            .known_peer(client, &conv.remote)
            .await
            .map_err(permanent)?;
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
