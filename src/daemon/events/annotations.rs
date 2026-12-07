//! Events that change a stored message or chat: reactions, poll votes, mutes and delivery
//! receipts, with the receipts that come before their message.

use anyhow::Result;

use crate::{
    adapter::Event,
    daemon::{
        Daemon,
        merge::{delivery_rank, replace_reactions},
    },
    ipc::Push,
    model::{ConvId, Delivery, PollVote, Reaction},
};

/// How many receipts wait for their message at most (`Daemon::early_receipts`).
const EARLY_RECEIPTS: usize = 1_000;

/// Put one reaction or its removal into `reactions`, so that only a change writes and pushes.
/// The newer stored reaction of the sender wins, because events can arrive out of order.
fn apply_reaction(
    reactions: &mut Vec<Reaction>,
    reaction: Reaction,
    removed: bool,
    several: bool,
) -> bool {
    let same =
        |r: &Reaction| r.sender_id == reaction.sender_id && (!several || r.emoji == reaction.emoji);
    if reactions.iter().any(|r| same(r) && r.ts > reaction.ts) {
        return false;
    }
    let old: Vec<&Reaction> = reactions.iter().filter(|r| same(r)).collect();
    let new: Vec<&Reaction> = if removed { vec![] } else { vec![&reaction] };
    if old == new {
        return false;
    }
    reactions.retain(|r| !same(r));
    if !removed {
        reactions.push(reaction);
    }
    true
}

impl Daemon {
    /// A reaction or a vote changes a stored message. The daemon pushes a changed message.
    pub(super) async fn on_annotation(&self, account: &str, event: Event) -> Result<Option<Push>> {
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
    /// several per sender). `removed` drops it. A repeat or an older reaction changes nothing.
    async fn on_reaction(
        &self,
        account: &str,
        message_id: &str,
        reaction: Reaction,
        removed: bool,
    ) -> Result<Option<Push>> {
        let several = self.several_reactions(account);
        let mut changed = false;
        let m = self
            .store
            .update_message(message_id, |m| {
                changed = apply_reaction(&mut m.reactions, reaction, removed, several);
                changed
            })
            .await?;
        Ok(m.filter(|_| changed).map(Push::Message))
    }

    /// Whether the account's network keeps several reactions per sender (one per emoji).
    pub(in crate::daemon) fn several_reactions(&self, account: &str) -> bool {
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
    pub(super) async fn on_muted(&self, conv: &ConvId, muted: bool) -> Result<Option<Push>> {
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
    pub(super) async fn on_receipt(
        &self,
        message_id: &str,
        delivery: Delivery,
    ) -> Result<Option<Push>> {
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
    pub(super) fn early_receipt(&self, message_id: &str) -> Option<Delivery> {
        self.early_receipts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(message_id)
            .cloned()
    }

    /// The store holds the message of a waiting receipt, so the receipt is spent.
    pub(super) fn spend_early_receipt(&self, message_id: &str) {
        self.early_receipts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shift_remove(message_id);
    }
}
