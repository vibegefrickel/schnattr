//! `WhatsApp` message protos -> schnattr messages (text, media, reactions, revokes, edits).

use wa::message::protocol_message::Type as PType;
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::download::MediaType;

use super::{
    IMPORT_ATTACHMENT_LIMIT, Live, State,
    media::{MediaRef, VOICE_MIME, fetch_to_media, media_type_name},
};
use crate::{
    adapter::Event,
    adapters::common,
    model::{Attachment, Author, ConvId, Message, MsgKind, Reaction},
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
            return self.protocol(&incoming, p);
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
    fn protocol(&self, incoming: &Incoming<'_>, p: &wa::message::ProtocolMessage) -> Vec<Event> {
        let target = p
            .key
            .as_option()
            .and_then(|k| k.id.as_deref())
            .unwrap_or(incoming.id);
        let target = self.message_id(incoming.chat, target);
        let conv = self.conv(incoming.chat);
        match p.r#type {
            Some(PType::Revoke) => vec![Event::Message(Message::tombstone(
                target,
                conv,
                incoming.ts,
                incoming.author(),
            ))],
            Some(PType::MessageEdit) => p
                .edited_message
                .as_option()
                .map(|edited| {
                    // A caption edit carries the image or the video with the new caption.
                    let edited = edited.get_base_message();
                    let text = edited
                        .text_content()
                        .or_else(|| edited.get_caption())
                        .unwrap_or_default()
                        .to_owned();
                    let mut message = incoming.message(target, conv, MsgKind::Text, text);
                    message.edited_at = Some(incoming.ts);
                    Event::Message(message)
                })
                .into_iter()
                .collect(),
            _ => vec![],
        }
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
        // Each media proto with the quoted message it can carry (stickers are never quotes).
        let media: Vec<(MediaFields<'_>, Option<&wa::ContextInfo>)> = [
            base.image_message
                .as_option()
                .map(|m| (m.into(), m.context_info.as_option())),
            base.video_message
                .as_option()
                .map(|m| (m.into(), m.context_info.as_option())),
            base.audio_message
                .as_option()
                .map(|m| (m.into(), m.context_info.as_option())),
            base.document_message
                .as_option()
                .map(|m| (m.into(), m.context_info.as_option())),
            base.sticker_message.as_option().map(|m| (m.into(), None)),
        ]
        .into_iter()
        .flatten()
        .collect();
        let mut ctx_info: Option<&wa::ContextInfo> = base
            .extended_text_message
            .as_option()
            .and_then(|e| e.context_info.as_option());
        let mut attachments = Vec::with_capacity(media.len());
        for (index, (fields, quoted)) in media.iter().enumerate() {
            ctx_info = ctx_info.or(*quoted);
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
            .any(|(f, _)| matches!(f.media_type, MediaType::Sticker))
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
        let mut message = incoming.message(message_id, self.conv(incoming.chat), kind, body);
        message.reply_to = ctx_info
            .and_then(|ci| ci.stanza_id.as_deref())
            .filter(|s| !s.is_empty())
            .map(|stanza| self.message_id(incoming.chat, stanza));
        message.attachments = attachments;
        vec![Event::Message(message)]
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
