//! IPC requests from the TUI and the CLI.

mod blocks;
mod conversations;
mod messages;
pub(super) mod pages;

use std::{pin::Pin, time::Duration};

use anyhow::{Result, anyhow};
use tokio::sync::broadcast;

use super::Daemon;
use crate::{
    adapter::{Command, Control},
    ipc::{self, Pushed, Request, Response, server::Handler},
    model::{ConvId, Message},
    store::Store,
};

/// How long a reaction, edit, delete or mute can take before the daemon tells the user to try
/// again. A block that takes longer finishes in the background.
pub(super) const ACTION_TIMEOUT: Duration = Duration::from_secs(30);

/// How many of a chat's newest messages a block or a delete reads: far more than the few that
/// it names to the network.
const RECENT_MESSAGES: usize = 50;

/// The newest messages of a chat, oldest first.
pub(super) async fn recent_history(store: &Store, conv: &ConvId) -> Result<Vec<Message>> {
    store.history(conv, None, RECENT_MESSAGES).await
}

/// The messages of `history` that the network knows, newest first: sends still in the outbox
/// have no network id.
pub(super) fn newest_on_network(
    history: Vec<Message>,
    account: &str,
) -> impl Iterator<Item = Message> + '_ {
    history
        .into_iter()
        .rev()
        .filter(|m| !is_local_id(&m.id, account))
}

/// Optimistic outbox copies are `<account>:local:<n>`. They have no id on the network yet.
pub(super) fn is_local_id(message_id: &str, account: &str) -> bool {
    message_id
        .strip_prefix(account)
        .and_then(|rest| rest.strip_prefix(":local:"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The reply to a request that has nothing to report, shaped for `Result::map`.
const fn ok((): ()) -> Response {
    Response::Ok
}

/// The daemon's answer to `Hello`: what a client compares before it trusts the daemon.
fn hello() -> Response {
    Response::Hello {
        protocol: ipc::PROTOCOL_VERSION,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        build: ipc::build_id(),
        pid: std::process::id(),
    }
}

impl Daemon {
    /// Each group of requests has its own function, so this match stays one arm per group.
    async fn handle_inner(&self, req: Request) -> Result<Response> {
        match req {
            Request::Hello
            | Request::Accounts
            | Request::Shutdown
            | Request::PauseAccount { .. }
            | Request::ResumeAccount { .. }
            | Request::Login { .. }
            | Request::AccountCounts { .. }
            | Request::Logout { .. }
            | Request::Subscribe => self.account_request(req).await,
            Request::Conversations
            | Request::MarkAllRead { .. }
            | Request::SetMuted { .. }
            | Request::SetPinned { .. }
            | Request::OpenChat { .. }
            | Request::SetDraft { .. }
            | Request::DeleteConversation { .. }
            | Request::MarkRead { .. } => self.conversation_request(req).await,
            Request::Block { .. } | Request::Unblock { .. } | Request::BlockedConversations => {
                self.block_request(req).await
            }
            Request::React { .. }
            | Request::Vote { .. }
            | Request::Edit { .. }
            | Request::Delete { .. }
            | Request::SendText { .. }
            | Request::SendFile { .. }
            | Request::Retry { .. }
            | Request::Download { .. } => self.message_request(req).await,
            Request::Search { .. } | Request::History { .. } | Request::ChatMedia { .. } => {
                self.page_request(req).await
            }
        }
    }

    /// Hello, accounts, the daemon and its adapters: start, pause, login and logout.
    async fn account_request(&self, req: Request) -> Result<Response> {
        match req {
            Request::Hello => Ok(hello()),
            Request::Accounts => Ok(Response::Accounts(
                self.accounts.read().await.values().cloned().collect(),
            )),
            Request::Shutdown => {
                self.shutdown.notify_one();
                Ok(Response::Ok)
            }
            Request::PauseAccount { account } => {
                self.control(&account, Control::Pause).await.map(ok)
            }
            Request::ResumeAccount { account } => {
                // A fresh start after a logout: its events count again.
                self.logged_out.write().await.remove(&account);
                self.control(&account, Control::Resume).await.map(ok)
            }
            Request::Login { account } => self.login(&account).await.map(ok),
            Request::AccountCounts { account } => self.account_counts(&account).await,
            Request::Logout { account } => self.logout(&account).await,
            // `ipc::server` handles this per connection. A request in this arm is a server bug.
            Request::Subscribe => Ok(Response::Error("subscribe is connection-level".into())),
            _ => Err(anyhow!("not an account request")),
        }
    }

    /// Pairing runs in the adapter: `WhatsApp` sends its history to the first connection only.
    async fn login(&self, account: &str) -> Result<()> {
        self.adapter_cmd(account, |reply| Command::Login { reply })
            .await
    }
}

impl Handler for Daemon {
    fn handle(&self, req: Request) -> Pin<Box<dyn Future<Output = Response> + Send + '_>> {
        Box::pin(async move {
            match self.handle_inner(req).await {
                Ok(r) => r,
                Err(e) => Response::Error(format!("{e:#}")),
            }
        })
    }

    fn subscribe(&self) -> broadcast::Receiver<Pushed> {
        self.bcast.subscribe()
    }
}
