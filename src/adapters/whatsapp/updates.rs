//! Live client events: connection state, inbound messages, receipts, mutes, bans.

use std::sync::Arc;

use whatsapp_rust::prelude::Event as WaEvent;
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::types::events;
use whatsapp_rust::wacore::types::presence::ReceiptType;

use super::{
    Live, State,
    convert::Incoming,
    ids::{is_status, secs_to_ms},
};
use crate::{
    adapter::Event,
    model::{ConnState, Delivery, ME, now_ms},
};

impl State {
    pub(super) async fn announce(
        &self,
        client: Live<'_>,
        chat_key: &str,
        push_name: Option<&str>,
        force: bool,
    ) {
        let first = self.known.lock().await.insert(chat_key.to_owned());
        if first || force {
            let c = self.conversation(client, chat_key, push_name, force).await;
            self.ctx.emit(Event::Conversation(c)).await;
        }
    }

    pub(super) async fn handle(&self, ev: &WaEvent, client: &Arc<Client>) {
        match ev {
            WaEvent::Connected(_) => self.ctx.emit(Event::State(ConnState::Connected)).await,
            WaEvent::Disconnected(_) => self.ctx.emit(Event::State(ConnState::Connecting)).await,
            WaEvent::LoggedOut(_) => {
                self.ctx.emit(Event::LoginRequired).await;
                self.ctx.emit(Event::State(ConnState::LoggedOut)).await;
            }
            WaEvent::MarkChatAsReadUpdate(u) => self.chat_read(client, u).await,
            WaEvent::MuteUpdate(u) => self.mute_update(client, u).await,
            WaEvent::PairSuccess(p) => {
                let (pn, lid) = (Some(p.id.clone()), Some(p.lid.clone()));
                self.ctx.emit(super::identity(pn, lid)).await;
                self.ctx.emit(Event::Linked).await;
            }
            WaEvent::PairError(e) => {
                let reason = format!("the phone refused the pairing: {}", e.error);
                self.ctx.emit(Event::LoginFailed(reason)).await;
            }
            WaEvent::PairingQrCodesExhausted(_) => {
                let reason = "no code was scanned in time".to_owned();
                self.ctx.emit(Event::LoginFailed(reason)).await;
            }
            WaEvent::TemporaryBan(b) => self.banned(b).await,
            WaEvent::Messages(batch) => {
                for m in batch {
                    self.inbound(Some(client), &m.info, &m.message, true).await;
                }
            }
            WaEvent::Receipt(r) => self.receipt(client, r).await,
            WaEvent::HistorySync(lazy) => {
                if let Some(hs) = lazy.get() {
                    self.history(Some(client), hs).await;
                }
            }
            WaEvent::PushNameUpdate(u) => self.push_name_update(client, u).await,
            WaEvent::ContactUpdate(c) => self.contact_update(client, c).await,
            WaEvent::GroupUpdate(g) => {
                // `force` also fetches the group metadata again, so the new title replaces the
                // cached one.
                let key = g.group_jid.to_non_ad_string();
                self.announce(Some(client), &key, None, true).await;
            }
            WaEvent::PictureUpdate(u) => {
                let chat = self.canon_live(Some(client), &u.jid).await;
                self.picture_update(&chat, u.picture_id.as_deref()).await;
            }
            WaEvent::OfflineSyncCompleted(_) => {
                self.ctx
                    .emit(Event::Log("offline sync completed".into()))
                    .await;
            }
            _ => {}
        }
    }

    /// The phone read a chat up to its last message (app-state sync, also at the initial full
    /// sync). The adapter does not mirror a chat that the phone marks unread: the read marker
    /// only moves forward.
    async fn chat_read(&self, client: &Arc<Client>, u: &events::MarkChatAsReadUpdate) {
        if !u.action.read.unwrap_or(false) {
            return;
        }
        let upto_ts = u
            .action
            .message_range
            .as_option()
            .and_then(|r| r.last_message_timestamp)
            .and_then(|secs| u64::try_from(secs).ok())
            .map_or_else(|| u.timestamp.timestamp_millis(), secs_to_ms);
        let chat = self.canon_live(Some(client), &u.jid).await;
        let conv = self.conv(&chat);
        self.ctx.emit(Event::Read { conv, upto_ts }).await;
    }

    /// A chat muted or unmuted on the phone or another device (app-state sync, also at the
    /// initial full sync).
    async fn mute_update(&self, client: &Arc<Client>, u: &events::MuteUpdate) {
        let chat = self.canon_live(Some(client), &u.jid).await;
        if Self::is_self_chat(Some(client), &chat) {
            return;
        }
        let muted = mute_holds(u.action.muted, u.action.mute_end_timestamp, now_ms());
        let conv = self.conv(&chat);
        self.ctx.emit(Event::Muted { conv, muted }).await;
    }

    async fn banned(&self, ban: &events::TemporaryBan) {
        self.ctx
            .emit(Event::State(ConnState::Error(format!(
                "temporarily banned by WhatsApp ({:?}, {} h)",
                ban.code,
                ban.expire.num_seconds() / 3600
            ))))
            .await;
    }

