//! Outgoing messages (with group context and quotes), reactions, poll votes, edits and deletes,
//! plus read receipts and the read sync for our own other devices.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use anyhow::{Result, anyhow};
use presage::{
    libsignal_service::{
        content::{ContentBody, DataMessage, GroupContextV2},
        prelude::{MessageSenderError, Uuid},
        proto::{
            AddressableMessage, AttachmentPointer, ConversationIdentifier, EditMessage,
            ReceiptMessage, SyncMessage, addressable_message, conversation_identifier,
            data_message, receipt_message,
            sync_message::{
                self, DeleteForMe, MessageRequestResponse, delete_for_me, message_request_response,
            },
        },
        protocol::ServiceId,
        zkgroup::groups::{GroupMasterKey, GroupSecretParams},
    },
    store::{ContentsStore, Thread},
};
use presage_store_sqlite::SqliteStore;
use tokio::sync::Mutex;

use super::{
    Mgr, convert,
    ids::{message_id, parse_remote},
    media,
};
use crate::{
    adapter::{AdapterContext, Event, React, SendFile, SendText, Vote, is_permanent, permanent},
    adapters::common::{self, Container, VoiceInfo},
    model::{Attachment, ConvId, ME, Message, Receipt, redact},
};

/// What sending needs from presage: its store, the two send calls and uploads. Tests put a fake
/// in place of the network.
pub(super) trait Transport {
    /// The presage store (contents: messages, groups, contacts).
    fn contents(&self) -> &SqliteStore;
    async fn to_contact(&mut self, sid: ServiceId, body: ContentBody, ts: u64) -> Result<()>;
    async fn to_group(&mut self, key: &[u8; 32], body: ContentBody, ts: u64) -> Result<()>;
    /// Upload a file. When `voice` is set, flag the file as a voice note.
    async fn upload(&mut self, path: &Path, voice: bool) -> Result<Vec<AttachmentPointer>>;
    /// Fetch an attachment on demand into the media cache.
    async fn download(&self, ctx: &AdapterContext, att: &Attachment) -> Result<PathBuf>;
    /// Unlink this device from the account (`schnattr logout`).
    async fn unlink(&mut self) -> Result<()>;
}

impl Transport for Mgr {
    fn contents(&self) -> &SqliteStore {
        self.store()
    }

    async fn to_contact(&mut self, sid: ServiceId, body: ContentBody, ts: u64) -> Result<()> {
        self.send_message(sid, body, ts).await.map_err(refusal)
    }

    async fn to_group(&mut self, key: &[u8; 32], body: ContentBody, ts: u64) -> Result<()> {
        Ok(self.send_message_to_group(key, body, ts).await?)
    }

    async fn upload(&mut self, path: &Path, voice: bool) -> Result<Vec<AttachmentPointer>> {
        media::upload(self, path, voice).await
    }

    async fn download(&self, ctx: &AdapterContext, att: &Attachment) -> Result<PathBuf> {
        media::download(self, ctx, att).await
    }

    async fn unlink(&mut self) -> Result<()> {
        self.unlink_self().await.map_err(|e| anyhow!("unlink: {e}"))
    }
}

/// A transport whose message sends go out one at a time, and its clones share the turn. A file
/// send on its own task and a receipt from the command loop must not encrypt to one
/// recipient at the same time. Both load the same session and store a different chain step.
/// Uploads and downloads do not touch a session, so they run without the turn.
#[derive(Clone)]
pub(super) struct OneAtATime<M> {
    pub(super) inner: M,
    turn: Rc<Mutex<()>>,
}

impl<M> OneAtATime<M> {
    /// `inner` with a turn of its own.
    pub(super) fn new(inner: M) -> Self {
        Self {
            inner,
            turn: Rc::default(),
        }
    }
}

impl<M: Transport> Transport for OneAtATime<M> {
    fn contents(&self) -> &SqliteStore {
        self.inner.contents()
    }

    async fn to_contact(&mut self, sid: ServiceId, body: ContentBody, ts: u64) -> Result<()> {
        let _turn = self.turn.lock().await;
        self.inner.to_contact(sid, body, ts).await
    }

    async fn to_group(&mut self, key: &[u8; 32], body: ContentBody, ts: u64) -> Result<()> {
        let _turn = self.turn.lock().await;
        self.inner.to_group(key, body, ts).await
    }

    async fn upload(&mut self, path: &Path, voice: bool) -> Result<Vec<AttachmentPointer>> {
        self.inner.upload(path, voice).await
    }

