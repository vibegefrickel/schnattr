//! Adapter events become store updates and client broadcasts. The store is the single source of
//! truth. The daemon reads unread counts, merged reactions and delivery states back from it
//! before it pushes them to clients.

mod annotations;
mod sanitize;
mod sweep;

use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::{Result, anyhow};

use super::{
    Daemon,
    merge::{delivery_rank, merge_message},
};
use crate::{
    adapter::{AdapterEvent, Event},
    adapters::common,
    ipc::Push,
    model::{Author, ConnState, ConvId, ConvKind, Conversation, Message, MsgKind, Network, redact},
    store::is_busy,
};

pub(super) use sanitize::redact_ids;
use sanitize::sanitize_event;

/// The conversation of an event. An event without a conversation gives `None`.
const fn conv_of(event: &Event) -> Option<&ConvId> {
    match event {
        Event::Conversation(c) => Some(&c.id),
        Event::Message(m) => Some(&m.conv),
        Event::Reaction { conv, .. }
        | Event::Reactions { conv, .. }
        | Event::PollVote { conv, .. }
        | Event::PollClosed { conv, .. }
        | Event::Receipt { conv, .. }
        | Event::Read { conv, .. }
        | Event::Muted { conv, .. } => Some(conv),
        Event::MergeConversation { into, .. } => Some(into),
        _ => None,
    }
}

/// How often an event meets a busy store before the dispatcher gives it up.
const DISPATCH_ATTEMPTS: u32 = 3;
/// The pause between two attempts.
const DISPATCH_PAUSE: Duration = Duration::from_millis(500);
/// Run one store write up to [`DISPATCH_ATTEMPTS`] times while the store is busy. A write can
/// commit a first step and fail on a later one. Then it must push on the next attempt too
/// (`on_merge` keeps `merges_due`, `on_muted` reads before it writes).
pub(super) async fn retrying_busy<T, F>(write: impl Fn() -> F) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    let mut attempt = 1;
    loop {
        match write().await {
            Err(e) if is_busy(&e) && attempt < DISPATCH_ATTEMPTS => {
                tracing::info!("store busy, tried again: {e:#}");
                attempt += 1;
                tokio::time::sleep(DISPATCH_PAUSE).await;
            }
            done => return done,
        }
    }
}

/// The pause after a conversation push that failed, so a broken store does not flood the log.
const PUSH_RETRY: Duration = Duration::from_secs(2);

/// The message of a content event, redacted for the log line of a lost event.
fn content_of(event: &Event) -> Option<String> {
    let (conv, message_id) = match event {
        Event::Message(m) => (&m.conv, &m.id),
        Event::Reaction {
            conv, message_id, ..
        }
        | Event::Reactions {
            conv, message_id, ..
        }
        | Event::PollVote {
            conv, message_id, ..
        } => (conv, message_id),
        _ => return None,
    };
    let network_id = common::network_id(message_id).unwrap_or_default();
    Some(format!("{} {}", conv.redacted(), redact(network_id)))
}

/// What an event is about, redacted for the log line of a lost event.
fn what_of(event: &Event) -> String {
    content_of(event)
        .or_else(|| conv_of(event).map(ConvId::redacted))
        .unwrap_or_else(|| "an event".to_owned())
}

impl Daemon {
    /// Drop events about blocked chats, and all but newer content about deleted chats. This
    /// function holds the guards until the store holds the event. So a block (`handler.rs`)
    /// or a delete (`deleted.rs`) waits for an event in flight, and that event cannot write
    /// over it.
    pub(super) async fn dispatch(&self, mut ev: AdapterEvent) -> Result<()> {
        // Before the delete guard parks an announcement that comes back without `apply`.
        sanitize_event(&mut ev.event);
        // Held like the guards below: a logout waits for the event in flight.
        let logged_out = self.logged_out.read().await;
        if logged_out.contains(&ev.account) {
            return Ok(());
        }
        // Moving a block writes the set the guard below reads.
        if let Event::MergeConversation { from, into } = &ev.event
            && self.carry_block(&ev.account, from, into).await?
        {
            return Ok(());
        }
        let blocked = self.blocked.read().await;
        if conv_of(&ev.event).is_some_and(|conv| blocked.contains(conv)) {
            return Ok(());
        }
        let deleted = self.deleted.read().await;
        if let Some(&upto) = conv_of(&ev.event).and_then(|conv| deleted.get(conv))
            && !self.past_delete(&ev, upto).await?
        {
            return Ok(());
        }
        self.apply(ev).await
    }

