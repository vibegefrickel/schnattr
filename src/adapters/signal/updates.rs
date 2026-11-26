//! The presage receive stream: contacts syncs, decryption errors, content, and the read syncs
//! that our other devices send for reads on the phone.

use std::convert::Infallible;

use anyhow::{Context as _, Result, bail};
use futures::{Stream, StreamExt, pin_mut};
use presage::{
    libsignal_service::{prelude::Uuid, protocol::ServiceId},
    model::messages::Received,
    store::ContentsStore,
};

use super::{
    Mgr,
    convert::{Account, convert},
    ids::{self, thread_remote},
    import::conversations,
    names::Names,
};
use crate::{
    adapter::{AdapterContext, Event},
    model::{ConnState, ConvId},
};

/// Sender of a read-sync entry. Current Signal apps send the 16-byte binary ACI and can leave
/// the string form empty. Older apps send only the string.
pub(super) fn read_sender(r: &presage::proto::sync_message::Read) -> Option<ServiceId> {
    if let Some(bytes) = r.sender_aci_binary.as_deref()
        && let Ok(uuid) = Uuid::from_slice(bytes)
    {
        return Some(ServiceId::Aci(uuid.into()));
    }
    r.sender_aci
        .as_deref()
        .and_then(ServiceId::parse_from_service_id_string)
}

/// Reads on our other devices as read markers, filed under the thread of each message.
pub(super) async fn read_events(
    manager: &Mgr,
    ctx: &AdapterContext,
    read: &[presage::proto::sync_message::Read],
) -> Vec<Event> {
    let mut evs = Vec::new();
    for r in read {
        let (Some(sid), Some(ts)) = (read_sender(r), r.timestamp) else {
            tracing::debug!("signal: read sync entry without sender or timestamp");
            continue;
        };
        // A guess of the DM of the sender here moves the wrong read marker for group messages.
        let Ok(Some(thread)) = manager
            .store()
            .thread_for_sender_and_timestamp(&sid, ts)
            .await
        else {
            tracing::debug!(
                "signal: read sync for unknown message {}@{ts}",
                sid.service_id_string()
            );
            continue;
        };
        evs.push(Event::Read {
            conv: ConvId::new(ctx.account.clone(), thread_remote(&thread)),
            upto_ts: ids::stored_ts(ts),
        });
    }
    evs
}

/// Never returns `Ok`. When the websocket closes, presage ends the stream: that is a lost
/// connection, not a shutdown.
pub(super) async fn receive_loop(
    mut manager: Mgr,
    ctx: &AdapterContext,
    names: &Names,
    me: Uuid,
) -> Result<Infallible> {
    let messages = manager
        .receive_messages()
        .await
        .context("init message stream")?;
    handle_stream(&manager, ctx, names, me, messages).await
}

/// An open stream is a connection. Its end is an error, so the caller reconnects.
pub(super) async fn handle_stream(
    manager: &Mgr,
    ctx: &AdapterContext,
    names: &Names,
    me: Uuid,
    messages: impl Stream<Item = Received>,
) -> Result<Infallible> {
    ctx.emit(Event::State(ConnState::Connected)).await;
    pin_mut!(messages);
    while let Some(received) = messages.next().await {
        handle(manager, ctx, names, me, received).await;
    }
    bail!("message stream closed")
}

/// One item of the stream: sync progress, a contacts sync, a decryption error or content.
pub(super) async fn handle(
    manager: &Mgr,
    ctx: &AdapterContext,
    names: &Names,
    me: Uuid,
    received: Received,
) {
    match received {
        Received::QueueEmpty => {
            ctx.emit(Event::Log("initial sync done, receiving live".into()))
                .await;
        }
        Received::Contacts { .. } => contacts_synced(manager, ctx, names, me).await,
        Received::DecryptionError(sid) => {
            ctx.emit(Event::Log(format!(
                "signal: decryption error from {}",
                sid.service_id_string()
            )))
            .await;
        }
        Received::Content(content) => {
            let account = Account {
                manager,
                ctx,
                names,
                me,
            };
            for ev in convert(account, &content, true, None).await {
                ctx.emit(ev).await;
            }
        }
    }
}

/// The primary sent contacts and groups: describe every thread again under the fresh names.
async fn contacts_synced(manager: &Mgr, ctx: &AdapterContext, names: &Names, me: Uuid) {
    names.by_id.clear();
    match conversations(manager, ctx, names, me).await {
        Ok(threads) => {
            for (_, conv) in &threads {
                ctx.emit(Event::Conversation(conv.clone())).await;
            }
            ctx.emit(Event::Log(format!(
                "signal: contacts synced, {} threads",
                threads.len()
            )))
            .await;
        }
        Err(e) => tracing::warn!("signal: contacts re-import failed: {e:#}"),
    }
}
