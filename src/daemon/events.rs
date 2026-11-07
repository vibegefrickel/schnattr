//! Adapter events become store updates and client broadcasts. The store is the single source of
//! truth. The daemon reads unread counts, merged reactions and delivery states back from it
//! before it pushes them to clients.

use std::{collections::HashSet, sync::Arc, time::Duration};

use anyhow::{Result, anyhow};

use super::{
    Daemon,
    merge::{delivery_rank, merge_message, replace_reactions},
};
use crate::{
    adapter::{AdapterEvent, Event},
    adapters::common,
    ipc::{AccountPush, Push, Pushed},
    model::{
        ConnState, ConvId, ConvKind, Conversation, Delivery, Message, Network, PollVote, Reaction,
        redact,
    },
    store::{Unlisted, is_busy},
};

/// Strip terminal control characters, bidi overrides and unbalanced bidi marks from network
/// text. ratatui filters control characters too. But the store and notifications must not
/// depend on a rendering library for that. A bidi override in a name reverses what the
/// terminal shows. Balanced embeddings and isolates stay, because Arabic and Hebrew text uses
/// them. An unterminated one reorders the rest of the line that shows it.
fn sanitize(s: &mut String) {
    if !s.chars().any(|c| is_unsafe(c) || bidi_mark(c).is_some()) {
        return;
    }
    let chars: Vec<char> = s.chars().collect();
    let mut keep = vec![true; chars.len()];
    let (mut embeddings, mut isolates) = (Vec::new(), Vec::new());
    for (i, &c) in chars.iter().enumerate() {
        let Some((pair, open)) = bidi_mark(c) else {
            keep[i] = !is_unsafe(c);
            continue;
        };
        let stack = match pair {
            BidiPair::Embedding => &mut embeddings,
            BidiPair::Isolate => &mut isolates,
        };
        if open {
            stack.push(i);
        } else {
            keep[i] = stack.pop().is_some();
        }
    }
    for i in embeddings.into_iter().chain(isolates) {
        keep[i] = false;
    }
    *s = chars
        .into_iter()
        .zip(keep)
        .filter_map(|(c, kept)| kept.then_some(c))
        .collect();
}

/// A character that changes what the terminal shows, and that the terminal does not show.
fn is_unsafe(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t') || matches!(c, '\u{202D}' | '\u{202E}')
}

/// The two kinds of bidi marks that come in pairs: an embedding closes with PDF (U+202C), an
/// isolate with PDI (U+2069).
#[derive(Clone, Copy)]
enum BidiPair {
    Embedding,
    Isolate,
}

/// The pair that `c` opens (`true`) or closes (`false`), so the strip can match them.
fn bidi_mark(c: char) -> Option<(BidiPair, bool)> {
    match c {
        '\u{202A}' | '\u{202B}' => Some((BidiPair::Embedding, true)),
        '\u{202C}' => Some((BidiPair::Embedding, false)),
        '\u{2066}'..='\u{2068}' => Some((BidiPair::Isolate, true)),
        '\u{2069}' => Some((BidiPair::Isolate, false)),
        _ => None,
    }
}

/// Sanitize every text of an event that a person reads, so no widget or CLI print has to. Ids
/// stay as the network spells them: they are keys that must match the stored rows.
fn sanitize_event(event: &mut Event) {
    match event {
        Event::Conversation(c) => sanitize_conversation(c),
        Event::Message(m) => sanitize_message(m),
        Event::Reaction { reaction, .. } => sanitize_reaction(reaction),
        Event::Reactions { reactions, .. } => reactions.iter_mut().for_each(sanitize_reaction),
        Event::PollVote { vote, .. } => sanitize(&mut vote.sender),
        Event::Log(s) | Event::LoginFailed(s) => sanitize(s),
        _ => {}
    }
}

/// The TUI shows the title, the participants and a draft in the list and the header.
fn sanitize_conversation(c: &mut Conversation) {
    sanitize(&mut c.title);
    c.participants.iter_mut().for_each(sanitize);
    if let Some(draft) = &mut c.draft {
        sanitize(&mut draft.body);
    }
}

/// A message carries the texts of its attachments, reactions and poll too.
fn sanitize_message(m: &mut Message) {
    sanitize(&mut m.body);
    sanitize(&mut m.sender);
    for attachment in &mut m.attachments {
        sanitize(&mut attachment.mime);
        if let Some(name) = &mut attachment.filename {
            sanitize(name);
        }
    }
    m.reactions.iter_mut().for_each(sanitize_reaction);
    if let Some(poll) = &mut m.poll {
        poll.options.iter_mut().for_each(sanitize);
        poll.votes
            .iter_mut()
            .for_each(|vote| sanitize(&mut vote.sender));
    }
}

