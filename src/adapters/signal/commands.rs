//! The commands of the Signal adapter: text and file sends, message requests, deletes for us,
//! reactions, poll votes, edits and deletes. They build their messages with the helpers of
//! `send.rs` and send them through a [`Transport`].

use anyhow::{Result, anyhow};
use presage::{
    libsignal_service::{
        content::ContentBody,
        prelude::Uuid,
        proto::{
            AddressableMessage, AttachmentPointer, ConversationIdentifier, SyncMessage,
            addressable_message, conversation_identifier,
            sync_message::{
                self, DeleteForMe, MessageRequestResponse, delete_for_me, message_request_response,
            },
        },
        protocol::ServiceId,
        zkgroup::groups::{GroupMasterKey, GroupSecretParams},
    },
    store::Thread,
};

use super::{
    ids::{self, parse_remote},
    send::{
        Transport, deletion_of, edit_echo, edit_of, group_context, quote_of, reaction_of, sent_at,
        sent_echo, stored_author, text_message, vote_of, with_duration,
    },
};
use crate::{
    adapter::{AdapterContext, Event, React, SendFile, SendText, Vote, permanent},
    adapters::common::{self, Container},
    model::{ConvId, Mention, Message},
};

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
        mentions,
        ..
    } = text;
    let thread = thread_of(&conv)?;
    let quote = quote_of(reply_to.as_deref());
    let group_v2 = group_context(manager.contents(), &thread).await;
    let dm = text_message(&body, &mentions, attachments.clone(), ts, quote, group_v2);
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
        mentions: Vec::new(),
    };
    let echo = deliver(manager, ctx, text, pointers).await?;
    ctx.emit(with_duration(echo, voice.as_ref())).await;
    Ok(())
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
    let now = ids::now_ts();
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
    let now = ids::now_ts();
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
    let now = ids::now_ts();
    let dm = reaction_of(target, &author, &emoji, remove, group_v2);
    send_body(manager, &thread, dm, now).await?;
    ctx.emit(Event::own_reaction(
        conv,
        message_id,
        emoji,
        remove,
        ids::stored_ts(now),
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
    let now = ids::now_ts();
    let dm = vote_of(target, &author, options.clone(), count, group_v2);
    send_body(manager, &thread, dm, now).await?;
    ctx.emit(Event::own_vote(
        conv,
        message_id,
        options,
        count,
        ids::stored_ts(now),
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
    mentions: &[Mention],
) -> Result<()> {
    let thread = thread_of(&conv)?;
    let target = target_timestamp(&message_id)?;
    let group_v2 = group_context(manager.contents(), &thread).await;
    let now = ids::now_ts();
    let edit = edit_of(target, &body, mentions, now, group_v2);
    send_body(manager, &thread, edit.clone(), now).await?;
    for event in edit_echo(ctx, me, &conv, target, now, &edit, body) {
        ctx.emit(event).await;
    }
    Ok(())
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
    let now = ids::now_ts();
    send_body(manager, &thread, deletion_of(target, group_v2), now).await?;
    ctx.emit(Event::own_tombstone(
        conv,
        message_id,
        ids::stored_ts(target),
    ))
    .await;
    Ok(())
}
