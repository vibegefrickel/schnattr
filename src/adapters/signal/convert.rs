//! presage content -> schnattr events: messages, edits, deletes, reactions, polls, receipts.

use std::collections::HashMap;

use presage::{
    libsignal_service::{
        content::{Content, ContentBody, DataMessage},
        prelude::Uuid,
        proto::{
            BodyRange, EditMessage, ReceiptMessage, SyncMessage,
            body_range::AssociatedValue,
            receipt_message,
            sync_message::{Content as SyncContent, Sent},
        },
        protocol::ServiceId,
    },
    store::{ContentExt, ContentsStore, Thread},
};

use super::{
    Mgr,
    ids::{self, thread_remote},
    media::{attachment, long_text, long_text_pointer, sticker_pointer},
    names::{Names, describe_thread},
    send::stored_author,
    updates::read_events,
};
use crate::{
    adapter::{AdapterContext, Event},
    adapters::common::{self, is_placeholder, message_id},
    model::{Author, ConvId, Delivery, ME, Message, MsgKind, Poll, PollVote, Reaction},
};

/// The account side of each conversion: the presage manager, the channel to the daemon, the
/// name cache and our ACI.
#[derive(Clone, Copy)]
pub(super) struct Account<'a> {
    pub(super) manager: &'a Mgr,
    pub(super) ctx: &'a AdapterContext,
    pub(super) names: &'a Names,
    pub(super) me: Uuid,
}

/// What every part of one received content shares: where it goes and who sent it.
#[derive(Clone, Copy)]
pub(super) struct Incoming<'a> {
    pub(super) conv: &'a ConvId,
    pub(super) remote: &'a str,
    /// The sent timestamp from the sender's clock. Signal names the message by it, so it is
    /// the network id in our message id.
    pub(super) sent: u64,
    /// The sent timestamp with a cap of one day into the future. It orders chats and read markers.
    pub(super) ts: u64,
    pub(super) from_me: bool,
    pub(super) sender: &'a str,
    pub(super) sender_sid: &'a ServiceId,
    pub(super) live: bool,
}

impl Incoming<'_> {
    fn author(&self) -> Author {
        Author::of(
            self.from_me,
            self.sender,
            self.sender_sid.service_id_string(),
        )
    }
}

/// The `DataMessage` carried by an incoming body or a sync transcript of our own send.
const fn data_message_of(body: &ContentBody) -> Option<&DataMessage> {
    match body {
        ContentBody::DataMessage(dm) => Some(dm),
        ContentBody::SynchronizeMessage(SyncMessage {
            content: Some(SyncContent::Sent(sent)),
            ..
        }) => sent.message.as_ref(),
        _ => None,
    }
}

