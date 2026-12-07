//! The delete of a chat (`:delete` in the list). The daemon forgets the chat under a marker,
//! deletes it for us on the network where the network can, and keeps it out afterwards. See
//! AGENTS.md, Chat actions.

use anyhow::{Result, anyhow};
use tokio::sync::oneshot;

use super::{
    Daemon, answer,
    handler::{ACTION_TIMEOUT, newest_on_network, recent_history},
};
use crate::{
    adapter::{AdapterEvent, Command, Event},
    ipc::{NetworkDelete, Push, Response},
    model::{ConvId, Conversation, Message, MsgKind},
};

/// How many of a chat's newest messages the network delete names. Signal's other devices find
/// the end of the conversation by them.
const NEWEST_NAMED: usize = 5;

impl Daemon {
    /// Forget the chat, then ask the network. The chat is gone here, whatever the network says.
    /// This is the user's delete, under a marker. `Store::delete_conversation` is the hard
    /// delete without one.
    pub(super) async fn delete_conversation(&self, conv: ConvId) -> Result<Response> {
        // A delete here alone differs from the network.
        if let Some(stored) = self.store.conversation(&conv).await?
            && !stored.network.can_delete_chats()
        {
            return Err(anyhow!(crate::model::CANNOT_DELETE_CHATS));
        }
        let newest = self.forget_conversation(&conv).await?;
        tracing::info!("deleted {}", conv.redacted());
        let network = self.delete_on_network(conv, newest).await;
        Ok(Response::ConversationDeleted { network })
    }

    /// Drop the chat's rows under a marker at its newest time and hide it from clients. Return
    /// its newest messages that the network knows (queued sends have no network id and go with
    /// it). This function sets the marker under the guard that `dispatch` holds. So the store
    /// holds an event in flight first, and deletes it with the rest.
    async fn forget_conversation(&self, conv: &ConvId) -> Result<Vec<Message>> {
        let mut deleted = self.deleted.write().await;
        let Some(stored) = self.store.conversation(conv).await? else {
            return Err(anyhow!("unknown chat {conv}"));
        };
        let history = recent_history(&self.store, conv).await?;
        let newest_ts = history.iter().map(|m| m.ts).max().unwrap_or_default();
        // The sender picks a ts, so the marker stops at now: else a message from the future
        // makes `past_delete` drop the new messages of the next day.
        let upto = deleted.get(conv).copied().unwrap_or_default().max(
            newest_ts
                .max(stored.last_activity)
                .min(crate::model::now_ms()),
        );
        self.store.forget_conversation(conv, upto).await?;
        deleted.insert(conv.clone(), upto);
        drop(deleted);
        // If the chat comes back before the network lists it again, the row as it was names
        // the chat. This holds in this run only, because parked chats do not survive a restart.
        self.parked.lock().await.insert(conv.clone(), stored);
        self.hide(conv).await;
        Ok(newest_on_network(history, &conv.account)
            .take(NEWEST_NAMED)
            .collect())
    }

    /// The network's part. The daemon waits for it up to the action timeout. A slower network
    /// finishes in the background, and the daemon logs a failure there.
    async fn delete_on_network(&self, conv: ConvId, newest: Vec<Message>) -> NetworkDelete {
        let sent = self
            .send_command(&conv.account, |reply| Command::DeleteConversation {
                conv: conv.clone(),
                newest,
                reply,
            })
            .await;
        let mut rx = match sent {
            Ok(rx) => rx,
            Err(e) => return outcome(&conv, Err(e)),
        };
        let Ok(received) = tokio::time::timeout(ACTION_TIMEOUT, &mut rx).await else {
            self.finish_in_background(conv, rx);
            return NetworkDelete::Pending;
        };
        outcome(&conv, answer(&conv.account, received))
    }

    /// A late answer of the network. A failure reaches the log and the clients' log stream.
    fn finish_in_background(&self, conv: ConvId, rx: oneshot::Receiver<Result<bool>>) {
        let Some(this) = self.this.upgrade() else {
            return;
        };
        tokio::spawn(async move {
            if let NetworkDelete::Failed(e) = outcome(&conv, answer(&conv.account, rx.await)) {
                let line = format!("deleting {conv} on the network failed: {e}");
                this.broadcast(conv.account.clone(), Push::Log(line));
            }
        });
    }

    /// Whether an event about a deleted chat gets through. Content newer than the delete gets
    /// through. An announcement of the chat waits (parked) until such a message brings it back.
    /// A tombstone or an edit stamped with its own time changes a message that the store
    /// perhaps no longer holds. It gets through only for a message that the store holds, so it
    /// never brings the chat back by itself.
    pub(super) async fn past_delete(&self, ev: &AdapterEvent, upto: i64) -> Result<bool> {
        Ok(match &ev.event {
            Event::Message(m) if m.ts <= upto => false,
            Event::Message(m) if undated(m) => self.store.message(&m.id).await?.is_some(),
            Event::Message(m) => {
                self.unpark(&ev.account, &m.conv).await?;
                true
            }
            Event::Conversation(c) => self.announced(c, upto).await?,
            Event::Read { upto_ts, .. } => *upto_ts > upto,
            _ => true,
        })
    }

    /// The store holds a chat that is back, or that an announcement shows with activity after
    /// the delete, as usual. The daemon keeps the announcement of any other chat for the
    /// message that brings it back.
    async fn announced(&self, c: &Conversation, upto: i64) -> Result<bool> {
        if c.last_activity > upto || self.store.conversation(&c.id).await?.is_some() {
            self.parked.lock().await.remove(&c.id);
            return Ok(true);
        }
        self.parked.lock().await.insert(c.id.clone(), c.clone());
        Ok(false)
    }

    /// A newer message brings the chat back, with the name of the last announcement and not a
    /// placeholder. The parked row goes only after the store holds the chat, so a retry still
    /// finds it.
    async fn unpark(&self, account: &str, conv: &ConvId) -> Result<()> {
        let Some(c) = self.parked.lock().await.get(conv).cloned() else {
            return Ok(());
        };
        if self.store.conversation(conv).await?.is_none() {
            let event = Event::Conversation(c);
            self.apply(AdapterEvent {
                account: account.to_owned(),
                event,
            })
            .await?;
        }
        self.parked.lock().await.remove(conv);
        Ok(())
    }
}

/// A tombstone, or an edit that carries the time of the edit instead of the message's
/// (`WhatsApp`). Its time says nothing about the time of the message that it changes.
fn undated(m: &Message) -> bool {
    m.kind == MsgKind::Deleted || m.edited_at == Some(m.ts)
}

/// The network's answer as clients see it. This function logs a failure once.
fn outcome(conv: &ConvId, answer: Result<bool>) -> NetworkDelete {
    match answer {
        Ok(true) => NetworkDelete::Done,
        Ok(false) => NetworkDelete::Unsupported,
        Err(e) => {
            tracing::warn!("deleting {} on the network failed: {e:#}", conv.redacted());
            NetworkDelete::Failed(format!("{e:#}"))
        }
    }
}