    /// Dispatch an event. When an event hits a busy store, this function tries it
    /// [`DISPATCH_ATTEMPTS`] times. So a long write beside the dispatcher does not lose it,
    /// because the adapter never sends it again. A retry cannot fix other errors, so this
    /// function logs them once.
    pub(super) async fn dispatch_retrying(&self, ev: AdapterEvent) {
        let Err(e) = retrying_busy(|| self.dispatch(ev.clone())).await else {
            return;
        };
        if is_busy(&e) {
            let (account, what) = (&ev.account, what_of(&ev.event));
            tracing::error!("[{account}] lost {what} after {DISPATCH_ATTEMPTS} attempts: {e:#}");
        } else {
            tracing::warn!("dispatch failed: {e:#}");
        }
    }

    /// Store one adapter event and push what clients need to see of it.
    pub(super) async fn apply(&self, ev: AdapterEvent) -> Result<()> {
        let AdapterEvent { account, mut event } = ev;
        self.file_own(&account, &mut event).await;
        // `deleted.rs` calls this without `dispatch`. A second pass changes nothing.
        sanitize_event(&mut event);
        let out = match event {
            Event::State(state) => Some(self.on_state(&account, state).await),
            Event::Conversation(c) => Some(self.on_conversation(c).await?),
            Event::Message(m) => self.on_message(&account, m).await?,
            Event::DeletedSomewhere {
                network_ids,
                in_chat,
            } => {
                self.on_deleted_somewhere(&account, &network_ids, in_chat)
                    .await?
            }
            Event::Reaction { .. }
            | Event::Reactions { .. }
            | Event::PollVote { .. }
            | Event::PollClosed { .. } => self.on_annotation(&account, event).await?,
            Event::Receipt {
                message_id,
                delivery,
                ..
            } => self.on_receipt(&message_id, delivery).await?,
            Event::Read { conv, upto_ts } => {
                // The sender picks the time (Signal), so a future time cannot hide later messages.
                let upto_ts = upto_ts.min(crate::model::now_ms());
                self.store.mark_read_settled(&conv, upto_ts).await?;
                self.touch(conv).await;
                None
            }
            Event::Muted { conv, muted } => self.on_muted(&conv, muted).await?,
            Event::ConversationsComplete { ids } => {
                self.on_conversations_complete(&account, ids).await?;
                None
            }
            Event::ConversationRemoved { conv } => self.on_conversation_removed(conv).await?,
            Event::MergeConversation { from, into } => {
                self.on_merge(&account, from, into).await?;
                None
            }
            Event::LoginRequired => Some(Push::LoginRequired),
            Event::Identity { ids } => {
                self.on_identity(&account, ids).await?;
                None
            }
            // Pairing progress is for the `schnattr login` client following the stream.
            Event::LoginCode { code, valid_secs } => Some(Push::LoginCode { code, valid_secs }),
            Event::Linked => Some(Push::Linked),
            Event::LoginFailed(e) => Some(Push::LoginFailed(e)),
            Event::Log(s) => {
                tracing::info!("[{account}] {}", redact_ids(&s));
                Some(Push::Log(s))
            }
        };
        if let Some(push) = out {
            self.broadcast(account, push);
        }
        Ok(())
    }

    /// A reconnect wakes the outbox so queued sends and owed read receipts go out at once. The
    /// `Disconnected` of an adapter stopping after a logout keeps the account logged out.
    async fn on_state(&self, account: &str, state: ConnState) -> Push {
        let mut accounts = self.accounts.write().await;
        let state = match accounts.get_mut(account) {
            Some(a) if a.state == ConnState::LoggedOut && state == ConnState::Disconnected => {
                ConnState::LoggedOut
            }
            Some(a) => {
                a.state = state.clone();
                state
            }
            None => state,
        };
        drop(accounts);
        if state == ConnState::Connected {
            self.wake_after_reconnect(account);
        }
        Push::State(state)
    }

    /// Store the row. Never let a placeholder or a bare phone number overwrite a real title,
    /// because an adapter that restarted knows no push names yet. The broadcast carries the
    /// store's unread count, not the adapter's zero.
    pub(super) async fn on_conversation(&self, mut c: Conversation) -> Result<Push> {
        let weak = |title: &str| common::is_placeholder(title) || common::is_phone_number(title);
        if weak(&c.title)
            && let Some(old) = self.store.conversation(&c.id).await?
            && !weak(&old.title)
        {
            c.title = old.title;
        }
        self.store.upsert_conversation(&c).await?;
        Ok(Push::Conversation(
            self.store.conversation(&c.id).await?.unwrap_or(c),
        ))
    }

