//! Actions on a whole chat: block (with the spam report and the delete), unblock, delete for
//! us, mute.

use std::sync::Arc;

use anyhow::{Result, anyhow};
use whatsapp_rust::prelude::*;
use whatsapp_rust::{
    features::{BlockingError, GroupError, SyncActionMessageRange, message_key, message_range},
    spam_report::{SpamFlow, SpamReportRequest},
};

use super::{State, ids::is_group, send::wire_chat};
use crate::{
    adapter::{BlockMessages, permanent},
    adapters::common,
    model::{ConvId, Message, redact},
};

/// Report the newest incoming message as spam, block the sender (or leave the group) and delete
/// the chat on every linked device up to the newest message, so our own later replies go too.
/// A refused report does not stop the block, and once blocked or left a failed delete only
/// costs the cleanup on other devices, so a retry never stalls on it. Answers `false` for a
/// contact `WhatsApp` cannot block (no LID mapping, bots, broadcasts): reported and deleted, the
/// daemon only hides it.
pub(super) async fn block(
    client: &Arc<Client>,
    state: &State,
    conv: &ConvId,
    messages: &BlockMessages,
) -> Result<bool> {
    let jid: Jid = conv
        .remote
        .parse()
        .map_err(|e| permanent(anyhow!("bad WhatsApp chat id {}: {e}", conv.remote)))?;
    let last = messages.last_incoming.as_ref();
    let author = match last {
        Some(m) if is_group(&jid) => state.group_author(client, &jid, &m.id, &m.sender_id).await,
        _ => None,
    };
    if let Some(request) = last.and_then(|m| spam_report(&jid, m, author.clone()))
        && let Err(e) = client.send_spam_report(request).await
    {
        tracing::warn!("whatsapp: report spam {}: {e}", redact(&jid.to_string()));
    }
    let blocked = cut_off(client, &jid).await?;
    // The newest message is either ours (no participant) or that same newest incoming one.
    let range = messages
        .newest
        .as_ref()
        .or(last)
        .and_then(|m| delete_range(&jid, m, author.as_ref()));
    if let Err(e) = client.chat_actions().delete_chat(&jid, true, range).await {
        tracing::warn!("whatsapp: delete chat {}: {e}", redact(&jid.to_string()));
    }
    Ok(blocked)
}

/// Delete the chat for us on every linked device, up to its newest message (in a group named
/// with that message's author as the group addresses it); the others keep their copy, and the
/// pictures saved on the phone stay.
pub(super) async fn delete_chat(
    client: &Arc<Client>,
    state: &State,
    conv: &ConvId,
    newest: Option<&Message>,
) -> Result<()> {
    let jid: Jid = conv
        .remote
        .parse()
        .map_err(|e| permanent(anyhow!("bad WhatsApp chat id {}: {e}", conv.remote)))?;
    let author = match newest {
        Some(m) if is_group(&jid) && !m.from_me => {
            state.group_author(client, &jid, &m.id, &m.sender_id).await
        }
        _ => None,
    };
    let range = newest.and_then(|m| delete_range(&jid, m, author.as_ref()));
    client
        .chat_actions()
        .delete_chat(&jid, false, range)
        .await
        .map_err(|e| anyhow!("delete chat: {e}"))
}

/// Lift a block on a contact; a left group has none to lift.
pub(super) async fn unblock(client: &Arc<Client>, conv: &ConvId) -> Result<bool> {
    let jid: Jid = conv
        .remote
        .parse()
        .map_err(|e| permanent(anyhow!("bad WhatsApp chat id {}: {e}", conv.remote)))?;
    if is_group(&jid) {
        return Ok(false);
    }
    match client.blocking().unblock(&jid).await {
        Ok(()) => Ok(true),
        Err(BlockingError::InvalidJid(why)) => Err(permanent(anyhow!("unblock: {why}"))),
        Err(e) => Err(anyhow!("unblock: {e}")),
    }
}

/// Mute forever or unmute through app state, which the phone and other devices follow. The
/// index names the chat the way the phone does (`wire_chat`: LID on a LID-migrated account),
/// else the phone files the mute under a chat it does not show.
pub(super) async fn set_muted(client: &Client, conv: &ConvId, muted: bool) -> Result<()> {
    let jid: Jid = conv
        .remote
        .parse()
        .map_err(|e| permanent(anyhow!("bad WhatsApp chat id {}: {e}", conv.remote)))?;
    let jid = wire_chat(client, &jid).await;
    let actions = client.chat_actions();
    let done = if muted {
        actions.mute_chat(&jid).await
    } else {
        actions.unmute_chat(&jid).await
    };
    done.map_err(|e| anyhow!("{}: {e}", if muted { "mute" } else { "unmute" }))
}

/// Leave a group or block a contact; `false` when `WhatsApp` cannot block the contact.
async fn cut_off(client: &Client, jid: &Jid) -> Result<bool> {
    if is_group(jid) {
        return match client.groups().leave(jid.clone()).await {
            Err(e) if !already_left(&e) => Err(anyhow!("leave group: {e}")),
            _ => Ok(true),
        };
    }
    match client.blocking().block(jid).await {
        Ok(()) => Ok(true),
        Err(BlockingError::InvalidJid(why)) => {
            tracing::info!(
                "whatsapp: {} cannot be blocked ({why}), only hidden",
                redact(&jid.to_string())
            );
            Ok(false)
        }
        Err(e) => Err(anyhow!("block: {e}")),
    }
}

/// A leave refused because we are no longer a member (403, whatsmeow's `ErrNotInGroup`) or the
/// group is gone (404) has nothing left to do.
pub(super) fn already_left(err: &GroupError) -> bool {
    matches!(
        err,
        GroupError::Iq(IqError::ServerError {
            code: 403 | 404,
            ..
        })
    )
}

/// The chat delete up to `m`, as WA Web and whatsmeow send it: `WhatsApp` counts seconds and
/// names the newest message by its key, so other devices delete exactly what we saw. Our own
/// messages carry no participant in that key (whatsmeow's `BuildMessageKey`).
pub(super) fn delete_range(
    chat: &Jid,
    m: &Message,
    participant: Option<&Jid>,
) -> Option<SyncActionMessageRange> {
    let stanza = common::network_id(&m.id).filter(|s| !s.is_empty())?;
    let secs = m.ts / 1000;
    let key = message_key(stanza, chat, m.from_me, participant.filter(|_| !m.from_me));
    Some(message_range(secs, None, vec![(key, secs)]))
}

/// The report of `m`, as its stanza arrived: from the chat, in a group with its participant
/// (resolved by the caller, see `State::group_author`).
pub(super) fn spam_report(
    chat: &Jid,
    m: &Message,
    participant: Option<Jid>,
) -> Option<SpamReportRequest> {
    let stanza = common::network_id(&m.id).filter(|s| !s.is_empty())?;
    let group = is_group(chat);
    Some(SpamReportRequest {
        message_id: stanza.to_owned(),
        message_timestamp: u64::try_from(m.ts / 1000).ok()?,
        from_jid: Some(chat.clone()),
        participant_jid: participant.filter(|_| group),
        group_jid: group.then(|| chat.clone()),
        spam_flow: if group {
            SpamFlow::GroupSpamBannerReport
        } else {
            SpamFlow::MessageMenu
        },
        ..SpamReportRequest::default()
    })
}
