//! Outgoing text and file messages, reactions, edits and deletes, and the message targets
//! (author, addressing mode) that they need.

use std::{
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result, anyhow};
use whatsapp_rust::prelude::*;
use whatsapp_rust::{
    RevokeType, UploadOptions, media,
    upload::UploadResponse,
    wacore::{download::MediaType, types::message::AddressingMode},
};

use super::{State, chats::not_a_member, ids::is_group, media::VOICE_MIME};
use crate::{
    adapter::{Event, React, permanent},
    adapters::common::{self, Container, VoiceInfo},
    model::{Attachment, ConvId, ME, Mention, Message, now_ms},
};

pub(super) enum Payload {
    Text {
        body: String,
        reply_to: Option<String>,
        mentions: Vec<Mention>,
    },
    File {
        path: PathBuf,
        caption: Option<String>,
        /// When the file is Ogg Opus, send it as push-to-talk audio.
        voice: bool,
    },
}

/// The largest file that `WhatsApp` takes. A larger file fails each retry, after a read of all of
/// it into memory.
pub(super) const MAX_UPLOAD: u64 = 2 * 1024 * 1024 * 1024;

/// Send to `conv`. Then echo our own copy. The network id exists only after the send.
pub(super) async fn send(
    client: &Arc<Client>,
    state: &Arc<State>,
    conv: &ConvId,
    payload: Payload,
    key: i64,
) -> Result<()> {
    let jid: Jid = conv
        .remote
        .parse()
        .map_err(|e| permanent(anyhow!("bad WhatsApp chat id {}: {e}", conv.remote)))?;
    let (message, body, reply_to, attachments) = match payload {
        Payload::Text {
            body,
            reply_to,
            mentions,
        } => {
            let mentioned = mention_jids(client, &jid, mentions).await;
            let message = text_message(&jid, &body, reply_to.as_deref(), &mentioned);
            (message, body, reply_to, Vec::new())
        }
        Payload::File {
            path,
            caption,
            voice,
        } => {
            let (message, attachment) = file_message(client, path, caption.clone(), voice).await?;
            (message, caption.unwrap_or_default(), None, vec![attachment])
        }
    };
    let options = SendOptions::default().with_message_id(stable_message_id(conv, key));
    let group = is_group(&jid);
    let sent = client
        .send_message_with_options(jid, message, options)
        .await
        .map_err(|e| send_error(&e, group))?;
    state
        .echo_sent(conv, &sent.message_id, body, reply_to, attachments)
        .await;
    Ok(())
}

/// The message id of a queued send, the same on each retry. A receiver that holds the id can
/// discard a second message with it. So a send that the outbox repeats does not show twice. The
/// shape is the one of `WhatsApp` Web: `3EB0` and 18 upper-case hex digits.
pub(super) fn stable_message_id(conv: &ConvId, key: i64) -> String {
    let seed = format!("{conv}\0{key}");
    let first = crate::hash::fnv1a(seed.as_bytes());
    let second = crate::hash::fnv1a(format!("{seed}\0salt").as_bytes());
    format!("3EB0{first:016X}{:02X}", second & 0xff)
}

/// A send error. An invalid request and a group that we left are permanent, because a retry
/// cannot fix them. A retry can fix the rest.
pub(super) fn send_error(err: &SendError, group: bool) -> anyhow::Error {
    match err {
        SendError::InvalidRequest(_) => permanent(anyhow!("send: {err}")),
        // The group info query of the send refuses a chat that we left.
        SendError::Iq(iq) if group && not_a_member(iq) => {
            permanent(anyhow!("you are not a member of this group"))
        }
        _ => anyhow!("send: {err}"),
    }
}

impl State {
    /// Remember a sent message as ours. Echo it under the stanza id that the send returned.
    pub(super) async fn echo_sent(
        &self,
        conv: &ConvId,
        stanza: &str,
        body: String,
        reply_to: Option<String>,
        mut attachments: Vec<Attachment>,
    ) {
        let id = self.message_id(&conv.remote, stanza);
        self.remember_origin(&id, true, ME, None).await;
        for (index, attachment) in attachments.iter_mut().enumerate() {
            attachment.id = common::attachment_id(&id, index);
        }
        let echo = Message::own(conv.clone(), id, now_ms(), body, reply_to, attachments);
        self.ctx.emit(Event::Message(echo)).await;
    }
}

