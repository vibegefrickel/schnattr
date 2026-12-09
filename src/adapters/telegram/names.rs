//! Titles, display names, member counts and pictures of chats and users.

use std::{path::PathBuf, time::Duration};

use grammers_client::{
    Client, InvocationError,
    peer::{Peer, User},
    tl,
};
use grammers_session::types::PeerRef;

use super::{State, import::flood_wait};
use crate::{
    adapter::Event,
    adapters::common::{self, Members, lock},
    model::{ConvKind, Conversation, Member},
};

pub(super) fn peer_title(p: &Peer) -> String {
    match p {
        Peer::User(u) => {
            let n = u.full_name();
            if !n.trim().is_empty() {
                n
            } else if let Some(un) = u.username() {
                format!("@{un}")
            } else {
                u.phone()
                    .map_or_else(|| "Telegram user".into(), |p| format!("+{p}"))
            }
        }
        Peer::Group(g) => g
            .title()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or("(group)")
            .to_owned(),
        Peer::Channel(c) => c.title().to_owned(),
        // Communities (layer 230) are groups of chats. schnattr lists their chats, not them.
        Peer::Community(c) => c.raw.title.clone(),
    }
}

/// Id of the peer's current profile picture, which changes whenever the picture does.
fn photo_id(p: &Peer) -> Option<i64> {
    match p {
        Peer::User(u) => u.photo().map(|ph| ph.photo_id),
        Peer::Group(g) => g.photo().map(|ph| ph.photo_id),
        Peer::Channel(c) => c.photo().map(|ph| ph.photo_id),
        Peer::Community(_) => None,
    }
}

fn to_count(n: i32) -> u32 {
    u32::try_from(n).unwrap_or(0)
}

/// The member count that the peer object itself carries. Megagroups and channels often omit it.
fn own_count(p: &Peer) -> Option<u32> {
    match p {
        Peer::Group(g) => match &g.raw {
            tl::enums::Chat::Chat(c) => Some(to_count(c.participants_count)),
            tl::enums::Chat::Channel(c) => c.participants_count.map(to_count),
            _ => None,
        },
        Peer::Channel(c) => c.raw.participants_count.map(to_count),
        Peer::User(_) | Peer::Community(_) => None,
    }
}

/// The id of a small group, which answers `messages.getFullChat` with its member list.
const fn small_group_id(p: &Peer) -> Option<i64> {
    match p {
        Peer::Group(g) => match &g.raw {
            tl::enums::Chat::Chat(c) => Some(c.id),
            _ => None,
        },
        _ => None,
    }
}

/// Channels and megagroups: both are `channel` on the wire and answer `channels.getFullChannel`.
fn is_channel_like(p: &Peer) -> bool {
    match p {
        Peer::Channel(_) => true,
        Peer::Group(g) => g.is_megagroup(),
        Peer::User(_) | Peer::Community(_) => false,
    }
}

impl State {
    pub(super) fn user_name(&self, p: &Peer) -> String {
        let title = peer_title(p);
        // For a user without a name in Telegram, the macOS Contacts by phone number come next.
        if let Peer::User(u) = p
            && u.full_name().trim().is_empty()
            && let Some(n) = u
                .phone()
                .and_then(|ph| self.ctx.contacts.name_for(&format!("+{ph}")))
        {
            return n;
        }
        title
    }

    /// The chat as the daemon stores it. `muted` is the notify setting of the dialog. A caller
    /// without one at hand (a live update) passes `None`, so the stored mute stays.
    pub(super) fn conversation(&self, p: &Peer, muted: Option<bool>) -> Conversation {
        let chat = self.chat_of(p.id());
        let title = self.user_name(p);
        lock(&self.titles).insert(chat, title.clone());
        let kind = if matches!(p, Peer::User(_)) {
            ConvKind::Dm
        } else {
            ConvKind::Group
        };
        let mut conv = Conversation::new(self.conv_id(chat), self.ctx.network, kind, title);
        conv.network_muted = muted;
        // Broadcast channels only take posts from their admins.
        conv.can_send = match p {
            Peer::Channel(c) => c.raw.creator || c.admin_rights().is_some(),
            _ => true,
        };
        let members = lock(&self.members).get(&chat).cloned().unwrap_or_default();
        conv.participants_count = own_count(p).or(members.count);
        conv.participants = members
            .names
            .into_iter()
            .map(|name| Member::new("", name))
            .collect();
        conv.avatar = self.avatar_path(p).filter(|p| p.exists());
        conv
    }

