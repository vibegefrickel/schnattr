//! History sync: the phone sends its conversations after the link. Everything that it sends
//! becomes conversations and messages, however old.

use whatsapp_rust::prelude::*;

use super::{
    Live, State,
    convert::Incoming,
    ids::{is_group, is_status, secs_to_ms},
};
use crate::{
    adapter::Event,
    model::{Author, Delivery, ME, Reaction, now_ms},
};

impl State {
    pub(super) async fn history(&self, client: Live<'_>, hs: &wa::HistorySync) {
        self.remember_push_names(&hs.pushnames).await;
        let mut imported = 0usize;
        for conv in &hs.conversations {
            imported += self.import_conversation(client, conv).await;
        }
        self.ctx
            .emit(Event::Log(format!(
                "history sync: {} chats, {imported} messages imported",
                hs.conversations.len()
            )))
            .await;
        // The groups of the sync have a title now. Their members come in one request.
        if let Some(client) = client
            && (hs.conversations.iter()).any(|c| c.id.parse().is_ok_and(|jid| is_group(&jid)))
        {
            self.fill_group_members(client).await;
        }
    }

    /// Push names are the weakest source, so they never overwrite a name that we already have.
    async fn remember_push_names(&self, pushnames: &[wa::Pushname]) {
        for p in pushnames {
            let (Some(id), Some(name)) = (&p.id, &p.pushname) else {
                continue;
            };
            let Ok(jid) = id.parse::<Jid>() else {
                continue;
            };
            let key = self.canon(&jid).await;
            if !self.names.contains(&key) {
                self.names.remember(&key, name);
            }
        }
    }

    /// Announce one synced chat and import its messages. The result is the count of emitted
    /// messages.
    async fn import_conversation(&self, client: Live<'_>, conv: &wa::Conversation) -> usize {
        let Ok(jid) = conv.id.parse::<Jid>() else {
            return 0;
        };
        if is_status(&jid) {
            return 0;
        }
        if let Some(pn) = conv.pn_jid.as_deref().and_then(|p| p.parse::<Jid>().ok()) {
            self.learn_lid(&jid, &pn).await;
        }
        let chat = self.canon(&jid).await;
        if Self::is_self_chat(client, &chat) {
            return 0;
        }
        if let Some(name) = conv.display_name.as_deref().or(conv.name.as_deref()) {
            self.names.remember(&chat, name);
        }
        self.known.lock().await.insert(chat.clone());
        let mut c = self.conversation(client, &chat, None, false).await;
        c.last_activity = conv.last_msg_timestamp.map_or(0, secs_to_ms);
        c.network_muted = conv.mute_end_time.map(synced_mute);
        let last_activity = c.last_activity;
        self.ctx.emit(Event::Conversation(c)).await;

        let mut imported = 0usize;
        for hm in &conv.messages {
            if let Some(wmi) = hm.message.as_option() {
                imported += self.import_message(client, &chat, &jid, wmi).await;
            }
        }
        let synced: Vec<(i64, bool)> = conv
            .messages
            .iter()
            .filter_map(|hm| hm.message.as_option())
            .map(|w| {
                let from_me = w.key.as_option().and_then(|k| k.from_me).unwrap_or(false);
                (w.message_timestamp.map_or(0, secs_to_ms), from_me)
            })
            .collect();
        let unread = conv
            .unread_count
            .unwrap_or(0)
            .max(u32::from(conv.marked_as_unread.unwrap_or(false)));
        if let Some(upto_ts) = read_marker(&synced, unread as usize, last_activity) {
            let conv = self.conv(&chat);
            self.ctx.emit(Event::Read { conv, upto_ts }).await;
        }
        imported
    }

    /// One synced message with its reactions. The result is the count of emitted message events.
    async fn import_message(
        &self,
        client: Live<'_>,
        chat: &str,
        jid: &Jid,
        wmi: &wa::WebMessageInfo,
    ) -> usize {
        let ts = wmi.message_timestamp.map_or(0, secs_to_ms);
        let Some(id) = wmi.key.as_option().and_then(|k| k.id.as_deref()) else {
            return 0;
        };
        let key = wmi.key.as_option();
        let from_me = key.and_then(|k| k.from_me).unwrap_or(false);
        // Group messages name their sender. In a direct chat, the chat partner is the sender.
        let sender_jid: Option<Jid> = synced_participant(wmi)
            .and_then(|p| p.parse().ok())
            .or_else(|| (!is_group(jid)).then(|| jid.clone()));
        let sender_key = if from_me {
            ME.to_owned()
        } else {
            // The LID store of the session knows the pairs of this sync, and live messages
            // name their senders by phone number. So a re-emit of another member has one form.
            match &sender_jid {
                Some(s) => self.canon_live(client, s).await,
                None => chat.to_owned(),
            }
        };
        let sender_name = if from_me {
            ME.to_owned()
        } else {
            self.name_for(&sender_key, wmi.push_name.as_deref())
        };
        // The participant as the key names it: our own messages carry ours in groups too.
        let participant = synced_participant(wmi)
            .filter(|_| is_group(jid))
            .and_then(|p| p.parse::<Jid>().ok())
            .map(|p| p.to_non_ad_string());
        let incoming = Incoming {
            chat,
            id,
            from_me,
            sender_key: &sender_key,
            participant: participant.as_deref(),
            sender_name: &sender_name,
            ts,
            live: false,
        };
        let mut imported = 0usize;
        // Our own messages carry the state that the phone knew: delivered or read.
        let delivery = from_me
            .then(|| synced_delivery(wmi, !is_group(jid)))
            .flatten();
        if let Some(m) = wmi.message.as_option() {
            for mut ev in self.convert(client, incoming, m).await {
                if let (Event::Message(msg), Some(d)) = (&mut ev, &delivery) {
                    msg.delivery = d.clone();
                }
                self.ctx.emit(ev).await;
                imported += 1;
            }
        }
        for r in &wmi.reactions {
            self.import_reaction(&incoming, r).await;
        }
        imported
    }