    async fn download(&self, ctx: &AdapterContext, att: &Attachment) -> Result<PathBuf> {
        self.inner.download(ctx, att).await
    }

    async fn unlink(&mut self) -> Result<()> {
        self.inner.unlink().await
    }
}

/// A retry does not reach a recipient that Signal does not know (unregistered).
pub(super) fn refusal<S>(err: presage::Error<S>) -> anyhow::Error
where
    S: std::error::Error + Send + Sync + 'static,
{
    let unregistered = matches!(
        &err,
        presage::Error::MessageSenderError(e) if matches!(**e, MessageSenderError::NotFound { .. })
    );
    if unregistered {
        permanent(err)
    } else {
        err.into()
    }
}

/// Read receipts to each sender (only with `notify_senders`), then the read sync to our own
/// other devices. One failed send does not stop the rest. The function reports the failures at
/// the end.
pub(super) async fn send_read_receipts(
    manager: &mut impl Transport,
    me: Uuid,
    receipts: Vec<Receipt>,
    notify_senders: bool,
) -> Result<()> {
    let by_sender = receipts_by_sender(&receipts);
    let mut failures = Failures::default();
    if notify_senders {
        for (sender, timestamps) in &by_sender {
            if let Err(e) = send_receipt(manager, sender, timestamps).await {
                let sender = redact(sender);
                tracing::warn!("signal: read receipt to {sender}: {e:#}");
                failures.add(&sender, &e);
            }
        }
    }
    // Tell our own other devices (the phone) too, so their unread badges clear.
    let reads = read_syncs(&by_sender);
    if !reads.is_empty() {
        let sync = SyncMessage {
            read: reads,
            ..Default::default()
        };
        let now = crate::model::now_ms() as u64;
        let own = ServiceId::Aci(me.into());
        if let Err(e) = manager
            .to_contact(own, ContentBody::SynchronizeMessage(sync), now)
            .await
        {
            tracing::warn!("signal: read sync: {e:#}");
            failures.add("our devices", &e);
        }
    }
    failures.into_result()
}

/// The receipt sends that failed. A transient failure keeps the whole range owed. After the
/// rest went out, a permanent error names the recipients that refuse permanently (unregistered).
#[derive(Default)]
struct Failures {
    transient: usize,
    refused: Vec<String>,
}

impl Failures {
    fn add(&mut self, recipient: &str, err: &anyhow::Error) {
        if is_permanent(err) {
            self.refused.push(recipient.to_owned());
        } else {
            self.transient += 1;
        }
    }

    /// A transient failure keeps the range owed for a retry. Refusals alone are permanent.
    fn into_result(self) -> Result<()> {
        if self.transient > 0 {
            return Err(anyhow!(
                "{} read receipt or sync send(s) failed",
                self.transient
            ));
        }
        if !self.refused.is_empty() {
            tracing::debug!(
                "signal: read receipts refused by {}",
                self.refused.join(", ")
            );
            return Err(permanent(anyhow!("read receipts refused by the recipient")));
        }
        Ok(())
    }
}

/// One read receipt for `timestamps` to `sender`. The function skips unparsable senders.
async fn send_receipt(
    manager: &mut impl Transport,
    sender: &str,
    timestamps: &[u64],
) -> Result<()> {
    let Some(sid) = ServiceId::parse_from_service_id_string(sender) else {
        return Ok(());
    };
    let receipt = ReceiptMessage {
        r#type: Some(receipt_message::Type::Read as i32),
        timestamp: timestamps.to_vec(),
    };
    let now = crate::model::now_ms() as u64;
    manager
        .to_contact(sid, ContentBody::ReceiptMessage(receipt), now)
        .await
}

/// Read timestamps grouped by sender. Our own messages need no receipt.
pub(super) fn receipts_by_sender(receipts: &[Receipt]) -> BTreeMap<String, Vec<u64>> {
    let mut by_sender: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for r in receipts {
        if r.sender_id == ME {
            continue;
        }
        by_sender
            .entry(r.sender_id.clone())
            .or_default()
            .push(r.ts as u64);
    }
    by_sender
}