    /// Where the peer's current profile picture lives on disk (downloaded or not).
    pub(super) fn avatar_path(&self, p: &Peer) -> Option<PathBuf> {
        let photo_id = photo_id(p)?;
        let name = format!("{}-{photo_id}.jpg", self.chat_of(p.id()));
        Some(common::avatar_path(&self.ctx.media_dir, &name))
    }

    /// Download the profile picture once. If a picture exists, the result is its path.
    pub(super) async fn fetch_avatar(
        &self,
        client: &Client,
        p: &Peer,
        peer_ref: &PeerRef,
    ) -> Option<PathBuf> {
        let path = self.avatar_path(p)?;
        if path.exists() {
            return Some(path);
        }
        let location = grammers_client::media::ChatPhoto {
            raw: tl::enums::InputFileLocation::InputPeerPhotoFileLocation(
                tl::types::InputPeerPhotoFileLocation {
                    big: false,
                    peer: tl::enums::InputPeer::from(peer_ref),
                    photo_id: photo_id(p)?,
                },
            ),
        };
        let part = common::PartFile::beside(&path).await.ok()?;
        let temporary = part.temporary().to_owned();
        match client.download_media(&location, &temporary).await {
            Ok(()) => part.finish().await.ok().map(|()| path),
            Err(e) => {
                tracing::debug!("telegram: avatar {}: {e}", path.display());
                None
            }
        }
    }

    /// Whether the import asks the network for the members: once per run for a small group,
    /// and for a channel or megagroup whose dialog has no count.
    pub(super) fn members_due(&self, p: &Peer, conv: &Conversation) -> bool {
        conv.kind == ConvKind::Group
            && !lock(&self.members).contains_key(&self.chat_of(p.id()))
            && (conv.participants_count.is_none() || small_group_id(p).is_some())
    }

    /// Queues a group whose members are due for the paced pass after the import: a small group
    /// for its names, a channel or megagroup without a count for its count. So a start with
    /// many groups costs no burst of requests.
    pub(super) fn members_for(&self, p: &Peer, peer_ref: &PeerRef, conv: &Conversation) {
        if self.members_due(p, conv) {
            lock(&self.members_queue).push(Due {
                peer: p.clone(),
                peer_ref: *peer_ref,
            });
        }
    }

    /// Fetch the members of each queued group, one group at a time with `MEMBERS_PACE` before
    /// each request, and announce the group with them. A failed fetch announces nothing, so the
    /// store keeps the names of an earlier run.
    pub(super) async fn fetch_queued_members(&self, client: &Client) {
        let queued = std::mem::take(&mut *lock(&self.members_queue));
        for due in queued {
            tokio::time::sleep(MEMBERS_PACE).await;
            let chat = self.chat_of(due.peer.id());
            if self
                .fetch_members(client, &due.peer, &due.peer_ref)
                .await
                .is_none()
            {
                tracing::debug!("telegram: no member list for {chat}");
                continue;
            }
            // A live update can rename the group during the pass, and `titles` holds its newest
            // title. The queued peer still has the title of the import.
            let title = lock(&self.titles).get(&chat).cloned();
            let mut conv = self.conversation(&due.peer, None);
            if let Some(title) = title {
                lock(&self.titles).insert(chat, title.clone());
                conv.title = title;
            }
            self.ctx.emit(Event::Conversation(conv)).await;
        }
    }

    /// The members of a group from its full chat: names and count of a small group
    /// (`messages.getFullChat`), the count only of a channel or megagroup
    /// (`channels.getFullChannel`), so that a large group costs no member listing.
    /// `through_floods` waits out a `FLOOD_WAIT` over the limit of grammers, so one wait does
    /// not fail the rest of the pass.
    pub(super) async fn fetch_members(
        &self,
        client: &Client,
        p: &Peer,
        peer_ref: &PeerRef,
    ) -> Option<Members> {
        let chat = self.chat_of(p.id());
        let full = through_floods(chat, || full_chat(client, p, peer_ref)).await?;
        self.keep_members(client, p, full)
    }

