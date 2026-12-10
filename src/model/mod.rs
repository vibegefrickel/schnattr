//! The network-agnostic domain model that the daemon, the store, IPC and the TUI share.
//! All timestamps are unix milliseconds.

mod conversation;
#[cfg(test)]
pub(crate) mod fixtures;
mod message;

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

pub(crate) use self::{
    conversation::{ConvKind, Conversation, Draft, Member, Mention, mentions_in, name_is_shared},
    message::{
        Attachment, Author, Delivery, ME, MediaItem, Message, MsgKind, Poll, PollVote, Reaction,
        Receipt, is_local_id, is_long_text_mime,
    },
};

pub(crate) type AccountId = String;

/// What a chat delete answers where the network cannot delete chats.
pub(crate) const CANNOT_DELETE_CHATS: &str = "this network cannot delete chats";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Network {
    Signal,
    Imessage,
    Whatsapp,
    Telegram,
    Slack,
}

impl Network {
    pub(crate) const ALL: [Self; 5] = [
        Self::Signal,
        Self::Imessage,
        Self::Whatsapp,
        Self::Telegram,
        Self::Slack,
    ];

    /// The network as its makers write it.
    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::Signal => "Signal",
            Self::Imessage => "iMessage",
            Self::Whatsapp => "WhatsApp",
            Self::Telegram => "Telegram",
            Self::Slack => "Slack",
        }
    }

    /// The lowercase name. It is also the account id and the `[accounts.<name>]` section in the
    /// config.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Signal => "signal",
            Self::Imessage => "imessage",
            Self::Whatsapp => "whatsapp",
            Self::Telegram => "telegram",
            Self::Slack => "slack",
        }
    }

    /// The Nerd Fonts glyph (Ghostty ships the symbol set as a built-in fallback).
    /// Signal and iMessage have no brand glyph: a chat bubble and the Apple logo stand in.
    pub(crate) const fn icon(self) -> &'static str {
        match self {
            Self::Signal => "\u{F0B79}",  // md-chat
            Self::Imessage => "\u{F179}", // fa-apple
            Self::Whatsapp => "\u{F232}", // fa-whatsapp
            Self::Telegram => "\u{F2C6}", // fa-telegram
            Self::Slack => "\u{F198}",    // fa-slack
        }
    }

    /// Whether the reaction of a sender replaces their earlier one on a message. Slack keeps
    /// several per sender, so the key of its reactions is the sender and the emoji. Telegram
    /// premium allows several too, but its adapter sets ours as the only one. The others arrive
    /// as the complete list of a message (`Event::Reactions`), which replaces the stored one.
    pub(crate) const fn one_reaction_per_sender(self) -> bool {
        !matches!(self, Self::Slack)
    }

    /// Whether the network can delete a chat for us. `iMessage` (a read-only `chat.db`, no delete
    /// in `AppleScript`) and Slack (no delete of a channel or a DM for one user) cannot. A
    /// delete in schnattr alone differs from the network.
    pub(crate) const fn can_delete_chats(self) -> bool {
        !matches!(self, Self::Imessage | Self::Slack)
    }

    /// Whether the network can edit our own messages. Only iMessage has no edit command.
    pub(crate) const fn can_edit(self) -> bool {
        !matches!(self, Self::Imessage)
    }

    /// Whether the network can block a contact for us. `iMessage` and Slack cannot, so a block
    /// there is only the stored one, and its lift needs no adapter.
    pub(crate) const fn can_block(self) -> bool {
        !matches!(self, Self::Imessage | Self::Slack)
    }

    /// Where the user removes this device or app by hand, for a network where `schnattr logout`
    /// cannot revoke it. `None` where there is nothing to remove.
    pub(crate) const fn unlink_hint(self) -> Option<&'static str> {
        match self {
            Self::Signal => Some("remove the device under Signal > Settings > Linked devices"),
            Self::Whatsapp => Some("remove the device under WhatsApp > Linked devices"),
            Self::Telegram => Some("end the session under Telegram > Settings > Devices"),
            Self::Slack => Some("remove the schnattr app from the workspace"),
            Self::Imessage => None,
        }
    }
}

/// `account:remote`, where `remote` is the own conversation key of the network.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct ConvId {
    pub account: AccountId,
    pub remote: String,
}

impl ConvId {
    pub(crate) fn new(account: impl Into<String>, remote: impl Into<String>) -> Self {
        Self {
            account: account.into(),
            remote: remote.into(),
        }
    }

    /// The id for log lines. Remotes are phone numbers or e-mail addresses on some networks,
    /// so the id keeps only the first characters, enough to tell chats apart.
    pub(crate) fn redacted(&self) -> String {
        format!("{}:{}", self.account, redact(&self.remote))
    }
}

/// A network id for log lines: the first four characters, enough to tell two apart.
pub(crate) fn redact(id: &str) -> String {
    format!("{}…", id.chars().take(4).collect::<String>())
}

impl fmt::Display for ConvId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.account, self.remote)
    }
}

impl FromStr for ConvId {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once(':') {
            Some((a, r)) if !a.is_empty() && !r.is_empty() => Ok(Self::new(a, r)),
            _ => Err(format!("chat id must look like account:remote, got {s:?}")),
        }
    }
}

/// What a message search covers: where the user was at the start of the search.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) enum SearchScope {
    All,
    Network(Network),
    Conversation(ConvId),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) enum ConnState {
    Disconnected,
    Connecting,
    Connected,
    LoggedOut,
    Error(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Account {
    pub id: AccountId,
    pub network: Network,
    pub label: String,
    pub state: ConnState,
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests;
