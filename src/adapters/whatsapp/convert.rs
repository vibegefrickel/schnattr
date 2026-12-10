//! `WhatsApp` message protos -> schnattr messages (text, media, reactions, revokes, edits).

use std::collections::HashMap;

use wa::message::protocol_message::Type as PType;
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::download::MediaType;

use super::{
    IMPORT_ATTACHMENT_LIMIT, Live, State,
    media::{MediaRef, VOICE_MIME, fetch_to_media, media_type_name},
    names::own_ids,
    send::Origin,
};
use crate::{
    adapter::Event,
    adapters::common,
    model::{Attachment, Author, ConvId, Message, MsgKind, Reaction, redact},
};

/// What one received message shares across its parts: where it goes, who sent it, when.
#[derive(Clone, Copy)]
pub(super) struct Incoming<'a> {
    pub(super) chat: &'a str,
    pub(super) id: &'a str,
    pub(super) from_me: bool,
    pub(super) sender_key: &'a str,
    /// In groups, the sender as the message arrived (LID or phone JID). Elsewhere `None`.
    pub(super) participant: Option<&'a str>,
    pub(super) sender_name: &'a str,
    pub(super) ts: i64,
    pub(super) live: bool,
}

impl Incoming<'_> {
    fn author(&self) -> Author {
        Author::of(self.from_me, self.sender_name, self.sender_key)
    }

    fn reaction(&self, emoji: &str) -> Reaction {
        Reaction::new(emoji, self.author(), self.ts)
    }

    fn message(&self, id: String, conv: ConvId, kind: MsgKind, body: String) -> Message {
        Message::new(id, conv, self.ts, self.author(), kind, body)
    }
}

/// What every media proto carries, so one loop turns image, video, audio, document and sticker
/// messages into attachments.
pub(super) struct MediaFields<'a> {
    media_type: MediaType,
    mime: Option<&'a str>,
    file_name: Option<&'a str>,
    length: Option<u64>,
    width: Option<u32>,
    height: Option<u32>,
    /// The length of audio. The apps show it next to a voice note.
    duration_ms: Option<u32>,
    direct_path: Option<&'a str>,
    media_key: Option<&'a [u8]>,
    file_sha256: Option<&'a [u8]>,
    file_enc_sha256: Option<&'a [u8]>,
    /// A video that plays as a GIF, or an animated sticker.
    animated: bool,
}

/// The media protos name their shared fields alike. Only the type tag and the extras that a
/// proto has (dimensions, file name) differ.
macro_rules! media_fields {
    ($proto:ty, $media_type:expr, |$m:ident| { $($extra:ident: $value:expr),* $(,)? }) => {
        impl<'a> From<&'a $proto> for MediaFields<'a> {
            fn from($m: &'a $proto) -> Self {
                Self {
                    $($extra: $value,)*
                    ..Self {
                        media_type: $media_type,
                        mime: $m.mimetype.as_deref(),
                        file_name: None,
                        length: $m.file_length,
                        width: None,
                        height: None,
                        duration_ms: None,
                        direct_path: $m.direct_path.as_deref(),
                        media_key: $m.media_key.as_deref(),
                        file_sha256: $m.file_sha256.as_deref(),
                        file_enc_sha256: $m.file_enc_sha256.as_deref(),
                        animated: false,
                    }
                }
            }
        }
    };
}

media_fields!(wa::message::ImageMessage, MediaType::Image, |m| {
    width: m.width,
    height: m.height,
});
media_fields!(wa::message::VideoMessage, MediaType::Video, |m| {
    width: m.width,
    height: m.height,
    animated: m.gif_playback == Some(true),
});
media_fields!(wa::message::AudioMessage, MediaType::Audio, |m| {
    mime: audio_mime(m),
    duration_ms: audio_duration_ms(m),
});

/// The mime type of audio as the network gives it. A push-to-talk note without one is Ogg Opus,
/// the only format of voice notes on `WhatsApp`. So the note does not read as an unknown file.
fn audio_mime(audio: &wa::message::AudioMessage) -> Option<&str> {
    audio
        .mimetype
        .as_deref()
        .or_else(|| (audio.ptt == Some(true)).then_some(VOICE_MIME))
}

/// The length of audio in milliseconds, from the whole seconds of the proto. 0 is unknown.
fn audio_duration_ms(audio: &wa::message::AudioMessage) -> Option<u32> {
    audio
        .seconds
        .filter(|&seconds| seconds > 0)
        .map(|seconds| seconds.saturating_mul(1000))
}
media_fields!(wa::message::DocumentMessage, MediaType::Document, |m| {
    file_name: m.file_name.as_deref(),
});
media_fields!(wa::message::StickerMessage, MediaType::Sticker, |m| {
    width: m.width,
    height: m.height,
    animated: m.is_animated == Some(true),
});