    /// In a direct chat, the receipt comes from the contact, often as its LID with a device
    /// suffix. `canon_live` files it under the chat that holds our send echo.
    async fn receipt(&self, client: &Arc<Client>, receipt: &events::Receipt) {
        let chat = self.canon_live(Some(client), &receipt.source.chat).await;
        // Our other devices' receipts in a direct chat name only us: the library discards the
        // `recipient` that says which chat. The phone's reads still arrive as a read sync.
        if Self::is_self_chat(Some(client), &chat) {
            return;
        }
        if read_on_another_device(&receipt.r#type) {
            let upto_ts = receipt.timestamp.timestamp_millis();
            let conv = self.conv(&chat);
            self.ctx.emit(Event::Read { conv, upto_ts }).await;
            return;
        }
        let Some(delivery) = receipt_delivery(&receipt.r#type) else {
            return;
        };
        for id in &receipt.message_ids {
            self.ctx
                .emit(Event::Receipt {
                    conv: self.conv(&chat),
                    message_id: self.message_id(&chat, id),
                    delivery: delivery.clone(),
                })
                .await;
        }
    }
}

/// An app-state mute action in effect at `now_ms`: muted with no end, or with an end that is
/// forever (-1) or still ahead. An unmute carries 0.
pub(super) fn mute_holds(muted: Option<bool>, end: Option<i64>, now_ms: i64) -> bool {
    muted == Some(true)
        && end
            .filter(|&e| e != 0)
            .is_none_or(|e| mute_ahead(e, now_ms))
}

/// Whether a mute that ends at `end` still holds at `now_ms`. A negative end is forever. App
/// state gives milliseconds. The size tells the unit of the history sync (seconds stay below
/// 10^11, milliseconds of any date after 1973 do not).
pub(super) const fn mute_ahead(end: i64, now_ms: i64) -> bool {
    match end {
        ..0 => true,
        0 => false,
        e if e < 100_000_000_000 => e.saturating_mul(1000) > now_ms,
        e => e > now_ms,
    }
}

/// What a receipt says about our message. `None` for retries, errors, server bookkeeping and
/// our own reads (see [`read_on_another_device`]).
pub(super) const fn receipt_delivery(receipt: &ReceiptType) -> Option<Delivery> {
    match receipt {
        ReceiptType::Read | ReceiptType::Played => Some(Delivery::Read),
        ReceiptType::Delivered => Some(Delivery::Delivered),
        _ => None,
    }
}

/// A `-self` receipt: we read (or played) the listed messages on another device, usually the
/// phone, at the receipt's time. It moves our read marker. It says nothing about delivery.
pub(super) const fn read_on_another_device(receipt: &ReceiptType) -> bool {
    matches!(receipt, ReceiptType::ReadSelf | ReceiptType::PlayedSelf)
}

impl State {
    /// A push name never replaces a name that we already have. It is only a fallback.
    async fn push_name_update(&self, client: &Arc<Client>, update: &events::PushNameUpdate) {
        let key = self.canon_live(Some(client), &update.jid).await;
        if !self.names.contains(&key) {
            self.names.remember(&key, &update.new_push_name);
            self.announce(Some(client), &key, None, true).await;
        }
    }

    async fn contact_update(&self, client: &Arc<Client>, update: &events::ContactUpdate) {
        let key = self.canon_live(Some(client), &update.jid).await;
        let name = update
            .action
            .full_name
            .as_deref()
            .or(update.action.first_name.as_deref())
            .unwrap_or_default();
        if !name.trim().is_empty() {
            self.names.remember(&key, name);
            self.announce(Some(client), &key, None, true).await;
        }
    }

    pub(super) async fn inbound(
        &self,
        client: Live<'_>,
        info: &MessageInfo,
        msg: &wa::Message,
        live: bool,
    ) {
        if is_status(&info.source.chat) {
            return;
        }
        if let Some(alt) = &info.source.sender_alt {
            self.learn_lid(&info.source.sender, alt).await;
        }
        let chat = self.canon_live(client, &info.source.chat).await;
        if Self::is_self_chat(client, &chat) {
            return;
        }
        let sender_key = if info.source.is_from_me {
            ME.to_owned()
        } else {
            // The chat's lookup above taught a DM partner's LID. A group sender keeps the
            // run's own map, so a flood in a LID group costs no store query per message.
            self.canon(&info.source.sender).await
        };
        // A DM partner's push name is the best name we get without a contact entry.
        if !info.source.is_from_me
            && !info.source.is_group
            && !info.push_name.trim().is_empty()
            && !self.names.contains(&chat)
            && self.contact_name(&chat).is_none()
        {
            self.names.remember(&chat, &info.push_name);
        }
        self.announce(client, &chat, Some(&info.push_name), false)
            .await;
        let sender_name = if info.source.is_from_me {
            ME.to_owned()
        } else {
            self.name_for(&sender_key, Some(&info.push_name))
        };
        let participant = info
            .source
            .is_group
            .then(|| info.source.sender.to_non_ad_string());
        let incoming = Incoming {
            chat: &chat,
            id: &info.id,
            from_me: info.source.is_from_me,
            sender_key: &sender_key,
            participant: participant.as_deref(),
            sender_name: &sender_name,
            ts: info.timestamp.timestamp_millis(),
            live,
        };
        for ev in self.convert(client, incoming, msg).await {
            self.ctx.emit(ev).await;
        }
    }
}
