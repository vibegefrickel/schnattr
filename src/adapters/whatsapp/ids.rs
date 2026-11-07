//! JIDs as conversation keys: groups and users, and the LID -> phone number mapping that
//! `WhatsApp` uses for privacy-preserving senders.

use whatsapp_rust::prelude::*;

use super::{Live, State};
use crate::{adapter::Event, adapters::common, model::ConvId};

pub(super) fn is_group(jid: &Jid) -> bool {
    jid.server.as_str() == "g.us"
}

/// Where `WhatsApp` sends status posts, the 24-hour stories under "Updates" on the phone.
pub(super) const STATUS: &str = "status@broadcast";

/// Status posts are no chat: the phone shows them apart, and schnattr leaves them out.
pub(super) fn is_status(jid: &Jid) -> bool {
    jid.user.as_str() == "status" && jid.server.as_str() == "broadcast"
}

/// Seconds from the wire as milliseconds. A nonsense value becomes 0 and does not overflow.
pub(super) fn secs_to_ms(secs: u64) -> i64 {
    i64::try_from(secs)
        .ok()
        .and_then(|s| s.checked_mul(1000))
        .unwrap_or(0)
}

impl State {
    pub(super) fn conv(&self, chat: &str) -> ConvId {
        ConvId::new(self.ctx.account.clone(), chat)
    }

    pub(super) fn message_id(&self, chat: &str, id: &str) -> String {
        common::message_id(&self.ctx.account, chat, id)
    }

    /// The chat with our own number (`WhatsApp`'s "message yourself"). It is out of scope, and the
    /// adapter discards it.
    pub(super) fn is_self_chat(client: Live<'_>, chat_key: &str) -> bool {
        let Some(client) = client else {
            return false;
        };
        [client.pn(), client.lid()]
            .into_iter()
            .flatten()
            .any(|own| own.to_non_ad_string() == chat_key)
    }

    /// Chat key without the device part. When a LID chat has a known phone mapping, the key is the
    /// phone-number JID.
    pub(super) async fn canon(&self, jid: &Jid) -> String {
        let bare = jid.to_non_ad();
        if bare.is_lid()
            && let Some(pn) = self.lid_to_pn.lock().await.get(bare.user_base())
        {
            return Jid::pn(pn.as_str()).to_non_ad_string();
        }
        bare.to_non_ad_string()
    }

    /// `canon` backed by the client's LID/PN store. A direct chat's receipts arrive from the
    /// contact's LID, often before any message of this run named its phone number.
    pub(super) async fn canon_live(&self, client: Live<'_>, jid: &Jid) -> String {
        let bare = jid.to_non_ad();
        let unmapped = bare.is_lid() && !self.lid_to_pn.lock().await.contains_key(bare.user_base());
        if unmapped
            && let Some(client) = client
            && let Ok(Some(entry)) = client.get_lid_pn_entry(&bare).await
        {
            self.learn_lid(&bare, &Jid::pn(&*entry.phone_number)).await;
        }
        self.canon(&bare).await
    }

    /// Remember a LID/PN pair. A pair that is new to this run can have a direct chat under the
    /// LID from before the adapter knew the pair. The daemon merges that chat into the
    /// phone-number chat. When there is no such chat, the daemon ignores the merge.
    pub(super) async fn learn_lid(&self, lid: &Jid, pn: &Jid) {
        if !lid.is_lid() || !pn.server.carries_phone_number() {
            return;
        }
        let pn = pn.user_base().to_owned();
        let old = self
            .lid_to_pn
            .lock()
            .await
            .insert(lid.user_base().to_owned(), pn.clone());
        if old.as_ref() != Some(&pn) {
            let from = self.conv(&lid.to_non_ad_string());
            let into = self.conv(&Jid::pn(pn.as_str()).to_non_ad_string());
            self.ctx.emit(Event::MergeConversation { from, into }).await;
        }
    }
}
