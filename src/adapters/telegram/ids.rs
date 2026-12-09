//! Telegram peers <-> schnattr conversation remotes (Bot-API style dialog ids).

use anyhow::{Result, anyhow};
use grammers_client::{Client, peer::Peer};
use grammers_session::{
    Session as _,
    types::{PeerId, PeerRef},
};

use super::State;
use crate::{adapter::permanent, adapters::common, model::ConvId};

/// Conversation key: the Bot-API style dialog id (users positive, chats negative, channels -100…).
pub(super) fn remote_of(id: PeerId) -> String {
    id.bot_api_dialog_id()
        .map_or_else(|| "self".into(), |i| i.to_string())
}

pub(super) fn peer_of(remote: &str) -> Option<PeerId> {
    remote
        .parse::<i64>()
        .ok()
        .and_then(PeerId::from_bot_api_dialog_id)
}

/// Saved Messages, the chat with ourselves: out of scope on every network.
pub(super) fn is_saved_messages(p: &Peer) -> bool {
    matches!(p, Peer::User(u) if u.is_self())
}

impl State {
    pub(super) fn chat_of(&self, id: PeerId) -> i64 {
        id.bot_api_dialog_id().unwrap_or(self.me)
    }

    pub(super) fn conv_id(&self, chat: i64) -> ConvId {
        ConvId::new(self.ctx.account.clone(), chat.to_string())
    }

    pub(super) fn message_id(&self, chat: i64, id: i32) -> String {
        common::message_id(&self.ctx.account, &chat.to_string(), id)
    }

    pub(super) async fn peer_ref(&self, remote: &str) -> Result<PeerRef> {
        let id = peer_of(remote).ok_or_else(|| anyhow!("not a Telegram chat id: {remote}"))?;
        self.session
            .peer_ref(id)
            .await
            .map_err(|e| anyhow!("{e}"))?
            .ok_or_else(|| anyhow!("unknown Telegram chat {remote}"))
    }

    /// The user of a member id, only when the session holds its access hash. A mention asks
    /// Telegram nothing.
    pub(super) async fn known_user(&self, member: &str) -> Option<PeerRef> {
        let id = PeerId::user(member.parse().ok()?)?;
        self.session.peer_ref(id).await.ok().flatten()
    }

    /// The peer of `remote` for a request to Telegram. A chat that only a short update named
    /// (the first message of a stranger) has no access hash in the session yet. The newest
    /// dialogs carry it, and grammers caches every peer of the answer, so look once more.
    pub(super) async fn known_peer(&self, client: &Client, remote: &str) -> Result<PeerRef> {
        if peer_of(remote).is_none() {
            return Err(permanent(anyhow!("not a Telegram chat id: {remote}")));
        }
        if let Ok(peer) = self.peer_ref(remote).await {
            return Ok(peer);
        }
        let refreshed = self.refresh_peers(client).await;
        self.after_refresh(remote, refreshed).await
    }

    /// The dialogs cache each page that arrives before an error, so look in the session first.
    /// A failed look-up can succeed later, so its error stays transient. A chat that the newest
    /// dialogs do not bring is unknown, and a retry cannot help.
    pub(super) async fn after_refresh(
        &self,
        remote: &str,
        refreshed: Result<()>,
    ) -> Result<PeerRef> {
        let found = self.peer_ref(remote).await;
        if found.is_ok() {
            return found;
        }
        refreshed.map_err(|e| anyhow!("cannot look up Telegram chat {remote}: {e:#}"))?;
        found.map_err(permanent)
    }

    /// Load the newest dialogs, only for the peers that the answer brings into the session.
    async fn refresh_peers(&self, client: &Client) -> Result<()> {
        let mut dialogs = client.iter_dialogs().limit(PEER_REFRESH_DIALOGS);
        while dialogs.next().await?.is_some() {}
        Ok(())
    }
}

/// The newest dialogs that `known_peer` loads: a chat without an access hash is a new one, so
/// it is among the first ones.
const PEER_REFRESH_DIALOGS: usize = 50;
