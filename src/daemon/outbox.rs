//! Offline-first sends. The store queues each send, and the clients show it at once as a
//! pending message. One worker per account delivers the sends with backoff. The worker marks
//! permanent failures on the message.

use std::{
    collections::HashSet,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use anyhow::{Result, anyhow};

use super::{Daemon, events::retrying_busy};
use crate::{
    adapter::{Command, SendFile, SendText, is_permanent, permanent},
    adapters::common,
    ipc::Push,
    model::{Attachment, ConvId, Delivery, Mention, Message, mentions_in, now_ms},
    store::{NewSend, OutboxItem, OutboxKind},
};

const MAX_ATTEMPTS: i64 = 30;
/// When an adapter does not answer a send within this time, the worker treats it as a transient
/// failure. So one stuck network call cannot block the account's outbox forever.
const SEND_TIMEOUT: Duration = Duration::from_secs(180);

const fn backoff_ms(attempts: i64) -> i64 {
    match attempts {
        0 | 1 => 10_000,
        2 => 30_000,
        3 => 60_000,
        4 => 120_000,
        _ => 300_000,
    }
}

impl Daemon {
    /// Queue a send and show it immediately as a pending message.
    pub(super) async fn enqueue(
        &self,
        conv: ConvId,
        kind: OutboxKind,
        body: String,
        path: Option<std::path::PathBuf>,
        reply_to: Option<String>,
    ) -> Result<()> {
        if !self.adapters.contains_key(&conv.account) {
            return Err(anyhow!("no adapter for account {}", conv.account));
        }
        // A blocked chat has no stored row. A send brings it back.
        if self.blocked.read().await.contains(&conv) {
            return Err(permanent(anyhow!("chat {conv} is blocked")));
        }
        if let Some(c) = self.store.conversation(&conv).await?
            && !c.can_send
        {
            return Err(anyhow!("chat is read-only"));
        }
        let file = match &path {
            Some(p) => Some((
                common::mime_of_path(p),
                tokio::fs::metadata(p).await.map(|m| m.len()).ok(),
            )),
            None => None,
        };
        let path_text = path.as_ref().map(|p| p.to_string_lossy().into_owned());
        let send = NewSend {
            conv: &conv,
            kind,
            body: &body,
            path: path_text.as_deref(),
            reply_to: reply_to.as_deref(),
        };
        let (_, m) = self
            .store
            .outbox_enqueue(send, |local_id| {
                let attachments = path
                    .zip(file)
                    .map(|(p, (mime, size))| Attachment {
                        size,
                        filename: p.file_name().map(|s| s.to_string_lossy().into_owned()),
                        local_path: Some(p),
                        ..Attachment::new(common::attachment_id(local_id, 0), mime)
                    })
                    .into_iter()
                    .collect();
                let own = Message::own(
                    conv.clone(),
                    local_id.to_owned(),
                    now_ms(),
                    body.clone(),
                    reply_to.clone(),
                    attachments,
                );
                Message {
                    delivery: Delivery::Pending,
                    ..own
                }
            })
            .await?;
        self.broadcast(conv.account.clone(), Push::Message(m));
        self.wake_outbox(&conv.account);
        // The chat moved up. Push its row, so the sidebar order does not wait for the echo.
        self.touch(conv).await;
        Ok(())
    }

    pub(super) async fn outbox_worker(self: Arc<Self>, account: String) {
        let Some(wake) = self.outbox_wake.get(&account).cloned() else {
            return;
        };
        loop {
            tokio::select! {
                () = wake.notify.notified() => {}
                () = tokio::time::sleep(Duration::from_secs(15)) => {}
            }
            if !self.connected(&account).await {
                continue;
            }
            // Read before the reply. Owed receipts go out ahead of the queued sends.
            if wake.receipts_due.swap(false, Ordering::Relaxed) {
                self.resend_receipts(&account).await;
            }
            let due = match self.store.outbox_due(&account, now_ms()).await {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!("outbox: {e:#}");
                    continue;
                }
            };
            // After a failure, the chat's later items wait too, so sends keep their order.
            let mut held_back = HashSet::new();
            for item in due {
                if !self.connected(&account).await {
                    break;
                }
                // A blocked chat sends nothing. The guard drops at the end of the condition,
                // so no `dispatch` guard waits on it. A successful block deletes the item.
                if held_back.contains(&item.conv) || self.blocked.read().await.contains(&item.conv)
                {
                    continue;
                }
                let conv = item.conv.clone();
                if !self.try_send(item).await {
                    held_back.insert(conv);
                }
            }
        }
    }

    /// Hand one due item to its adapter. The result is `false` for an item that goes back into
    /// the queue. An item that the user deleted after the due scan does not go out.
    pub(super) async fn try_send(&self, item: OutboxItem) -> bool {
        match self.store.outbox_claim(item.id).await {
            Ok(true) => {}
            Ok(false) => return true,
            Err(e) => {
                tracing::warn!("outbox: claim: {e:#}");
                return false;
            }
        }
        let res = tokio::time::timeout(SEND_TIMEOUT, self.send_item(&item))
            .await
            .unwrap_or_else(|_| Err(anyhow!("adapter did not answer within {SEND_TIMEOUT:?}")));
        match res {
            Ok(()) => {
                // The adapter emitted (or will poll) the real message. The optimistic copy goes.
                // A send that stays `sending` goes out again at the next start (twice on Slack
                // and iMessage), so a busy store gets retries.
                let finish = || self.store.outbox_finish(item.id, &item.local_id);
                match retrying_busy(finish).await {
                    Ok(true) => self.broadcast(
                        item.account.clone(),
                        Push::MessageRemoved {
                            conv: item.conv.clone(),
                            message_id: item.local_id.clone(),
                        },
                    ),
                    Ok(false) => {}
                    Err(e) => tracing::warn!("outbox: mark done: {e:#}"),
                }
                true
            }
            Err(e) => {
                self.record_failure(&item, &e).await;
                false
            }
        }
    }

    /// Queue the item again with backoff. When a retry cannot help, park it and show the
    /// message as failed.
    async fn record_failure(&self, item: &OutboxItem, e: &anyhow::Error) {
        let err = format!("{e:#}");
        let permanent = is_permanent(e) || item.attempts + 1 >= MAX_ATTEMPTS;
        tracing::warn!(
            "outbox: send to {} failed (attempt {}): {err}{}",
            item.conv.redacted(),
            item.attempts + 1,
            if permanent { " [permanent]" } else { "" }
        );
        let next = now_ms() + backoff_ms(item.attempts + 1);
        // A row left in `sending` skips the hold-back of `outbox_due`, so a busy store gets retries.
        let fail = || self.store.outbox_fail(item.id, &err, permanent, next);
        match retrying_busy(fail).await {
            Ok(Some(m)) => self.broadcast(item.account.clone(), Push::Message(m)),
            Ok(None) => {}
            Err(e) => tracing::warn!("outbox: record failure: {e:#}"),
        }
    }

    /// The mentions of `body` among the stored members of `conv`. A store error mentions nobody,
    /// so the text still goes out.
    pub(super) async fn mentions(&self, conv: &ConvId, body: &str) -> Vec<Mention> {
        if !body.contains('@') {
            return Vec::new();
        }
        match self.store.conversation(conv).await {
            Ok(Some(c)) => mentions_in(body, &c.participants),
            Ok(None) => Vec::new(),
            Err(e) => {
                tracing::warn!("outbox: members of {}: {e:#}", conv.redacted());
                Vec::new()
            }
        }
    }

    /// Hand one queued item to its adapter. A file that vanished is a permanent failure.
    async fn send_item(&self, item: &OutboxItem) -> Result<()> {
        let conv = item.conv.clone();
        if matches!(item.kind, OutboxKind::File | OutboxKind::Voice) {
            let path = std::path::PathBuf::from(item.path.clone().unwrap_or_default());
            if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
                return Err(permanent(anyhow!("no such file: {}", path.display())));
            }
            let file = SendFile {
                conv,
                path,
                caption: (!item.body.is_empty()).then(|| item.body.clone()),
                reply_to: item.reply_to.clone(),
                key: item.created,
                voice: item.kind == OutboxKind::Voice,
            };
            self.adapter_cmd(&item.account, |reply| Command::SendFile(file, reply))
                .await
        } else {
            let mentions = self.mentions(&conv, &item.body).await;
            let text = SendText {
                conv,
                body: item.body.clone(),
                reply_to: item.reply_to.clone(),
                key: item.created,
                mentions,
            };
            if !text.mentions.is_empty() {
                tracing::debug!(
                    "outbox: {} mentions in a send to {}",
                    text.mentions.len(),
                    text.conv.redacted()
                );
            }
            self.adapter_cmd(&item.account, |reply| Command::SendText(text, reply))
                .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permanent_marker_survives_context() {
        let plain = anyhow!("thread spread bad gateway unknown");
        assert!(!is_permanent(&plain));
        let marked = permanent(anyhow!("account is not linked"));
        assert!(is_permanent(&marked));
        assert_eq!(format!("{marked:#}"), "account is not linked");
        let wrapped = marked.context("send to signal:+49");
        assert!(is_permanent(&wrapped));
    }

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(backoff_ms(1), 10_000);
        assert_eq!(backoff_ms(2), 30_000);
        assert_eq!(backoff_ms(3), 60_000);
        assert_eq!(backoff_ms(4), 120_000);
        assert_eq!(backoff_ms(5), backoff_ms(50));
    }
}
