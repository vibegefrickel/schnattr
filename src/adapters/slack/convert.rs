//! Slack message JSON -> schnattr `Message` (subtypes, edits, tombstones, files, reactions).

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::Value;

use super::{
    emoji::emoji_of,
    ids::{thread_parent, ts_to_ms},
    media::{FileJson, attachments_of},
    names::Directory,
    text::{blocks_text, plain_text},
};
use crate::{
    adapters::common::{self, message_id},
    model::{Author, ConvId, Message, MsgKind, Reaction},
};

/// A message as `conversations.history`/`replies` and the `message` events carry it.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub(super) struct MessageJson {
    pub(super) subtype: String,
    pub(super) ts: String,
    pub(super) user: String,
    pub(super) bot_id: String,
    /// A bot message's sender name.
    pub(super) username: String,
    pub(super) bot_profile: Option<BotProfile>,
    pub(super) text: String,
    /// The parent of the thread. It equals `ts` on the parent itself.
    pub(super) thread_ts: String,
    pub(super) reply_count: u32,
    /// A thread parent's newest reply.
    pub(super) latest_reply: String,
    pub(super) files: Vec<FileJson>,
    pub(super) reactions: Vec<ReactionJson>,
    pub(super) edited: Option<Edited>,
    pub(super) blocks: Vec<Value>,
    /// Legacy attachments (bots): their `fallback` text stands in for an empty message.
    pub(super) attachments: Vec<Value>,
    /// `message_changed`: the message as it is now.
    pub(super) message: Option<Box<Self>>,
    /// `message_changed`/`message_deleted`: the message before.
    pub(super) previous_message: Option<Box<Self>>,
    /// `message_deleted`: which message went.
    pub(super) deleted_ts: String,
}