    /// Store a message. A tombstone of a message that the store does not hold has nothing to
    /// delete, so it changes nothing. iMessage and Slack are the exceptions: there, a message
    /// that its sender unsent before the import, or a deleted Slack thread parent, has only the
    /// tombstone.
    async fn on_message(&self, account: &str, mut m: Message) -> Result<Option<Push>> {
        let network = self.adapters.get(account).map(|a| a.network);
        if m.kind == MsgKind::Deleted
            && !matches!(network, Some(Network::Imessage | Network::Slack))
            && !self.store.holds_message(&m.id).await?
        {
            return Ok(None);
        }
        // A receipt that came first. The merge keeps the better of it and the stored state.
        let id = m.id.clone();
        let early = self.early_receipt(&id);
        if let Some(delivery) = early.clone()
            && delivery_rank(&delivery) > delivery_rank(&m.delivery)
        {
            m.delivery = delivery;
        }
        // One transaction writes a placeholder for an unknown chat, the merged row, the
        // chat's activity and, for our own message, the read marker. All that came before our
        // own message is read, on each device that we wrote it on.
        let placeholder = |m: &Message| {
            let network = network.ok_or_else(|| anyhow!("unknown account {account}"))?;
            Ok(placeholder_conversation(network, m))
        };
        let stored = self
            .store
            .store_message(m, placeholder, merge_message)
            .await?;
        // The store holds the message now, changed or not, and holds the better delivery.
        if early.is_some() {
            self.spend_early_receipt(&id);
        }
        // An unchanged row (a replayed import) has nothing to push.
        let Some(merged) = stored else {
            return Ok(None);
        };
        // Unread count and ordering live in the store. The debounced push carries them, so the
        // TUI never has to guess (it cannot tell imports from live messages).
        self.touch(merged.conv.clone()).await;
        Ok(Some(Push::Message(merged)))
    }

    /// Deletes that name no chat reach the stored messages that they can mean. The push of
    /// each tombstone goes out here, because one event changes many rows.
    async fn on_deleted_somewhere(
        &self,
        account: &str,
        network_ids: &[String],
        in_chat: fn(&str) -> bool,
    ) -> Result<Option<Push>> {
        let (rows, batches) = self
            .rows_deleted_somewhere(account, network_ids, in_chat)
            .await?;
        let (ids, found) = (network_ids.len(), rows.len());
        tracing::debug!(
            "[{account}] {ids} deletes without a chat: {found} found, {batches} batch queries"
        );
        for m in rows {
            // The merge keeps the stored author and time.
            let author = Author::of(m.from_me, "", "");
            let tombstone = Message::tombstone(m.id, m.conv, m.ts, author);
            if let Some(push) = self.on_message(account, tombstone).await? {
                self.broadcast(account.to_owned(), push);
            }
        }
        Ok(None)
    }

    /// The stored rows of a batch of deletes without a chat, and the number of batch queries
    /// over every chat. A batch mostly clears one chat, so the first id finds the chat, the
    /// other ids are point reads there, and only their misses go to one more batch query. The
    /// chats that `in_chat` accepts share one id space, so a hit in that chat is the only row.
    pub(super) async fn rows_deleted_somewhere(
        &self,
        account: &str,
        network_ids: &[String],
        in_chat: fn(&str) -> bool,
    ) -> Result<(Vec<Message>, usize)> {
        let Some((first, rest)) = network_ids.split_first() else {
            return Ok((Vec::new(), 0));
        };
        let mut rows = self
            .only_rows(account, std::slice::from_ref(first), in_chat)
            .await?;
        let mut misses = Vec::new();
        if let Some(chat) = rows.first().map(|m| m.conv.clone()) {
            for network_id in rest {
                // A row that does not parse goes to the batch query, which counts it as a row.
                match self.store.message(&format!("{chat}:{network_id}")).await {
                    Ok(Some(m)) => rows.push(m),
                    Ok(None) | Err(_) => misses.push(network_id.clone()),
                }
            }
        } else {
            misses.extend_from_slice(rest);
        }
        if misses.is_empty() {
            return Ok((rows, 1));
        }
        rows.extend(self.only_rows(account, &misses, in_chat).await?);
        Ok((rows, 2))
    }

