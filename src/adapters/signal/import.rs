//! Start-up import: contacts and groups as conversations, then stored history per thread.

use anyhow::Result;
use presage::{
    libsignal_service::{prelude::Uuid, protocol::ServiceId},
    store::{ContentsStore, Thread},
};

use super::{
    Mgr,
    convert::{Account, convert},
    names::{Names, describe_thread},
};
use crate::{
    adapter::{AdapterContext, Event},
    adapters::common::short_id,
    model::Conversation,
};

/// Announce every known thread, then replay its stored history oldest first.
pub(super) async fn import(
    manager: &Mgr,
    ctx: &AdapterContext,
    names: &Names,
    me: Uuid,
) -> Result<()> {
    let threads = conversations(manager, ctx, names, me).await?;
    let account = Account {
        manager,
        ctx,
        names,
        me,
    };
    let mut imported = 0usize;
    for (thread, conv) in &threads {
        ctx.emit(Event::Conversation(conv.clone())).await;
        // Everything stored: a linked device holds nothing from before the link.
        let messages = match manager.store().messages(thread, ..).await {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("signal: messages for {}: {e}", conv.id.redacted());
                continue;
            }
        };
        // presage hands the history out newest first. Oldest first keeps the chronology: an
        // edit then follows its original, and a reaction its message.
        let mut stored: Vec<_> = messages.flatten().collect();
        stored.reverse();
        for content in stored {
            for ev in convert(account, &content, false, Some(thread)).await {
                ctx.emit(ev).await;
                imported += 1;
            }
        }
    }
    ctx.emit(Event::Log(format!(
        "signal: imported {imported} items from {} threads",
        threads.len()
    )))
    .await;
    Ok(())
}

/// Contacts and groups from the presage store as conversations.
pub(super) async fn conversations(
    manager: &Mgr,
    ctx: &AdapterContext,
    names: &Names,
    me: Uuid,
) -> Result<Vec<(Thread, Conversation)>> {
    let mut threads: Vec<(Thread, Conversation)> = Vec::new();

    let contacts = manager.store().contacts().await?;
    for c in contacts.flatten() {
        if c.uuid == me {
            continue;
        }
        let thread = Thread::Contact(ServiceId::Aci(c.uuid.into()));
        let conv = describe_thread(manager, ctx, names, me, &thread).await;
        // If only a truncated id can show, leave the contact out. When it messages us, we
        // announce it.
        if conv.title == short_id(&conv.id.remote) {
            names.by_id.forget(&conv.id.remote);
            continue;
        }
        names.announce(&conv.id.remote);
        threads.push((thread, conv));
    }
    let groups = manager.store().groups().await?;
    for (key, _) in groups.flatten() {
        let thread = Thread::Group(key);
        let conv = describe_thread(manager, ctx, names, me, &thread).await;
        names.announce(&conv.id.remote);
        threads.push((thread, conv));
    }
    Ok(threads)
}
