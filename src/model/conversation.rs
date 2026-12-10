//! A chat as the list shows it, and the draft that the composer left in it.

use std::{path::PathBuf, str::FromStr};

use serde::{Deserialize, Serialize};

use super::{ConvId, Network};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ConvKind {
    Dm,
    Group,
}

impl ConvKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Dm => "dm",
            Self::Group => "group",
        }
    }
}

impl FromStr for ConvKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "dm" => Ok(Self::Dm),
            "group" => Ok(Self::Group),
            other => Err(format!("unknown conversation kind {other:?}")),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags (mute, writable, pin, picture removed), not one state"
)]
pub(crate) struct Conversation {
    pub id: ConvId,
    pub network: Network,
    pub kind: ConvKind,
    pub title: String,
    pub participants: Vec<Member>,
    pub last_activity: i64,
    pub unread: u32,
    /// Notifications off, as the network has it. Networks without a mute leave it `false`.
    pub muted: bool,
    pub can_send: bool,
    /// The full member count of a group, ourselves included. `participants` leaves us out,
    /// and a Telegram channel lists nobody.
    pub participants_count: Option<u32>,
    /// The group or contact picture, which the adapter caches on disk.
    pub avatar: Option<PathBuf>,
    /// The chat stays at the top of the chat list. Only the user sets it, never an adapter.
    pub pinned: bool,
    /// What the user left in the composer here. Only the user sets it, like `pinned`.
    pub draft: Option<Draft>,
    /// The network no longer has this chat: two listings a day apart missed it, or the network
    /// removed it. It stays only because the user pinned or drafted it. A chat that only one
    /// listing missed does not carry it. Only the daemon sets it. A listing, a message or an
    /// announce clears it.
    pub unlisted: bool,
    /// The mute of the network, adapter to daemon only. `Some` replaces the stored `muted`.
    /// `None` (not known to this announce) keeps it. Clients see the result in `muted`.
    #[serde(skip)]
    pub network_muted: Option<bool>,
    /// The network says that the picture is gone, adapter to daemon only. The daemon then
    /// clears the stored `avatar`. Else a `None` avatar means "unknown" and keeps the stored one.
    #[serde(skip)]
    pub avatar_removed: bool,
}

impl Conversation {
    /// A conversation as an adapter first announces it. Writable, unread and activity come
    /// from the store, and it has no picture or member count yet.
    pub(crate) fn new(
        id: ConvId,
        network: Network,
        kind: ConvKind,
        title: impl Into<String>,
    ) -> Self {
        Self {
            id,
            network,
            kind,
            title: title.into(),
            participants: Vec::new(),
            last_activity: 0,
            unread: 0,
            muted: false,
            can_send: true,
            participants_count: None,
            avatar: None,
            pinned: false,
            draft: None,
            unlisted: false,
            network_muted: None,
            avatar_removed: false,
        }
    }
}

/// A member of a chat: the network id that a mention names, and the name that the TUI shows.
/// The id is empty where the adapter does not know it, and such a member cannot be mentioned.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Member {
    pub id: String,
    pub name: String,
}

impl Member {
    pub(crate) fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
        }
    }
}

/// One "@name" in the text of a send: the byte offset of its `@` and the member that it names.
/// The mention covers `@` and `member.name`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Mention {
    pub at: usize,
    pub member: Member,
}

/// The mentions of `body`: each `@` that starts the text or follows no letter or digit, followed
/// by the longest member name with an id, where no letter or digit follows the name. A name of
/// two ids names nobody, so no wrong person gets the ping. They come in the order of the text.
pub(crate) fn mentions_in(body: &str, members: &[Member]) -> Vec<Mention> {
    let mut longest_first: Vec<&Member> = members
        .iter()
        .filter(|m| !m.id.is_empty() && !m.name.is_empty())
        .collect();
    longest_first.sort_by_key(|m| std::cmp::Reverse(m.name.len()));
    body.match_indices('@')
        .filter(|(at, _)| {
            !body
                .get(..*at)
                .and_then(|before| before.chars().next_back())
                .is_some_and(char::is_alphanumeric)
        })
        .filter_map(|(at, _)| {
            let rest = body.get(at + 1..)?;
            let member = longest_first.iter().find(|m| {
                rest.strip_prefix(m.name.as_str())
                    .is_some_and(|after| !after.starts_with(char::is_alphanumeric))
            })?;
            if name_is_shared(members, &member.name) {
                return None;
            }
            Some(Mention {
                at,
                member: (*member).clone(),
            })
        })
        .collect()
}

/// Whether two members with different ids have `name`. A "@name" then names nobody, so neither
/// the daemon nor the mention list of the TUI takes it.
pub(crate) fn name_is_shared(members: &[Member], name: &str) -> bool {
    let mut ids = members
        .iter()
        .filter(|m| m.name == name && !m.id.is_empty())
        .map(|m| m.id.as_str());
    ids.next().is_some_and(|first| ids.any(|id| id != first))
}

/// The composer of plain writing as the user left it in a chat: its text and the message that
/// it replies to. The daemon keeps it, so it survives chat switches and restarts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Draft {
    pub body: String,
    pub reply_to: Option<String>,
}

#[cfg(test)]
impl Draft {
    /// A draft fixture.
    pub(crate) fn of(body: &str, reply_to: Option<&str>) -> Self {
        Self {
            body: body.into(),
            reply_to: reply_to.map(Into::into),
        }
    }
}

impl Draft {
    /// Nothing worth keeping: blank text and no reply target.
    pub(crate) fn is_empty(&self) -> bool {
        self.body.trim().is_empty() && self.reply_to.is_none()
    }
}