/// The read sync for our other devices. It addresses senders by ACI, so it leaves PNIs out.
pub(super) fn read_syncs(by_sender: &BTreeMap<String, Vec<u64>>) -> Vec<sync_message::Read> {
    by_sender
        .iter()
        .filter(|(sender, _)| !sender.starts_with("PNI:"))
        .flat_map(|(sender, timestamps)| {
            timestamps.iter().map(move |ts| sync_message::Read {
                sender_aci: Some(sender.clone()),
                sender_aci_binary: ServiceId::parse_from_service_id_string(sender)
                    .map(|sid| sid.raw_uuid().as_bytes().to_vec()),
                timestamp: Some(*ts),
            })
        })
        .collect()
}

/// The sent timestamp for a queued send. Signal names a message by it. So the key of the
/// outbox (the enqueue time) makes a send that repeats after a timeout the same message, not a
/// second one. A key of 0 (direct calls, tests) means now.
pub(super) fn sent_at(key: i64) -> u64 {
    u64::try_from(key)
        .ok()
        .filter(|k| *k > 0)
        .unwrap_or_else(|| crate::model::now_ms() as u64)
}

/// A text, or the caption of `attachments`, sent at the key of `text` and echoed as ours.
pub(super) async fn send(
    manager: &mut impl Transport,
    ctx: &AdapterContext,
    text: SendText,
    attachments: Vec<AttachmentPointer>,
) -> Result<()> {
    let echo = deliver(manager, ctx, text, attachments).await?;
    ctx.emit(echo).await;
    Ok(())
}

/// Send as [`send`] does and return the echo, so a file send can add what the pointers do not
/// carry.
async fn deliver(
    manager: &mut impl Transport,
    ctx: &AdapterContext,
    text: SendText,
    attachments: Vec<AttachmentPointer>,
) -> Result<Event> {
    let ts = sent_at(text.key);
    let SendText {
        conv,
        body,
        reply_to,
        ..
    } = text;
    let thread = thread_of(&conv)?;
    let quote = quote_of(reply_to.as_deref());
    let group_v2 = group_context(manager.contents(), &thread).await;
    let dm = text_message(&body, attachments.clone(), ts, quote, group_v2);
    send_body(manager, &thread, dm, ts).await?;
    Ok(sent_echo(
        &ctx.account,
        &conv,
        ts,
        body,
        reply_to,
        &attachments,
    ))
}

/// A text (or caption with attachments) sent at `ts`. An empty body is no body.
pub(super) fn text_message(
    body: &str,
    attachments: Vec<AttachmentPointer>,
    ts: u64,
    quote: Option<data_message::Quote>,
    group_v2: Option<GroupContextV2>,
) -> DataMessage {
    DataMessage {
        body: if body.is_empty() {
            None
        } else {
            Some(body.to_owned())
        },
        attachments,
        timestamp: Some(ts),
        quote,
        group_v2,
        ..Default::default()
    }
}

/// Our sent message as the store keeps it, under the id that the network will echo back.
pub(super) fn sent_echo(
    account: &str,
    conv: &ConvId,
    ts: u64,
    body: String,
    reply_to: Option<String>,
    attachments: &[AttachmentPointer],
) -> Event {
    let id = message_id(account, &conv.remote, ts);
    let atts = attachments
        .iter()
        .enumerate()
        .map(|(i, ap)| media::from_pointer(common::attachment_id(&id, i), ap))
        .collect::<Vec<_>>();
    Event::Message(Message::own(
        conv.clone(),
        id,
        ts as i64,
        body,
        reply_to,
        atts,
    ))
}

/// Group messages must carry the group context. presage only fans the message out to the
/// members. Without it, recipients see a 1:1 message, and our own devices discard the sync
/// transcript.
pub(super) async fn group_context(store: &SqliteStore, thread: &Thread) -> Option<GroupContextV2> {
    let Thread::Group(key) = thread else {
        return None;
    };
    let revision = store
        .group(*key)
        .await
        .ok()
        .flatten()
        .map_or(0, |g| g.revision);
    Some(GroupContextV2 {
        master_key: Some(key.to_vec()),
        revision: Some(revision),
        ..Default::default()
    })
}

/// One content body to whoever is behind `thread`: the contact, or every group member.
async fn send_body(
    manager: &mut impl Transport,
    thread: &Thread,
    body: impl Into<ContentBody>,
    ts: u64,
) -> Result<()> {
    match thread {
        Thread::Contact(sid) => manager.to_contact(*sid, body.into(), ts).await?,
        Thread::Group(key) => manager.to_group(key, body.into(), ts).await?,
    }
    Ok(())
}

