//! Our own ids: content from them is filed under `ME`, also in rows stored before the ids
//! were known.

use std::collections::BTreeSet;

use anyhow::Result;

use super::Daemon;
use crate::{
    adapter::Event,
    ipc::Push,
    model::{ME, Message, Reaction},
};

impl Daemon {
    /// Content from one of the account's own ids is ours: filed under `ME`, like the send echo.
    pub(super) async fn file_own(&self, account: &str, event: &mut Event) {
        let own = self.own_ids.read().await;
        let Some(ids) = own.get(account) else {
            return;
        };
        match event {
            Event::Message(m) if ids.contains(&m.sender_id) => {
                m.sender = ME.into();
                m.sender_id = ME.into();
                m.from_me = true;
            }
            Event::Reaction { reaction, .. } if ids.contains(&reaction.sender_id) => {
                reaction.sender = ME.into();
                reaction.sender_id = ME.into();
            }
            Event::Reactions { reactions, .. } => {
                for r in reactions.iter_mut().filter(|r| ids.contains(&r.sender_id)) {
                    r.sender = ME.into();
                    r.sender_id = ME.into();
                }
            }
            _ => {}
        }
    }

    /// Remember who the account is, and refile what was stored under those ids before they were
    /// known.
    pub(super) async fn on_identity(&self, account: &str, ids: Vec<String>) -> Result<()> {
        let ids: BTreeSet<String> = ids
            .into_iter()
            .filter(|id| !id.is_empty() && id != ME)
            .collect();
        // Refiling scans the account's stored rows: once per id set, not on every reconnect.
        let known: Vec<String> = ids.iter().cloned().collect();
        if self.store.own_ids(account).await? == known {
            self.own_ids.write().await.insert(account.to_owned(), ids);
            return Ok(());
        }
        let several = self.several_reactions(account);
        let mut refiled = 0usize;
        let mut touched = BTreeSet::new();
        for id in &ids {
            for found in self.store.messages_mentioning(account, id).await? {
                // Read and write in one transaction: a download stored meanwhile is kept.
                let mut changed = false;
                let stored = self
                    .store
                    .update_message(&found.id, |m| {
                        changed = refile_own(m, &ids, several);
                        changed
                    })
                    .await?;
                if let Some(m) = stored.filter(|_| changed) {
                    touched.insert(m.conv.clone());
                    self.broadcast(account, Push::Message(m));
                    refiled += 1;
                }
            }
        }
        // Refiling flips `from_me`, which changes the unread count the row carries.
        for conv in touched {
            self.touch(conv).await;
        }
        if refiled > 0 {
            tracing::info!("[{account}] {refiled} stored messages refiled under our own sender");
        }
        self.store.set_own_ids(account, &known).await?;
        self.own_ids.write().await.insert(account.to_owned(), ids);
        Ok(())
    }
}

/// File a stored message and its reactions from our own `ids` under `ME`; whether anything
/// changed.
fn refile_own(m: &mut Message, ids: &BTreeSet<String>, several: bool) -> bool {
    let sender = ids.contains(&m.sender_id);
    if sender {
        m.sender = ME.into();
        m.sender_id = ME.into();
        m.from_me = true;
    }
    let mut reactions = false;
    for r in m
        .reactions
        .iter_mut()
        .filter(|r| ids.contains(&r.sender_id))
    {
        r.sender = ME.into();
        r.sender_id = ME.into();
        reactions = true;
    }
    if reactions {
        keep_newest_own(&mut m.reactions, several);
    }
    sender || reactions
}

/// A reaction stored under an own id before the id was known can sit next to one already under
/// `ME` (the send echo): once both are ours, the newer replaces the older as in `on_reaction`,
/// whatever the emoji where the network keeps one per sender, per emoji where it keeps several.
fn keep_newest_own(reactions: &mut Vec<Reaction>, several: bool) {
    let replaced = |i: usize, r: &Reaction| {
        r.sender_id == ME
            && reactions.iter().enumerate().any(|(j, n)| {
                n.sender_id == ME && (n.ts, j) > (r.ts, i) && (!several || n.emoji == r.emoji)
            })
    };
    let keep: Vec<bool> = reactions
        .iter()
        .enumerate()
        .map(|(i, r)| !replaced(i, r))
        .collect();
    let mut keep = keep.into_iter();
    reactions.retain(|_| keep.next().unwrap_or(true));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refiled_own_reactions_keep_the_newest_per_sender_or_per_emoji() {
        let react = |emoji: &str, sender_id: &str, ts| Reaction {
            emoji: emoji.into(),
            sender: sender_id.into(),
            sender_id: sender_id.into(),
            ts,
        };
        let mut m = crate::model::fixtures::message("signal:+49:1", "signal:+49", 10, false, "hi");
        m.reactions = vec![
            react("❤️", ME, 11),
            react("👍", "own", 12),
            react("👍", ME, 13),
            react("😂", "alice", 14),
        ];
        let ids = BTreeSet::from(["own".to_owned()]);
        let mut several = m.clone();
        assert!(refile_own(&mut m, &ids, false));
        assert_eq!(m.reactions, [react("👍", ME, 13), react("😂", "alice", 14)]);
        assert!(refile_own(&mut several, &ids, true));
        assert_eq!(
            several.reactions,
            [
                react("❤️", ME, 11),
                react("👍", ME, 13),
                react("😂", "alice", 14)
            ],
            "several per sender: the newest per emoji"
        );
        assert!(!refile_own(&mut m, &ids, false), "nothing left to refile");
    }
}
