//! Requests about one chat or all chats: the list, reads, mutes, pins and drafts.

use anyhow::{Result, anyhow};

use super::ok;
use crate::{
    adapter::Command,
    daemon::Daemon,
    ipc::{Push, Request, Response},
    model::{ConvId, Conversation, Draft},
};

impl Daemon {
    /// The chat list and the state of each chat.
    pub(super) async fn conversation_request(&self, req: Request) -> Result<Response> {
        match req {
            Request::Conversations => self
                .visible_conversations()
                .await
                .map(Response::Conversations),
            Request::MarkAllRead { account } => self
                .mark_all_read(account.as_deref())
                .await
                .map(Response::Count),
            Request::SetMuted { conv, muted } => self.set_muted(conv, muted).await.map(ok),
            Request::SetPinned { conv, pinned } => self.set_pinned(conv, pinned).await.map(ok),
            Request::OpenChat { conv } => {
                self.broadcast(conv.account.clone(), Push::OpenChat { conv });
                Ok(Response::Ok)
            }
            Request::SetDraft {
                conv,
                body,
                reply_to,
            } => self
                .set_draft(conv, &Draft { body, reply_to })
                .await
                .map(ok),
            Request::DeleteConversation { conv } => self.delete_conversation(conv).await,
            Request::MarkRead { conv, upto_ts } => self.mark_read(conv, upto_ts).await.map(ok),
            _ => Err(anyhow!("not a chat request")),
        }
    }

    /// Stored conversations without those a block is still finishing on the network.
    async fn visible_conversations(&self) -> Result<Vec<Conversation>> {
        let mut convs = self.store.conversations().await?;
        let blocked = self.blocked.read().await;
        convs.retain(|c| !blocked.contains(&c.id));
        Ok(convs)
    }

    /// Push every affected conversation again, so all clients drop their unread badges.
    async fn mark_all_read(&self, account: Option<&str>) -> Result<u64> {
        // Only rows with unread messages change, because otherwise a workspace of
        // thousands of chats pushes (and every client re-sorts) thousands of unchanged rows.
        let unread: Vec<ConvId> = self
            .visible_conversations()
            .await?
            .into_iter()
            .filter(|c| c.unread > 0 && account.is_none_or(|a| c.id.account == a))
            .map(|c| c.id)
            .collect();
        let n = self.store.mark_all_read(account).await?;
        for conv in unread {
            self.push_conversation(&conv).await?;
        }
        Ok(n)
    }

    /// Mute is the network's. The adapter mutes there first (or refuses where the network has
    /// no mute). Then the stored flag follows and goes back to every client.
    async fn set_muted(&self, conv: ConvId, muted: bool) -> Result<()> {
        if !self.store.conversation_exists(&conv).await? {
            return Err(anyhow!("unknown chat {conv}"));
        }
        self.adapter_action(&conv.account, |reply| Command::SetMuted {
            conv: conv.clone(),
            muted,
            reply,
        })
        .await?;
        // The daemon pushes the row also after the echo stored the flag first, because the
        // client asked.
        self.store.set_muted(&conv, muted).await?;
        self.push_conversation(&conv).await
    }

    /// The stored pin goes back to every client, which sorts by it.
    async fn set_pinned(&self, conv: ConvId, pinned: bool) -> Result<()> {
        if !self.store.set_pinned(&conv, pinned).await? {
            return Err(anyhow!("unknown chat {conv}"));
        }
        self.push_or_release(conv).await
    }

    /// Store the draft, or drop an empty one, and push it back, so every client's list shows
    /// the marker. A blocked chat takes no draft: the request fails, and the daemon pushes nothing.
    async fn set_draft(&self, conv: ConvId, draft: &Draft) -> Result<()> {
        if self.blocked.read().await.contains(&conv) {
            return Err(anyhow!("chat {conv} is blocked"));
        }
        if !self.store.set_draft(&conv, draft).await? {
            return Err(anyhow!("unknown chat {conv}"));
        }
        self.push_or_release(conv).await
    }

    /// Push the changed row. Some chats are gone on the network (two listings a day apart, or a
    /// removal). When the user takes the last pin or draft of such a chat away, it goes at once.
    async fn push_or_release(&self, conv: ConvId) -> Result<()> {
        if self.store.release_unlisted(&conv).await? {
            tracing::info!(
                "dropped {}: unlisted, no pin or draft keeps it",
                conv.redacted()
            );
            self.broadcast(conv.account.clone(), Push::ConversationRemoved { conv });
            return Ok(());
        }
        self.push_conversation(&conv).await
    }

    /// The local marker always moves. What the user read here and the network does not have
    /// yet goes to the adapter for the read sync on our own devices. The senders get a receipt
    /// only with `read_receipts = "on_open"`. If nothing is owed, nothing goes out
    /// (`receipts.rs`).
    async fn mark_read(&self, conv: ConvId, upto_ts: i64) -> Result<()> {
        let owed = self.store.mark_read(&conv, upto_ts).await?;
        if let Some(owed) = owed
            && self.adapters.contains_key(&conv.account)
        {
            self.send_receipts(owed).await;
        }
        self.push_conversation(&conv).await
    }
}
