//! Titles, display names, member counts and pictures of chats and users.

use std::path::PathBuf;

use grammers_client::{Client, peer::Peer, tl};
use grammers_session::types::PeerRef;

use super::State;
use crate::{
    adapters::common::{self, lock},
    model::{ConvKind, Conversation},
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
        // Communities (layer 230) are groups of chats; schnattr lists their chats, not them.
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
    n.max(0) as u32
}

/// Member count the peer object itself carries; megagroups and channels often omit it.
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
        // Users without a name in Telegram: try the macOS Contacts by phone number.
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

    /// The chat as the daemon stores it; `muted` is the dialog's notify setting, `None` where
    /// the caller has none at hand (a live update), so the stored mute stays.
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
        conv.participants_count = own_count(p).or_else(|| lock(&self.counts).get(&chat).copied());
        conv.avatar = self.avatar_path(p).filter(|p| p.exists());
        conv
    }

    /// Where the peer's current profile picture lives on disk (downloaded or not).
    pub(super) fn avatar_path(&self, p: &Peer) -> Option<PathBuf> {
        let photo_id = photo_id(p)?;
        let name = format!("{}-{photo_id}.jpg", self.chat_of(p.id()));
        Some(common::avatar_path(&self.ctx.media_dir, &name))
    }

    /// Download the profile picture once; returns the path when a picture exists.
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

    /// Member count of a channel or megagroup from `channels.getFullChannel`.
    pub(super) async fn fetch_count(
        &self,
        client: &Client,
        p: &Peer,
        peer_ref: &PeerRef,
    ) -> Option<u32> {
        if !is_channel_like(p) {
            return None;
        }
        let full = client
            .invoke(&tl::functions::channels::GetFullChannel {
                channel: tl::enums::InputChannel::from(peer_ref),
            })
            .await
            .ok()?;
        let count = full_count(full)?;
        lock(&self.counts).insert(self.chat_of(p.id()), count);
        Some(count)
    }
}

/// Member count from a full chat: channels carry it, small groups list their participants.
pub(super) fn full_count(full: tl::enums::messages::ChatFull) -> Option<u32> {
    let tl::enums::messages::ChatFull::Full(full) = full;
    let count = match full.full_chat {
        tl::enums::ChatFull::ChannelFull(f) => f.participants_count,
        tl::enums::ChatFull::Full(f) => match f.participants {
            tl::enums::ChatParticipants::Participants(p) => Some(p.participants.len() as i32),
            tl::enums::ChatParticipants::Forbidden(_) => None,
        },
        tl::enums::ChatFull::CommunityFull(_) => None,
    }?;
    Some(to_count(count))
}
