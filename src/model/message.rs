//! A message, its attachments and reactions, and who wrote it.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::ConvId;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum MsgKind {
    Text,
    Media,
    Sticker,
    System,
    Deleted,
    /// A poll: `Message::body` is the question, `Message::poll` the options and the votes.
    Poll,
}

/// The options and the votes of a poll message (`MsgKind::Poll`). The question is the body
/// of the message, so the chat list, the search and the notifications show it as text.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Poll {
    pub options: Vec<String>,
    pub allow_multiple: bool,
    /// One per voter: a newer vote of the same voter replaces the older one.
    pub votes: Vec<PollVote>,
    /// The author ended the poll: votes no longer change it.
    pub closed: bool,
}

/// The vote of one person: the indexes into `Poll::options`. After the person takes the vote
/// back, none.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct PollVote {
    pub sender: String,
    pub sender_id: String,
    pub options: Vec<u32>,
    /// The vote number of this voter on this poll, counted up on each vote (Signal
    /// `voteCount`). A vote that arrives late never replaces a newer one.
    pub count: u32,
    pub ts: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Delivery {
    Pending,
    Sent,
    Delivered,
    Read,
    Failed(String),
}

/// One cached picture or video of a chat, for its gallery (`Request::ChatMedia`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub(crate) struct MediaItem {
    pub message_id: String,
    /// The index of the attachment in `Message::attachments`.
    pub index: usize,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Attachment {
    pub id: String,
    pub mime: String,
    pub size: Option<u64>,
    pub filename: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_ms: Option<u32>,
    pub local_path: Option<PathBuf>,
    pub thumbnail: Option<PathBuf>,
    /// The network-specific handle for a later download (opaque to the core).
    pub remote_ref: Option<String>,
    /// The network marks the file as a GIF or an animated sticker, so the file moves. Rows from
    /// before this field have none. An animated WebP sticker of Signal stays false: Signal sends
    /// no flag for it, and its type is the type of a still. The TUI reads the file itself, so a
    /// wrong false costs nothing.
    #[serde(default)]
    pub animated: bool,
    /// The cached copy of the moving part of a Live Photo. The still is the attachment itself.
    #[serde(default)]
    pub motion: Option<PathBuf>,
}

/// The type of the attachment that carries the full text of a long Signal message. The Signal
/// apps cut a body at 2048 bytes and send the whole text this way.
const LONG_TEXT_MIME: &str = "text/x-signal-plain";

/// Whether `mime` names the long text of a Signal message, in any letter case and with or
/// without parameters.
pub(crate) fn is_long_text_mime(mime: &str) -> bool {
    mime.split(';')
        .next()
        .is_some_and(|essence| essence.trim().eq_ignore_ascii_case(LONG_TEXT_MIME))
}

impl Attachment {
    /// An attachment with nothing known but its id and mime type. Adapters fill in the rest.
    pub(crate) fn new(id: String, mime: impl Into<String>) -> Self {
        Self {
            id,
            mime: mime.into(),
            size: None,
            filename: None,
            width: None,
            height: None,
            duration_ms: None,
            local_path: None,
            thumbnail: None,
            remote_ref: None,
            animated: false,
            motion: None,
        }
    }