/// The quote for a reply. Signal addresses the quoted message by its sent timestamp, which is
/// the network id at the end of our message id.
pub(super) fn quote_of(reply_to: Option<&str>) -> Option<data_message::Quote> {
    reply_to
        .and_then(common::network_id)
        .and_then(|s| s.parse::<u64>().ok())
        .map(|qid| data_message::Quote {
            id: Some(qid),
            ..Default::default()
        })
}

/// Upload first, then send the pointers as one message with the caption as body.
pub(super) async fn send_file(
    manager: &mut impl Transport,
    ctx: &AdapterContext,
    file: SendFile,
) -> Result<()> {
    // A conversation that we can never send to must not cost an upload first.
    thread_of(&file.conv)?;
    let voice = common::voice_send(&file.path, file.voice, Container::Mp4, "signal").await;
    let pointers = manager.upload(&file.path, voice.is_some()).await?;
    let text = SendText {
        conv: file.conv,
        body: file.caption.unwrap_or_default(),
        reply_to: file.reply_to,
        key: file.key,
    };
    let echo = deliver(manager, ctx, text, pointers).await?;
    ctx.emit(with_duration(echo, voice.as_ref())).await;
    Ok(())
}

/// The echo of a voice note with its duration, which the pointer does not carry, so the chat
/// shows the length at once.
pub(super) fn with_duration(mut echo: Event, voice: Option<&VoiceInfo>) -> Event {
    let duration_ms = voice.map(|v| v.duration_ms).filter(|&ms| ms > 0);
    if let (Event::Message(message), Some(ms)) = (&mut echo, duration_ms) {
        for attachment in &mut message.attachments {
            attachment.duration_ms = Some(ms);
        }
    }
    echo
}

/// Tell our own devices about a message-request action on `conv`, as a tap in the app does.
/// `Block` blocks the contact or group on the primary device. `Accept` lifts a block. A
/// linked device has no other way to block. The primary applies it to the whole account.
pub(super) async fn message_request(
    manager: &mut impl Transport,
    me: Uuid,
    conv: &ConvId,
    action: message_request_response::Type,
) -> Result<()> {
    let response = match thread_of(conv)? {
        Thread::Contact(ServiceId::Aci(aci)) => {
            let uuid: Uuid = aci.into();
            MessageRequestResponse {
                thread_aci: Some(uuid.to_string()),
                thread_aci_binary: Some(uuid.into_bytes().to_vec()),
                group_id: None,
                r#type: Some(action.into()),
            }
        }
        Thread::Contact(ServiceId::Pni(_)) => {
            return Err(permanent(anyhow!(
                "a contact known only by phone number identity cannot be blocked from here"
            )));
        }
        Thread::Group(key) => MessageRequestResponse {
            thread_aci: None,
            thread_aci_binary: None,
            group_id: Some(group_identifier(&key)),
            r#type: Some(action.into()),
        },
    };
    let sync = SyncMessage {
        content: Some(sync_message::Content::MessageRequestResponse(response)),
        ..Default::default()
    };
    let now = crate::model::now_ms() as u64;
    manager
        .to_contact(
            ServiceId::Aci(me.into()),
            ContentBody::SynchronizeMessage(sync),
            now,
        )
        .await
}

/// Tell our own devices to delete `conv` for us, as a delete in the app does. The `DeleteForMe`
/// sync names the conversation and its newest messages (author and sent timestamp), so the
/// devices find how far to delete. The other members keep their copy. presage applies no such
/// sync, so this builds it by hand like the read sync. Without a message to name, the function
/// sends nothing, and the answer is `false`.
pub(super) async fn delete_for_me(
    manager: &mut impl Transport,
    me: Uuid,
    conv: &ConvId,
    newest: &[Message],
) -> Result<bool> {
    let messages: Vec<AddressableMessage> =
        newest.iter().filter_map(|m| addressable(me, m)).collect();
    if messages.is_empty() {
        return Ok(false);
    }
    let delete = delete_for_me::ConversationDelete {
        conversation: Some(conversation_identifier(conv)?),
        most_recent_messages: messages.clone(),
        is_full_delete: Some(true),
        most_recent_non_expiring_messages: messages,
    };
    let sync = SyncMessage {
        content: Some(sync_message::Content::DeleteForMe(DeleteForMe {
            conversation_deletes: vec![delete],
            ..Default::default()
        })),
        ..Default::default()
    };
    let now = crate::model::now_ms() as u64;
    manager
        .to_contact(
            ServiceId::Aci(me.into()),
            ContentBody::SynchronizeMessage(sync),
            now,
        )
        .await
        .map(|()| true)
}

