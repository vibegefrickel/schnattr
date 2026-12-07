//! Merges. A chat that the network re-keyed joins its new key, and a re-emitted message joins
//! its stored row.

use std::path::Path;

use anyhow::Result;

use super::Daemon;
use crate::{
    adapters::common,
    ipc::Push,
    model::{Attachment, ConvId, Delivery, ME, Message, MsgKind, Network, Reaction, redact},
};

impl Daemon {
    /// A chat that the network re-keyed joins its new key. Clients get the merged row, then
    /// follow `from` to it. A merge stays within the account. When the store does not hold the
    /// old chat, only its delete marker moves. When the old chat merges into a deleted chat
    /// with nothing newer, the daemon forgets the old one too. A retry after a busy store finds
    /// nothing to merge, so `merges_due` keeps the stored merge until its follow-up ran.
    pub(super) async fn on_merge(&self, account: &str, from: ConvId, into: ConvId) -> Result<()> {
        if !same_account(account, &from, &into) {
            return Ok(());
        }
        let merged = self
            .store
            .merge_conversation(&from, &into, merge_message)
            .await?;
        let pair = (from, into);
        let mut due = self.merges_due.lock().await;
        if merged {
            due.insert(pair.clone());
        } else if !due.contains(&pair) {
            return Ok(());
        }
        drop(due);
        let (from, into) = &pair;
        self.after_merge(account, from, into).await?;
        self.merges_due.lock().await.remove(&pair);
        Ok(())
    }

    /// What a stored merge owes the clients. Each step can run again after a busy store.
    async fn after_merge(&self, account: &str, from: &ConvId, into: &ConvId) -> Result<()> {
        self.parked.lock().await.remove(from);
        if !self.store.conversation_exists(into).await? {
            tracing::info!("dropped {}, merged into a deleted chat", from.redacted());
            self.hide(from).await;
            return Ok(());
        }
        tracing::info!("merged {} into {}", from.redacted(), into.redacted());
        self.revive_parked(into).await?;
        self.touched.lock().await.remove(from);
        self.push_conversation(into).await?;
        self.broadcast(
            account,
            Push::ConversationMerged {
                from: from.clone(),
                into: into.clone(),
            },
        );
        Ok(())
    }

    /// A merge brought a deleted chat back, with the name of its last announcement and not the
    /// name of the old chat. The parked row goes only after the store holds it, so a retry
    /// still finds it.
    async fn revive_parked(&self, conv: &ConvId) -> Result<()> {
        let parked = self.parked.lock().await.get(conv).cloned();
        if let Some(c) = parked {
            self.on_conversation(c).await?;
            self.parked.lock().await.remove(conv);
        }
        Ok(())
    }

    /// A merge that touches a block merges nothing. A blocked `from` moves its block to `into`.
    /// A blocked `into` takes `from` with it (forgotten, clients drop it). So nothing of a
    /// blocked contact stays reachable under either key. The result tells whether either was
    /// blocked. A merge without a block also hands the delete marker of `from` to `into` here.
    /// `dispatch` holds the deleted set from its guard to the end of `on_merge`, so only this
    /// step can write it.
    pub(super) async fn carry_block(
        &self,
        account: &str,
        from: &ConvId,
        into: &ConvId,
    ) -> Result<bool> {
        if !same_account(account, from, into) {
            return Ok(false);
        }
        let blocked = self.move_block(from, into).await?;
        if !blocked {
            self.carry_delete(from, into).await?;
        }
        Ok(blocked)
    }

    /// `into` takes the later delete marker of the two chats, as `Store::merge_conversation`
    /// does in the store. So a re-import under the new key stays out. `from` keeps its own.
    /// When a newer message brings `from` back, its parked row names `into`.
    async fn carry_delete(&self, from: &ConvId, into: &ConvId) -> Result<()> {
        let mut deleted = self.deleted.write().await;
        let Some(&upto) = deleted.get(from) else {
            return Ok(());
        };
        let marker = deleted.entry(into.clone()).or_insert(upto);
        *marker = (*marker).max(upto);
        drop(deleted);
        if self.store.conversation_exists(into).await? {
            return Ok(());
        }
        let mut parked = self.parked.lock().await;
        if let Some(mut row) = parked.remove(from) {
            row.id = into.clone();
            parked.entry(into.clone()).or_insert(row);
        }
        Ok(())
    }