    pub(crate) fn is_image(&self) -> bool {
        self.mime.starts_with("image/") && !self.mime.contains("svg")
    }
    /// A video goes into the gallery of the chat, as a picture does.
    pub(crate) fn is_video(&self) -> bool {
        self.mime.starts_with("video/")
    }
    /// Whether this is the full text of a long Signal message. Once the adapter fetched it, the
    /// body holds the text, and the file says nothing more.
    pub(crate) fn is_long_text(&self) -> bool {
        is_long_text_mime(&self.mime)
    }
    pub(crate) fn display_name(&self) -> String {
        self.filename
            .clone()
            .or_else(|| {
                self.local_path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|s| s.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| self.mime.clone())
    }
}

/// An incoming message that the user read now. Signal names it by sender and timestamp,
/// `WhatsApp` by message id (and sender in groups).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Receipt {
    pub message_id: String,
    pub sender_id: String,
    pub ts: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Reaction {
    pub emoji: String,
    pub sender: String,
    pub sender_id: String,
    pub ts: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Message {
    /// Globally unique: `<account>:<remote>:<network id>` (`common::message_id`).
    pub id: String,
    pub conv: ConvId,
    pub ts: i64,
    pub sender: String,
    pub sender_id: String,
    pub from_me: bool,
    pub kind: MsgKind,
    pub body: String,
    pub reply_to: Option<String>,
    pub attachments: Vec<Attachment>,
    pub reactions: Vec<Reaction>,
    pub edited_at: Option<i64>,
    pub delivery: Delivery,
    /// The options and the votes of a `MsgKind::Poll` message. Rows from before polls have none.
    #[serde(default)]
    pub poll: Option<Poll>,
}

/// `sender` and `sender_id` of our own messages on every network.
pub(crate) const ME: &str = "me";

/// Optimistic outbox copies are `<account>:local:<n>`. They have no id on the network yet.
pub(crate) fn is_local_id(message_id: &str, account: &str) -> bool {
    message_id
        .strip_prefix(account)
        .and_then(|rest| rest.strip_prefix(":local:"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Who wrote a message or reaction. Ours is `Me` on every network. So the send echo, the sync
/// copy of the phone and a re-import agree on one sender, and the daemon keeps one of each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Author {
    Me,
    Peer { name: String, id: String },
}

impl Author {
    /// `Me` for our own content, else the peer with its display name and network key. Every
    /// adapter knows ownership, by a flag or by a comparison of ids.
    pub(crate) fn of(from_me: bool, name: impl Into<String>, id: impl Into<String>) -> Self {
        if from_me {
            Self::Me
        } else {
            Self::Peer {
                name: name.into(),
                id: id.into(),
            }
        }
    }

    pub(crate) const fn is_me(&self) -> bool {
        matches!(self, Self::Me)
    }

    /// The display name and the network key that the store keeps.
    fn into_sender(self) -> (String, String) {
        match self {
            Self::Me => (ME.into(), ME.into()),
            Self::Peer { name, id } => (name, id),
        }
    }
}

impl Poll {
    /// A poll as its author created it: no votes yet, open.
    pub(crate) const fn new(options: Vec<String>, allow_multiple: bool) -> Self {
        Self {
            options,
            allow_multiple,
            votes: Vec::new(),
            closed: false,
        }
    }

    /// Record `vote`. It replaces an older vote of the same voter. A vote with a lower count
    /// than the stored one is a late arrival and changes nothing. The function drops a vote that
    /// names no option of the poll, or several options where the poll takes one, as the Signal
    /// clients do. Return whether anything changed.
    pub(crate) fn record(&mut self, vote: PollVote) -> bool {
        if !self.accepts(&vote.options) {
            return false;
        }
        let stored = self
            .votes
            .iter()
            .position(|v| v.sender_id == vote.sender_id);
        match stored {
            Some(i) if self.votes[i].count > vote.count => false,
            Some(i) if self.votes[i] == vote => false,
            Some(i) => {
                self.votes[i] = vote;
                true
            }
            None => {
                self.votes.push(vote);
                true
            }
        }
    }

    /// Whether `options` are a valid choice on this poll: each index names an option, and only
    /// a multiple-choice poll takes more than one.
    fn accepts(&self, options: &[u32]) -> bool {
        let known = u32::try_from(self.options.len()).unwrap_or(u32::MAX);
        options.iter().all(|&i| i < known) && (options.len() <= 1 || self.allow_multiple)
    }

    /// Our votes. Without a vote of ours, none.
    pub(crate) fn own_vote(&self) -> Option<&PollVote> {
        self.votes.iter().find(|v| v.sender_id == ME)
    }
}

impl PollVote {
    pub(crate) fn new(author: Author, options: Vec<u32>, count: u32, ts: i64) -> Self {
        let (sender, sender_id) = author.into_sender();
        Self {
            sender,
            sender_id,
            options,
            count,
            ts,
        }
    }
}

impl Reaction {
    pub(crate) fn new(emoji: impl Into<String>, author: Author, ts: i64) -> Self {
        let (sender, sender_id) = author.into_sender();
        Self {
            emoji: emoji.into(),
            sender,
            sender_id,
            ts,
        }
    }
}

impl Message {
    /// A message as the network delivered or synced it: no reply, attachments, reactions or
    /// edit yet. Ours count as sent, everything else as delivered.
    pub(crate) fn new(
        id: String,
        conv: ConvId,
        ts: i64,
        author: Author,
        kind: MsgKind,
        body: String,
    ) -> Self {
        let from_me = author.is_me();
        let (sender, sender_id) = author.into_sender();
        Self {
            id,
            conv,
            ts,
            sender,
            sender_id,
            from_me,
            kind,
            body,
            reply_to: None,
            attachments: Vec::new(),
            reactions: Vec::new(),
            edited_at: None,
            delivery: if from_me {
                Delivery::Sent
            } else {
                Delivery::Delivered
            },
            poll: None,
        }
    }

    /// A message that we sent ourselves, as every adapter echoes it after a successful send.
    pub(crate) fn own(
        conv: ConvId,
        id: String,
        ts: i64,
        body: String,
        reply_to: Option<String>,
        attachments: Vec<Attachment>,
    ) -> Self {
        let kind = if attachments.is_empty() {
            MsgKind::Text
        } else {
            MsgKind::Media
        };
        Self {
            reply_to,
            attachments,
            ..Self::new(id, conv, ts, Author::Me, kind, body)
        }
    }

    /// What remains of a message that the network side deleted.
    pub(crate) fn tombstone(id: String, conv: ConvId, ts: i64, author: Author) -> Self {
        Self::new(id, conv, ts, author, MsgKind::Deleted, String::new())
    }

    /// The optimistic copy of a send in the outbox. A delete keeps it off the network.
    pub(crate) fn is_unsent(&self) -> bool {
        is_local_id(&self.id, &self.conv.account)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `messages.data` row as the store wrote it before polls (store version 8). Every
    /// field that comes after this shape needs `#[serde(default)]`. Without it, every old row
    /// fails to parse, and the store loses the new message that merges into it.
    const STORED_BEFORE_POLLS: &str = r#"{"id":"signal:+49:1","conv":{"account":"signal","remote":"+49"},"ts":10,"sender":"Alice","sender_id":"alice-uuid","from_me":false,"kind":"text","body":"hi","reply_to":null,"attachments":[{"id":"signal:+49:1:0","mime":"image/png","size":12,"filename":"a.png","width":null,"height":null,"duration_ms":null,"local_path":null,"thumbnail":null,"remote_ref":"r"}],"reactions":[{"emoji":"👍","sender":"Bob","sender_id":"bob-uuid","ts":11}],"edited_at":null,"delivery":"delivered"}"#;

    #[test]
    fn a_row_from_before_polls_still_parses() {
        let m: Message = serde_json::from_str(STORED_BEFORE_POLLS).expect("old row");
        assert_eq!(m.id, "signal:+49:1");
        assert_eq!(m.kind, MsgKind::Text);
        assert_eq!(m.attachments.len(), 1);
        assert_eq!(m.reactions[0].sender_id, "bob-uuid");
        assert!(m.poll.is_none());
        assert!(!m.attachments[0].animated && m.attachments[0].motion.is_none());
        let again: Message =
            serde_json::from_str(&serde_json::to_string(&m).unwrap()).expect("round trip");
        assert_eq!(again.body, "hi");
    }
}
