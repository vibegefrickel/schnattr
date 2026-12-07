//! The end of a listing and the removal of a chat: the sweep of the chats that the network no
//! longer lists.

use std::{collections::HashSet, sync::Arc};

use anyhow::Result;

use crate::{daemon::Daemon, ipc::Push, model::ConvId, store::Unlisted};

impl Daemon {
    /// A stored conversation that the adapter no longer lists can be gone on the network side.
    /// Or the listing can be short. So the first miss marks a chat, and a miss a day later
    /// (`SWEEP_CONFIRM` in the store) removes it. The delete of a long chat runs the search
    /// index trigger per message. So it runs beside the event loop, one transaction per chat,
    /// and the daemon pushes each change after its transaction. Each transaction keeps a chat that
    /// had activity after the snapshot or that the user pinned or drafted. One task at a time
    /// runs per account.
    pub(super) async fn on_conversations_complete(
        &self,
        account: &str,
        ids: Vec<ConvId>,
    ) -> Result<()> {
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
        let Some(daemon) = self.this.upgrade() else {
            return Ok(());
        };
        let Some(sweep) = StaleSweep::start(&self.sweeping, account) else {
            tracing::info!(
                "[{account}] a sweep of stale conversations runs already, so the stale chats of this list wait for the next one"
            );
            return Ok(());
        };
        tracing::info!("[{account}] {} chats are not in the listing", stale.len());
        let sweeper = Sweeper { sweep, daemon };
        tokio::spawn(sweeper.run(stale));
        Ok(())
    }

    /// The network removed one chat (Messages.app deleted it, Slack archived it). A pinned or
    /// drafted chat stays with its mark. So the removal reaches the clients only after the
    /// store deleted the rows.
    pub(super) async fn on_conversation_removed(&self, conv: ConvId) -> Result<Option<Push>> {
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

/// What the sweep task of one listing holds: the account mark and the daemon that it writes
/// and pushes through.
struct Sweeper {
    sweep: StaleSweep,
    daemon: Arc<Daemon>,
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
        let daemon = &self.daemon;
        let outcome = daemon
            .store
            .delete_unlisted(&conv, Some(seen_activity))
            .await;
        match &outcome {
            Ok(Unlisted::Removed) => {
                daemon.broadcast(account.clone(), Push::ConversationRemoved { conv });
            }
            // The clients see no mark before a second miss, so there is nothing to push.
            Ok(Unlisted::Marked) => {}
            Ok(Unlisted::Kept) => self.push_kept(&conv).await,
            Ok(Unlisted::Untouched) => tracing::info!("kept {}: active again", conv.redacted()),
            Err(e) => tracing::warn!("dropping {}: {e:#}", conv.redacted()),
        }
        outcome.ok()
    }

    /// Push the row of a kept chat, so the clients show its `unlisted` mark at once.
    async fn push_kept(&self, conv: &ConvId) {
        log_kept(&self.daemon.kept_logged, conv);
        if let Err(e) = self.daemon.push_conversation(conv).await {
            tracing::warn!("push kept {}: {e:#}", conv.redacted());
        }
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
}