    /// The block part of [`Self::carry_block`]. The result tells whether either chat was
    /// blocked.
    async fn move_block(&self, from: &ConvId, into: &ConvId) -> Result<bool> {
        let (from_blocked, into_blocked) = {
            let blocked = self.blocked.read().await;
            (blocked.contains(from), blocked.contains(into))
        };
        if from_blocked {
            return self.block_new_key(from, into).await;
        }
        if !into_blocked || !self.store.conversation_exists(from).await? {
            return Ok(into_blocked);
        }
        self.store.delete_conversation(from).await?;
        tracing::info!("dropped {}, merged into a blocked chat", from.redacted());
        self.hide(from).await;
        Ok(true)
    }

    /// Block `into` (and forget it, clients drop it) instead of a merge, and unblock `from`. A
    /// block of `from` that still waits for the network (in the set, not stored yet) moves too.
    /// When it settles, it also stores `from`. If it fails, `take_back` frees only `from`, and
    /// `into` stays blocked without a network block. This case is rare, and `unblock` undoes it.
    async fn block_new_key(&self, from: &ConvId, into: &ConvId) -> Result<bool> {
        let mut blocked = self.blocked.write().await;
        if !blocked.contains(from) {
            return Ok(false);
        }
        self.store.move_block(from, into).await?;
        blocked.remove(from);
        blocked.insert(into.clone());
        drop(blocked);
        tracing::info!("block of {} moved to {}", from.redacted(), into.redacted());
        self.hide(into).await;
        Ok(true)
    }
}

/// A merge names two chats of `account` that differ.
fn same_account(account: &str, from: &ConvId, into: &ConvId) -> bool {
    from != into && from.account == account && into.account == account
}

/// Re-emitted messages (edits, delivery updates) must not lose what the store already knows.
/// A tombstone is the exception. Nothing of the deleted content can survive it, but the row
/// keeps its author. An edit only brings new text, and only from the author of the message.
/// Adapters without a store (`WhatsApp`) stamp it with the edit time, which must not move the
/// message in the timeline.
pub(super) fn merge_message(mut m: Message, mut old: Message) -> Message {
    if delivery_rank(&old.delivery) > delivery_rank(&m.delivery) {
        m.delivery = old.delivery.clone();
    }
    if m.kind == MsgKind::Deleted && is_forged_whatsapp_delete(&m, &old) {
        return old;
    }
    if m.kind == MsgKind::Deleted {
        // A delete does not move a message (WhatsApp stamps the revoke time), and an already
        // read message must not become unread by its delete. A delete names no author that the
        // daemon trusts (Telegram names none, a group member can send one for any message). So
        // the stored author stays, and our message never turns into an unread incoming one.
        m.ts = old.ts;
        m.sender = old.sender;
        m.sender_id = old.sender_id;
        m.from_me = old.from_me;
        m.body.clear();
        m.attachments.clear();
        m.reactions.clear();
        m.poll = None;
        return m;
    }
    let refused = if m.edited_at.is_some() {
        !same_author(&m, &old)
    } else {
        is_forged_re_emit(&m, &old)
    };
    if refused {
        log_refused_edit(&old);
        return old;
    }
    if old.kind == MsgKind::Deleted {
        // A delete is final. A late edit or a re-import of the original keeps the tombstone.
        return Message {
            delivery: m.delivery,
            ..old
        };
    }
    if m.edited_at.is_some() && m.edited_at < old.edited_at {
        // An older edit comes after a newer one. The later edit wins, as in `moved_is_new`.
        return Message {
            delivery: m.delivery,
            ..old
        };
    }
    if !m.attachments.iter().any(Attachment::is_long_text) {
        // The adapter fetched the long text of a Signal message into the body, or an edit
        // replaced the text. The file that an earlier run stored for it says nothing more.
        old.attachments.retain(|a| !a.is_long_text());
    }
    if m.edited_at.is_some() {
        // The same sender can come with a better name than the stored row (a placeholder).
        let renamed = m.sender_id == old.sender_id && !m.sender.trim().is_empty();
        // An edit of a caption comes as text, and the photo stays.
        let kind = if old.kind == MsgKind::Media && m.kind == MsgKind::Text {
            old.kind
        } else {
            m.kind
        };
        return Message {
            body: m.body,
            edited_at: m.edited_at,
            kind,
            delivery: m.delivery,
            sender: if renamed { m.sender } else { old.sender },
            ..old
        };
    }
    if old.edited_at.is_some() {
        // The original of an edited message comes again (a re-import that lists the edit
        // first, presage hands the history out newest first). The stored text is the newer one.
        m.body = old.body;
        m.edited_at = old.edited_at;
        m.kind = old.kind;
    }
    if m.reactions.is_empty() {
        m.reactions = old.reactions;
    }
    // A re-import of a poll brings its options, never its votes. The stored votes and the
    // close stay.
    if let (Some(poll), Some(stored)) = (m.poll.as_mut(), old.poll) {
        poll.votes = stored.votes;
        poll.closed = stored.closed;
    }
    keep_measurements(&mut m.attachments, &old.attachments);
    if m.attachments.iter().all(|a| a.local_path.is_none())
        && old.attachments.iter().any(|a| a.local_path.is_some())
    {
        m.attachments = keep_downloads(m.attachments, old.attachments);
    }
    m
}