/// The TUI shows the emoji and the name of a reaction under the message.
fn sanitize_reaction(reaction: &mut Reaction) {
    sanitize(&mut reaction.emoji);
    sanitize(&mut reaction.sender);
}

/// An adapter log line with each word that looks like a network id redacted. Adapters write
/// free text, and the log file must not keep phone numbers or account ids.
pub(super) fn redact_ids(line: &str) -> String {
    line.split(' ')
        .map(|word| {
            if looks_like_id(word) {
                redact(word)
            } else {
                word.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Phone numbers, UUIDs, JIDs and user ids are long and carry digits, and Slack ids are upper
/// case with a few digits. Counts and words are neither. A part after a colon counts alone.
fn looks_like_id(word: &str) -> bool {
    word.split(':')
        .map(|part| part.trim_matches(|c: char| c.is_ascii_punctuation() && c != '+'))
        .any(|part| {
            let digits = part.chars().filter(char::is_ascii_digit).count();
            let upper = part
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
            part.chars().count() >= 8 && (digits >= 4 || (digits >= 1 && upper))
        })
}

/// The conversation of an event. An event without a conversation gives `None`.
fn conv_of(event: &Event) -> Option<&ConvId> {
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
/// How many receipts wait for their message at most (`Daemon::early_receipts`).
const EARLY_RECEIPTS: usize = 1_000;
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

/// Log a failed attempt to store `event`. The result tells whether another attempt can fix it.
fn try_again(account: &str, event: &Event, e: &anyhow::Error, attempt: u32) -> bool {
    if !is_busy(e) {
        tracing::warn!("dispatch failed: {e:#}");
        return false;
    }
    if attempt == DISPATCH_ATTEMPTS {
        let what = what_of(event);
        tracing::error!("[{account}] lost {what} after {DISPATCH_ATTEMPTS} attempts: {e:#}");
        return false;
    }
    // A handler can commit a first step and fail on a later one. Then it must push on the
    // next attempt too (`on_merge` keeps `merges_due`, `on_muted` reads before it writes).
    let what = what_of(event);
    tracing::info!("[{account}] store busy, {what} tried again: {e:#}");
    true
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
        for attempt in 1..=DISPATCH_ATTEMPTS {
            let Err(e) = self.dispatch(ev.clone()).await else {
                return;
            };
            if !try_again(&ev.account, &ev.event, &e, attempt) {
                return;
            }
            tokio::time::sleep(DISPATCH_PAUSE).await;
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
            Event::Message(m) => Some(self.on_message(&account, m).await?),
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

    async fn on_message(&self, account: &str, mut m: Message) -> Result<Push> {
        let network = self.adapters.get(account).map(|a| a.network);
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
        let merged = self
            .store
            .store_message(m, placeholder, merge_message)
            .await?;
        if early.is_some() {
            // By both ids: a store that re-keys the message must not leave the entry behind.
            self.spend_early_receipt(&id);
            self.spend_early_receipt(&merged.id);
        }
        // Unread count and ordering live in the store. The debounced push carries them, so the
        // TUI never has to guess (it cannot tell imports from live messages).
        self.touch(merged.conv.clone()).await;
        Ok(Push::Message(merged))
    }

    /// A reaction or a vote changes a stored message. The daemon pushes a changed message.
    async fn on_annotation(&self, account: &str, event: Event) -> Result<Option<Push>> {
        match event {
            Event::Reaction {
                message_id,
                reaction,
                removed,
                ..
            } => {
                self.on_reaction(account, &message_id, reaction, removed)
                    .await
            }
            Event::Reactions {
                message_id,
                reactions,
                keep_own,
                ..
            } => self.on_reactions(&message_id, reactions, keep_own).await,
            Event::PollVote {
                message_id, vote, ..
            } => self.on_poll_vote(&message_id, vote).await,
            Event::PollClosed { message_id, .. } => self.on_poll_closed(&message_id).await,
            _ => Ok(None),
        }
    }

    /// A reaction replaces the sender's earlier one (only the same emoji where the network keeps
    /// several per sender). `removed` drops it.
    async fn on_reaction(
        &self,
        account: &str,
        message_id: &str,
        reaction: Reaction,
        removed: bool,
    ) -> Result<Option<Push>> {
        let several = self.several_reactions(account);
        let m = self
            .store
            .update_message(message_id, |m| {
                m.reactions.retain(|r| {
                    r.sender_id != reaction.sender_id || (several && r.emoji != reaction.emoji)
                });
                if !removed {
                    m.reactions.push(reaction);
                }
                true
            })
            .await?;
        Ok(m.map(Push::Message))
    }

    /// Whether the account's network keeps several reactions per sender (one per emoji).
    pub(super) fn several_reactions(&self, account: &str) -> bool {
        self.adapters
            .get(account)
            .is_some_and(|a| !a.network.one_reaction_per_sender())
    }

    /// A message's complete reactions from the network. The daemon pushes only changed
    /// reactions, so an import of unchanged messages broadcasts nothing.
    async fn on_reactions(
        &self,
        message_id: &str,
        reactions: Vec<Reaction>,
        keep_own: bool,
    ) -> Result<Option<Push>> {
        let mut changed = false;
        let m = self
            .store
            .update_message(message_id, |m| {
                changed = replace_reactions(m, reactions, keep_own);
                changed
            })
            .await?;
        Ok(m.filter(|_| changed).map(Push::Message))
    }

    /// A vote on a poll. The daemon records it on the poll message and pushes a changed poll. A
    /// vote on a message that is no poll, or on a closed poll, changes nothing.
    async fn on_poll_vote(&self, message_id: &str, vote: PollVote) -> Result<Option<Push>> {
        let mut changed = false;
        let m = self
            .store
            .update_message(message_id, |m| {
                if let Some(poll) = m.poll.as_mut().filter(|p| !p.closed) {
                    changed = poll.record(vote);
                }
                changed
            })
            .await?;
        Ok(m.filter(|_| changed).map(Push::Message))
    }

    /// The author ended a poll: no vote changes it any more.
    async fn on_poll_closed(&self, message_id: &str) -> Result<Option<Push>> {
        let mut changed = false;
        let m = self
            .store
            .update_message(message_id, |m| {
                if let Some(poll) = m.poll.as_mut().filter(|p| !p.closed) {
                    poll.closed = true;
                    changed = true;
                }
                changed
            })
            .await?;
        Ok(m.filter(|_| changed).map(Push::Message))
    }

    /// A mute changed on the network. The stored row follows and goes out. Unknown chats and
    /// repeats of the stored state (full syncs, the echo of our own `:mute`) push nothing. This
    /// function reads the row before the write, so a busy store after the write cannot lose the
    /// push.
    async fn on_muted(&self, conv: &ConvId, muted: bool) -> Result<Option<Push>> {
        let Some(mut row) = self.store.conversation(conv).await? else {
            return Ok(None);
        };
        if row.muted == muted || !self.store.set_muted(conv, muted).await? {
            return Ok(None);
        }
        row.muted = muted;
        Ok(Some(Push::Conversation(row)))
    }

    /// A receipt for an unknown message waits for it. The send echo comes after the network
    /// call returns, and a fast receipt can come before it.
    async fn on_receipt(&self, message_id: &str, delivery: Delivery) -> Result<Option<Push>> {
        let mut moved = false;
        let early = delivery.clone();
        let m = self
            .store
            .update_message(message_id, |m| {
                moved = delivery_rank(&delivery) > delivery_rank(&m.delivery);
                if moved {
                    m.delivery = delivery;
                }
                moved
            })
            .await?;
        if m.is_none() {
            self.keep_early_receipt(message_id, early);
        }
        Ok(m.filter(|_| moved).map(Push::Message))
    }

    /// Keep the best receipt of a message that the store does not hold yet. When the map is
    /// full, the oldest goes, so receipts of messages that never come do not pile up.
    fn keep_early_receipt(&self, message_id: &str, delivery: Delivery) {
        let mut early = self
            .early_receipts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(kept) = early.get_mut(message_id) {
            if delivery_rank(&delivery) > delivery_rank(kept) {
                *kept = delivery;
            }
            return;
        }
        if early.len() >= EARLY_RECEIPTS {
            early.shift_remove_index(0);
        }
        early.insert(message_id.to_owned(), delivery);
    }

    /// The waiting receipt of `message_id`, or `None`. It stays until the store holds the
    /// message.
    fn early_receipt(&self, message_id: &str) -> Option<Delivery> {
        self.early_receipts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(message_id)
            .cloned()
    }

    /// The store holds the message of a waiting receipt, so the receipt is spent.
    fn spend_early_receipt(&self, message_id: &str) {
        self.early_receipts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shift_remove(message_id);
    }

    /// A stored conversation that the adapter no longer lists can be gone on the network side.
    /// Or the listing can be short. So the first miss marks a chat, and a miss a day later
    /// (`SWEEP_CONFIRM` in the store) removes it. The delete of a long chat runs the search
    /// index trigger per message. So it runs beside the event loop, one transaction per chat,
    /// and the daemon pushes each change after its transaction. Each transaction keeps a chat that
    /// had activity after the snapshot or that the user pinned or drafted. One task at a time
    /// runs per account.
    async fn on_conversations_complete(&self, account: &str, ids: Vec<ConvId>) -> Result<()> {
        let keep: HashSet<ConvId> = ids.into_iter().collect();
        for conv in self.store.relist_listed(account, &keep).await? {
            self.touch(conv).await;
        }
        let stale: Vec<(ConvId, i64)> = self
            .store
            .conversation_activity(account)
            .await?
            .into_iter()
            .filter(|(c, _)| !keep.contains(c))
            .collect();
        if stale.is_empty() {
            return Ok(());
        }
        let Some(sweep) = StaleSweep::start(&self.sweeping, account) else {
            tracing::info!(
                "[{account}] a sweep of stale conversations runs already, so the stale chats of this list wait for the next one"
            );
            return Ok(());
        };
        tracing::info!("[{account}] {} chats are not in the listing", stale.len());
        let sweeper = Sweeper {
            sweep,
            store: self.store.clone(),
            bcast: self.bcast.clone(),
            kept_logged: Arc::clone(&self.kept_logged),
        };
        tokio::spawn(sweeper.run(stale));
        Ok(())
    }

    /// The network removed one chat (Messages.app deleted it, Slack archived it). A pinned or
    /// drafted chat stays with its mark. So the removal reaches the clients only after the
    /// store deleted the rows.
    async fn on_conversation_removed(&self, conv: ConvId) -> Result<Option<Push>> {
        if self.store.delete_unlisted(&conv, None).await? == Unlisted::Kept {
            log_kept(&self.kept_logged, &conv);
            return Ok(self
                .store
                .conversation(&conv)
                .await?
                .map(Push::Conversation));
        }
        Ok(Some(Push::ConversationRemoved { conv }))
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

    /// Push the touched rows. The result tells whether all of them went out. A failed one
    /// stays touched.
    async fn push_touched(&self) -> bool {
        let ids: Vec<ConvId> = std::mem::take(&mut *self.touched.lock().await)
            .into_iter()
            .collect();
        let mut all = true;
        for id in ids {
            if let Err(e) = self.push_conversation(&id).await {
                tracing::warn!("push conversation {}: {e:#}", id.redacted());
                self.touch(id).await;
                all = false;
            }
        }
        all
    }
}

/// One line for a chat that the network dropped and the user still wants, once per run. Each
/// listing names it again, and Signal removes Note to Self on each start.
fn log_kept(logged: &std::sync::Mutex<HashSet<ConvId>>, conv: &ConvId) {
    let fresh = logged.lock().is_ok_and(|mut set| set.insert(conv.clone()));
    if fresh {
        tracing::info!(
            "kept {}, pinned or drafted, the network no longer lists it",
            conv.redacted()
        );
    }
}

/// What the sweep task of one listing holds: the account mark and the handles that it writes
/// and pushes through.
struct Sweeper {
    sweep: StaleSweep,
    store: crate::store::Store,
    bcast: tokio::sync::broadcast::Sender<Pushed>,
    kept_logged: Arc<std::sync::Mutex<HashSet<ConvId>>>,
}

impl Sweeper {
    /// Mark or remove each stale chat of one listing in turn. Log the count of each outcome, so
    /// a short listing shows in the log. At the end, this task lifts the sweep mark of the
    /// account.
    async fn run(self, stale: Vec<(ConvId, i64)>) {
        let (mut marked, mut removed) = (0_usize, 0_usize);
        for (conv, seen_activity) in stale {
            match self.one(conv, seen_activity).await {
                Some(Unlisted::Marked) => marked += 1,
                Some(Unlisted::Removed) => removed += 1,
                _ => {}
            }
        }
        tracing::info!(
            "[{}] {marked} chats marked unlisted until a later miss, {removed} removed after a second miss",
            self.sweep.account
        );
    }

    /// Mark, keep or remove one stale chat and push what changed. A store error gives `None`.
    async fn one(&self, conv: ConvId, seen_activity: i64) -> Option<Unlisted> {
        let account = &self.sweep.account;
        let outcome = self.store.delete_unlisted(&conv, Some(seen_activity)).await;
        match &outcome {
            Ok(Unlisted::Removed) => {
                let push = Push::ConversationRemoved { conv };
                let account = account.clone();
                let _ = self
                    .bcast
                    .send(Pushed::Account(AccountPush { account, push }));
            }
            // The clients see no mark before a second miss, so there is nothing to push.
            Ok(Unlisted::Marked) => {}
            Ok(Unlisted::Kept) => {
                log_kept(&self.kept_logged, &conv);
                push_kept(&self.store, &self.bcast, account, &conv).await;
            }
            Ok(Unlisted::Untouched) => tracing::info!("kept {}: active again", conv.redacted()),
            Err(e) => tracing::warn!("dropping {}: {e:#}", conv.redacted()),
        }
        outcome.ok()
    }
}

/// Push the row of a kept chat from the sweep task, so the clients show its `unlisted` mark at
/// once.
async fn push_kept(
    store: &crate::store::Store,
    bcast: &tokio::sync::broadcast::Sender<Pushed>,
    account: &str,
    conv: &ConvId,
) {
    match store.conversation(conv).await {
        Ok(Some(c)) => {
            let push = Push::Conversation(c);
            let account = account.to_owned();
            let _ = bcast.send(Pushed::Account(AccountPush { account, push }));
        }
        Ok(None) => {}
        Err(e) => tracing::warn!("push kept {}: {e:#}", conv.redacted()),
    }
}

/// Marks an account as swept while it lives, so two `ConversationsComplete` events never start
/// two deleters.
struct StaleSweep {
    account: String,
    running: Arc<std::sync::Mutex<HashSet<String>>>,
}

impl StaleSweep {
    /// When a sweep of the account runs already, this gives `None`.
    fn start(running: &Arc<std::sync::Mutex<HashSet<String>>>, account: &str) -> Option<Self> {
        let fresh = running
            .lock()
            .is_ok_and(|mut set| set.insert(account.to_owned()));
        fresh.then(|| Self {
            account: account.to_owned(),
            running: Arc::clone(running),
        })
    }
}

impl Drop for StaleSweep {
    fn drop(&mut self) {
        if let Ok(mut set) = self.running.lock() {
            set.remove(&self.account);
        }
    }
}

/// A thread that we did not see as a conversation yet (a brand-new DM, for example). Announce
/// it with what the first message tells us. The adapter's real description replaces it later.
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

    #[test]
    fn one_sweep_runs_per_account() {
        let running = Arc::default();
        let first = StaleSweep::start(&running, "signal").unwrap();
        assert!(StaleSweep::start(&running, "signal").is_none());
        assert!(StaleSweep::start(&running, "telegram").is_some());
        drop(first);
        assert!(StaleSweep::start(&running, "signal").is_some());
    }

    #[test]
    fn sanitize_drops_escape_sequences_but_keeps_newlines() {
        let mut s = "hi\x1b]52;c;SGVsbG8=\x07 there\nnext\tcol".to_owned();
        sanitize(&mut s);
        assert_eq!(s, "hi]52;c;SGVsbG8= there\nnext\tcol");
    }

    #[test]
    fn sanitize_drops_the_bidi_overrides_and_keeps_balanced_pairs() {
        let kept = "\u{202A}a\u{202C} \u{202B}ب\u{202C} \u{2066}c\u{2069} \u{2067}d\u{2068}e\u{2069}\u{2069}";
        let mut s = format!("\u{202D}{kept}\u{202E}");
        sanitize(&mut s);
        assert_eq!(s, kept);
        let hebrew = "\u{202B}שלום \u{2067}דנה\u{2069}\u{202C}";
        let mut s = hebrew.to_owned();
        sanitize(&mut s);
        assert_eq!(s, hebrew, "balanced Hebrew text stays");
    }

    #[test]
    fn sanitize_drops_unbalanced_bidi_marks() {
        let cases = [
            ("Bob\u{202B}", "Bob", "an unterminated RLE"),
            ("\u{202C}Bob", "Bob", "a lone PDF"),
            ("\u{2068}Bob", "Bob", "an unterminated FSI"),
            ("Bob\u{2069}", "Bob", "a lone PDI"),
            (
                "\u{202B}a\u{202B}b\u{202C}",
                "a\u{202B}b\u{202C}",
                "the outer RLE",
            ),
            ("\u{202B}a\u{2069}", "a", "a PDI does not close an RLE"),
        ];
        for (text, expected, what) in cases {
            let mut s = text.to_owned();
            sanitize(&mut s);
            assert_eq!(s, expected, "{what}");
        }
    }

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
        let reaction = Reaction::new("👍", crate::model::Author::of(false, "Alice", "+49"), 20);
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
