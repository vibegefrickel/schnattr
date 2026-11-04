//! Outgoing text and files, reactions, edits, deletes and read marks. Every command but the file
//! upload emits its own result under the id the socket echo carries, so the echo only upserts it;
//! a shared file arrives as a message event.

use std::{num::NonZeroUsize, path::Path, time::Duration};

use anyhow::{Context as _, Result, anyhow};
use serde::{Deserialize, de::IgnoredAny};
use tokio::time::Instant;

use super::{
    LruCache, State,
    convert::MessageJson,
    emoji::shortcode_of,
    ids::{thread_parent, ts_key, ts_to_ms},
    limiter::Priority,
    session::slack_error,
    text::escape_outgoing,
};
use crate::{
    adapter::{Event, is_permanent, permanent},
    adapters::common::{self, lock, message_id},
    model::{ConvId, Message, Receipt, now_ms},
};

/// Slack refuses longer texts (`msg_too_long`).
const MAX_TEXT: usize = 40_000;
/// Slack's cap per file; workspace admins can set a lower one.
const MAX_UPLOAD: u64 = 1 << 30;
/// Thread roots remembered for replies; older messages are looked up again.
const THREAD_CACHE: NonZeroUsize = NonZeroUsize::new(4096).unwrap();
/// A file send ends within this, before the outbox stops waiting for it (180 s): one it gave
/// up on must not be shared later and then sent again.
const SEND_FILE_BUDGET: Duration = Duration::from_secs(170);
/// The part of [`SEND_FILE_BUDGET`] kept for `files.completeUploadExternal`.
const COMPLETE_RESERVE: Duration = Duration::from_secs(30);
/// Less time than this left for the bytes: the send is tried again later instead.
const MIN_UPLOAD_WINDOW: Duration = Duration::from_secs(20);

/// The thread root of recent messages: a reply must name the root, never another reply.
#[derive(Debug)]
pub(super) struct Threads(LruCache<(String, String), String>);

impl Default for Threads {
    fn default() -> Self {
        Self(LruCache::new(THREAD_CACHE))
    }
}

impl Threads {
    /// `ts` in `channel` belongs to the thread under `thread_ts` (empty or `ts`: its own root).
    /// The stored root is updated if the key is already cached.
    pub(super) fn remember(&mut self, channel: &str, ts: &str, thread_ts: &str) {
        let root = thread_parent(ts, thread_ts).unwrap_or(ts).to_owned();
        let key = (channel.to_owned(), ts.to_owned());
        if let Some(existing) = self.0.peek_mut(&key) {
            *existing = root;
        } else {
            self.0.put(key, root);
        }
    }

    /// The remembered root of `ts` in `channel`.
    pub(super) fn root(&self, channel: &str, ts: &str) -> Option<&str> {
        self.0
            .peek(&(channel.to_owned(), ts.to_owned()))
            .map(String::as_str)
    }
}

/// `chat.postMessage`: the `ts` the message got.
#[derive(Deserialize)]
struct Posted {
    ts: String,
}

/// `conversations.replies`: the thread's root first.
#[derive(Deserialize)]
struct Replies {
    #[serde(default)]
    messages: Vec<MessageJson>,
}

/// `files.getUploadURLExternal`: where the bytes go and the file they become.
#[derive(Deserialize)]
struct UploadUrl {
    upload_url: String,
    file_id: String,
}

/// The `ts` behind `message_id`, which must be a message of `conv`.
pub(super) fn target<'a>(conv: &ConvId, message_id: &'a str) -> Result<&'a str> {
    let ts = common::network_id_of(conv, message_id)?;
    if ts_key(ts).is_none() {
        return Err(permanent(anyhow!(
            "not a message of this chat: {message_id}"
        )));
    }
    Ok(ts)
}

/// `body` escaped for Slack; refused for good when Slack refuses it as too long.
pub(super) fn outgoing(body: &str) -> Result<String> {
    if body.chars().count() > MAX_TEXT {
        return Err(permanent(anyhow!(
            "Slack allows at most {MAX_TEXT} characters per message"
        )));
    }
    Ok(escape_outgoing(body))
}

/// The newest `ts` among `receipts` that belong to `conv`.
pub(super) fn newest_read<'a>(conv: &ConvId, receipts: &'a [Receipt]) -> Option<&'a str> {
    receipts
        .iter()
        .filter_map(|r| target(conv, &r.message_id).ok())
        .max_by_key(|ts| ts_key(ts))
}

/// A call whose Slack error `codes` mean the wish already holds (reacted, gone) as success.
fn done_unless<T>(res: Result<T>, codes: &[&str]) -> Result<()> {
    match res {
        Err(e) if slack_error(&e).is_some_and(|s| codes.contains(&s.code.as_str())) => Ok(()),
        other => other.map(drop),
    }
}

