//! The requests of outgoing text and file messages, and their errors. The echo of a send comes
//! from the message that Telegram returns, so it goes through the same conversion as every other
//! message.
use std::{
    hash::{BuildHasher as _, RandomState},
    path::Path,
};

use anyhow::{Result, anyhow};
use grammers_client::{
    Client, InvocationError,
    media::Uploaded,
    message::{InputMessage, Message as GrammersMessage},
    tl,
};
use grammers_session::types::PeerRef;

use super::{convert::TelegramMsg, convert::to_message, updates::Seen};
use crate::{
    adapter::{SendFile, permanent},
    adapters::common::{self, VoiceInfo},
    model::{ConvId, Mention, Message, now_ms},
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
        "ENTITY_MENTION_USER_INVALID",
        "Telegram refused a mention in this text",
    ),
    (
        "ENTITY_BOUNDS_INVALID",
        "Telegram refused a mention in this text",
    ),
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
    (
        "YOU_BLOCKED_USER",
        "we blocked this user on Telegram: unblock the user first",
    ),
    (
        "MESSAGE_TOO_LONG",
        "the text is longer than Telegram allows (4096 characters)",
    ),
    (
        "MEDIA_CAPTION_TOO_LONG",
        "the caption is longer than Telegram allows (1024 characters)",
    ),
    (
        "PHOTO_INVALID_DIMENSIONS",
        "Telegram rejects the size of this photo",
    ),
    (
        "PHOTO_SAVE_FILE_INVALID",
        "Telegram cannot store this photo",
    ),
    (
        "IMAGE_PROCESS_FAILED",
        "Telegram cannot process this picture",
    ),
    (
        "FILE_PARTS_INVALID",
        "the file is larger than Telegram allows",
    ),
];

/// Permanent errors get their readable text. Every other error stays transient, and the outbox
/// tries it again.
pub(super) fn rpc_error(what: &str, err: &InvocationError) -> anyhow::Error {
    if let Some((_, text)) = PERMANENT_RPC.iter().find(|(name, _)| err.is(name)) {
        return permanent(anyhow!("{text}"));
    }
    match err {
        // 403 is a right that this chat does not give us, such as CHAT_SEND_MEDIA_FORBIDDEN.
        InvocationError::Rpc(rpc) if rpc.code == 403 => permanent(anyhow!(
            "Telegram does not allow this in this chat ({})",
            rpc.name
        )),
        _ => anyhow!("telegram {what}: {err}"),
    }
}

/// A failed upload as [`rpc_error`] when Telegram refused a part, else a transient error.
pub(super) fn upload_error(path: &Path, err: &std::io::Error) -> anyhow::Error {
    match err
        .get_ref()
        .and_then(|e| e.downcast_ref::<InvocationError>())
    {
        Some(rpc) => rpc_error("upload", rpc),
        None => anyhow!("upload {}: {err}", path.display()),
    }
}

/// The largest photo that Telegram takes. A larger JPEG or PNG goes out as a document.
pub(super) const PHOTO_LIMIT: u64 = 10 * 1024 * 1024;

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
pub(super) fn reply_id(reply_to: Option<&str>) -> Option<i32> {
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
        quote_rich: None,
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
        crate::hash::fnv1a(format!("{conv}\0{key}\0{payload}").as_bytes())
    };
    hash.cast_signed()
}

/// The payload of a file send for [`random_id_of`]: its path and caption, the same on each retry.
pub(super) fn file_payload(file: &SendFile) -> String {
    let caption = file.caption.as_deref().unwrap_or_default();
    format!("{}\0{caption}", file.path.display())
}

/// An uploaded file of `size` bytes as Telegram media: JPEG and PNG up to [`PHOTO_LIMIT`] as
/// photos, everything else as a document under its file name.
pub(super) fn file_media(uploaded: Uploaded, path: &Path, size: u64) -> tl::enums::InputMedia {
    let mime_type = common::mime_of_path(path);
    if size <= PHOTO_LIMIT && matches!(mime_type.as_str(), "image/jpeg" | "image/png") {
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
        .map_or_default(|n| n.to_string_lossy().into_owned());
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

/// The `MentionName` entity over the `@name` of `mention`, so Telegram links it to `user`.
/// Telegram counts offsets and lengths in UTF-16 units. A span outside `body` gives `None`.
pub(super) fn mention_entity(
    body: &str,
    mention: &Mention,
    user: PeerRef,
) -> Option<tl::enums::MessageEntity> {
    let end = mention.at + 1 + mention.member.name.len();
    let utf16 = |s: &str| i32::try_from(s.encode_utf16().count()).ok();
    Some(
        tl::types::InputMessageEntityMentionName {
            offset: utf16(body.get(..mention.at)?)?,
            length: utf16(body.get(mention.at..end)?)?,
            user_id: user.into(),
        }
        .into(),
    )
}

/// `messages.sendMessage` with `entities`, without link previews, named by `random_id`.
pub(super) fn send_message_request(
    peer: PeerRef,
    message: String,
    entities: Vec<tl::enums::MessageEntity>,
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
        entities: (!entities.is_empty()).then_some(entities),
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
const fn raw_id(raw: &tl::enums::Message) -> i32 {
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
