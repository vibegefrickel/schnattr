//! IPC requests from the TUI and the CLI.

use std::{path::PathBuf, pin::Pin, time::Duration};

use anyhow::{Result, anyhow};
use tokio::sync::{broadcast, oneshot};

use super::{Daemon, answer};
use crate::{
    adapter::{BlockMessages, Command, Control, React, Vote},
    ipc::{self, Push, Pushed, Request, Response, server::Handler},
    model::{ConvId, Conversation, Delivery, Draft, Message, SearchScope},
    store::{OutboxKind, Store},
};

/// How long a reaction, edit, delete or mute can take before the daemon tells the user to try
/// again. A block that takes longer finishes in the background.
pub(super) const ACTION_TIMEOUT: Duration = Duration::from_secs(30);

/// The daemon cuts a message page at this encoded size, well inside `ipc::MAX_FRAME`. A reply
/// that the server cannot frame reaches the client only as an error. The daemon logs a cut
/// page and replies with `more`, so the client pages on from its edge.
pub(super) const MAX_PAGE_BYTES: usize = 48 * 1024 * 1024;

/// Which end of a page survives a cut. The oldest messages of a forward page and of search
/// results survive (both start where the client asked), and the newest of a backward page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Keep {
    Front,
    Back,
}

/// `messages` cut to those whose encoded size fits `max_bytes`, counted from the kept end.
pub(super) fn fit_page(mut messages: Vec<Message>, max_bytes: usize, keep: Keep) -> Vec<Message> {
    let size = |m: &Message| postcard::experimental::serialized_size(m).unwrap_or(usize::MAX);
    let mut total = 0usize;
    let fits = |m: &&Message| {
        total = total.saturating_add(size(m));
        total <= max_bytes
    };
    let n = match keep {
        Keep::Front => messages.iter().take_while(fits).count(),
        Keep::Back => messages.iter().rev().take_while(fits).count(),
    };
    if n < messages.len() {
        tracing::warn!(
            "a page of {} messages is cut to {n} to fit the socket",
            messages.len()
        );
        match keep {
            Keep::Front => messages.truncate(n),
            Keep::Back => drop(messages.drain(..messages.len() - n)),
        }
    }
    messages
}

/// `page` as a reply, cut to `max_bytes`. The reply has `more` in two cases, and then the
/// client pages on from the edge that it got:
/// - The store filled the page (`limit` rows, or beyond it after the tie completion added a
///   run of equal timestamps).
/// - The cut dropped rows.
pub(super) fn page_response(
    page: Vec<Message>,
    limit: usize,
    max_bytes: usize,
    keep: Keep,
) -> Response {
    let fetched = page.len();
    let messages = fit_page(page, max_bytes, keep);
    let more = fetched >= limit || messages.len() < fetched;
    Response::Messages { messages, more }
}

/// How many of a chat's newest messages a block or a delete reads: far more than the few that
/// it names to the network.
const RECENT_MESSAGES: usize = 50;

/// The newest messages of a chat, oldest first.
pub(super) async fn recent_history(store: &Store, conv: &ConvId) -> Result<Vec<Message>> {
    store.history(conv, None, RECENT_MESSAGES).await
}

/// The messages of `history` that the network knows, newest first: sends still in the outbox
/// have no network id.
pub(super) fn newest_on_network(
    history: Vec<Message>,
    account: &str,
) -> impl Iterator<Item = Message> + '_ {
    history
        .into_iter()
        .rev()
        .filter(|m| !is_local_id(&m.id, account))
}