    /// A synced reaction belongs to the message that lists it. Its key is the reaction's own,
    /// so it names who reacted: us, a group participant, or (in a direct chat) the chat partner.
    async fn import_reaction(&self, incoming: &Incoming<'_>, r: &wa::Reaction) {
        let (Some(emoji), Some(rk)) = (r.text.as_deref(), r.key.as_option()) else {
            return;
        };
        let who = if rk.from_me.unwrap_or(false) {
            Author::Me
        } else {
            let author = rk
                .participant
                .as_deref()
                .filter(|p| !p.is_empty())
                .or(rk.remote_jid.as_deref())
                .unwrap_or(incoming.chat);
            let key = match author.parse::<Jid>() {
                Ok(jid) => self.canon(&jid).await,
                Err(_) => author.to_owned(),
            };
            let name = self.name_for(&key, None);
            Author::of(false, name, key)
        };
        self.ctx
            .emit(Event::Reaction {
                conv: self.conv(incoming.chat),
                message_id: self.message_id(incoming.chat, incoming.id),
                reaction: Reaction::new(emoji, who, r.sender_timestamp_ms.unwrap_or(incoming.ts)),
                removed: emoji.is_empty(),
            })
            .await;
    }
}

/// A history-sync mute end (unsigned on the wire, so forever arrives as `u64::MAX`) in effect now.
pub(super) fn synced_mute(end: u64) -> bool {
    super::updates::mute_ahead(i64::try_from(end).unwrap_or(-1), now_ms())
}

/// The delivery state of our own synced message, so its ticks do not stay at "sent". The status
/// is what the phone showed (in a group, read only after all members read). In a direct chat, the
/// one receipt of the partner also counts, for a message without a status. `None` says no more
/// than "sent".
pub(super) fn synced_delivery(wmi: &wa::WebMessageInfo, direct: bool) -> Option<Delivery> {
    use wa::web_message_info::Status;
    let receipts = if direct { &wmi.user_receipt[..] } else { &[] };
    let read = matches!(wmi.status, Some(Status::READ | Status::PLAYED))
        || receipts
            .iter()
            .any(|r| r.read_timestamp.is_some() || r.played_timestamp.is_some());
    let delivered = matches!(wmi.status, Some(Status::DELIVERY_ACK))
        || receipts.iter().any(|r| r.receipt_timestamp.is_some());
    if read {
        Some(Delivery::Read)
    } else {
        delivered.then_some(Delivery::Delivered)
    }
}

/// The participant that a synced message names: its key's, else the one on the message itself
/// (whatsapp-rust's own history sync falls back the same way).
pub(super) fn synced_participant(wmi: &wa::WebMessageInfo) -> Option<&str> {
    wmi.key
        .as_option()
        .and_then(|k| k.participant.as_deref())
        .filter(|p| !p.is_empty())
        .or_else(|| wmi.participant.as_deref().filter(|p| !p.is_empty()))
}

/// The read marker that leaves exactly the phone's `unread` newest incoming messages unread.
/// It sits directly below the oldest of them, or, with nothing unread, at the newest message
/// or activity. If the synced messages do not reach back to the oldest unread one, the result
/// is `None`.
pub(super) fn read_marker(
    messages: &[(i64, bool)],
    unread: usize,
    last_activity: i64,
) -> Option<i64> {
    if unread == 0 {
        return messages
            .iter()
            .map(|m| m.0)
            .chain([last_activity])
            .max()
            .filter(|ts| *ts > 0);
    }
    let mut incoming: Vec<i64> = messages.iter().filter(|m| !m.1).map(|m| m.0).collect();
    incoming.sort_unstable_by(|a, b| b.cmp(a));
    incoming
        .get(unread - 1)
        .map(|oldest_unread| oldest_unread - 1)
}