/// Turn one received content into events, plus the conversation of a thread seen first.
pub(super) async fn convert(
    account: Account<'_>,
    content: &Content,
    live: bool,
    stored_in: Option<&Thread>,
) -> Vec<Event> {
    let Account {
        manager,
        ctx,
        names,
        me,
    } = account;
    // Messages that we read back from the store carry the thread that presage saved them under.
    // If we derive the thread from the content, our own sent messages go under a thread with
    // ourselves.
    let thread = match stored_in {
        Some(t) => t.clone(),
        None => match Thread::try_from(content) {
            Ok(t) => t,
            Err(_) => return vec![],
        },
    };

    // Reads on our other devices (the phone) move the local marker. They arrive as sync
    // messages that presage files under a thread with ourselves, so this code handles them first.
    if let ContentBody::SynchronizeMessage(SyncMessage { read, .. }) = &content.body
        && !read.is_empty()
    {
        return read_events(manager, ctx, read).await;
    }
    // A thread with ourselves (Note to Self) is out of scope. If we announce it, an empty
    // "me" chat goes into the list.
    if matches!(&thread, Thread::Contact(sid) if sid.raw_uuid() == me) {
        return vec![];
    }
    let remote = thread_remote(&thread);
    let conv = ConvId::new(ctx.account.clone(), remote.clone());
    let sender_sid = content.metadata.sender;
    let sender = names.resolve(manager, ctx, &sender_sid, me).await;

    // A group change (title, picture, members) announces the group again, so the TUI shows the
    // new metadata at once. A failed fetch keeps the stored group (`upsert_group`). Only live
    // traffic does this, so the start-up replay announces no duplicate conversations.
    if live
        && let Some(dm) = data_message_of(&content.body)
        && let Some(group) = &dm.group_v2
        && group.group_change.is_some()
    {
        names.forget_thread(&remote);
    }

    let sent = content.timestamp();
    let incoming = Incoming {
        conv: &conv,
        remote: &remote,
        sent,
        ts: sender_timestamp(sent),
        from_me: sender_sid.raw_uuid() == me,
        sender: &sender,
        sender_sid: &sender_sid,
        live,
    };
    let events = match &content.body {
        ContentBody::DataMessage(dm) => data_message(account, &thread, incoming, dm).await,
        ContentBody::SynchronizeMessage(SyncMessage {
            content: Some(SyncContent::Sent(sent)),
            ..
        }) => transcript(account, &thread, incoming, sent).await,
        ContentBody::EditMessage(em) => edit(account, &thread, incoming, em).await,
        ContentBody::ReceiptMessage(receipt) => receipts(account, receipt).await,
        _ => vec![],
    };
    // A contact gets a chat only with a message. Group members who are not our contacts send
    // their receipts, typing and sender keys to us directly. The phone shows no chat for them.
    let wanted = !matches!(thread, Thread::Contact(_))
        || events.iter().any(|e| matches!(e, Event::Message(_)));
    let mut out = Vec::new();
    if wanted && names.announce(&remote) {
        out.push(Event::Conversation(
            describe_thread(manager, ctx, names, me, &thread).await,
        ));
    }
    out.extend(events);
    out
}

/// A transcript of what we sent from another device: our own message or edit.
async fn transcript(
    account: Account<'_>,
    thread: &Thread,
    incoming: Incoming<'_>,
    sent: &Sent,
) -> Vec<Event> {
    let at = sent.timestamp.unwrap_or(incoming.sent);
    let own = Incoming {
        sent: at,
        ts: sender_timestamp(at),
        from_me: true,
        sender: ME,
        ..incoming
    };
    if let Some(dm) = &sent.message {
        data_message(account, thread, own, dm).await
    } else if let Some(em) = &sent.edit_message {
        edit(account, thread, own, em).await
    } else {
        vec![]
    }
}

/// An edit that names its target and carries the new text. Other edits give no event.
async fn edit(
    account: Account<'_>,
    thread: &Thread,
    incoming: Incoming<'_>,
    em: &EditMessage,
) -> Vec<Event> {
    match (em.target_sent_timestamp, &em.data_message) {
        (Some(target), Some(dm)) if by_author(account, thread, incoming, target).await => {
            // The edit has its own sent timestamp, so its long text gets its own cache file.
            let id = message_id(&account.ctx.account, incoming.remote, incoming.sent);
            let (body, _) = body_of(account, &id, dm, incoming.live).await;
            edit_message(account.ctx, incoming, target, dm, body)
        }
        _ => vec![],
    }
}

/// Signal clients apply a delete, an edit or a poll close only from the author of its target.
/// So a group member cannot change the message of another. The author comes from the messages
/// that this run converted, else from the presage store. An unknown author passes: the target
/// is from before the link, or presage already deleted it (it stores the nil ACI as its sender).
async fn by_author(
    account: Account<'_>,
    thread: &Thread,
    incoming: Incoming<'_>,
    target: u64,
) -> bool {
    if incoming.from_me {
        return true;
    }
    let author = match account.names.authors.get(incoming.remote, target) {
        Some(author) => Some(author),
        None => stored_author(account.manager.store(), thread, target, None, account.me)
            .await
            .ok()
            .filter(|author| !author.raw_uuid().is_nil()),
    };
    match author {
        Some(author) if author != *incoming.sender_sid => {
            tracing::debug!(
                remote = incoming.remote,
                target,
                "signal: dropped a delete, edit or poll close from a sender who is not the author"
            );
            false
        }
        _ => true,
    }
}