    /// The rows of one batch query whose network id names exactly one row, a readable one, in
    /// the chats that `in_chat` accepts. An id with two rows changes nothing.
    async fn only_rows(
        &self,
        account: &str,
        network_ids: &[String],
        in_chat: fn(&str) -> bool,
    ) -> Result<Vec<Message>> {
        let mut by_id = HashMap::<String, Vec<Option<Message>>>::new();
        for (network_id, m) in self
            .store
            .messages_with_network_ids(account, network_ids, in_chat)
            .await?
        {
            by_id.entry(network_id).or_default().push(m);
        }
        Ok(by_id
            .into_values()
            .filter_map(|rows| match <[_; 1]>::try_from(rows) {
                Ok([row]) => row,
                Err(_) => None,
            })
            .collect())
    }

    /// Queue a conversation for the next debounced push of its stored row.
    pub(super) async fn touch(&self, conv: ConvId) {
        self.touched.lock().await.insert(conv);
        self.touched_notify.notify_one();
    }

    /// Push touched conversation rows at most every 200 ms. An import of thousands of messages
    /// becomes a handful of pushes instead of one per message, and the TUI re-sorts once.
    #[expect(clippy::infinite_loop, reason = "runs for the daemon's lifetime")]
    pub(super) async fn flush_touched(self: Arc<Self>) {
        loop {
            self.touched_notify.notified().await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            if !self.push_touched().await {
                tokio::time::sleep(PUSH_RETRY).await;
            }
        }
    }

    /// Push the touched rows. The result tells whether all of them went out. A row that failed
    /// on a busy store stays touched. Another error repeats on each try, so it drops the row.
    async fn push_touched(&self) -> bool {
        let ids: Vec<ConvId> = std::mem::take(&mut *self.touched.lock().await)
            .into_iter()
            .collect();
        let mut all = true;
        for id in ids {
            match self.push_conversation(&id).await {
                Err(e) if is_busy(&e) => {
                    tracing::warn!("push conversation {}: {e:#}", id.redacted());
                    self.touch(id).await;
                    all = false;
                }
                Err(e) => tracing::warn!("push conversation {}, dropped: {e:#}", id.redacted()),
                Ok(()) => {}
            }
        }
        all
    }
}

/// A thread that the daemon did not see as a conversation yet (a brand-new DM, for example).
/// The placeholder carries what the first message tells. The adapter's real description
/// replaces it later.
fn placeholder_conversation(network: Network, m: &Message) -> Conversation {
    let group = m.conv.remote.starts_with("g:");
    let title = if group {
        "(group)".to_owned()
    } else if m.from_me {
        m.conv.remote.clone()
    } else {
        m.sender.clone()
    };
    let kind = if group { ConvKind::Group } else { ConvKind::Dm };
    Conversation {
        last_activity: m.ts,
        ..Conversation::new(m.conv.clone(), network, kind, title)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Reaction;

    #[test]
    fn placeholder_conversation_follows_the_first_message() {
        let m = Message::own(
            "signal:g:abcd".parse().unwrap(),
            "signal:g:abcd:1".into(),
            5,
            "hi".into(),
            None,
            Vec::new(),
        );
        let c = placeholder_conversation(Network::Signal, &m);
        assert_eq!(c.kind, ConvKind::Group);
        assert!(common::is_placeholder(&c.title));
        let mut dm = Message::own(
            "signal:+49".parse().unwrap(),
            "signal:+49:1".into(),
            5,
            "hi".into(),
            None,
            Vec::new(),
        );
        dm.from_me = false;
        dm.sender = "Alice".into();
        let c = placeholder_conversation(Network::Signal, &dm);
        assert_eq!(c.kind, ConvKind::Dm);
        assert_eq!(c.title, "Alice");
        assert_eq!(c.last_activity, 5);
    }

    #[test]
    fn only_messages_and_reactions_are_content_that_a_busy_store_retries() {
        let conv: ConvId = "signal:+49".parse().unwrap();
        let reaction = Reaction::new("👍", Author::of(false, "Alice", "+49"), 20);
        let message = content_of(&Event::Message(crate::model::fixtures::message(
            "signal:+49:1",
            "signal:+49",
            10,
            false,
            "hi",
        )));
        assert!(message.is_some());
        let one = Event::Reaction {
            conv: conv.clone(),
            message_id: "signal:+49:1".into(),
            reaction: reaction.clone(),
            removed: false,
        };
        let all = Event::Reactions {
            conv,
            message_id: "signal:+49:1".into(),
            reactions: vec![reaction],
            keep_own: false,
        };
        assert_eq!(content_of(&one), message);
        assert_eq!(content_of(&all), message);
        assert_eq!(content_of(&Event::State(ConnState::Connected)), None);
    }
}
