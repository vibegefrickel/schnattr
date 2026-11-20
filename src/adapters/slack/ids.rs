//! Slack ids <-> schnattr ids. Channels and group DMs are `<account>:<channel id>` (C…, G…,
//! unique per workspace). A DM is `<account>:<user id>` (U…, W…). The adapter files it under
//! the person and not under its channel (D…). Every member is a chat before any DM exists, and
//! the first message opens the channel without a change to the id of the chat. `slack.json`
//! keeps user id -> DM channel. The network id of a message is its `ts`, as the exact string of
//! Slack. It has no colon, so `common::network_id` gives it back from `common::message_id`.

use anyhow::{Result, anyhow};
use serde::Deserialize;

use super::{State, limiter::Priority, names::ChannelJson};
use crate::{adapter::permanent, adapters::common::lock};

/// `conversations.open`: the DM channel.
#[derive(Deserialize)]
struct Opened {
    channel: OpenedChannel,
}

#[derive(Deserialize)]
struct OpenedChannel {
    id: String,
}

/// Users (`U…`) and enterprise users (`W…`), not bots, teams or channels: the ids worth a
/// `users.info` and the remotes of DMs.
pub(super) fn is_user_id(id: &str) -> bool {
    (id.starts_with('U') || id.starts_with('W')) && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// The remote of a listed conversation: a DM under its person, the rest under the channel id.
pub(super) fn remote_of_listed(ch: &ChannelJson) -> &str {
    if ch.is_im && is_user_id(&ch.user) {
        &ch.user
    } else {
        &ch.id
    }
}

impl State {
    /// The remote that the adapter files the messages, reactions and reads of `channel` under:
    /// the person for a known DM, else the channel itself.
    pub(super) fn remote_of(&self, channel: &str) -> String {
        lock(&self.file)
            .im_peer(channel)
            .unwrap_or(channel)
            .to_owned()
    }

    /// The Slack channel behind `remote`. It is `None` for a person that we have no DM with yet.
    pub(super) fn channel_of(&self, remote: &str) -> Option<String> {
        if !is_user_id(remote) {
            return Some(remote.to_owned());
        }
        lock(&self.file).im_with(remote).map(str::to_owned)
    }

    /// The channel behind `remote` for a command on an existing message: without a DM there is
    /// none, and no retry brings one.
    pub(super) fn existing_channel(&self, remote: &str) -> Result<String> {
        self.channel_of(remote)
            .ok_or_else(|| permanent(anyhow!("no Slack DM with {remote} yet")))
    }

    /// The channel that a send goes to. The first message opens the DM of a person, never
    /// earlier, because an open DM shows in the Slack sidebar of the user.
    pub(super) async fn channel_to_send(&self, remote: &str) -> Result<String> {
        if let Some(channel) = self.channel_of(remote) {
            return Ok(channel);
        }
        let opened: Opened = self
            .ask(Priority::User, "conversations.open", &[("users", remote)])
            .await?;
        let channel = opened.channel.id;
        self.remember_im(remote, &channel);
        self.track(&channel);
        tracing::info!("{}: opened the DM with {remote}", self.ctx.account);
        Ok(channel)
    }

    /// `channel` is the DM with `user`. The adapter keeps this in `slack.json`.
    pub(super) fn remember_im(&self, user: &str, channel: &str) {
        let before = lock(&self.file)
            .ims
            .insert(user.to_owned(), channel.to_owned());
        if before.as_deref() != Some(channel) {
            self.save_progress();
        }
    }
}

/// `ts` (`"1712345678.123456"`) as seconds and microseconds, the order Slack's timestamps have.
pub(super) fn ts_key(ts: &str) -> Option<(i64, i64)> {
    let (secs, micros) = ts.split_once('.').unwrap_or((ts, "0"));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(secs) || !digits(micros) || micros.len() > 6 {
        return None;
    }
    Some((secs.parse().ok()?, format!("{micros:0<6}").parse().ok()?))
}

/// `ts` as milliseconds since the epoch. The microseconds below a millisecond stay only in the
/// message id.
pub(super) fn ts_to_ms(ts: &str) -> Option<i64> {
    let (secs, micros) = ts_key(ts)?;
    secs.checked_mul(1000)?.checked_add(micros / 1000)
}

/// Whether `ts` is later than `than`. An empty or broken `than` is "nothing yet".
pub(super) fn is_newer(ts: &str, than: &str) -> bool {
    ts_key(ts) > ts_key(than)
}

/// Milliseconds as a `ts` bound for the `oldest`/`latest` parameters.
pub(super) fn ms_to_ts(ms: i64) -> String {
    format!("{}.{:03}000", ms.div_euclid(1000), ms.rem_euclid(1000))
}

/// The parent of a thread reply. If `thread_ts` names another message than `ts` itself,
/// `thread_ts` is the parent.
pub(super) fn thread_parent<'a>(ts: &str, thread_ts: &'a str) -> Option<&'a str> {
    (!thread_ts.is_empty() && thread_ts != ts).then_some(thread_ts)
}

/// `<file id> <url_private_download>`, the handle a later download starts from.
pub(super) fn remote_ref(file_id: &str, url: &str) -> String {
    format!("{file_id} {url}")
}

/// The file id and the URL of a `remote_ref`. When Slack listed no URL, the URL is empty (Slack
/// Connect files need `files.info` first).
pub(super) fn parse_remote_ref(remote: &str) -> Option<(&str, &str)> {
    let (id, url) = remote
        .trim()
        .split_once(' ')
        .unwrap_or_else(|| (remote.trim(), ""));
    (!id.is_empty()).then_some((id, url.trim()))
}