/// Delivery and read receipts for our messages. The adapter discards a receipt for a message
/// that we cannot place (sent before the link, for example). It does not file the receipt under
/// the DM of the sender.
async fn receipts(account: Account<'_>, receipt: &ReceiptMessage) -> Vec<Event> {
    let ReceiptMessage { r#type, timestamp } = receipt;
    let delivery = match receipt_message::Type::try_from(r#type.unwrap_or(0)) {
        Ok(receipt_message::Type::Read | receipt_message::Type::Viewed) => Delivery::Read,
        _ => Delivery::Delivered,
    };
    let me_sid = ServiceId::Aci(account.me.into());
    let mut evs = Vec::new();
    for t in timestamp {
        let Ok(Some(thread)) = account
            .manager
            .store()
            .thread_for_sender_and_timestamp(&me_sid, *t)
            .await
        else {
            continue;
        };
        let remote = thread_remote(&thread);
        evs.push(Event::Receipt {
            conv: ConvId::new(account.ctx.account.clone(), remote.clone()),
            message_id: message_id(&account.ctx.account, &remote, *t),
            delivery: delivery.clone(),
        });
    }
    evs
}

/// A data message from someone, or a sync transcript of ours: a reaction, a delete or a message.
async fn data_message(
    account: Account<'_>,
    thread: &Thread,
    incoming: Incoming<'_>,
    dm: &DataMessage,
) -> Vec<Event> {
    let Account {
        manager,
        ctx,
        names,
        ..
    } = account;
    let Incoming {
        conv,
        remote,
        sent,
        ts,
        from_me,
        sender_sid,
        live,
        ..
    } = incoming;
    if dm.profile_key.is_some() && !from_me {
        // A fresh profile key can unlock the profile name of the sender. Forget placeholder names.
        let key = sender_sid.service_id_string();
        if names.by_id.get(&key).is_none_or(|n| is_placeholder(&n)) {
            names.by_id.forget(&key);
            names.forget_thread(remote);
        }
    }
    if let Some(target) = authored_target(dm)
        && !by_author(account, thread, incoming, target).await
    {
        return vec![];
    }
    if let Some(events) =
        reaction_or_tombstone(ctx, incoming, dm).or_else(|| poll_update(ctx, incoming, dm))
    {
        return events;
    }
    if is_silent(dm) {
        return vec![];
    }
    names.authors.remember(remote, sent, *sender_sid);
    let id = message_id(&ctx.account, remote, sent);
    let (body, long_text) = body_of(account, &id, dm, live).await;
    let mut attachments = Vec::new();
    for (i, ap) in dm.attachments.iter().enumerate() {
        if Some(i) == long_text {
            continue;
        }
        attachments.push(attachment(manager, ctx, &id, i, ap, live).await);
    }
    if let Some((ap, animated)) = sticker_pointer(dm) {
        let index = dm.attachments.len();
        let mut sticker = attachment(manager, ctx, &id, index, &ap, live).await;
        sticker.animated |= animated;
        attachments.push(sticker);
    }
    let author = incoming.author();
    vec![Event::Message(Message {
        reply_to: quote_id(ctx, remote, dm),
        attachments,
        poll: poll_of(dm),
        ..Message::new(
            id,
            conv.clone(),
            ids::stored_ts(ts),
            author,
            kind_of(dm),
            body,
        )
    })]
}

/// The text of a message: the question of a poll, the full text of a long message, else the
/// body, with the names of its mentions. With the full text comes the position of the long-text
/// attachment, which the message then does not show as a file. When its fetch fails, the cut
/// body and the file stay.
async fn body_of(
    account: Account<'_>,
    id: &str,
    dm: &DataMessage,
    live: bool,
) -> (String, Option<usize>) {
    if let Some(poll) = &dm.poll_create {
        return (poll.question.clone().unwrap_or_default(), None);
    }
    let (text, index) = match long_text_pointer(dm) {
        Some((index, ap)) => {
            match long_text(account.manager, account.ctx, id, index, ap, live).await {
                Some(text) => (text, Some(index)),
                None => (dm.body.clone().unwrap_or_default(), None),
            }
        }
        None => (dm.body.clone().unwrap_or_default(), None),
    };
    (with_mentions(account, dm, text).await, index)
}

/// Signal puts U+FFFC where a mention stands and names the person in a body range. So the
/// text gets "@name" there, as on the phone.
async fn with_mentions(account: Account<'_>, dm: &DataMessage, text: String) -> String {
    let spans = mention_spans(
        &text,
        dm.body_ranges.iter().filter_map(mention_of).collect(),
    );
    if spans.is_empty() {
        return text;
    }
    let mut names: HashMap<ServiceId, String> = HashMap::new();
    let mut mentions = Vec::with_capacity(spans.len());
    for (byte, sid) in spans {
        let name = if let Some(name) = names.get(&sid) {
            name.clone()
        } else {
            let name = account
                .names
                .mention_name(account.manager, account.ctx, &sid, account.me)
                .await;
            names.insert(sid, name.clone());
            name
        };
        mentions.push((byte, name));
    }
    splice_mentions(&text, mentions)
}

/// The most mentions that one message names. A forged message can carry thousands of ranges,
/// and the import converts each message again at every start.
const MAX_MENTIONS: usize = 100;

/// The byte offset and the person of each mention range that covers exactly one U+FFFC of
/// `text`, in text order, at most `MAX_MENTIONS`. The ranges count UTF-16 units, so one pass
/// over the text maps the sorted starts to bytes.
fn mention_spans(
    text: &str,
    mut ranges: Vec<(usize, usize, ServiceId)>,
) -> Vec<(usize, ServiceId)> {
    ranges.retain(|r| r.1 == 1);
    ranges.sort_by_key(|r| r.0);
    ranges.dedup_by_key(|r| r.0);
    let mut ranges = ranges.into_iter().peekable();
    let mut spans = Vec::new();
    let mut unit = 0;
    for (byte, c) in text.char_indices() {
        while ranges.next_if(|r| r.0 < unit).is_some() {}
        if ranges.peek().is_none() || spans.len() == MAX_MENTIONS {
            break;
        }
        if c == '\u{FFFC}'
            && let Some((_, _, sid)) = ranges.next_if(|r| r.0 == unit)
        {
            spans.push((byte, sid));
        }
        unit += c.len_utf16();
    }
    spans
}

/// The UTF-16 range and the person of a mention. Current apps send the binary ACI, older apps
/// the string.
fn mention_of(range: &BodyRange) -> Option<(usize, usize, ServiceId)> {
    let sid = match range.associated_value.as_ref()? {
        AssociatedValue::MentionAciBinary(bytes) => {
            ServiceId::Aci(Uuid::from_slice(bytes).ok()?.into())
        }
        AssociatedValue::MentionAci(aci) => ServiceId::parse_from_service_id_string(aci)?,
        AssociatedValue::Style(_) => return None,
    };
    Some((range.start? as usize, range.length? as usize, sid))
}

/// Put "@name" over the U+FFFC at each byte offset of `mentions`, which come in text order.
fn splice_mentions(text: &str, mentions: Vec<(usize, String)>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (from, name) in mentions {
        out.push_str(text.get(done..from).unwrap_or_default());
        out.push('@');
        out.push_str(&name);
        done = from + '\u{FFFC}'.len_utf8();
    }
    out.push_str(text.get(done..).unwrap_or_default());
    out
}

/// Reactions and deletes address an earlier message. They need neither names nor attachments.
/// If `dm` is neither, the result is `None`. If `dm` is one without a target, the result is an
/// empty vector.
pub(super) fn reaction_or_tombstone(
    ctx: &AdapterContext,
    incoming: Incoming<'_>,
    dm: &DataMessage,
) -> Option<Vec<Event>> {
    if let Some(reaction) = &dm.reaction {
        let Some(target) = reaction.target_sent_timestamp else {
            return Some(vec![]);
        };
        return Some(vec![Event::Reaction {
            conv: incoming.conv.clone(),
            message_id: message_id(&ctx.account, incoming.remote, target),
            reaction: Reaction::new(
                reaction.emoji.clone().unwrap_or_default(),
                incoming.author(),
                ids::stored_ts(incoming.ts),
            ),
            removed: reaction.remove.unwrap_or(false),
        }]);
    }
    let del = dm.delete.as_ref()?;
    let Some(target) = del.target_sent_timestamp else {
        return Some(vec![]);
    };
    Some(vec![Event::Message(Message::tombstone(
        message_id(&ctx.account, incoming.remote, target),
        incoming.conv.clone(),
        ids::stored_ts(target),
        incoming.author(),
    ))])
}

/// The target of a delete or a poll close: both apply only from the author of the target. A
/// reaction comes first, as `reaction_or_tombstone` takes it first.
const fn authored_target(dm: &DataMessage) -> Option<u64> {
    if dm.reaction.is_some() {
        return None;
    }
    match (&dm.delete, &dm.poll_terminate) {
        (Some(delete), _) => delete.target_sent_timestamp,
        (None, Some(close)) => close.target_sent_timestamp,
        (None, None) => None,
    }
}

/// Votes and closes address an earlier poll, as reactions address a message. If `dm` is
/// neither, the result is `None`. If `dm` is one without a target, the result is an empty
/// vector.
fn poll_update(
    ctx: &AdapterContext,
    incoming: Incoming<'_>,
    dm: &DataMessage,
) -> Option<Vec<Event>> {
    let target_id = |target| message_id(&ctx.account, incoming.remote, target);
    if let Some(vote) = &dm.poll_vote {
        let Some(target) = vote.target_sent_timestamp else {
            return Some(vec![]);
        };
        return Some(vec![Event::PollVote {
            conv: incoming.conv.clone(),
            message_id: target_id(target),
            vote: PollVote::new(
                incoming.author(),
                vote.option_indexes.clone(),
                vote.vote_count.unwrap_or(0),
                ids::stored_ts(incoming.ts),
            ),
        }]);
    }
    let close = dm.poll_terminate.as_ref()?;
    Some(
        close
            .target_sent_timestamp
            .map(|target| Event::PollClosed {
                conv: incoming.conv.clone(),
                message_id: target_id(target),
            })
            .into_iter()
            .collect(),
    )
}

/// The options of a new poll, open and without votes.
fn poll_of(dm: &DataMessage) -> Option<Poll> {
    dm.poll_create
        .as_ref()
        .map(|poll| Poll::new(poll.options.clone(), poll.allow_multiple.unwrap_or(false)))
}

/// A data message with nothing to show: profile key updates, expiration timer changes and
/// similar.
pub(super) fn is_silent(dm: &DataMessage) -> bool {
    dm.body.as_deref().is_none_or(str::is_empty)
        && dm.attachments.is_empty()
        && dm.sticker.is_none()
        && dm.poll_create.is_none()
}

/// Polls, stickers, media without a caption and texts show differently in the TUI.
pub(super) fn kind_of(dm: &DataMessage) -> MsgKind {
    if dm.poll_create.is_some() {
        MsgKind::Poll
    } else if dm.sticker.is_some() {
        MsgKind::Sticker
    } else if dm.body.as_deref().is_none_or(str::is_empty) {
        MsgKind::Media
    } else {
        MsgKind::Text
    }
}

/// If the message is a reply, the id of the quoted message.
pub(super) fn quote_id(ctx: &AdapterContext, remote: &str, dm: &DataMessage) -> Option<String> {
    dm.quote
        .as_ref()
        .and_then(|q| q.id)
        .map(|qid| message_id(&ctx.account, remote, qid))
}

/// An edit as the message it replaces: the id of the target, the edit time and `body`, the
/// text that [`body_of`] gave.
pub(super) fn edit_message(
    ctx: &AdapterContext,
    incoming: Incoming<'_>,
    target: u64,
    dm: &DataMessage,
    body: String,
) -> Vec<Event> {
    let id = message_id(&ctx.account, incoming.remote, target);
    let author = incoming.author();
    vec![Event::Message(Message {
        edited_at: Some(ids::stored_ts(sender_timestamp(dm.timestamp.unwrap_or(0)))),
        ..Message::new(
            id,
            incoming.conv.clone(),
            ids::stored_ts(sender_timestamp(target)),
            author,
            MsgKind::Text,
            body,
        )
    })]
}

/// The envelope timestamp is the clock of the sender. This function clamps a crafted one far in
/// the future before it orders chats and read markers. The message id keeps the raw value.
fn sender_timestamp(ts: u64) -> u64 {
    let clamped = common::clamp_future(i64::try_from(ts).unwrap_or(i64::MAX));
    u64::try_from(clamped).unwrap_or(0)
}