impl MessageJson {
    /// A thread parent with replies to fetch.
    pub(super) fn has_replies(&self) -> bool {
        self.reply_count > 0 && (self.thread_ts.is_empty() || self.thread_ts == self.ts)
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub(super) struct BotProfile {
    pub(super) name: String,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub(super) struct ReactionJson {
    /// Shortcode without colons, maybe with `::skin-tone-N`.
    pub(super) name: String,
    /// Slack lists only the first reactors of a popular reaction. `count` is authoritative.
    pub(super) users: Vec<String>,
    pub(super) count: u32,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub(super) struct Edited {
    pub(super) ts: String,
}

/// Subtypes that are the content of someone. Every other subtype is a system line.
const CONTENT: [&str; 5] = [
    "",
    "me_message",
    "bot_message",
    "file_share",
    "thread_broadcast",
];

/// What a conversion needs besides the message: where it lives and who is who.
pub(super) struct Convert<'a> {
    pub(super) account: &'a str,
    /// The conversation's remote: the person for a DM, the channel otherwise (`ids.rs`).
    pub(super) remote: &'a str,
    /// Our own user id.
    pub(super) me: &'a str,
    pub(super) names: &'a Directory,
}

/// The schnattr message for `m`. It is `None` for content that the adapter does not show (thread
/// notices, empty content). An edit shows the message as it is now, and that can be a tombstone
/// (a deleted thread parent).
pub(super) fn to_message(cx: &Convert<'_>, m: &MessageJson) -> Option<Message> {
    match m.subtype.as_str() {
        "message_changed" => to_message(cx, m.message.as_deref()?),
        "message_deleted" => tombstone(cx, &m.deleted_ts, m.previous_message.as_deref()),
        "tombstone" => tombstone(cx, &m.ts, Some(m)),
        "message_replied" => None,
        _ => content(cx, m),
    }
}

/// A message with text, files and reactions. Other subtypes (joins, topics) become system lines.
fn content(cx: &Convert<'_>, m: &MessageJson) -> Option<Message> {
    let ts = ts_to_ms(&m.ts)?;
    let id = message_id(cx.account, cx.remote, &m.ts);
    let (attachments, links) = attachments_of(&id, &m.files);
    let mut body = body_of(cx.names, m);
    for link in links {
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(&link);
    }
    let kind = if !CONTENT.contains(&m.subtype.as_str()) {
        MsgKind::System
    } else if attachments.is_empty() {
        MsgKind::Text
    } else {
        MsgKind::Media
    };
    if body.is_empty() && attachments.is_empty() {
        return None;
    }
    let mut msg = Message::new(
        id,
        ConvId::new(cx.account, cx.remote),
        ts,
        author(cx, m),
        kind,
        body,
    );
    msg.reply_to =
        thread_parent(&m.ts, &m.thread_ts).map(|parent| message_id(cx.account, cx.remote, parent));
    msg.attachments = attachments;
    msg.reactions = reactions_of(cx, m, ts);
    msg.edited_at = m.edited.as_ref().and_then(|e| ts_to_ms(&e.ts));
    Some(msg)
}

/// What is left of a deleted message. If Slack still knows the author, `before` names it.
fn tombstone(cx: &Convert<'_>, ts: &str, before: Option<&MessageJson>) -> Option<Message> {
    let author = before.map_or_else(|| Author::of(false, "", ""), |m| author(cx, m));
    Some(Message::tombstone(
        message_id(cx.account, cx.remote, ts),
        ConvId::new(cx.account, cx.remote),
        ts_to_ms(ts)?,
        author,
    ))
}

/// The person (or app) behind `m`. Ours is `Author::Me`.
fn author(cx: &Convert<'_>, m: &MessageJson) -> Author {
    if !m.user.is_empty() {
        return Author::of(m.user == cx.me, cx.names.user_name(&m.user), &m.user);
    }
    let name = [
        m.username.as_str(),
        m.bot_profile.as_ref().map_or("", |b| b.name.as_str()),
    ]
    .into_iter()
    .find(|n| !n.trim().is_empty())
    .unwrap_or("Slack");
    Author::of(false, format!("{name} (app)"), &m.bot_id)
}

/// The visible text: the message's own, else what its blocks or legacy attachments say.
fn body_of(names: &Directory, m: &MessageJson) -> String {
    let text = plain_text(names, &m.text).trim().to_owned();
    if !text.is_empty() {
        return text;
    }
    let blocks = blocks_text(names, &m.blocks);
    if !blocks.is_empty() {
        return blocks;
    }
    m.attachments
        .iter()
        .filter_map(|a| {
            ["fallback", "text", "title"]
                .into_iter()
                .find_map(|key| a.get(key)?.as_str().filter(|s| !s.trim().is_empty()))
        })
        .map(|s| plain_text(names, s))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every reaction as one per user, with the time of the message (Slack keeps no reaction time).
fn reactions_of(cx: &Convert<'_>, m: &MessageJson, ts: i64) -> Vec<Reaction> {
    m.reactions
        .iter()
        .flat_map(|r| {
            let emoji = emoji_of(cx.names, &r.name);
            let listed = r.users.iter().map({
                let emoji = emoji.clone();
                move |user| {
                    let author = Author::of(user == cx.me, cx.names.user_name(user), user);
                    Reaction::new(emoji.clone(), author, ts)
                }
            });
            listed.chain(unlisted_reactors(r, &emoji, ts))
        })
        .collect()
}

/// The reactors that Slack did not list (`count` above the users given), as one stand-in entry
/// per emoji, so that the count still shows: `+3 more`.
fn unlisted_reactors(r: &ReactionJson, emoji: &str, ts: i64) -> Option<Reaction> {
    let unlisted = usize::try_from(r.count)
        .unwrap_or(0)
        .saturating_sub(r.users.len());
    common::unlisted_reactors(emoji, &r.name, unlisted, ts)
}

/// The users a message names (author, reactions, mentions), for name lookups before converting.
pub(super) fn user_ids(m: &MessageJson) -> BTreeSet<String> {
    let inner = m
        .message
        .as_deref()
        .into_iter()
        .chain(m.previous_message.as_deref());
    std::iter::once(m)
        .chain(inner)
        .flat_map(|m| {
            let mentions = m
                .text
                .split("<@")
                .skip(1)
                .filter_map(|rest| rest.split(['>', '|']).next());
            let reactors = m
                .reactions
                .iter()
                .flat_map(|r| r.users.iter().map(String::as_str));
            let in_blocks = m.blocks.iter().flat_map(rich_text_users);
            std::iter::once(m.user.as_str())
                .chain(mentions)
                .chain(reactors)
                .chain(in_blocks)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The `user` elements of a rich-text block, at any depth (sections, lists, quotes).
fn rich_text_users(block: &Value) -> Vec<&str> {
    let mut out = Vec::new();
    let mut stack = vec![block];
    while let Some(v) = stack.pop() {
        match v {
            Value::Object(o) => {
                if o.get("type").and_then(Value::as_str) == Some("user")
                    && let Some(id) = o.get("user_id").and_then(Value::as_str)
                {
                    out.push(id);
                }
                stack.extend(o.values());
            }
            Value::Array(a) => stack.extend(a),
            _ => {}
        }
    }
    out
}