/// Optimistic outbox copies are `<account>:local:<n>`. They have no id on the network yet.
pub(super) fn is_local_id(message_id: &str, account: &str) -> bool {
    message_id
        .strip_prefix(account)
        .and_then(|rest| rest.strip_prefix(":local:"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The reply to a request that has nothing to report, shaped for `Result::map`.
fn ok((): ()) -> Response {
    Response::Ok
}

/// The daemon's answer to `Hello`: what a client compares before it trusts the daemon.
fn hello() -> Response {
    Response::Hello {
        protocol: ipc::PROTOCOL_VERSION,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        build: ipc::build_id(),
        pid: std::process::id(),
    }
}

impl Daemon {
    #[expect(
        clippy::cognitive_complexity,
        reason = "one flat arm per request, and every `.await` counts"
    )]
    async fn handle_inner(&self, req: Request) -> Result<Response> {
        match req {
            Request::Hello => Ok(hello()),
            Request::Accounts => Ok(Response::Accounts(
                self.accounts.read().await.values().cloned().collect(),
            )),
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
            Request::React {
                message_id,
                emoji,
                remove,
            } => self.react(message_id, emoji, remove).await.map(ok),
            Request::Vote {
                message_id,
                options,
            } => self.vote(message_id, options).await.map(ok),
            Request::Edit { message_id, body } => self.edit(message_id, body).await.map(ok),
            Request::Delete { message_id } => self.delete_message(message_id).await.map(ok),
            Request::Block { conv } => self.block(conv).await,
            Request::Unblock { conv } => self.unblock(conv).await,
            Request::BlockedConversations => self
                .store
                .blocked_conversations()
                .await
                .map(Response::ConversationIds),
            Request::DeleteConversation { conv } => self.delete_conversation(conv).await,
            Request::Search {
                query,
                limit,
                scope,
            } => self.search(&query, limit, &scope).await,
            Request::History {
                conv,
                before_ts,
                after_ts,
                limit,
            } => self.history(&conv, before_ts, after_ts, limit).await,
            Request::SendText {
                conv,
                body,
                reply_to,
            } => self.send_text(conv, body, reply_to).await.map(ok),
            Request::SendFile {
                conv,
                path,
                caption,
                reply_to,
                voice,
            } => {
                let caption = caption.unwrap_or_default();
                let kind = if voice {
                    OutboxKind::Voice
                } else {
                    OutboxKind::File
                };
                self.enqueue(conv, kind, caption, Some(path), reply_to)
                    .await
                    .map(ok)
            }
            Request::Retry { message_id } => self.retry(&message_id).await.map(ok),
            Request::Download {
                message_id,
                attachment_id,
            } => self
                .download(&message_id, &attachment_id)
                .await
                .map(Response::Path),
            Request::MarkRead { conv, upto_ts } => self.mark_read(conv, upto_ts).await.map(ok),
            Request::Shutdown => {
                self.shutdown.notify_one();
                Ok(Response::Ok)
            }
            Request::PauseAccount { account } => {
                self.control(&account, Control::Pause).await.map(ok)
            }
            Request::ResumeAccount { account } => {
                // A fresh start after a logout: its events count again.
                self.logged_out.write().await.remove(&account);
                self.control(&account, Control::Resume).await.map(ok)
            }
            Request::Login { account } => self.login(&account).await.map(ok),
            Request::AccountCounts { account } => self.account_counts(&account).await,
            Request::Logout { account } => self.logout(&account).await,
            // `ipc::server` handles this per connection. A request in this arm is a server bug.
            Request::Subscribe => Ok(Response::Error("subscribe is connection-level".into())),
        }
    }

    /// Pairing runs in the adapter: `WhatsApp` sends its history to the first connection only.
    async fn login(&self, account: &str) -> Result<()> {
        self.adapter_cmd(account, |reply| Command::Login { reply })
            .await
    }

    async fn react(&self, message_id: String, emoji: String, remove: bool) -> Result<()> {
        let target = self.target(&message_id, false).await?;
        let account = target.conv.account.clone();
        let reaction = React {
            conv: target.conv,
            message_id,
            sender_id: target.sender_id,
            emoji,
            remove,
        };
        self.adapter_action(&account, |reply| Command::React(reaction, reply))
            .await
    }

    /// Our vote on a poll, numbered one above our stored vote, so the network and the other
    /// devices take it as the newer one.
    async fn vote(&self, message_id: String, options: Vec<u32>) -> Result<()> {
        let target = self.target(&message_id, false).await?;
        let Some(poll) = &target.poll else {
            return Err(anyhow!("not a poll"));
        };
        if poll.closed {
            return Err(anyhow!("the poll is closed"));
        }
        let known = u32::try_from(poll.options.len()).unwrap_or(u32::MAX);
        if options.iter().any(|&i| i >= known) {
            return Err(anyhow!("no such option"));
        }
        if options.len() > 1 && !poll.allow_multiple {
            return Err(anyhow!("this poll takes one option"));
        }
        let count = poll.own_vote().map_or(1, |v| v.count.saturating_add(1));
        let account = target.conv.account.clone();
        let vote = Vote {
            conv: target.conv,
            message_id,
            sender_id: target.sender_id,
            options,
            count,
        };
        self.adapter_action(&account, |reply| Command::Vote(vote, reply))
            .await
    }

    async fn edit(&self, message_id: String, body: String) -> Result<()> {
        let conv = self.target(&message_id, true).await?.conv;
        self.adapter_action(&conv.account, |reply| Command::Edit {
            conv: conv.clone(),
            message_id,
            body,
            reply,
        })
        .await
    }

    async fn delete_message(&self, message_id: String) -> Result<()> {
        let conv = self.target(&message_id, true).await?.conv;
        self.adapter_action(&conv.account, |reply| Command::Delete {
            conv: conv.clone(),
            message_id,
            reply,
        })
        .await
    }

    /// Search results start with the newest hit, so a cut keeps the front.
    async fn search(&self, query: &str, limit: u32, scope: &SearchScope) -> Result<Response> {
        let limit = limit.clamp(1, 500) as usize;
        let hits = self.store.search(query, limit, scope).await?;
        Ok(page_response(hits, limit, MAX_PAGE_BYTES, Keep::Front))
    }

    /// One history page. `after_ts` pages forward from a view that left the newest messages.
    async fn history(
        &self,
        conv: &ConvId,
        before_ts: Option<i64>,
        after_ts: Option<i64>,
        limit: u32,
    ) -> Result<Response> {
        let limit = limit.clamp(1, 500) as usize;
        let (page, keep) = match after_ts {
            Some(after) => (
                self.store.history_after(conv, after, limit).await?,
                Keep::Front,
            ),
            None => (
                self.store.history(conv, before_ts, limit).await?,
                Keep::Back,
            ),
        };
        Ok(page_response(page, limit, MAX_PAGE_BYTES, keep))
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

    /// A queued text is what the user wrote the draft for. The draft goes, and the row follows
    /// with the next debounced push.
    async fn send_text(&self, conv: ConvId, body: String, reply_to: Option<String>) -> Result<()> {
        self.enqueue(conv.clone(), OutboxKind::Text, body, None, reply_to)
            .await?;
        if self.store.drop_draft(&conv).await? {
            self.touch(conv).await;
        }
        Ok(())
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
        // Waits for an event about the chat that `dispatch` stores right now. The daemon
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

        let on_network = answer(&conv.account, received)?;
        self.store.unblock_conversation(&conv).await?;
        self.blocked.write().await.remove(&conv);
        tracing::info!("unblocked {}", conv.redacted());
        Ok(Response::Unblocked { on_network })
    }

    /// The adapter's answer to a block: stored and removed on success, taken back otherwise.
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
    pub(super) async fn hide(&self, conv: &ConvId) {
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

        let _ = self.push_conversation(&conv).await;
        self.broadcast(conv.account.clone(), Push::Log(line));
    }

    /// The stored message that the user reacts to, edits or deletes. This function refuses
    /// sends still in the outbox (they have no network id yet). With `own_only`, it also
    /// refuses other people's messages.
    async fn target(&self, message_id: &str, own_only: bool) -> Result<Message> {
        let Some(m) = self.store.message(message_id).await? else {
            return Err(anyhow!("unknown message {message_id}"));
        };
        if own_only && !m.from_me {
            return Err(anyhow!("not our message"));
        }
        if is_local_id(&m.id, &m.conv.account) {
            return Err(anyhow!("message is still being sent"));
        }
        Ok(m)
    }

    /// A message action that the user waits for. The daemon reports one stuck network call as a
    /// transient error and does not block the TUI. The adapter emits the resulting event itself.
    pub(super) async fn adapter_action<T>(
        &self,
        account: &str,
        make: impl FnOnce(oneshot::Sender<Result<T>>) -> Command,
    ) -> Result<T> {
        tokio::time::timeout(ACTION_TIMEOUT, self.adapter_cmd(account, make))
            .await
            .unwrap_or_else(|_| {
                Err(anyhow!(
                    "adapter did not answer within {ACTION_TIMEOUT:?}. Try again."
                ))
            })
    }

    /// Re-queue a permanently failed send and show it as pending again.
    async fn retry(&self, message_id: &str) -> Result<()> {
        let Some(item) = self.store.outbox_by_local_id(message_id).await? else {
            return Err(anyhow!("nothing queued for {message_id}"));
        };
        self.store.outbox_retry(item.id).await?;
        let pending = |m: &mut Message| {
            m.delivery = Delivery::Pending;
            true
        };
        if let Some(m) = self.store.update_message(message_id, pending).await? {
            self.broadcast(item.account.clone(), Push::Message(m));
        }
        self.wake_outbox(&item.account);
        Ok(())
    }

    /// Fetch an attachment through its adapter (once) and remember the local path.
    async fn download(&self, message_id: &str, attachment_id: &str) -> Result<PathBuf> {
        let Some(m) = self.store.message(message_id).await? else {
            return Err(anyhow!("unknown message {message_id}"));
        };
        let Some(att) = m
            .attachments
            .iter()
            .find(|a| a.id == attachment_id)
            .cloned()
        else {
            return Err(anyhow!("unknown attachment {attachment_id}"));
        };
        if let Some(p) = att.local_path {
            return Ok(p);
        }
        let account = m.conv.account.clone();
        let path = self
            .adapter_cmd(&account, |reply| Command::Download {
                attachment: att,
                reply,
            })
            .await?;
        // The row is re-read: reactions or receipts stored during the download stay.
        let attach = |m: &mut Message| {
            let Some(a) = m.attachments.iter_mut().find(|a| a.id == attachment_id) else {
                return false;
            };
            a.local_path = Some(path.clone());
            true
        };
        if let Some(m) = self.store.update_message(message_id, attach).await? {
            self.broadcast(account, Push::Message(m));
        }
        Ok(path)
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

impl Handler for Daemon {
    fn handle(&self, req: Request) -> Pin<Box<dyn Future<Output = Response> + Send + '_>> {
        Box::pin(async move {
            match self.handle_inner(req).await {
                Ok(r) => r,
                Err(e) => Response::Error(format!("{e:#}")),
            }
        })
    }

    fn subscribe(&self) -> broadcast::Receiver<Pushed> {
        self.bcast.subscribe()
    }
}