/// A text with its `mentions` (`wire_mentions`). Only in direct chats, it quotes `reply_to`
/// (group quotes need the participant JID).
pub(super) fn text_message(
    jid: &Jid,
    body: &str,
    reply_to: Option<&str>,
    mentions: &[(Jid, Mention)],
) -> wa::Message {
    let (text, mentioned_jid) = wire_mentions(body, mentions);
    let mut message = wa::Message::text(text);
    let stanza = reply_to
        .filter(|_| !is_group(jid))
        .and_then(common::network_id);
    let mut ctx = stanza.map(|stanza| {
        let quoted = wa::Message::text("…");
        whatsapp_rust::wacore::proto_helpers::build_quote_context(
            stanza,
            jid.to_non_ad_string(),
            &quoted,
        )
    });
    if !mentioned_jid.is_empty() {
        ctx.get_or_insert_default().mentioned_jid = mentioned_jid;
    }
    if let Some(ctx) = ctx {
        message.set_context_info(ctx);
    }
    message
}

/// `body` with each mention as "@" and the user part of its JID, as `WhatsApp` clients write
/// it, and the mentioned JIDs in text order. A range outside the body or inside an earlier
/// mention stays as it is.
pub(super) fn wire_mentions(body: &str, mentions: &[(Jid, Mention)]) -> (String, Vec<String>) {
    let mut text = String::with_capacity(body.len());
    let mut jids: Vec<String> = Vec::new();
    let mut done = 0;
    for (jid, mention) in mentions {
        let end = mention.at + 1 + mention.member.name.len();
        let (Some(before), Some(_)) = (body.get(done..mention.at), body.get(mention.at..end))
        else {
            continue;
        };
        text.push_str(before);
        text.push('@');
        text.push_str(jid.user_base());
        let bare = jid.to_non_ad_string();
        if !jids.contains(&bare) {
            jids.push(bare);
        }
        done = end;
    }
    text.push_str(body.get(done..).unwrap_or_default());
    (text, jids)
}

/// Each mention with the JID of its member in the addressing mode of the chat, as a reaction
/// target gets it (`participant`). The stored member id prefers the phone-number JID for the
/// name, and a LID group mentions by LID. A member id that is no JID stays plain text.
async fn mention_jids(client: &Client, chat: &Jid, mentions: Vec<Mention>) -> Vec<(Jid, Mention)> {
    if mentions.is_empty() {
        return Vec::new();
    }
    let lid = lid_addressed(client, chat).await;
    let mut mentioned = Vec::with_capacity(mentions.len());
    for mention in mentions {
        if let Ok(jid) = mention.member.id.parse::<Jid>() {
            mentioned.push((in_mode(client, jid, lid).await, mention));
        }
    }
    mentioned
}

/// Upload `path`. Wrap it in the media message that its mime type calls for, or in
/// push-to-talk audio for a voice send in Ogg Opus. The caller fills in the id of the
/// attachment after the message id exists.
async fn file_message(
    client: &Arc<Client>,
    path: PathBuf,
    caption: Option<String>,
    voice: bool,
) -> Result<(wa::Message, Attachment)> {
    refuse_too_large(&path).await?;
    let voice = common::voice_send(&path, voice, Container::OggOpus, "whatsapp").await;
    let data = tokio::fs::read(&path)
        .await
        .with_context(|| format!("read {}", path.display()))?;
    let mime = match voice {
        Some(_) => VOICE_MIME.to_owned(),
        None => common::mime_of_path(&path),
    };
    let file_name = path.file_name().map(|s| s.to_string_lossy().into_owned());
    let media_type = upload_type(&mime, caption.as_deref(), voice.is_some());
    let size = data.len() as u64;
    let upload = client
        .upload(data, media_type, UploadOptions::new())
        .await
        .map_err(|e| anyhow!("upload: {e}"))?;
    let message = match &voice {
        Some(info) => media::audio_message(upload, voice_options(info)),
        None => media_message(upload, media_type, &mime, caption, file_name.clone()),
    };
    let mut attachment = sent_attachment(path, mime, size, file_name);
    attachment.duration_ms = voice.map(|info| info.duration_ms).filter(|&ms| ms > 0);
    Ok((message, attachment))
}

/// A permanent error for a file above [`MAX_UPLOAD`], before the read of all of it.
pub(super) async fn refuse_too_large(path: &Path) -> Result<()> {
    let size = tokio::fs::metadata(path)
        .await
        .with_context(|| format!("read {}", path.display()))?
        .len();
    if size > MAX_UPLOAD {
        return Err(permanent(anyhow!(
            "{} is larger than WhatsApp's limit of {} GiB",
            path.display(),
            MAX_UPLOAD / (1024 * 1024 * 1024)
        )));
    }
    Ok(())
}