    /// The members of a full chat, remembered for the run.
    fn keep_members(
        &self,
        client: &Client,
        p: &Peer,
        full: tl::enums::messages::ChatFull,
    ) -> Option<Members> {
        let members = self.full_members(client, full)?;
        lock(&self.members).insert(self.chat_of(p.id()), members.clone());
        Some(members)
    }

    /// Members from a full chat: channels carry the count, small groups list their members.
    pub(super) fn full_members(
        &self,
        client: &Client,
        full: tl::enums::messages::ChatFull,
    ) -> Option<Members> {
        let tl::enums::messages::ChatFull::Full(full) = full;
        match full.full_chat {
            tl::enums::ChatFull::ChannelFull(f) => Some(Members {
                names: Vec::new(),
                count: Some(to_count(f.participants_count?)),
            }),
            tl::enums::ChatFull::Full(f) => {
                self.small_group_members(client, &f.participants, &full.users)
            }
            tl::enums::ChatFull::CommunityFull(_) => None,
        }
    }

    /// The names of the members of a small group without ourselves, and the count with us.
    /// A member without a user object in the answer is counted and not named.
    fn small_group_members(
        &self,
        client: &Client,
        participants: &tl::enums::ChatParticipants,
        users: &[tl::enums::User],
    ) -> Option<Members> {
        let tl::enums::ChatParticipants::Participants(list) = participants else {
            return None;
        };
        let names = list
            .participants
            .iter()
            .map(tl::enums::ChatParticipant::user_id)
            .filter(|&id| id != self.me)
            .filter_map(|id| users.iter().find(|u| u.id() == id))
            .map(|u| self.user_name(&Peer::User(User::from_raw(client, u.clone()))))
            .collect();
        let count = u32::try_from(list.participants.len()).ok();
        Some(Members { names, count })
    }
}

/// The full chat of a group: `channels.getFullChannel` for a channel or megagroup,
/// `messages.getFullChat` for a small group. `None` for a peer that is neither.
async fn full_chat(
    client: &Client,
    p: &Peer,
    peer_ref: &PeerRef,
) -> Option<Result<tl::enums::messages::ChatFull, InvocationError>> {
    Some(if is_channel_like(p) {
        client
            .invoke(&tl::functions::channels::GetFullChannel {
                channel: tl::enums::InputChannel::from(peer_ref),
            })
            .await
    } else {
        client
            .invoke(&tl::functions::messages::GetFullChat {
                chat_id: small_group_id(p)?,
            })
            .await
    })
}

/// Asks with `ask` again after each `FLOOD_WAIT` of `chat`, once the wait is over, at most
/// `MAX_FLOOD_WAITS` times. `None` for a peer without a full chat, for every other error and
/// after the last wait, which skips the group.
pub(super) async fn through_floods<T, F, Fut>(chat: i64, mut ask: F) -> Option<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<Result<T, InvocationError>>>,
{
    for waits in 0.. {
        match ask().await? {
            Ok(answer) => return Some(answer),
            Err(e) => {
                let wait = members_wait(&e)?;
                if waits == MAX_FLOOD_WAITS {
                    tracing::info!("telegram: member list of {chat}: {e}; skipped");
                    return None;
                }
                tracing::info!(
                    "telegram: member list of {chat}: {e}; waiting {}s",
                    wait.as_secs()
                );
                tokio::time::sleep(wait).await;
            }
        }
    }
    None
}

/// The `FLOOD_WAIT`s that the member pass waits out for one group. A group that hits more of
/// them keeps the names of an earlier run, and the pass goes on.
pub(super) const MAX_FLOOD_WAITS: u32 = 3;

/// How long the paced pass waits after a failed member request before it asks again: the
/// `FLOOD_WAIT` of Telegram. `None` for every other error, which skips the group.
pub(super) fn members_wait(e: &InvocationError) -> Option<Duration> {
    match e {
        InvocationError::Rpc(r) if r.code == 420 => Some(flood_wait(r.value)),
        _ => None,
    }
}

/// Pause before each member request of the paced pass: a start with many small groups must not
/// run into `FLOOD_WAIT`.
pub(super) const MEMBERS_PACE: Duration = Duration::from_secs(2);

/// A small group that waits for the paced member pass.
pub(super) struct Due {
    pub(super) peer: Peer,
    pub(super) peer_ref: PeerRef,
}
