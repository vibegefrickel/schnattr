//! Read receipts for what the user read here: owed until the adapter confirms them, and sent
//! again once per reconnect by the outbox worker. See AGENTS.md, Chat actions.

use std::time::Duration;

use anyhow::{Context as _, Result};
use tokio::sync::oneshot;

use super::{Daemon, answer};
use crate::{
    adapter::{Command, MarkRead, is_permanent},
    config::ReadReceipts,
    store::{OwedReceipts, Store},
};

/// Conversations per pass: a long offline spell does not turn into a flood after reconnecting.
const PASS_CONVERSATIONS: usize = 50;
/// Receipts per conversation and request, the newest; older ones are given up with the range.
pub(super) const PASS_RECEIPTS: usize = 200;
/// An adapter that does not confirm within this time ends the pass; the next reconnect retries.
const RECEIPT_TIMEOUT: Duration = Duration::from_secs(60);
/// Failed passes after which a chat's owed range is given up, so one chat the network keeps
/// refusing does not come back on every reconnect forever.
pub(super) const MAX_PASSES: i64 = 5;

/// Record the adapter's answer for `owed`. Delivered and permanently refused ranges are settled
/// (never retried); a transient failure keeps them owed. Returns whether the range is settled.
async fn settle(store: &Store, owed: &OwedReceipts, outcome: Result<()>) -> bool {
    if !settles(owed, outcome) {
        return false;
    }
    if let Err(e) = store.receipted(&owed.conv, owed.owed_upto).await {
        tracing::warn!("read receipts for {}: {e:#}", owed.conv.redacted());
    }
    true
}

/// Whether an adapter's answer settles a range; a permanent refusal is logged and given up.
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
    /// Senders hear about reads only with `read_receipts = "on_open"`; our devices always.
    pub(super) fn notify_senders(&self) -> bool {
        self.read_receipts == ReadReceipts::OnOpen
    }

    /// The user read a chat here: hand what is owed to the adapter without waiting for the
    /// network; its answer settles the range in the background.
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
            // An adapter that never answers keeps the range owed instead of a task forever.
            let outcome = match tokio::time::timeout(RECEIPT_TIMEOUT, rx).await {
                Ok(received) => answer(&owed.conv.account, received),
                Err(_) => Err(anyhow::anyhow!("no answer from the adapter")),
            };
            settle(&store, &owed, outcome).await;
        });
    }

    /// One pass over the account's owed receipts, most recently read chats first. A chat the
    /// network refuses does not hold up the others; an adapter that is gone or does not answer
    /// ends the pass, and the next reconnect starts a new one.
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

    /// Send one conversation's owed receipts again and wait for the answer. `Err` only when the
    /// adapter cannot be reached; a failed chat counts towards [`MAX_PASSES`].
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

    /// One more failed pass for `owed`; after [`MAX_PASSES`] the range is given up.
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

    /// Count the failed pass; whether that was the last one and the range is settled now.
    async fn give_up_after_passes(&self, owed: &OwedReceipts) -> Result<bool> {
        if self.store.receipt_failed(&owed.conv).await? < MAX_PASSES {
            return Ok(false);
        }
        self.store.receipted(&owed.conv, owed.owed_upto).await?;
        Ok(true)
    }

    /// The `MarkRead` for an owed range, its newest [`PASS_RECEIPTS`] receipts; the answer
    /// arrives on the returned channel. A range without incoming messages is settled at once
    /// and asks nothing (`None`): no network call when there is nothing to tell.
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
