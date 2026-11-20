//! Telegram peers <-> schnattr conversation remotes (Bot-API style dialog ids).

use anyhow::{Result, anyhow};
use grammers_client::{Client, peer::Peer};
use grammers_session::{
    Session as _,
    types::{PeerId, PeerRef},
};

use super::State;
use crate::{adapters::common, model::ConvId};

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

    /// The peer of `remote` for a request to Telegram. A chat that only a short update named
    /// (the first message of a stranger) has no access hash in the session yet. The newest
    /// dialogs carry it, and grammers caches every peer of the answer, so look once more.
    pub(super) async fn known_peer(&self, client: &Client, remote: &str) -> Result<PeerRef> {
        if let Ok(peer) = self.peer_ref(remote).await {
            return Ok(peer);
        }
        if peer_of(remote).is_some() {
            self.refresh_peers(client).await;
        }
        self.peer_ref(remote).await
    }

    /// Load the newest dialogs, only for the peers that the answer brings into the session.
    async fn refresh_peers(&self, client: &Client) {
        let mut dialogs = client.iter_dialogs().limit(PEER_REFRESH_DIALOGS);
        loop {
            match dialogs.next().await {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(e) => {
                    tracing::debug!("{}: dialogs for a new peer: {e}", self.ctx.account);
                    break;
                }
            }
        }
    }
}

/// The newest dialogs that `known_peer` loads: a chat without an access hash is a new one, so
/// it is among the first ones.
const PEER_REFRESH_DIALOGS: usize = 50;