/// A target message (or thread) that is gone cannot come back: no retry for it.
fn gone_for_good(e: anyhow::Error) -> anyhow::Error {
    let gone = slack_error(&e)
        .is_some_and(|s| matches!(s.code.as_str(), "message_not_found" | "thread_not_found"));
    if gone && !is_permanent(&e) {
        permanent(e)
    } else {
        e
    }
}

/// `step` of a file send, failed as transient once the send's `deadline` passed.
pub(super) async fn within<T>(
    deadline: Instant,
    step: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout_at(deadline, step)
        .await
        .map_err(|_elapsed| {
            anyhow!("Slack took too long to take the file. The send will run again later.")
        })?
}

/// The size of a file to upload; empty files and those above Slack's cap are refused for good.
async fn upload_size(path: &Path) -> Result<u64> {
    let meta = tokio::fs::metadata(path)
        .await
        .with_context(|| format!("read {}", path.display()))?;
    match meta.len() {
        0 => Err(permanent(anyhow!(
            "Slack does not take empty files: {}",
            path.display()
        ))),
        n if n > MAX_UPLOAD => Err(permanent(anyhow!(
            "{} is larger than Slack's limit of 1 GB",
            path.display()
        ))),
        n => Ok(n),
    }
}

impl State {
    /// Post `body`, under the thread of `reply_to` when given, and emit it as ours.
    pub(super) async fn send_text(
        &self,
        conv: &ConvId,
        body: String,
        reply_to: Option<String>,
    ) -> Result<()> {
        let text = outgoing(&body)?;
        let root = match reply_to.as_deref() {
            Some(id) => Some(self.thread_root(conv, id).await?),
            None => None,
        };
        let channel = self.channel_to_send(&conv.remote).await?;
        let channel = channel.as_str();
        let mut params = vec![("channel", channel), ("text", text.as_str())];
        if let Some(root) = &root {
            params.push(("thread_ts", root));
        }
        let posted: Posted = self
            .ask(Priority::User, "chat.postMessage", &params)
            .await?;
        lock(&self.threads).remember(channel, &posted.ts, root.as_deref().unwrap_or_default());
        let id = message_id(&conv.account, &conv.remote, &posted.ts);
        let ts = ts_to_ms(&posted.ts).unwrap_or_else(now_ms);
        let reply_to = root.map(|root| message_id(&conv.account, &conv.remote, &root));
        let msg = Message::own(conv.clone(), id, ts, body, reply_to, Vec::new());
        self.ctx.emit(Event::Message(msg)).await;
        Ok(())
    }

    /// The root of the thread `message_id` is in (itself when it is in none): remembered, or
    /// asked of Slack, which lists a thread's root first.
    pub(super) async fn thread_root(&self, conv: &ConvId, message_id: &str) -> Result<String> {
        let ts = target(conv, message_id)?;
        let channel = self.existing_channel(&conv.remote)?;
        let channel = channel.as_str();
        let cached = lock(&self.threads).root(channel, ts).map(str::to_owned);
        if let Some(root) = cached {
            return Ok(root);
        }
        let params = [("channel", channel), ("ts", ts), ("limit", "1")];
        let replies: Replies = self
            .ask(Priority::User, "conversations.replies", &params)
            .await
            .map_err(gone_for_good)?;
        let root = replies
            .messages
            .first()
            .map(|m| m.thread_ts.as_str())
            .filter(|root| !root.is_empty())
            .unwrap_or(ts)
            .to_owned();
        lock(&self.threads).remember(channel, ts, &root);
        Ok(root)
    }

    /// Share `path` in `conv` with an optional caption; the message arrives as an event.
    /// A file, into the thread of `reply_to` when given.
    pub(super) async fn send_file(
        &self,
        conv: &ConvId,
        path: &Path,
        caption: Option<String>,
        reply_to: Option<String>,
    ) -> Result<()> {
        let root = match reply_to.as_deref() {
            Some(id) => Some(self.thread_root(conv, id).await?),
            None => None,
        };
        let channel = self.channel_to_send(&conv.remote).await?;
        self.upload(&channel, path, caption.as_deref(), root.as_deref())
            .await
    }