/// The conversation as syncs name it: the contact's service id, or the group identifier.
fn conversation_identifier(conv: &ConvId) -> Result<ConversationIdentifier> {
    let identifier = match thread_of(conv)? {
        Thread::Contact(sid) => {
            conversation_identifier::Identifier::ThreadServiceId(sid.service_id_string())
        }
        Thread::Group(key) => {
            conversation_identifier::Identifier::ThreadGroupId(group_identifier(&key))
        }
    };
    Ok(ConversationIdentifier {
        identifier: Some(identifier),
    })
}

/// A stored message as Signal addresses it: its author's service id and its sent timestamp.
fn addressable(me: Uuid, m: &Message) -> Option<AddressableMessage> {
    let sent = target_timestamp(&m.id).ok()?;
    let author = if m.from_me {
        me.to_string()
    } else {
        m.sender_id.clone()
    };
    Some(AddressableMessage {
        author: Some(addressable_message::Author::AuthorServiceId(author)),
        sent_timestamp: Some(sent),
    })
}

/// The group identifier that Signal names a group by in syncs, derived from its master key.
fn group_identifier(master_key: &[u8; 32]) -> Vec<u8> {
    GroupSecretParams::derive_from_master_key(GroupMasterKey::new(*master_key))
        .get_group_identifier()
        .to_vec()
}

/// The sent timestamp that a reaction, edit or delete addresses: the network id at the end of
/// our message id. Anything else is a wrong id and not worth a retry.
pub(super) fn target_timestamp(message_id: &str) -> Result<u64> {
    common::network_id(message_id)
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| permanent(anyhow!("not a Signal message id: {message_id}")))
}

/// The thread behind a conversation. A remote that is no Signal thread is a permanent error.
fn thread_of(conv: &ConvId) -> Result<Thread> {
    parse_remote(&conv.remote).map_err(permanent)
}

/// Who wrote the message at `target`. The presage store comes first (our own messages carry
/// our ACI there), else `sender_id`, the stored author that the daemon names (`ME` for ours). A
/// new link starts an empty presage store, and the daemon keeps the older messages. Signal
/// rejects reactions and votes without an author. A store error stays an error, so the outbox
/// tries again.
pub(super) async fn stored_author(
    store: &SqliteStore,
    thread: &Thread,
    target: u64,
    sender_id: Option<&str>,
    me: Uuid,
) -> Result<ServiceId> {
    if let Some(content) = store.message(thread, target).await? {
        return Ok(content.metadata.sender);
    }
    match sender_id {
        Some(ME) => Some(ServiceId::Aci(me.into())),
        Some(id) => ServiceId::parse_from_service_id_string(id),
        None => None,
    }
    .ok_or_else(|| {
        permanent(anyhow!(
            "message {target} is not in the Signal store and has no known author"
        ))
    })
}

/// A reaction on the message of `author` sent at `target`. `remove` takes an earlier one back.
pub(super) fn reaction_of(
    target: u64,
    author: &ServiceId,
    emoji: &str,
    remove: bool,
    group_v2: Option<GroupContextV2>,
) -> DataMessage {
    DataMessage {
        reaction: Some(data_message::Reaction {
            emoji: Some(emoji.to_owned()),
            remove: Some(remove),
            target_author_aci: Some(author.raw_uuid().to_string()),
            target_author_aci_binary: Some(author.raw_uuid().as_bytes().to_vec()),
            target_sent_timestamp: Some(target),
        }),
        group_v2,
        ..Default::default()
    }
}

/// Our vote on the poll of `author` sent at `target`. No options take the vote back. Clients
/// without polls must not show it as an empty message, so it requires the poll protocol.
pub(super) fn vote_of(
    target: u64,
    author: &ServiceId,
    options: Vec<u32>,
    count: u32,
    group_v2: Option<GroupContextV2>,
) -> DataMessage {
    DataMessage {
        poll_vote: Some(data_message::PollVote {
            target_author_aci_binary: Some(author.raw_uuid().as_bytes().to_vec()),
            target_sent_timestamp: Some(target),
            option_indexes: options,
            vote_count: Some(count),
        }),
        required_protocol_version: Some(data_message::ProtocolVersion::Polls as u32),
        group_v2,
        ..Default::default()
    }
}

/// Delete for everyone of our message sent at `target`.
pub(super) fn deletion_of(target: u64, group_v2: Option<GroupContextV2>) -> DataMessage {
    DataMessage {
        delete: Some(data_message::Delete {
            target_sent_timestamp: Some(target),
        }),
        group_v2,
        ..Default::default()
    }
}