/// A re-import that does not know the duration or the size of an attachment keeps the stored
/// one. A Signal pointer has no duration, so our own voice note keeps the length of its echo.
fn keep_measurements(new: &mut [Attachment], stored: &[Attachment]) {
    for (attachment, old) in new.iter_mut().zip(stored) {
        attachment.duration_ms = attachment.duration_ms.or(old.duration_ms);
        attachment.width = attachment.width.or(old.width);
        attachment.height = attachment.height.or(old.height);
    }
}

/// The stored attachments keep their downloaded files, except where the adapter demoted one.
/// Then the new attachment points at the stored path as its `remote_ref` and no longer at a
/// file.
fn keep_downloads(new: Vec<Attachment>, stored: Vec<Attachment>) -> Vec<Attachment> {
    let mut new = new.into_iter();
    stored
        .into_iter()
        .map(|old| match new.next() {
            Some(a) if is_demoted(&a, &old) => a,
            Some(a) => with_marks_of(old, a),
            None => old,
        })
        .collect()
}

/// A kept download gets the animation mark and the Live Photo motion of the re-import, so a row
/// from before these fields learns them.
fn with_marks_of(mut old: Attachment, new: Attachment) -> Attachment {
    old.animated |= new.animated;
    old.motion = new.motion.or(old.motion);
    old
}

/// Whether `new` is the stored file of `old`, given back to the adapter as a remote handle.
fn is_demoted(new: &Attachment, old: &Attachment) -> bool {
    new.local_path.is_none()
        && new
            .remote_ref
            .as_deref()
            .zip(old.local_path.as_deref())
            .is_some_and(|(remote, path)| Path::new(remote) == path)
}

/// Whether `edit` comes from the author of `old`. Our own edits carry `ME`. Where Telegram
/// rebuilds them from memory, they carry an empty id.
fn same_author(edit: &Message, old: &Message) -> bool {
    edit.from_me == old.from_me && (edit.from_me || edit.sender_id == old.sender_id)
}

/// Whether a re-emit that is not an edit comes from another author than the stored row. The
/// sender picks the id on Signal (the sent timestamp) and on `WhatsApp` (the stanza id). `WhatsApp`
/// names one person by a LID and by a phone number, and the adapter knows the pair only after it
/// learns it. So there only `from_me` and two different ids of one form mark a forgery.
fn is_forged_re_emit(m: &Message, old: &Message) -> bool {
    let account = old.conv.account.as_str();
    if account == Network::Signal.name() {
        return !same_author(m, old);
    }
    // shortcut: a member under one form can still forge the row of a member under the other form
    // (a LID against a phone number, in both directions). The main exposure is a history-synced
    // group row of a LID that the session store did not map. Close it when the store keeps the
    // participant of each message.
    account == Network::Whatsapp.name() && is_other_whatsapp_author(m, old)
}

/// Whether `m` names another author than `old` on `WhatsApp`: another side, or another id of
/// the same form. A LID against a phone number can be one person, so it counts as the same.
fn is_other_whatsapp_author(m: &Message, old: &Message) -> bool {
    m.from_me != old.from_me
        || (!m.from_me
            && m.sender_id != old.sender_id
            && id_form(&m.sender_id) == id_form(&old.sender_id))
}