/// The media kind of an upload. An audio file with a caption goes out as a document, because
/// `WhatsApp` audio has no caption. A voice note stays audio.
pub(super) fn upload_type(mime: &str, caption: Option<&str>, voice: bool) -> MediaType {
    match media_type_of(mime) {
        MediaType::Audio if !voice && caption.is_some_and(|c| !c.is_empty()) => MediaType::Document,
        media_type => media_type,
    }
}

/// Push-to-talk audio with the duration and the waveform that the apps show. If `ffprobe` or
/// `ffmpeg` did not measure a value, that value stays out.
pub(super) fn voice_options(info: &VoiceInfo) -> media::AudioOptions {
    media::AudioOptions {
        mimetype: Some(VOICE_MIME.to_owned()),
        ptt: Some(true),
        duration_seconds: Some(info.seconds()).filter(|&s| s > 0),
        waveform: (!info.samples.is_empty()).then(|| common::waveform_64(&info.samples).to_vec()),
        ..Default::default()
    }
}

/// The media message of a plain file upload, by its media kind.
fn media_message(
    upload: UploadResponse,
    media_type: MediaType,
    mime: &str,
    caption: Option<String>,
    file_name: Option<String>,
) -> wa::Message {
    match media_type {
        MediaType::Image => media::image_message(
            upload,
            media::ImageOptions {
                caption,
                mimetype: Some(mime.to_owned()),
                ..Default::default()
            },
        ),
        MediaType::Video => media::video_message(
            upload,
            media::VideoOptions {
                caption,
                mimetype: Some(mime.to_owned()),
                ..Default::default()
            },
        ),
        MediaType::Audio => media::audio_message(
            upload,
            media::AudioOptions {
                mimetype: Some(mime.to_owned()),
                ..Default::default()
            },
        ),
        _ => media::document_message(
            upload,
            media::DocumentOptions {
                mimetype: Some(mime.to_owned()),
                file_name,
                caption,
                ..Default::default()
            },
        ),
    }
}

/// The media kind that the upload of a file uses, by the top-level part of its mime type.
pub(super) fn media_type_of(mime: &str) -> MediaType {
    match mime.split('/').next().unwrap_or("") {
        "image" => MediaType::Image,
        "video" => MediaType::Video,
        "audio" => MediaType::Audio,
        _ => MediaType::Document,
    }
}

/// Our copy of an uploaded file. It points at the local original.
pub(super) fn sent_attachment(
    path: PathBuf,
    mime: String,
    size: u64,
    file_name: Option<String>,
) -> Attachment {
    let mut attachment = Attachment::new(String::new(), mime);
    attachment.size = Some(size);
    attachment.filename = file_name;
    attachment.local_path = Some(path);
    attachment
}

/// How many authors the adapter remembers: the newest messages of a run.
pub(super) const ORIGIN_CACHE: NonZeroUsize = NonZeroUsize::new(20_000).unwrap();

/// Who sent a message that this run saw: a reaction key must name the author the way
/// `WhatsApp` does (`from_me`, and the participant in groups).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Origin {
    pub(super) from_me: bool,
    pub(super) sender_key: String,
    /// In groups, the sender exactly as the message arrived (LID or phone JID).
    pub(super) participant: Option<String>,
}

/// A schnattr message id resolved for an operation on it: the chat and the stanza id. If this
/// run saw the message, it also holds the author.
#[derive(Debug)]
pub(super) struct Target {
    pub(super) jid: Jid,
    pub(super) stanza: String,
    pub(super) origin: Option<Origin>,
}

impl Target {
    /// Edits and deletes only work on our own messages. When we know better, refuse early.
    pub(super) fn ensure_own(&self) -> Result<()> {
        match &self.origin {
            Some(Origin { from_me: false, .. }) => Err(permanent(anyhow!(
                "not your message, it cannot be edited or deleted"
            ))),
            _ => Ok(()),
        }
    }
}

impl State {
    pub(super) async fn remember_origin(
        &self,
        message_id: &str,
        from_me: bool,
        sender_key: &str,
        participant: Option<&str>,
    ) {
        self.origins.lock().await.put(
            message_id.to_owned(),
            Origin {
                from_me,
                sender_key: sender_key.to_owned(),
                participant: participant.map(str::to_owned),
            },
        );
    }

