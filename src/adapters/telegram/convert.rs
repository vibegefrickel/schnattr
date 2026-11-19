//! grammers messages -> schnattr messages. `TelegramMsg` holds what schnattr needs from
//! grammers' message type, so the mapping is testable without a client.

use crate::{
    adapters::common::{attachment_id, message_id, unlisted_reactors},
    model::{Attachment, Author, ConvId, Delivery, ME, Message, MsgKind, Reaction},
};
use grammers_client::tl;
use grammers_session::types::PeerId;

/// The mime type that Telegram photos download as.
pub(super) const PHOTO: &str = "image/jpeg";

/// The mime type of a static sticker.
pub(super) const STATIC_STICKER: &str = "image/webp";

/// The mime type of an animated sticker, a gzip-compressed Lottie file.
const ANIMATED_STICKER: &str = "application/x-tgsticker";

/// The mime type of a video sticker.
const VIDEO_STICKER: &str = "video/webm";

/// The sticker types that become attachments.
const STICKERS: [&str; 3] = [STATIC_STICKER, ANIMATED_STICKER, VIDEO_STICKER];

#[derive(Clone, Debug, Default)]
pub(super) struct TelegramMsg {
    pub(super) chat: i64,
    pub(super) id: i32,
    pub(super) date_ms: i64,
    pub(super) outgoing: bool,
    pub(super) sender_name: String,
    pub(super) sender_id: String,
    pub(super) text: String,
    pub(super) reply_to: Option<i32>,
    pub(super) edited_ms: Option<i64>,
    pub(super) media: Option<TelegramMedia>,
    /// The text of a service message as the timeline shows it. Some("") marks a service message
    /// that we do not show.
    pub(super) action: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) enum TelegramMedia {
    Photo {
        size: Option<u64>,
    },
    Document {
        name: Option<String>,
        mime: Option<String>,
        size: Option<u64>,
        width: Option<u32>,
        height: Option<u32>,
        duration_ms: Option<u32>,
        /// Telegram marks a GIF as an animated document (`DocumentAttributeAnimated`).
        animated: bool,
    },
    /// Static (`STATIC_STICKER`), animated (`ANIMATED_STICKER`, Lottie) and video (`VIDEO_STICKER`)
    /// stickers become attachments. A sticker of another type stays text.
    Sticker {
        emoji: String,
        mime: Option<String>,
        size: Option<u64>,
        width: Option<u32>,
        height: Option<u32>,
    },
    Other(&'static str),
}

/// Map to the message of schnattr. `read_outbox_max` marks our own messages that the other
/// side read.
pub(super) fn to_message(
    account: &str,
    m: &TelegramMsg,
    read_outbox_max: Option<i32>,
) -> Option<Message> {
    let id = message_id(account, &m.chat.to_string(), m.id);
    let mut body = m.text.clone();
    let mut kind = MsgKind::Text;
    let mut attachments = Vec::new();
    match &m.action {
        Some(text) if text.is_empty() => return None,
        Some(text) => {
            kind = MsgKind::System;
            body.clone_from(text);
        }
        None => {}
    }
    // The message id is the download handle: the adapter fetches Telegram media again through its
    // message.
    let attachment = |mime: &str, size: Option<u64>| {
        let mut att = Attachment::new(attachment_id(&id, 0), mime);
        att.size = size;
        att.remote_ref = Some(m.id.to_string());
        att
    };
    match &m.media {
        Some(TelegramMedia::Photo { size }) => attachments.push(attachment(PHOTO, *size)),
        Some(TelegramMedia::Document {
            name,
            mime,
            size,
            width,
            height,
            duration_ms,
            animated,
        }) => {
            let mut att = attachment(mime.as_deref().unwrap_or("application/octet-stream"), *size);
            att.filename.clone_from(name);
            att.width = *width;
            att.height = *height;
            att.duration_ms = *duration_ms;
            att.animated = *animated;
            attachments.push(att);
        }
        Some(TelegramMedia::Sticker {
            emoji,
            mime,
            size,
            width,
            height,
        }) => {
            kind = MsgKind::Sticker;
            let sticker = mime.as_deref().filter(|m| STICKERS.contains(m));
            let picture = sticker.is_some();
            if let Some(mime) = sticker {
                let mut att = attachment(mime, *size);
                att.width = *width;
                att.height = *height;
                att.animated = mime != STATIC_STICKER;
                attachments.push(att);
            }
            if body.is_empty() {
                body = sticker_body(emoji, picture);
            }
        }
        Some(TelegramMedia::Other(label)) if body.is_empty() => body = format!("[{label}]"),
        Some(TelegramMedia::Other(_)) | None => {}
    }
    if kind == MsgKind::Text && body.is_empty() {
        if attachments.is_empty() {
            return None;
        }
        kind = MsgKind::Media;
    }
    let delivery = match (m.outgoing, read_outbox_max) {
        (false, _) => Delivery::Delivered,
        (true, Some(max)) if m.id <= max => Delivery::Read,
        (true, _) => Delivery::Sent,
    };
    let author = Author::of(m.outgoing, m.sender_name.as_str(), m.sender_id.as_str());
    let conv = ConvId::new(account, m.chat.to_string());
    Some(Message {
        reply_to: m
            .reply_to
            .map(|r| message_id(account, &m.chat.to_string(), r)),
        attachments,
        edited_at: m.edited_ms,
        delivery,
        ..Message::new(id, conv, m.date_ms, author, kind, body)
    })
}

/// A sticker's text: its emoji, plus a "(sticker)" note where no picture stands next to it.
fn sticker_body(emoji: &str, picture: bool) -> String {
    if picture {
        emoji.to_owned()
    } else {
        format!("{emoji} (sticker)")
    }
}

/// Service messages worth a line in the timeline. The empty string hides the rest.
pub(super) fn describe_action(action: &tl::enums::MessageAction) -> String {
    use tl::enums::MessageAction as A;
    match action {
        A::ChatCreate(a) => format!("created the group {}", a.title),
        A::ChatEditTitle(a) => format!("renamed the group to {}", a.title),
        A::ChatAddUser(_) => "added members".into(),
        A::ChatDeleteUser(_) => "removed a member".into(),
        A::ChatJoinedByLink(_) => "joined via invite link".into(),
        A::PinMessage => "pinned a message".into(),
        _ => String::new(),
    }
}

/// The full reactions of a message as Telegram reports them. First the named reactors: ours as
/// `Author::Me`, also those that only `chosen_order` marks. Then, per emoji, one `+N more`
/// stand-in for the reactors that Telegram only counts or that we cannot name, as on Slack.
/// `ts` stamps the reactions without a date.
pub(super) fn reactions_of(
    raw: &tl::types::MessageReactions,
    me: i64,
    ts: i64,
    name_of: impl Fn(i64) -> Option<String>,
) -> Vec<Reaction> {
    let named: Vec<Reaction> = raw
        .recent_reactions
        .iter()
        .flatten()
        .filter_map(|r| named_reaction(r, me, &name_of))
        .collect();
    let mut reactions = Vec::new();
    for tl::enums::ReactionCount::Count(count) in &raw.results {
        let Some(emoji) = emoji_of(&count.reaction) else {
            continue;
        };
        let mut listed: Vec<Reaction> =
            named.iter().filter(|r| r.emoji == emoji).cloned().collect();
        if count.chosen_order.is_some() && !listed.iter().any(|r| r.sender_id == ME) {
            listed.push(Reaction::new(emoji.clone(), Author::Me, ts));
        }
        let unlisted = usize::try_from(count.count)
            .unwrap_or(0)
            .saturating_sub(listed.len());
        reactions.extend(listed);
        reactions.extend(unlisted_reactors(&emoji, &emoji, unlisted, ts));
    }
    reactions
}

/// One reactor that Telegram names. `None` for one that we have no name for (we count it
/// instead).
fn named_reaction(
    r: &tl::enums::MessagePeerReaction,
    me: i64,
    name_of: impl Fn(i64) -> Option<String>,
) -> Option<Reaction> {
    let tl::enums::MessagePeerReaction::Reaction(r) = r;
    let emoji = emoji_of(&r.reaction)?;
    let id = PeerId::from(r.peer_id.clone()).bot_api_dialog_id()?;
    let author = if r.my || id == me {
        Author::Me
    } else {
        Author::of(false, name_of(id)?, id.to_string())
    };
    Some(Reaction::new(emoji, author, i64::from(r.date) * 1000))
}

/// What a reaction shows as. Custom emoji need their sticker set.
fn emoji_of(r: &tl::enums::Reaction) -> Option<String> {
    use tl::enums::Reaction as R;
    match r {
        R::Emoji(e) => Some(e.emoticon.clone()),
        R::CustomEmoji(_) => Some("(custom)".into()),
        R::Paid => Some("⭐".into()),
        R::Empty => None,
    }
}