/// The new text for our message sent at `target`. `now` becomes the edit time on every device.
pub(super) fn edit_of(
    target: u64,
    body: &str,
    now: u64,
    group_v2: Option<GroupContextV2>,
) -> EditMessage {
    EditMessage {
        target_sent_timestamp: Some(target),
        data_message: Some(DataMessage {
            body: Some(body.to_owned()),
            timestamp: Some(now),
            group_v2,
            ..Default::default()
        }),
    }
}

/// Send a reaction to the author of the target and echo it as ours.
pub(super) async fn react(
    manager: &mut impl Transport,
    ctx: &AdapterContext,
    me: Uuid,
    reaction: React,
) -> Result<()> {
    let React {
        conv,
        message_id,
        sender_id,
        emoji,
        remove,
    } = reaction;
    let thread = thread_of(&conv)?;
    let target = target_timestamp(&message_id)?;
    let author = stored_author(manager.contents(), &thread, target, Some(&sender_id), me).await?;
    let group_v2 = group_context(manager.contents(), &thread).await;
    let now = crate::model::now_ms() as u64;
    let dm = reaction_of(target, &author, &emoji, remove, group_v2);
    send_body(manager, &thread, dm, now).await?;
    ctx.emit(Event::own_reaction(
        conv, message_id, emoji, remove, now as i64,
    ))
    .await;
    Ok(())
}

/// Send our vote to the chat of the poll and echo it as ours.
pub(super) async fn vote(
    manager: &mut impl Transport,
    ctx: &AdapterContext,
    me: Uuid,
    vote: Vote,
) -> Result<()> {
    let Vote {
        conv,
        message_id,
        sender_id,
        options,
        count,
    } = vote;
    let thread = thread_of(&conv)?;
    let target = target_timestamp(&message_id)?;
    let author = stored_author(manager.contents(), &thread, target, Some(&sender_id), me).await?;
    let group_v2 = group_context(manager.contents(), &thread).await;
    let now = crate::model::now_ms() as u64;
    let dm = vote_of(target, &author, options.clone(), count, group_v2);
    send_body(manager, &thread, dm, now).await?;
    ctx.emit(Event::own_vote(
        conv, message_id, options, count, now as i64,
    ))
    .await;
    Ok(())
}

/// Send an edit of our message. Echo it in the shape of an incoming edit.
pub(super) async fn edit(
    manager: &mut impl Transport,
    ctx: &AdapterContext,
    me: Uuid,
    conv: ConvId,
    message_id: String,
    body: String,
) -> Result<()> {
    let thread = thread_of(&conv)?;
    let target = target_timestamp(&message_id)?;
    let group_v2 = group_context(manager.contents(), &thread).await;
    let now = crate::model::now_ms() as u64;
    let edit = edit_of(target, &body, now, group_v2);
    send_body(manager, &thread, edit.clone(), now).await?;
    for event in edit_echo(ctx, me, &conv, target, now, &edit) {
        ctx.emit(event).await;
    }
    Ok(())
}

/// Our edit in the same shape an incoming edit takes, so the store treats both alike.
pub(super) fn edit_echo(
    ctx: &AdapterContext,
    me: Uuid,
    conv: &ConvId,
    target: u64,
    now: u64,
    edit: &EditMessage,
) -> Vec<Event> {
    let me_sid = ServiceId::Aci(me.into());
    let own = convert::Incoming {
        conv,
        remote: &conv.remote,
        sent: now,
        ts: now,
        from_me: true,
        sender: ME,
        sender_sid: &me_sid,
        live: true,
    };
    edit.data_message
        .as_ref()
        .map_or_else(Vec::new, |dm| convert::edit_message(ctx, own, target, dm))
}

/// Delete our message for everyone. Then echo the tombstone.
pub(super) async fn delete(
    manager: &mut impl Transport,
    ctx: &AdapterContext,
    conv: ConvId,
    message_id: String,
) -> Result<()> {
    let thread = thread_of(&conv)?;
    let target = target_timestamp(&message_id)?;
    let group_v2 = group_context(manager.contents(), &thread).await;
    let now = crate::model::now_ms() as u64;
    send_body(manager, &thread, deletion_of(target, group_v2), now).await?;
    ctx.emit(Event::own_tombstone(conv, message_id, target as i64))
        .await;
    Ok(())
}