    /// Unknown chat ids and empty stanza ids are the caller's fault, so the outbox does not try
    /// them again.
    pub(super) async fn target(&self, conv: &ConvId, message_id: &str) -> Result<Target> {
        let jid: Jid = conv
            .remote
            .parse()
            .map_err(|e| permanent(anyhow!("bad WhatsApp chat id {}: {e}", conv.remote)))?;
        let stanza = common::network_id(message_id)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| permanent(anyhow!("bad WhatsApp message id {message_id}")))?;
        let origin = self.origins.lock().await.get(message_id).cloned();
        Ok(Target {
            jid,
            stanza: stanza.to_owned(),
            origin,
        })
    }
}

/// Who wrote a reaction target, as far as the adapter can tell without asking the network.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Writer {
    /// Not a group: the key names no participant.
    Direct,
    /// The participant exactly as the message arrived this run.
    Wire(String),
    /// Our own message: our JID in the group's addressing mode.
    Us,
    /// Someone else, known only by the stored (canonical) sender id.
    Stored(String),
}

/// `from_me` of a reaction target and who wrote it: what this run saw on the wire, else the
/// stored author (`sender_id`, `ME` for ours). So messages from before a restart work too.
pub(super) fn writer(target: &Target, sender_id: &str) -> (bool, Writer) {
    let from_me = target
        .origin
        .as_ref()
        .map_or(sender_id == ME, |o| o.from_me);
    let wire = target.origin.as_ref().and_then(|o| o.participant.clone());
    let writer = match wire {
        _ if !is_group(&target.jid) => Writer::Direct,
        Some(participant) => Writer::Wire(participant),
        None if from_me => Writer::Us,
        None => Writer::Stored(sender_id.to_owned()),
    };
    (from_me, writer)
}

/// The key `WhatsApp` wants for a reaction target.
pub(super) fn target_key(
    target: &Target,
    from_me: bool,
    participant: Option<String>,
) -> wa::MessageKey {
    wa::MessageKey {
        remote_jid: Some(target.jid.to_string()),
        from_me: Some(from_me),
        id: Some(target.stanza.clone()),
        participant,
    }
}

/// One line per key for the log, to compare our keys with the ones other clients send.
pub(super) fn key_text(key: &wa::MessageKey) -> String {
    format!(
        "chat={} id={} from_me={} participant={}",
        key.remote_jid.as_deref().unwrap_or("-"),
        key.id.as_deref().unwrap_or("-"),
        key.from_me.unwrap_or(false),
        key.participant.as_deref().unwrap_or("-"),
    )
}

/// The participant for `writer` in the group's addressing mode (LID or phone number).
async fn participant(client: &Client, group: &Jid, writer: Writer) -> Option<String> {
    let jid = match writer {
        Writer::Direct => return None,
        Writer::Wire(participant) => return Some(participant),
        // If we do not know our LID yet, a LID group gets our phone JID instead of none.
        Writer::Us if lid_addressed(client, group).await => client.lid().or_else(|| client.pn()),
        Writer::Us => client.pn(),
        Writer::Stored(id) => {
            let jid: Jid = id.parse().ok()?;
            Some(in_mode(client, jid, lid_addressed(client, group).await).await)
        }
    };
    jid.map(|j| j.to_non_ad_string())
}

/// Whether the group addresses its members by LID (cached group info).
async fn lid_addressed(client: &Client, group: &Jid) -> bool {
    client
        .groups()
        .query_info(group)
        .await
        .is_ok_and(|g| g.addressing_mode == AddressingMode::Lid)
}

/// Where a read receipt for `chat` goes. A group goes as it is. A direct chat goes in the 1:1
/// namespace of the account, like the library's own sends. That is LID after the account is
/// LID-migrated, else the phone JID. `mark_as_read` sends `to` verbatim, and a phone JID misses
/// a LID-addressed contact.
pub(super) async fn wire_chat(client: &Client, chat: &Jid) -> Jid {
    if is_group(chat) {
        return chat.clone();
    }
    in_mode(client, chat.clone(), client.is_lid_migrated().await).await
}

/// `jid` as a LID (`lid`) or phone JID, through the client's mapping. An unknown `jid` stays
/// unchanged.
async fn in_mode(client: &Client, jid: Jid, lid: bool) -> Jid {
    if jid.is_lid() == lid {
        return jid;
    }
    match client.get_lid_pn_entry(&jid).await {
        Ok(Some(entry)) if lid => Jid::lid(&*entry.lid),
        Ok(Some(entry)) => Jid::pn(&*entry.phone_number),
        _ => jid,
    }
}