/// What a received revoke may do to its target. The sender picks the key, so a revoke from
/// someone else must not delete a message that is not theirs.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Revoke {
    Allow,
    /// Someone else's message in a group: only a group admin can revoke it.
    IfAdmin,
    Deny,
}

/// The verdict on a received revoke from what the key says and what this run saw of the target.
pub(super) fn revoke_verdict(
    incoming: &Incoming<'_>,
    key: Option<&wa::MessageKey>,
    origin: Option<&Origin>,
) -> Revoke {
    if incoming.from_me {
        return Revoke::Allow;
    }
    // Without a key, the revoke falls back to its own id.
    let Some(key) = key else {
        return Revoke::Allow;
    };
    let group = incoming.participant.is_some();
    match origin {
        Some(o) if !o.from_me && is_author(o, incoming) => Revoke::Allow,
        Some(_) if group => Revoke::IfAdmin,
        // `key.from_me` is from the view of the revoker: true names their own message.
        None if key.from_me == Some(true) => Revoke::Allow,
        // An admin revoke names the author of the target.
        None if group
            && key.from_me == Some(false)
            && key
                .participant
                .as_deref()
                .is_some_and(|author| Some(author) != incoming.participant) =>
        {
            Revoke::IfAdmin
        }
        _ => Revoke::Deny,
    }
}

/// The author of the target of an admin revoke, as `(from_me, sender id)`: the daemon keeps a
/// tombstone only from the author of its row. This run's origin wins, else the participant of
/// the key, which is us when it is one of our `own` ids. `None` when neither names one.
pub(super) fn admin_target(
    origin: Option<&Origin>,
    key: Option<&wa::MessageKey>,
    own: &[String],
) -> Option<(bool, String)> {
    if let Some(o) = origin {
        return Some((o.from_me, o.sender_key.clone()));
    }
    let author = key?.participant.as_deref()?;
    let bare = author
        .parse::<Jid>()
        .map_or_else(|_| author.to_owned(), |jid| jid.to_non_ad_string());
    Some((own.contains(&bare), bare))
}

/// `body` with each `@user` that `names` lists as `@name`. `WhatsApp` writes a mention as
/// the user part of the JID, which reads as a bare number. Any other "@" stays as it is.
pub(super) fn named_mentions(body: &str, names: &HashMap<String, String>) -> String {
    if names.is_empty() {
        return body.to_owned();
    }
    let mut text = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(at) = rest.find('@') {
        let (before, tail) = rest.split_at(at + 1);
        text.push_str(before);
        let user_len = tail
            .find(|c: char| !c.is_alphanumeric())
            .unwrap_or(tail.len());
        let (user, after) = tail.split_at(user_len);
        text.push_str(names.get(user).map_or(user, String::as_str));
        rest = after;
    }
    text.push_str(rest);
    text
}

/// The context of the text or the caption of `base`: the one of the text, else the one of the
/// first media message. It holds the quote and the mentions. Stickers carry none.
fn context_of(base: &wa::Message) -> Option<&wa::ContextInfo> {
    [
        base.extended_text_message
            .as_option()
            .and_then(|m| m.context_info.as_option()),
        base.image_message
            .as_option()
            .and_then(|m| m.context_info.as_option()),
        base.video_message
            .as_option()
            .and_then(|m| m.context_info.as_option()),
        base.audio_message
            .as_option()
            .and_then(|m| m.context_info.as_option()),
        base.document_message
            .as_option()
            .and_then(|m| m.context_info.as_option()),
    ]
    .into_iter()
    .flatten()
    .next()
}

/// Whether the sender of `incoming` wrote the message of `origin`, by the canonical key or by
/// the participant as both arrived.
fn is_author(origin: &Origin, incoming: &Incoming<'_>) -> bool {
    origin.sender_key == incoming.sender_key
        || origin.participant.is_some() && origin.participant.as_deref() == incoming.participant
}

impl State {
    pub(super) async fn convert(
        &self,
        client: Live<'_>,
        incoming: Incoming<'_>,
        msg: &wa::Message,
    ) -> Vec<Event> {
        let base = msg.get_base_message();
        if let Some(r) = base.reaction_message.as_option() {
            return self.reaction(&incoming, r);
        }
        if let Some(p) = base.protocol_message.as_option() {
            return self.protocol(client, &incoming, p).await;
        }
        self.content(client, &incoming, base).await
    }