    /// Slack's external upload: ask for an upload URL, stream the bytes there, then share the
    /// file in `channel` (in the thread under `thread_ts` when given); all within
    /// [`SEND_FILE_BUDGET`].
    pub(super) async fn upload(
        &self,
        channel: &str,
        path: &Path,
        caption: Option<&str>,
        thread_ts: Option<&str>,
    ) -> Result<()> {
        let length = upload_size(path).await?;
        let comment = caption
            .filter(|c| !c.trim().is_empty())
            .map(outgoing)
            .transpose()?;
        let filename = path
            .file_name()
            .map_or_else(|| "file".to_owned(), |n| n.to_string_lossy().into_owned());
        let deadline = Instant::now() + SEND_FILE_BUDGET;
        let size = length.to_string();
        let params = [("filename", filename.as_str()), ("length", size.as_str())];
        let url: UploadUrl = within(
            deadline,
            self.ask(Priority::User, "files.getUploadURLExternal", &params),
        )
        .await?;
        let window = deadline
            .saturating_duration_since(Instant::now())
            .saturating_sub(COMPLETE_RESERVE);
        if window < MIN_UPLOAD_WINDOW {
            return Err(anyhow!(
                "Slack was slow to hand out an upload URL. The send will run again later."
            ));
        }
        let mime = common::mime_of_path(path);
        self.api
            .upload(&url.upload_url, path, length, &mime, window)
            .await?;
        let files = serde_json::json!([{ "id": url.file_id, "title": filename }]).to_string();
        let mut params = vec![("files", files.as_str()), ("channel_id", channel)];
        if let Some(comment) = &comment {
            params.push(("initial_comment", comment));
        }
        if let Some(thread_ts) = thread_ts {
            params.push(("thread_ts", thread_ts));
        }
        let _: IgnoredAny = within(
            deadline,
            self.ask(Priority::User, "files.completeUploadExternal", &params),
        )
        .await?;
        Ok(())
    }

    /// Add or (with `remove`) take back our reaction; one we already have, or no longer have,
    /// counts as done.
    pub(super) async fn react(
        &self,
        conv: &ConvId,
        message_id: String,
        emoji: String,
        remove: bool,
    ) -> Result<()> {
        let ts = target(conv, &message_id)?;
        let name = shortcode_of(&emoji)
            .ok_or_else(|| permanent(anyhow!("no Slack name for this emoji: {emoji}")))?;
        let (method, already) = if remove {
            ("reactions.remove", "no_reaction")
        } else {
            ("reactions.add", "already_reacted")
        };
        let channel = self.existing_channel(&conv.remote)?;
        let params = [
            ("channel", channel.as_str()),
            ("timestamp", ts),
            ("name", name.as_str()),
        ];
        let res = self
            .ask::<IgnoredAny>(Priority::User, method, &params)
            .await;
        done_unless(res, &[already]).map_err(gone_for_good)?;
        let event = Event::own_reaction(conv.clone(), message_id, emoji, remove, now_ms());
        self.ctx.emit(event).await;
        Ok(())
    }

    /// Replace the text of our message and emit it edited; the daemon keeps its time, reply and
    /// attachments.
    pub(super) async fn edit(&self, conv: &ConvId, message_id: String, body: String) -> Result<()> {
        let ts = target(conv, &message_id)?;
        let text = outgoing(&body)?;
        let channel = self.existing_channel(&conv.remote)?;
        let params = [
            ("channel", channel.as_str()),
            ("ts", ts),
            ("text", text.as_str()),
        ];
        let _: IgnoredAny = self
            .ask(Priority::User, "chat.update", &params)
            .await
            .map_err(gone_for_good)?;
        let sent = ts_to_ms(ts).unwrap_or_else(now_ms);
        let mut msg = Message::own(conv.clone(), message_id, sent, body, None, Vec::new());
        msg.edited_at = Some(now_ms());
        self.ctx.emit(Event::Message(msg)).await;
        Ok(())
    }

    /// Delete our message for everyone (one already gone counts as deleted) and leave a
    /// tombstone.
    pub(super) async fn delete(&self, conv: &ConvId, message_id: String) -> Result<()> {
        let ts = target(conv, &message_id)?;
        let channel = self.existing_channel(&conv.remote)?;
        let params = [("channel", channel.as_str()), ("ts", ts)];
        let res = self
            .ask::<IgnoredAny>(Priority::User, "chat.delete", &params)
            .await;
        done_unless(res, &["message_not_found"])?;
        let sent = ts_to_ms(ts).unwrap_or_else(now_ms);
        self.ctx
            .emit(Event::own_tombstone(conv.clone(), message_id, sent))
            .await;
        Ok(())
    }

    /// Move Slack's read cursor to the newest of `receipts`. Slack shows read state to no one
    /// else, so it is synced whatever the read-receipt setting says; the read poll learns the
    /// new position, so it does not report it back.
    pub(super) async fn mark_read(&self, conv: &ConvId, receipts: &[Receipt]) -> Result<()> {
        let Some(ts) = newest_read(conv, receipts) else {
            return Ok(());
        };
        let channel = self.existing_channel(&conv.remote)?;
        let params = [("channel", channel.as_str()), ("ts", ts)];
        let _: IgnoredAny = self
            .ask(Priority::User, "conversations.mark", &params)
            .await?;
        lock(&self.read).read(&channel, ts);
        Ok(())
    }
}
