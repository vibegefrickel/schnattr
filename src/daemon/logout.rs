//! `Request::Logout`. The daemon revokes on the network through the adapter and holds the
//! adapter stopped. Then it deletes what the account left in the store, the data directory and
//! the media cache. The Keychain items and the config section stay with the CLI, which runs
//! where the user is.

use anyhow::{Context as _, Result, anyhow};

use super::{Daemon, prune::replace_backups};
use crate::{
    adapter::{Command, Control},
    ipc::{Push, Response},
    model::ConnState,
    paths::Paths,
};

impl Daemon {
    /// What `schnattr logout` removes. The daemon refuses unknown accounts, as it does
    /// everywhere else.
    pub(super) async fn account_counts(&self, account: &str) -> Result<Response> {
        self.known_account(account).await?;
        let (conversations, messages) = self.store.account_counts(account).await?;
        Ok(Response::AccountCounts {
            conversations: u64::try_from(conversations).unwrap_or(0),
            messages: u64::try_from(messages).unwrap_or(0),
        })
    }

    /// Revoke first (the adapter needs its session for that). Then hold the adapter stopped, so
    /// nothing reopens the files that this function deletes. The rows go last, and every client
    /// resyncs. A fresh store copy replaces the older copies in the background. A failed revoke
    /// does not stop the removal. The daemon then tells the user to unlink by hand.
    pub(super) async fn logout(&self, account: &str) -> Result<Response> {
        self.known_account(account).await?;
        let network = self.revoke(account).await;
        self.hold_stopped(account).await?;
        // Events the adapter queued before it stopped must not bring rows back.
        self.logged_out.write().await.insert(account.to_owned());
        self.store.delete_account(account).await?;
        self.forget_account(account).await;
        let (paths, owned) = (self.paths.clone(), account.to_owned());
        tokio::task::spawn_blocking(move || remove_account_dirs(&paths, &owned))
            .await
            .context("remove task")??;
        // The copy takes long on a large store, and the client waits for the answer. The older
        // copies hold the account's history and go only after the new one exists.
        let (store, paths) = (self.store.clone(), self.paths.clone());
        tokio::spawn(async move { replace_backups(&store, &paths).await });

        self.broadcast(account, Push::State(ConnState::LoggedOut));
        self.broadcast_resync();
        tracing::info!("[{account}] removed");
        Ok(Response::LoggedOut { network })
    }

    /// The adapter's word on the network side. This function logs it, and the error text
    /// travels to the CLI.
    async fn revoke(&self, account: &str) -> Result<String, String> {
        let network = self
            .adapter_action(account, |reply| Command::Logout { reply })
            .await
            .map_err(|e| format!("{e:#}"));
        match &network {
            Ok(line) => tracing::info!("[{account}] logout: {line}"),
            Err(e) => tracing::warn!("[{account}] logout: not revoked on the network: {e}"),
        }
        network
    }

    /// Hold the adapter stopped, so nothing reopens the files that the logout deletes. An
    /// adapter whose supervisor ended stopped for good already (`WhatsApp` does so after a
    /// logout). An account that never got an adapter has nothing to hold.
    async fn hold_stopped(&self, account: &str) -> Result<()> {
        match self.adapters.get(account) {
            Some(handle) if !handle.control.is_closed() => {
                self.control(account, Control::Pause).await
            }
            _ => {
                tracing::info!("[{account}] adapter stopped already");
                Ok(())
            }
        }
    }

    async fn known_account(&self, account: &str) -> Result<()> {
        if self.accounts.read().await.contains_key(account) {
            Ok(())
        } else {
            Err(anyhow!("no account {account}"))
        }
    }

    /// Drop what the daemon remembers of the account beside the store: pending pushes, blocked
    /// and deleted chats, own ids. The account stays in the list as logged out until the config
    /// changes.
    async fn forget_account(&self, account: &str) {
        self.touched
            .lock()
            .await
            .retain(|conv| conv.account != account);
        self.blocked
            .write()
            .await
            .retain(|conv| conv.account != account);
        self.deleted
            .write()
            .await
            .retain(|conv, _| conv.account != account);
        self.parked
            .lock()
            .await
            .retain(|conv, _| conv.account != account);
        self.own_ids.write().await.remove(account);
        if let Some(a) = self.accounts.write().await.get_mut(account) {
            a.state = ConnState::LoggedOut;
        }
    }
}

/// Delete the account's data directory (its link or session), its media cache and the loop
/// files of the timeline. A loop file names no account, so the whole loop folder goes, and the
/// TUI decodes the loops of the other accounts again. A missing directory is fine. The store
/// copies belong to `replace_backups`, which writes a new one first.
pub(crate) fn remove_account_dirs(paths: &Paths, account: &str) -> Result<()> {
    let dirs = [
        paths.account_dir(account),
        paths.media_dir(account),
        paths.loops_dir(),
    ];
    for dir in dirs {
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => tracing::info!("removed {}", dir.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(anyhow!("remove {}: {e}", dir.display())),
        }
    }
    Ok(())
}