    fn reaction(&self, incoming: &Incoming<'_>, r: &wa::message::ReactionMessage) -> Vec<Event> {
        // Other clients' keys in groups, to compare with ours (`send::react` logs those).
        if let (Some(by), Some(key)) = (incoming.participant, r.key.as_option()) {
            tracing::debug!(
                "whatsapp: group reaction by {by} on {}",
                super::send::key_text(key)
            );
        }
        let (Some(target), Some(text)) = (
            r.key.as_option().and_then(|k| k.id.as_deref()),
            r.text.as_deref(),
        ) else {
            return vec![];
        };
        vec![Event::Reaction {
            conv: self.conv(incoming.chat),
            message_id: self.message_id(incoming.chat, target),
            reaction: incoming.reaction(text),
            removed: text.is_empty(),
        }]
    }

    /// Revokes and edits address an earlier message. Without a key, they fall back to their own id.
    async fn protocol(
        &self,
        client: Live<'_>,
        incoming: &Incoming<'_>,
        p: &wa::message::ProtocolMessage,
    ) -> Vec<Event> {
        let key = p.key.as_option();
        let target = key.and_then(|k| k.id.as_deref()).unwrap_or(incoming.id);
        let target = self.message_id(incoming.chat, target);
        let conv = self.conv(incoming.chat);
        match p.r#type {
            Some(PType::Revoke) => self.revoke(client, incoming, key, target, conv).await,
            Some(PType::MessageEdit) => {
                let Some(edited) = p.edited_message.as_option() else {
                    return vec![];
                };
                // A caption edit carries the image or the video with the new caption.
                let edited = edited.get_base_message();
                let text = edited
                    .text_content()
                    .or_else(|| edited.get_caption())
                    .unwrap_or_default();
                let names = self.mention_names(client, incoming.chat, context_of(edited));
                let text = named_mentions(text, &names.await);
                let mut message = incoming.message(target, conv, MsgKind::Text, text);
                message.edited_at = Some(incoming.ts);
                vec![Event::Message(message)]
            }
            _ => vec![],
        }
    }

    /// A tombstone for the target of a revoke, or nothing for a revoke that `revoke_verdict`
    /// refuses.
    async fn revoke(
        &self,
        client: Live<'_>,
        incoming: &Incoming<'_>,
        key: Option<&wa::MessageKey>,
        target: String,
        conv: ConvId,
    ) -> Vec<Event> {
        let origin = self.origins.lock().await.get(&target).cloned();
        let author = match revoke_verdict(incoming, key, origin.as_ref()) {
            Revoke::Allow => Some(incoming.author()),
            Revoke::IfAdmin => {
                let by = [
                    incoming.sender_key,
                    incoming.participant.unwrap_or_default(),
                ];
                if self.is_group_admin(client, incoming.chat, &by).await {
                    tracing::info!(
                        "whatsapp: admin {} revoked {} in {}",
                        redact(incoming.sender_key),
                        redact(common::network_id(&target).unwrap_or_default()),
                        conv.redacted()
                    );
                    self.target_author(client, origin.as_ref(), key).await
                } else {
                    None
                }
            }
            Revoke::Deny => None,
        };
        let Some(author) = author else {
            tracing::info!(
                "whatsapp: dropped a revoke by {} of {} in {}",
                redact(incoming.sender_key),
                redact(common::network_id(&target).unwrap_or_default()),
                conv.redacted()
            );
            return vec![];
        };
        let tombstone = Message::tombstone(target, conv, incoming.ts, author);
        vec![Event::Message(tombstone)]
    }

    /// The author of the target of an admin revoke (`admin_target`), in the canonical form of
    /// the store.
    async fn target_author(
        &self,
        client: Live<'_>,
        origin: Option<&Origin>,
        key: Option<&wa::MessageKey>,
    ) -> Option<Author> {
        let own = client.map_or_default(|c| own_ids(c));
        let (from_me, id) = admin_target(origin, key, &own)?;
        if from_me {
            return Some(Author::Me);
        }
        let id = match id.parse::<Jid>() {
            Ok(jid) => self.canon(&jid).await,
            Err(_) => id,
        };
        Some(Author::of(false, self.name_for(&id, None), id))
    }

    async fn content(
        &self,
        client: Live<'_>,
        incoming: &Incoming<'_>,
        base: &wa::Message,
    ) -> Vec<Event> {
        let message_id = self.message_id(incoming.chat, incoming.id);
        let mut body = base.text_content().map_or_default(str::to_owned);
        if body.is_empty() {
            body = base.get_caption().map_or_default(str::to_owned);
        }
        let media: Vec<MediaFields<'_>> = [
            base.image_message.as_option().map(Into::into),
            base.video_message.as_option().map(Into::into),
            base.audio_message.as_option().map(Into::into),
            base.document_message.as_option().map(Into::into),
            base.sticker_message.as_option().map(Into::into),
        ]
        .into_iter()
        .flatten()
        .collect();
        let ctx_info = context_of(base);
        let mut attachments = Vec::with_capacity(media.len());
        for (index, fields) in media.iter().enumerate() {
            attachments.push(
                self.media_attachment(client, &message_id, index, fields, incoming.live)
                    .await,
            );
        }
        if body.is_empty() && attachments.is_empty() {
            return vec![]; // key distribution, app state, polls and calls have nothing to show
        }
        let kind = if media
            .iter()
            .any(|f| matches!(f.media_type, MediaType::Sticker))
        {
            MsgKind::Sticker
        } else if media.is_empty() || !body.is_empty() {
            MsgKind::Text
        } else {
            MsgKind::Media
        };
        self.remember_origin(
            &message_id,
            incoming.from_me,
            incoming.sender_key,
            incoming.participant,
        )
        .await;
        let names = self.mention_names(client, incoming.chat, ctx_info).await;
        let body = named_mentions(&body, &names);
        let mut message = incoming.message(message_id, self.conv(incoming.chat), kind, body);
        message.reply_to = ctx_info
            .and_then(|ci| ci.stanza_id.as_deref())
            .filter(|s| !s.is_empty())
            .map(|stanza| self.message_id(incoming.chat, stanza));
        message.attachments = attachments;
        vec![Event::Message(message)]
    }

    /// The name of each mentioned JID, by the user part that the text carries after the "@".
    /// The JID goes through `canon_live` first, so a LID gets the contact name of its number.
    /// A member of `chat` keeps the name of the member list, which can be a push name.
    async fn mention_names(
        &self,
        client: Live<'_>,
        chat: &str,
        ctx_info: Option<&wa::ContextInfo>,
    ) -> HashMap<String, String> {
        let mut names = HashMap::new();
        let mut seen = std::collections::HashSet::new();
        // A forged message can name thousands of JIDs, and each one can cost a store read.
        let mentioned = ctx_info
            .into_iter()
            .flat_map(|ci| &ci.mentioned_jid)
            .filter(|raw| seen.insert(*raw))
            .take(common::MAX_MENTIONS);
        for jid in mentioned.filter_map(|raw| raw.parse::<Jid>().ok()) {
            let key = self.canon_live(client, &jid).await;
            let member = self.members.lock().await.get(chat).and_then(|known| {
                let member = known.members.iter().find(|m| m.id == key)?;
                Some(member.name.clone())
            });
            let name = member.unwrap_or_else(|| self.name_for(&key, None));
            names.insert(jid.user_base().to_owned(), name);
        }
        names
    }

    pub(super) async fn media_attachment(
        &self,
        client: Live<'_>,
        message_id: &str,
        index: usize,
        fields: &MediaFields<'_>,
        live: bool,
    ) -> Attachment {
        let mime = fields.mime.unwrap_or("application/octet-stream");
        let size = fields.length.unwrap_or(0);
        let reference = match (
            fields.direct_path,
            fields.media_key,
            fields.file_sha256,
            fields.file_enc_sha256,
        ) {
            (Some(dp), Some(mk), Some(sha), Some(enc)) => Some(MediaRef {
                direct_path: dp.to_owned(),
                media_key: mk.to_vec(),
                file_sha256: sha.to_vec(),
                file_enc_sha256: enc.to_vec(),
                file_length: size,
                media_type: media_type_name(fields.media_type).to_owned(),
                mime: mime.to_owned(),
                file_name: fields.file_name.map(str::to_owned),
            }),
            _ => None,
        };
        let mut att = Attachment::new(common::attachment_id(message_id, index), mime);
        att.size = Some(size);
        att.filename = fields.file_name.map(str::to_owned);
        att.width = fields.width;
        att.height = fields.height;
        att.duration_ms = fields.duration_ms;
        att.animated = fields.animated;
        att.remote_ref = reference
            .as_ref()
            .and_then(|r| serde_json::to_string(r).ok());
        if let Some(r) = &reference
            && let (Some(cl), true) = (
                client,
                common::should_fetch(live, fields.length, IMPORT_ATTACHMENT_LIMIT),
            )
        {
            let limit = Some(common::fetch_limit(live, IMPORT_ATTACHMENT_LIMIT));
            let res = fetch_to_media(cl, &self.ctx, r, message_id, index, limit).await;
            common::attach_fetched(&mut att, "whatsapp", res);
        }
        att
    }
}