/// Whether a `WhatsApp` tombstone comes from another author than the stored row. Only the
/// author deletes there: the adapter gives the revoke of a group admin the author of its target.
/// The adapter forgets its targets at a restart, so the daemon checks here too.
fn is_forged_whatsapp_delete(m: &Message, old: &Message) -> bool {
    let forged = old.conv.account == Network::Whatsapp.name() && is_other_whatsapp_author(m, old);
    if forged {
        let network_id = common::network_id(&old.id).unwrap_or_default();
        tracing::info!(
            "refused a delete of {} {} from another sender",
            old.conv.redacted(),
            redact(network_id)
        );
    }
    forged
}

/// The server part of a `WhatsApp` id (`lid`, `s.whatsapp.net`): the form of the id.
fn id_form(id: &str) -> Option<&str> {
    id.rsplit_once('@').map(|(_, server)| server)
}

/// A refused edit or re-emit, redacted. `WhatsApp` logs it at `info`. Its group senders go through a LID
/// map that the run learns over time. So a real edit can come under the other id of its author.
fn log_refused_edit(old: &Message) {
    let network_id = common::network_id(&old.id).unwrap_or_default();
    let what = format!("{} {}", old.conv.redacted(), redact(network_id));
    if old.conv.account == Network::Whatsapp.name() {
        tracing::info!("refused an edit or a re-emit of {what} from another sender id");
    } else {
        tracing::debug!("refused an edit or a re-emit of {what} from another sender");
    }
}

/// Replace a message's reactions with the network's complete list. With `keep_own` and a list
/// that does not name ours, our stored one stays. This function then lowers the emoji's
/// "+N more" stand-in (whose count includes us) by one. The result tells whether anything
/// changed.
pub(super) fn replace_reactions(
    m: &mut Message,
    mut reactions: Vec<Reaction>,
    keep_own: bool,
) -> bool {
    if keep_own && !reactions.iter().any(|r| r.sender_id == ME) {
        for own in m.reactions.iter().filter(|r| r.sender_id == ME) {
            common::lower_unlisted(&mut reactions, &own.emoji);
            reactions.push(own.clone());
        }
    }
    if m.reactions == reactions {
        return false;
    }
    m.reactions = reactions;
    true
}

