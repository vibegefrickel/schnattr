//! Read receipts to the senders and the read sync for our own devices.

use anyhow::{Result, anyhow};
use whatsapp_rust::features::{SyncActionMessageRange, message_key, message_range};
use whatsapp_rust::prelude::*;

use super::{State, ids::is_group, send::wire_chat};
use crate::{
    adapters::common,
    model::{ME, Receipt},
};

impl State {
    /// The stanza ids of `receipts` with the participant that `WhatsApp` wants for each: none in a
    /// direct chat, in a group the author (`group_author`). The function skips our own, id-less
    /// and unattributable messages.
    pub(super) async fn receipt_targets(
        &self,
        client: &Client,
        chat: &Jid,
        receipts: &[Receipt],
    ) -> Vec<(Option<Jid>, String)> {
        let mut targets = Vec::new();
        for r in receipts.iter().filter(|r| r.sender_id != ME) {
            let Some(stanza) = common::network_id(&r.message_id).filter(|s| !s.is_empty()) else {
                continue;
            };
            let participant = if is_group(chat) {
                let author = self.group_author(client, chat, &r.message_id, &r.sender_id);
                let Some(author) = author.await else {
                    continue;
                };
                Some(author)
            } else {
                None
            };
            targets.push((participant, stanza.to_owned()));
        }
        targets
    }
}

/// The read sync up to `newest`, as WA Web sends it: in seconds, with the message named by its
/// key. So our other devices mark what the user read here, not the whole chat.
pub(super) fn read_range(
    chat: &Jid,
    newest: &Receipt,
    participant: Option<&Jid>,
) -> Option<SyncActionMessageRange> {
    let stanza = common::network_id(&newest.message_id).filter(|s| !s.is_empty())?;
    let secs = newest.ts / 1000;
    let key = message_key(stanza, chat, false, participant);
    Some(message_range(secs, None, vec![(key, secs)]))
}

impl State {
    /// Read receipts to the senders with `notify_senders`, then the chat marked read up to the
    /// newest receipt for our own devices. The function tries every part and reports any
    /// failure. Without receipts, there is no network call: the user read nothing.
    pub(super) async fn mark_read(
        &self,
        client: &Client,
        chat: &Jid,
        receipts: &[Receipt],
        notify_senders: bool,
    ) -> Result<()> {
        let mut failed = 0usize;
        if notify_senders {
            let to = wire_chat(client, chat).await;
            let targets = self.receipt_targets(client, chat, receipts).await;
            for (sender, ids) in receipt_batches(targets) {
                let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
                if let Err(e) = client.mark_as_read(&to, sender.as_ref(), &ids).await {
                    tracing::warn!("whatsapp: read receipts: {e:#}");
                    failed += 1;
                }
            }
        }
        if let Some(range) = self.newest_read(client, chat, receipts).await
            && let Err(e) = client
                .chat_actions()
                .mark_chat_as_read(chat, true, Some(range))
                .await
        {
            tracing::debug!("whatsapp: mark read: {e}");
            failed += 1;
        }
        if failed > 0 {
            return Err(anyhow!("{failed} read receipt or read sync send(s) failed"));
        }
        Ok(())
    }

    /// The range of the read sync: the newest incoming receipt. If the adapter knows the author in
    /// a group, the range names the author too.
    async fn newest_read(
        &self,
        client: &Client,
        chat: &Jid,
        receipts: &[Receipt],
    ) -> Option<SyncActionMessageRange> {
        let newest = receipts
            .iter()
            .filter(|r| r.sender_id != ME)
            .max_by_key(|r| r.ts)?;
        let participant = if is_group(chat) {
            self.group_author(client, chat, &newest.message_id, &newest.sender_id)
                .await
        } else {
            None
        };
        read_range(chat, newest, participant.as_ref())
    }
}

/// Read receipts per participant, in first-seen order: one batch in a direct chat (no
/// participant), one per sender in a group.
pub(super) fn receipt_batches(
    targets: Vec<(Option<Jid>, String)>,
) -> Vec<(Option<Jid>, Vec<String>)> {
    let mut batches: Vec<(Option<Jid>, Vec<String>)> = Vec::new();
    for (participant, stanza) in targets {
        match batches.iter_mut().find(|(p, _)| *p == participant) {
            Some((_, ids)) => ids.push(stanza),
            None => batches.push((participant, vec![stanza])),
        }
    }
    batches
}
