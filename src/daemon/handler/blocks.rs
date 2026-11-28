//! Blocks and unblocks of a chat: the network answer, and the block that finishes in the
//! background.

use anyhow::{Result, anyhow};
use tokio::sync::oneshot;

use super::{ACTION_TIMEOUT, newest_on_network, recent_history};
use crate::{
    adapter::{BlockMessages, Command},
    daemon::{Daemon, answer},
    ipc::{Push, Request, Response},
    model::ConvId,
};

impl Daemon {
    /// Blocks, unblocks and the list of blocked chats.
    pub(super) async fn block_request(&self, req: Request) -> Result<Response> {
        match req {
            Request::Block { conv } => self.block(conv).await,
            Request::Unblock { conv } => self.unblock(conv).await,
            Request::BlockedConversations => self
                .store
                .blocked_conversations()
                .await
                .map(Response::ConversationIds),
            _ => Err(anyhow!("not a block request")),
        }
    }

    /// Block on the network where the network supports a block. Then forget the chat and keep
    /// it out. The chat counts as blocked before the daemon asks the adapter, so no event in the
    /// meantime brings it back. A failed network block or store write takes that back for
    /// another try.
    /// A network slower than the action timeout is no failure. The block then finishes in the
    /// background.
    async fn block(&self, conv: ConvId) -> Result<Response> {
        if self.store.conversation(&conv).await?.is_none() {
            return Err(anyhow!("unknown chat {conv}"));
        }
        // Sends still in the outbox have no network id, and the block drops them.
        let history = recent_history(&self.store, &conv).await?;
        let (newest, last_incoming) = {
            let mut on_network = newest_on_network(history, &conv.account);
            let newest = on_network.next();
            let last_incoming = newest
                .clone()
                .filter(|m| !m.from_me)
                .or_else(|| on_network.find(|m| !m.from_me));
            (newest, last_incoming)
        };
        // This write waits for an event about the chat that `dispatch` stores right now. The daemon
        // refuses a second block of the same chat, because its failure undoes the first one.
        if !self.blocked.write().await.insert(conv.clone()) {
            return Err(anyhow!("already blocking {conv}"));
        }
        let sent = self
            .send_command(&conv.account, |reply| Command::Block {
                conv: conv.clone(),
                messages: Box::new(BlockMessages {
                    last_incoming,
                    newest,
                }),
                reply,
            })
            .await;
        let mut rx = match sent {
            Ok(rx) => rx,
            Err(e) => {
                self.blocked.write().await.remove(&conv);
                return Err(e);
            }
        };
        let Ok(received) = tokio::time::timeout(ACTION_TIMEOUT, &mut rx).await else {
            self.block_in_background(conv, rx).await;
            return Ok(Response::Blocking);
        };
        let on_network = self
            .settle_block(&conv, answer(&conv.account, received))
            .await?;
        Ok(Response::Blocked { on_network })
    }

    /// Lift a block: the network first (a failure keeps the block), then the store and the
    /// set that drops the chat's events. This function does not make the chat again. The
    /// adapter announces it again with its next message or listing.
    async fn unblock(&self, conv: ConvId) -> Result<Response> {
        let stored = self.store.blocked_conversations().await?;
        if !stored.contains(&conv) {
            return Err(anyhow!("{conv} is not blocked"));
        }
        let on_network = if self
            .adapters
            .get(&conv.account)
            .is_some_and(|a| a.network.can_block())
        {
            self.unblock_on_network(&conv).await?
        } else {
            // The block is only the stored one, so an unlinked account can lift it too.
            false
        };
        self.store.unblock_conversation(&conv).await?;
        self.blocked.write().await.remove(&conv);
        tracing::info!("unblocked {}", conv.redacted());
        Ok(Response::Unblocked { on_network })
    }

    /// The adapter's lift of a block on the network. A failure keeps the block.
    async fn unblock_on_network(&self, conv: &ConvId) -> Result<bool> {
        let rx = self
            .send_command(&conv.account, |reply| Command::Unblock {
                conv: conv.clone(),
                reply,
            })
            .await?;
        let received = tokio::time::timeout(ACTION_TIMEOUT, rx)
            .await
            .map_err(|elapsed| {
                anyhow!("the network did not answer in time ({elapsed}). Try again.")
            })?;
        answer(&conv.account, received)
    }

    /// The adapter's answer to a block. On success, the daemon stores the block and hides the
    /// chat. On a failure, it takes the block back.
    async fn settle_block(&self, conv: &ConvId, answer: Result<bool>) -> Result<bool> {
        let stored = match answer {
            Ok(on_network) => self
                .store
                .block_conversation(conv)
                .await
                .map(|()| on_network),
            Err(e) => Err(e),
        };
        match stored {
            Ok(on_network) => {
                self.hide(conv).await;
                Ok(on_network)
            }
            Err(e) => {
                self.take_back(conv).await;
                Err(e)
            }
        }
    }

    /// A failed block gives the chat back, unless the store holds it as blocked already. Then
    /// the block is real, and the chat stays out.
    async fn take_back(&self, conv: &ConvId) {
        let stored = self.store.blocked_conversations().await;
        if !stored.is_ok_and(|blocked| blocked.contains(conv)) {
            self.blocked.write().await.remove(conv);
        }
    }

    /// Clients drop the chat, and the debounced push cannot bring its row back.
    pub(in crate::daemon) async fn hide(&self, conv: &ConvId) {
        self.touched.lock().await.remove(conv);
        self.broadcast(
            conv.account.clone(),
            Push::ConversationRemoved { conv: conv.clone() },
        );
    }

    /// The network block outlasted the action timeout. Hide the chat now. Settle the block
    /// after the adapter answers.
    async fn block_in_background(&self, conv: ConvId, rx: oneshot::Receiver<Result<bool>>) {
        self.hide(&conv).await;
        let Some(this) = self.this.upgrade() else {
            return;
        };
        tracing::info!(
            "block of {} takes long, finishing in the background",
            conv.redacted()
        );
        tokio::spawn(async move { this.finish_block(conv, rx).await });
    }

    /// A late answer to a block. A failure brings the chat back to every client, with a log
    /// line saying why, so the user can block it again.
    async fn finish_block(&self, conv: ConvId, rx: oneshot::Receiver<Result<bool>>) {
        let received = answer(&conv.account, rx.await);
        let Err(e) = self.settle_block(&conv, received).await else {
            tracing::info!("block of {} finished", conv.redacted());
            return;
        };
        let line = format!("blocking {conv} failed: {e:#}");
        tracing::warn!("blocking {} failed: {e:#}", conv.redacted());

        #[expect(
            clippy::let_underscore_must_use,
            reason = "the warn above reports the failed block, and a store error here leaves the clients with the row of before"
        )]
        let _ = self.push_conversation(&conv).await;
        self.broadcast(conv.account.clone(), Push::Log(line));
    }
}
