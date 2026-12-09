//! Requests about one message: sends, retries, downloads, reactions, votes, edits and deletes.

use std::path::PathBuf;

use anyhow::{Result, anyhow};
use tokio::sync::oneshot;

use super::{ACTION_TIMEOUT, ok};
use crate::{
    adapter::{Command, React, Vote},
    daemon::Daemon,
    ipc::{Push, Request, Response},
    model::{ConvId, Delivery, Message, is_local_id},
    store::{Cancel, OutboxKind},
};

/// Whether `message_id` names an optimistic outbox copy. An account id has no colon, so the
/// account is the part before the first one.
fn is_outbox_copy(message_id: &str) -> bool {
    message_id
        .split_once(':')
        .is_some_and(|(account, _)| is_local_id(message_id, account))
}

impl Daemon {
    /// Sends, retries, downloads and the changes of one message.
    pub(super) async fn message_request(&self, req: Request) -> Result<Response> {
        match req {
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
            _ => Err(anyhow!("not a message request")),
        }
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
        let mentions = self.mentions(&conv, &body).await;
        self.adapter_action(&conv.account, |reply| Command::Edit {
            conv: conv.clone(),
            message_id,
            body,
            mentions,
            reply,
        })
        .await
    }

    /// A delete of a send that waits in the outbox keeps it off the network. The network
    /// deletes any other own message for everyone.
    async fn delete_message(&self, message_id: String) -> Result<()> {
        if is_outbox_copy(&message_id) {
            return self.delete_unsent(message_id).await;
        }
        let conv = self.target(&message_id, true).await?.conv;
        self.adapter_action(&conv.account, |reply| Command::Delete {
            conv: conv.clone(),
            message_id,
            reply,
        })
        .await
    }

    /// The outbox row and the optimistic copy go, and every client drops the copy.
    async fn delete_unsent(&self, message_id: String) -> Result<()> {
        match self.store.outbox_cancel(&message_id).await? {
            Cancel::Removed(conv) => {
                let account = conv.account.clone();
                self.broadcast(account, Push::MessageRemoved { conv, message_id });
                Ok(())
            }
            Cancel::Sending => Err(anyhow!("the send runs now. Try again in a moment")),
            Cancel::NotQueued => Err(anyhow!(
                "the message went out before the delete. Delete it again"
            )),
        }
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

    /// The stored message that the user reacts to, edits or deletes on the network. This
    /// function refuses sends still in the outbox (they have no network id yet). With
    /// `own_only`, it also refuses other people's messages.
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
    pub(in crate::daemon) async fn adapter_action<T>(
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
        if !self.store.outbox_retry(item.id).await? {
            return Err(anyhow!("nothing queued for {message_id}"));
        }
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
        // A cache cleaner or a stop between eviction and detach can leave a dead path.
        if let Some(p) = att.local_path.as_ref().filter(|p| p.exists()) {
            return Ok(p.clone());
        }
        let account = m.conv.account.clone();
        let path = self
            .adapter_cmd(&account, |reply| Command::Download {
                attachment: att,
                reply,
            })
            .await?;
        // The store reads the row again, so reactions or receipts stored during the download stay.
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
}
