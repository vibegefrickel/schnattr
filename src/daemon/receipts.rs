//! Read receipts for what the user read here. They stay owed until the adapter accepts them.
//! The outbox worker sends them again once per reconnect. See AGENTS.md, Chat actions.

use std::time::Duration;

use anyhow::{Context as _, Result};
use tokio::sync::oneshot;

use super::{Daemon, answer};
use crate::{
    adapter::{Command, MarkRead, is_permanent},
    config::ReadReceipts,
    store::{OwedReceipts, Store},
};

/// Conversations per pass. So a long time offline does not turn into a flood after a reconnect.
const PASS_CONVERSATIONS: usize = 50;
/// Receipts per conversation and request, the newest. The older ones go with the range.
pub(super) const PASS_RECEIPTS: usize = 200;
/// An adapter that does not answer within this time ends the pass. The next reconnect retries.
const RECEIPT_TIMEOUT: Duration = Duration::from_secs(60);
/// Failed passes after which the daemon gives up a chat's owed range. So one chat that the
/// network keeps refusing does not come back on every reconnect forever.
pub(super) const MAX_PASSES: i64 = 5;

/// Record the adapter's answer for `owed`. This function settles delivered and permanently
/// refused ranges and never retries them. A transient failure keeps them owed. Return whether
/// the range is settled.
async fn settle(store: &Store, owed: &OwedReceipts, outcome: Result<()>) -> bool {
    if !settles(owed, outcome) {
        return false;
    }
    if let Err(e) = store.receipted(&owed.conv, owed.owed_upto).await {
        tracing::warn!("read receipts for {}: {e:#}", owed.conv.redacted());
    }
    true
}

/// Whether an adapter's answer settles a range. This function logs a permanent refusal and
/// gives the range up.
fn settles(owed: &OwedReceipts, outcome: Result<()>) -> bool {
    let conv = &owed.conv;
    match outcome {
        Ok(()) => true,
        Err(e) if is_permanent(&e) => {
            tracing::warn!("read receipts for {} given up: {e:#}", conv.redacted());
            true
        }
        Err(e) => {
            tracing::debug!("read receipts for {conv} stay owed: {e:#}");
            false
        }
    }
}

impl Daemon {
    /// Senders hear about reads only with `read_receipts = "on_open"`. Our devices always hear
    /// about them.
    pub(super) fn notify_senders(&self) -> bool {
        self.read_receipts == ReadReceipts::OnOpen
    }

    /// The user read a chat here. Hand what is owed to the adapter, and do not wait for the
    /// network. Its answer settles the range in the background.
    pub(super) async fn send_receipts(&self, owed: OwedReceipts) {
        let rx = match self.request_receipts(&owed).await {
            Ok(Some(rx)) => rx,
            Ok(None) => return,
            Err(e) => {
                tracing::debug!("{}: read receipts stay owed: {e:#}", owed.conv);
                return;
            }
        };
        let store = self.store.clone();
        tokio::spawn(async move {
            // An adapter that never answers keeps the range owed, and no task waits forever.
            let outcome = match tokio::time::timeout(RECEIPT_TIMEOUT, rx).await {
                Ok(received) => answer(&owed.conv.account, received),
                Err(_) => Err(anyhow::anyhow!("no answer from the adapter")),
            };
            settle(&store, &owed, outcome).await;
        });
    }

    /// One pass over the account's owed receipts, most recently read chats first. A chat that
    /// the network refuses does not hold up the others. An adapter that is gone or does not
    /// answer ends the pass, and the next reconnect starts a new one.
    pub(super) async fn resend_receipts(&self, account: &str) {
        let owed = match self.store.owed_receipts(account, PASS_CONVERSATIONS).await {
            Ok(owed) => owed,
            Err(e) => {
                tracing::warn!("{account}: owed read receipts: {e:#}");
                return;
            }
        };
        for item in owed {
            if self.blocked.read().await.contains(&item.conv) {
                continue;
            }
            if let Err(e) = self.resend(&item).await {
                tracing::debug!("{account}: read receipts wait for the next reconnect: {e:#}");
                return;
            }
            if !self.connected(account).await {
                return;
            }
        }
    }

    /// Send one conversation's owed receipts again and wait for the answer. The result is `Err`
    /// only for an adapter that the daemon cannot reach. A failed chat counts towards
    /// [`MAX_PASSES`].
    async fn resend(&self, owed: &OwedReceipts) -> Result<()> {
        let Some(rx) = self.request_receipts(owed).await? else {
            return Ok(());
        };
        let outcome = tokio::time::timeout(RECEIPT_TIMEOUT, rx)
            .await
            .context("no answer from the adapter")?
            .context("adapter dropped the request")?;
        if !settle(&self.store, owed, outcome).await {
            self.count_failed_pass(owed).await;
        }
        Ok(())
    }

    /// One more failed pass for `owed`. After [`MAX_PASSES`], the daemon gives the range up.
    async fn count_failed_pass(&self, owed: &OwedReceipts) {
        let conv = &owed.conv;
        match self.give_up_after_passes(owed).await {
            Ok(false) => {}
            Ok(true) => {
                tracing::warn!(
                    "read receipts for {} given up after {MAX_PASSES} passes",
                    conv.redacted()
                );
            }
            Err(e) => tracing::warn!("read receipts for {}: {e:#}", conv.redacted()),
        }
    }

    /// Count the failed pass. The result tells whether that was the last one and the range is
    /// settled now.
    async fn give_up_after_passes(&self, owed: &OwedReceipts) -> Result<bool> {
        if self.store.receipt_failed(&owed.conv).await? < MAX_PASSES {
            return Ok(false);
        }
        self.store.receipted(&owed.conv, owed.owed_upto).await?;
        Ok(true)
    }

    /// The `MarkRead` for an owed range, its newest [`PASS_RECEIPTS`] receipts. The answer
    /// arrives on the returned channel. A range without incoming messages is settled at once
    /// and asks nothing (`None`). So nothing calls the network without news to tell.
    async fn request_receipts(
        &self,
        owed: &OwedReceipts,
    ) -> Result<Option<oneshot::Receiver<Result<()>>>> {
        let conv = &owed.conv;
        let receipts = self
            .store
            .unreceipted(conv, owed.receipted_upto, owed.owed_upto, PASS_RECEIPTS)
            .await?;
        if receipts.is_empty() {
            self.store.receipted(conv, owed.owed_upto).await?;
            return Ok(None);
        }

        let read = MarkRead {
            conv: conv.clone(),
            receipts,
            notify_senders: self.notify_senders(),
        };
        let rx = self
            .send_command(&conv.account, |reply| Command::MarkRead(read, reply))
            .await?;
        Ok(Some(rx))
    }
}
