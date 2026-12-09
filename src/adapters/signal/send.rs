//! The transport of outgoing messages, the builders of messages (with group context and quotes),
//! reactions, poll votes, edits and deletes, plus read receipts and the read sync for our own other
//! devices.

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
            AttachmentPointer, BodyRange, EditMessage, ReceiptMessage, SyncMessage,
            body_range::AssociatedValue, data_message, receipt_message, sync_message,
        },
        protocol::ServiceId,
    },
    store::{ContentsStore, Thread},
};
use presage_store_sqlite::SqliteStore;
use tokio::sync::Mutex;

use super::{Mgr, convert, ids, media};
use crate::{
    adapter::{AdapterContext, Event, is_permanent, permanent},
    adapters::common::{self, VoiceInfo, message_id},
    model::{Attachment, ConvId, ME, Mention, Message, Receipt, redact},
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
        self.send_message(sid, body, ts)
            .await
            .map(drop)
            .map_err(refusal)
    }

    async fn to_group(&mut self, key: &[u8; 32], body: ContentBody, ts: u64) -> Result<()> {
        self.send_message_to_group(key, body, ts).await?;
        Ok(())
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
        let now = ids::now_ts();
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
    let now = ids::now_ts();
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
            .push(sent_ts(r));
    }
    by_sender
}

/// Signal names a message by its raw sent time, which our id keeps. The stored `ts` can be
/// clamped, so it serves only an id without that time.
fn sent_ts(r: &Receipt) -> u64 {
    common::network_id(&r.message_id)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_else(|| ids::signal_ts(r.ts))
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
        .unwrap_or_else(ids::now_ts)
}

/// A text (or caption with attachments) sent at `ts`. An empty body is no body. Each mention
/// becomes a Signal mention, so the phone of the member shows and notifies it.
pub(super) fn text_message(
    body: &str,
    mentions: &[Mention],
    attachments: Vec<AttachmentPointer>,
    ts: u64,
    quote: Option<data_message::Quote>,
    group_v2: Option<GroupContextV2>,
) -> DataMessage {
    let (body, body_ranges) = with_mention_ranges(body, mentions);
    DataMessage {
        required_protocol_version: (!body_ranges.is_empty())
            .then_some(data_message::ProtocolVersion::Mentions as u32),
        body: (!body.is_empty()).then_some(body),
        body_ranges,
        attachments,
        timestamp: Some(ts),
        quote,
        group_v2,
        ..Default::default()
    }
}

/// The body as Signal sends it: U+FFFC in place of each "@name" of an ACI, and one body range per
/// mention, in UTF-16 units. A mention that does not fit the body or names no ACI stays text.
fn with_mention_ranges(body: &str, mentions: &[Mention]) -> (String, Vec<BodyRange>) {
    let mut text = String::with_capacity(body.len());
    let mut ranges = Vec::new();
    let mut done = 0;
    for mention in mentions {
        let end = mention.at + 1 + mention.member.name.len();
        let named = body
            .get(mention.at..end)
            .and_then(|s| s.strip_prefix('@'))
            .is_some_and(|name| name == mention.member.name);
        if mention.at < done || !named {
            continue;
        }
        let Some(ServiceId::Aci(aci)) = ServiceId::parse_from_service_id_string(&mention.member.id)
        else {
            continue;
        };
        let Some(before) = body.get(done..mention.at) else {
            continue;
        };
        let units = text.encode_utf16().count() + before.encode_utf16().count();
        let Ok(start) = u32::try_from(units) else {
            continue;
        };
        text.push_str(before);
        text.push('\u{FFFC}');
        ranges.push(BodyRange {
            start: Some(start),
            length: Some(1),
            associated_value: Some(AssociatedValue::MentionAciBinary(
                Uuid::from(aci).as_bytes().to_vec(),
            )),
        });
        done = end;
    }
    text.push_str(body.get(done..).unwrap_or_default());
    (text, ranges)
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
        ids::stored_ts(ts),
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

/// The new text for our message sent at `target`, with its mentions as a send has them. `now`
/// becomes the edit time on every device.
pub(super) fn edit_of(
    target: u64,
    body: &str,
    mentions: &[Mention],
    now: u64,
    group_v2: Option<GroupContextV2>,
) -> EditMessage {
    EditMessage {
        target_sent_timestamp: Some(target),
        data_message: Some(text_message(
            body,
            mentions,
            Vec::new(),
            now,
            None,
            group_v2,
        )),
    }
}

/// Our edit in the same shape an incoming edit takes, so the store treats both alike. The echo
/// keeps `body` with its "@name" text, as a send echo does.
pub(super) fn edit_echo(
    ctx: &AdapterContext,
    me: Uuid,
    conv: &ConvId,
    target: u64,
    now: u64,
    edit: &EditMessage,
    body: String,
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
    edit.data_message.as_ref().map_or_else(Vec::new, |dm| {
        convert::edit_message(ctx, own, target, dm, body)
    })
}