/// Delivery only moves forward. `Failed` outranks `Pending` alone. A later real receipt (or a
/// retry) must be able to replace it.
pub(super) const fn delivery_rank(d: &Delivery) -> u8 {
    match d {
        Delivery::Pending => 0,
        Delivery::Sent | Delivery::Failed(_) => 1,
        Delivery::Delivered => 2,
        Delivery::Read => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Author;

    #[test]
    fn delivery_never_regresses_but_failed_can_be_replaced() {
        let failed = Delivery::Failed("x".into());
        assert!(delivery_rank(&Delivery::Read) > delivery_rank(&Delivery::Delivered));
        assert!(delivery_rank(&Delivery::Delivered) > delivery_rank(&failed));
        assert!(delivery_rank(&failed) > delivery_rank(&Delivery::Pending));
        assert!(delivery_rank(&failed) <= delivery_rank(&Delivery::Sent));
    }

    #[test]
    fn a_tombstone_replaces_body_attachments_and_reactions() {
        let conv: ConvId = "signal:+49".parse().unwrap();
        let mut old = Message::own(
            conv.clone(),
            "signal:+49:1".into(),
            5,
            "photo".into(),
            None,
            vec![Attachment {
                local_path: Some("/tmp/x.jpg".into()),
                ..Attachment::new("signal:+49:1:a0".into(), "image/jpeg")
            }],
        );
        old.delivery = Delivery::Read;
        old.reactions.push(Reaction {
            emoji: "👍".into(),
            sender: "Alice".into(),
            sender_id: "alice-uuid".into(),
            ts: 6,
        });
        let tomb = Message::tombstone("signal:+49:1".into(), conv, 5, Author::Me);
        let merged = merge_message(tomb, old);
        assert_eq!(merged.kind, MsgKind::Deleted);
        assert!(merged.body.is_empty());
        assert!(merged.attachments.is_empty());
        assert!(merged.reactions.is_empty());
        assert_eq!(
            merged.delivery,
            Delivery::Read,
            "delivery still never regresses"
        );
    }

    #[test]
    fn the_original_of_an_edited_message_keeps_the_edit() {
        let conv: ConvId = "signal:+49".parse().unwrap();
        let mut edited = Message::own(
            conv.clone(),
            "signal:+49:1".into(),
            5,
            "fixed".into(),
            None,
            Vec::new(),
        );
        edited.edited_at = Some(9);
        let original = Message::own(
            conv,
            "signal:+49:1".into(),
            5,
            "fixd".into(),
            None,
            Vec::new(),
        );
        let merged = merge_message(original, edited);
        assert_eq!((merged.body.as_str(), merged.edited_at), ("fixed", Some(9)));
        assert_eq!(merged.kind, MsgKind::Text);
    }

    #[test]
    fn a_plain_re_emit_keeps_reactions_and_downloaded_files_but_takes_new_ones() {
        let conv: ConvId = "signal:+49".parse().unwrap();
        let file = |local: Option<&str>| Attachment {
            local_path: local.map(Into::into),
            ..Attachment::new("signal:+49:1:a0".into(), "image/jpeg")
        };
        let mut old = Message::own(
            conv.clone(),
            "signal:+49:1".into(),
            5,
            "photo".into(),
            None,
            vec![file(Some("/tmp/x.jpg"))],
        );
        old.reactions.push(Reaction {
            emoji: "👍".into(),
            sender: "Alice".into(),
            sender_id: "alice-uuid".into(),
            ts: 6,
        });
        let again = Message::own(
            conv,
            "signal:+49:1".into(),
            5,
            "photo".into(),
            None,
            vec![file(None)],
        );
        let merged = merge_message(again.clone(), old.clone());
        assert_eq!(merged.reactions.len(), 1);
        assert!(merged.attachments[0].local_path.is_some());

        let mut fresh = again;
        fresh.reactions.push(Reaction {
            emoji: "❤️".into(),
            sender: "Bob".into(),
            sender_id: "bob-uuid".into(),
            ts: 7,
        });
        fresh.attachments = vec![file(Some("/tmp/y.jpg"))];
        let merged = merge_message(fresh, old);
        assert_eq!(
            merged.reactions[0].emoji, "❤️",
            "the network's reactions win"
        );
        assert_eq!(
            merged.attachments[0].local_path.as_deref(),
            Some(Path::new("/tmp/y.jpg"))
        );
    }

    #[test]
    fn a_complete_reaction_list_replaces_the_stored_one() {
        let conv: ConvId = "telegram:4711".parse().unwrap();
        let mut m = Message::own(
            conv,
            "telegram:4711:1".into(),
            5,
            "hi".into(),
            None,
            Vec::new(),
        );
        let bob = Reaction::new("👍", Author::of(false, "Bob", "7"), 6);
        let mine = Reaction::new("❤️", Author::Me, 7);
        assert!(replace_reactions(
            &mut m,
            vec![bob.clone(), mine.clone()],
            false
        ));
        assert!(
            !replace_reactions(&mut m, vec![bob, mine.clone()], false),
            "the same list changes nothing"
        );
        assert!(replace_reactions(&mut m, Vec::new(), true));
        assert_eq!(
            m.reactions,
            [mine],
            "Bob took theirs back, ours stays where the list cannot tell"
        );
        let ours = Reaction::new("🔥", Author::Me, 8);
        assert!(replace_reactions(&mut m, vec![ours.clone()], true));
        assert_eq!(m.reactions, [ours], "a list naming ours replaces it");
        assert!(replace_reactions(&mut m, Vec::new(), false));
        assert!(m.reactions.is_empty(), "everyone took theirs back");
    }

    /// A message of ours that stores our `❤️` and a list that carries `+N more` stand-ins.
    fn message_with_own_heart() -> Message {
        let mut m = Message::own(
            "telegram:4711".parse().unwrap(),
            "telegram:4711:1".into(),
            5,
            "hi".into(),
            None,
            Vec::new(),
        );
        m.reactions = vec![Reaction::new("❤️", Author::Me, 7)];
        m
    }

    fn stand_in(emoji: &str, unlisted: usize) -> Reaction {
        common::unlisted_reactors(emoji, emoji, unlisted, 6).unwrap()
    }

    #[test]
    fn a_kept_own_reaction_lowers_its_stand_in() {
        let mut m = message_with_own_heart();
        let list = vec![stand_in("❤️", 3), stand_in("👍", 2)];
        assert!(replace_reactions(&mut m, list, true));
        assert_eq!(
            m.reactions,
            [
                stand_in("❤️", 2),
                stand_in("👍", 2),
                Reaction::new("❤️", Author::Me, 7)
            ],
            "ours leaves the heart's count, the thumbs stay"
        );
    }

    #[test]
    fn a_kept_own_reaction_drops_a_stand_in_at_zero() {
        let mut m = message_with_own_heart();
        let list = vec![stand_in("❤️", 1), stand_in("👍", 2)];
        assert!(replace_reactions(&mut m, list, true));
        assert_eq!(
            m.reactions,
            [stand_in("👍", 2), Reaction::new("❤️", Author::Me, 7)]
        );
    }

    #[test]
    fn stand_ins_stay_when_ours_is_named_or_not_kept() {
        let mut m = message_with_own_heart();
        let named = vec![stand_in("❤️", 3), Reaction::new("❤️", Author::Me, 9)];
        assert!(replace_reactions(&mut m, named.clone(), true));
        assert_eq!(
            m.reactions, named,
            "the list names us, so its count is exact"
        );
        let mut m = message_with_own_heart();
        let list = vec![stand_in("❤️", 3)];
        assert!(replace_reactions(&mut m, list.clone(), false));
        assert_eq!(m.reactions, list, "nothing is re-added, nothing is lowered");
    }

    #[test]
    fn a_signal_re_emit_from_another_sender_keeps_the_stored_row() {
        use crate::model::fixtures::message;
        let old = message("signal:g:aa:1", "signal:g:aa", 5, false, "from alice");
        let mut forged = message("signal:g:aa:1", "signal:g:aa", 5, false, "from bob");
        forged.sender = "Bob".into();
        forged.sender_id = "bob-uuid".into();
        forged.delivery = Delivery::Read;
        let merged = merge_message(forged, old.clone());
        assert_eq!(
            (merged.body.as_str(), merged.sender_id.as_str()),
            ("from alice", "alice-uuid")
        );
        assert_eq!(
            merged.delivery,
            Delivery::Delivered,
            "not even the delivery of the forgery applies"
        );
        let mut ours = message("signal:g:aa:1", "signal:g:aa", 5, true, "from me");
        ours.delivery = Delivery::Read;
        let merged = merge_message(ours, old.clone());
        assert_eq!(
            (merged.body.as_str(), merged.from_me),
            ("from alice", false)
        );

        let mut again = message("signal:g:aa:1", "signal:g:aa", 5, false, "from alice");
        again.sender = "Alice A.".into();
        again.delivery = Delivery::Read;
        let merged = merge_message(again, old);
        assert_eq!(
            (merged.sender.as_str(), merged.delivery),
            ("Alice A.", Delivery::Read),
            "the same author still updates the row"
        );
    }

    #[test]
    fn a_whatsapp_re_emit_under_the_other_id_of_its_sender_still_merges() {
        use crate::model::fixtures::message;
        let conv = "whatsapp:123@g.us";
        let mut old = message("whatsapp:123@g.us:A1", conv, 5, false, "hi");
        old.sender_id = "4711@lid".into();
        let mut again = message("whatsapp:123@g.us:A1", conv, 5, false, "hi");
        again.sender_id = "49170@s.whatsapp.net".into();
        again.delivery = Delivery::Read;
        let merged = merge_message(again, old);
        assert_eq!(merged.sender_id, "49170@s.whatsapp.net");
        assert_eq!(merged.delivery, Delivery::Read);
    }

    /// The fields that a forged re-emit must not change.
    fn row(m: &Message) -> (&str, &str, &str, bool, &Delivery) {
        (&m.body, &m.sender, &m.sender_id, m.from_me, &m.delivery)
    }

    #[test]
    fn a_whatsapp_re_emit_from_another_member_keeps_the_stored_row() {
        use crate::model::fixtures::message;
        let conv = "whatsapp:123@g.us";
        let id = "whatsapp:123@g.us:A1";
        for (alice, bob) in [
            ("4711@lid", "4712@lid"),
            ("49170@s.whatsapp.net", "49171@s.whatsapp.net"),
        ] {
            let mut old = message(id, conv, 5, false, "from alice");
            old.sender_id = alice.into();
            let mut forged = message(id, conv, 5, false, "from bob");
            forged.sender = "Bob".into();
            forged.sender_id = bob.into();
            forged.delivery = Delivery::Read;
            let merged = merge_message(forged, old.clone());
            assert_eq!(row(&merged), row(&old), "{bob} forges {alice}");
        }
    }

    #[test]
    fn a_whatsapp_contact_cannot_turn_our_message_into_an_incoming_one() {
        use crate::model::fixtures::message;
        let conv = "whatsapp:49170@s.whatsapp.net";
        let id = "whatsapp:49170@s.whatsapp.net:A1";
        let ours = message(id, conv, 5, true, "from me");
        let mut forged = message(id, conv, 5, false, "from the contact");
        forged.sender_id = "49170@s.whatsapp.net".into();
        assert_eq!(row(&merge_message(forged, ours.clone())), row(&ours));
        let mut theirs = message(id, conv, 5, false, "from the contact");
        theirs.sender_id = "49170@s.whatsapp.net".into();
        let claimed = message(id, conv, 5, true, "from me");
        assert_eq!(row(&merge_message(claimed, theirs.clone())), row(&theirs));
    }

    #[test]
    fn a_whatsapp_edit_still_needs_the_stored_sender_id() {
        use crate::model::fixtures::message;
        let conv = "whatsapp:123@g.us";
        let id = "whatsapp:123@g.us:A1";
        let mut old = message(id, conv, 5, false, "v1");
        old.sender_id = "4711@lid".into();
        let mut edit = message(id, conv, 5, false, "v2");
        edit.sender_id = "49170@s.whatsapp.net".into();
        edit.edited_at = Some(9);
        assert_eq!(merge_message(edit.clone(), old.clone()).body, "v1");
        edit.sender_id = "4711@lid".into();
        assert_eq!(merge_message(edit, old).body, "v2");
    }

    #[test]
    fn an_older_edit_keeps_the_newer_one_but_takes_the_delivery() {
        use crate::model::fixtures::message;
        let mut newer = message("telegram:4711:1", "telegram:4711", 5, true, "v2");
        newer.edited_at = Some(200);
        newer.delivery = Delivery::Sent;
        let mut older = message("telegram:4711:1", "telegram:4711", 5, true, "v1");
        older.edited_at = Some(100);
        older.delivery = Delivery::Read;
        let merged = merge_message(older, newer);
        assert_eq!((merged.body.as_str(), merged.edited_at), ("v2", Some(200)));
        assert_eq!(merged.delivery, Delivery::Read);
    }

    #[test]
    fn an_edited_caption_keeps_the_media_kind() {
        use crate::model::fixtures::message;
        let mut photo = message(
            "whatsapp:49@s.whatsapp.net:A1",
            "whatsapp:49@s.whatsapp.net",
            5,
            true,
            "cat",
        );
        photo.kind = MsgKind::Media;
        photo.attachments = vec![Attachment::new("a0".into(), "image/jpeg")];
        let mut edit = message(
            "whatsapp:49@s.whatsapp.net:A1",
            "whatsapp:49@s.whatsapp.net",
            5,
            true,
            "dog",
        );
        edit.edited_at = Some(9);
        let merged = merge_message(edit, photo);
        assert_eq!((merged.body.as_str(), merged.kind), ("dog", MsgKind::Media));
        assert_eq!(merged.attachments.len(), 1);
    }

    #[test]
    fn an_edit_or_a_re_emit_after_a_tombstone_keeps_the_tombstone() {
        use crate::model::fixtures::message;
        let tomb = Message::tombstone(
            "telegram:4711:1".into(),
            "telegram:4711".parse().unwrap(),
            5,
            Author::Me,
        );
        let mut edit = message("telegram:4711:1", "telegram:4711", 5, true, "back");
        edit.edited_at = Some(9);
        edit.delivery = Delivery::Read;
        let merged = merge_message(edit, tomb.clone());
        assert_eq!((merged.kind, merged.body.as_str()), (MsgKind::Deleted, ""));
        assert_eq!(merged.edited_at, None);
        assert_eq!(
            merged.delivery,
            Delivery::Read,
            "the delivery still moves up"
        );
        let original = message("telegram:4711:1", "telegram:4711", 5, true, "back");
        let merged = merge_message(original, tomb);
        assert_eq!((merged.kind, merged.body.as_str()), (MsgKind::Deleted, ""));
    }
}