/// Our edited message. The adapter has no store, so `ts` is the edit time, not the original's.
pub(super) fn edited_event(conv: ConvId, message_id: String, body: String, ts: i64) -> Event {
    let mut message = Message::own(conv, message_id, ts, body, None, Vec::new());
    message.edited_at = Some(ts);
    Event::Message(message)
}

/// An empty text takes our reaction back. `send_reaction` also covers announcement groups. They
/// accept only encrypted reactions.
pub(super) async fn react(client: &Arc<Client>, state: &Arc<State>, reaction: React) -> Result<()> {
    let React {
        conv,
        message_id,
        sender_id,
        emoji,
        remove,
    } = reaction;
    let target = state.target(&conv, &message_id).await?;
    let (from_me, writer) = writer(&target, &sender_id);
    let participant = participant(client, &target.jid, writer).await;
    let key = target_key(&target, from_me, participant);
    if is_group(&target.jid) {
        tracing::debug!("whatsapp: group reaction {emoji:?} on {}", key_text(&key));
    }
    let text = if remove { "" } else { &emoji };
    client
        .send_reaction(target.jid, key, text)
        .await
        .map_err(|e| anyhow!("react: {e}"))?;
    let event = Event::own_reaction(conv, message_id, emoji, remove, now_ms());
    state.ctx.emit(event).await;
    Ok(())
}

/// The client builds the `MessageEdit` protocol message (with our participant JID in groups)
/// and marks the stanza as an edit.
pub(super) async fn edit(
    client: &Arc<Client>,
    state: &Arc<State>,
    conv: &ConvId,
    message_id: &str,
    body: &str,
    mentions: Vec<Mention>,
) -> Result<()> {
    let target = state.target(conv, message_id).await?;
    target.ensure_own()?;
    if is_group(&target.jid) {
        tracing::info!(
            "whatsapp: group edit of {} in {}",
            target.stanza,
            target.jid
        );
    }
    let content = edit_content(client, &target.jid, body, mentions).await;
    client
        .edit_message(target.jid, target.stanza, content)
        .await
        .map_err(|e| anyhow!("edit: {e}"))?;
    let event = edited_event(
        conv.clone(),
        message_id.to_owned(),
        body.to_owned(),
        now_ms(),
    );
    state.ctx.emit(event).await;
    Ok(())
}

/// The new text of an edit with its mentions, as a send builds it, so an edit keeps them.
pub(super) async fn edit_content(
    client: &Client,
    chat: &Jid,
    body: &str,
    mentions: Vec<Mention>,
) -> wa::Message {
    let mentioned = mention_jids(client, chat, mentions).await;
    text_message(chat, body, None, &mentioned)
}

/// A sender revoke: delete for everyone.
pub(super) async fn delete(
    client: &Arc<Client>,
    state: &Arc<State>,
    conv: &ConvId,
    message_id: &str,
) -> Result<()> {
    let target = state.target(conv, message_id).await?;
    target.ensure_own()?;
    if is_group(&target.jid) {
        tracing::info!(
            "whatsapp: group delete of {} in {}",
            target.stanza,
            target.jid
        );
    }
    client
        .revoke_message(target.jid, target.stanza, RevokeType::Sender)
        .await
        .map_err(|e| anyhow!("delete: {e}"))?;
    let event = Event::own_tombstone(conv.clone(), message_id.to_owned(), now_ms());
    state.ctx.emit(event).await;
    Ok(())
}

impl State {
    /// The author of an incoming group message as the group addresses it. That is the participant
    /// as it arrived this run, else the stored sender in the group's mode (LID or phone number).
    pub(super) async fn group_author(
        &self,
        client: &Client,
        group: &Jid,
        message_id: &str,
        sender_id: &str,
    ) -> Option<Jid> {
        let wire = self
            .origins
            .lock()
            .await
            .get(message_id)
            .and_then(|o| o.participant.clone());
        if let Some(jid) = wire.and_then(|p| p.parse().ok()) {
            return Some(jid);
        }
        // A stored message without its participant names only the group: the author is unknown.
        let stored = sender_id.parse::<Jid>().ok().filter(|jid| !is_group(jid))?;
        Some(in_mode(client, stored, lid_addressed(client, group).await).await)
    }
}
