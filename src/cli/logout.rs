//! `schnattr logout <account>`: the counterpart of `login`. With a running daemon, the daemon
//! revokes the network side and holds the adapter stopped before its data goes. Without one,
//! the local parts go, and the user unlinks the device by hand. This command forgets the
//! Keychain items in both cases. The config section stays for the user to delete.

#![expect(clippy::print_stdout, reason = "command-line output")]

use anyhow::{Result, bail};

use super::daemon_request;
use crate::{config, daemon, ipc, model::Network, paths::Paths, prompt, secrets, store};

/// Remove `account` after a confirmation, unless `yes`.
pub(super) fn run(paths: &Paths, account: &str, yes: bool) -> Result<()> {
    let (cfg, created) = config::load(paths)?;
    if let Some(note) = super::first_run_note(paths, created) {
        println!("{note}");
    }
    let Some(acc) = cfg.accounts.get(account) else {
        bail!(
            "no account {account:?} in {}",
            paths.config_file().display()
        );
    };
    let network = acc.network();
    let rt = tokio::runtime::Runtime::new()?;
    let (conversations, messages) = rt.block_on(counts(paths, account))?;
    let question =
        format!("remove account {account} with {conversations} chats and {messages} messages?");
    if !yes && !prompt::confirm(&question)? {
        println!("kept {account}");
        return Ok(());
    }
    let (revoke, backups) = rt.block_on(remove(paths, account))?;
    // A refused Keychain item or an old store copy that stayed fails the command. The failure
    // comes after the lines of what did happen.
    let keychain = forget_secrets(account, network);
    println!("{}", network_line(&revoke, network));
    if network == Network::Imessage {
        println!("chat.db stays: it is Apple's, schnattr only read it");
    }
    if let Some(backups) = &backups {
        println!("{backups}");
    }
    println!("{}", done_line(paths, account));
    keychain?;
    match backups {
        Some(backups) if !backups.complete() => bail!(
            "older store copies in {} can still hold the history of {account}",
            store::backup_dir(&paths.store_db()).display()
        ),
        _ => Ok(()),
    }
}

/// Delete the Keychain items of `account` (none on most networks) and say which items went.
pub(super) fn forget_secrets(account: &str, network: Network) -> Result<()> {
    forget_secrets_with(account, network, secrets::delete)
}

/// [`forget_secrets`] through `delete`, so that a test can stand in for a locked Keychain.
fn forget_secrets_with(
    account: &str,
    network: Network,
    delete: impl Fn(&str) -> Result<bool>,
) -> Result<()> {
    let forgotten = secrets::forget_with(account, network, delete);
    for key in &forgotten.removed {
        println!("removed Keychain item schnattr/{key}");
    }
    let Some(line) = forgotten.stayed_line() else {
        return Ok(());
    };
    let them = if forgotten.stayed.len() == 1 {
        "it"
    } else {
        "them"
    };
    bail!("{line}, delete {them} in Keychain Access")
}

/// What the logout did on the network side.
#[derive(Debug, PartialEq, Eq)]
enum Revoke {
    /// The daemon asked the adapter: the line of the adapter, or why the revoke failed.
    Daemon(Result<String, String>),
    /// No daemon was running, so nobody can ask the network.
    NoDaemon,
}

/// The conversations and messages that `account` has: the count of the daemon, or the count of
/// the store without one.
async fn counts(paths: &Paths, account: &str) -> Result<(u64, u64)> {
    let req = ipc::Request::AccountCounts {
        account: account.to_owned(),
    };
    let counted = daemon_request(paths, req, |r| match r {
        ipc::Response::AccountCounts {
            conversations,
            messages,
        } => Ok((conversations, messages)),
        other => Err(Box::new(other)),
    })
    .await?;
    if let Some(counts) = counted {
        return Ok(counts);
    }
    let store = store::Store::open(&paths.store_db()).await?;
    let (conversations, messages) = store.account_counts(account).await?;
    store.close().await;
    Ok((
        u64::try_from(conversations).unwrap_or(0),
        u64::try_from(messages).unwrap_or(0),
    ))
}

/// Remove the account. While the daemon runs, the daemon does it with the network side. Else
/// this command removes the store rows, the directories and the old store copies. The daemon
/// replaces the copies in the background, so only this side knows what happened to them.
async fn remove(paths: &Paths, account: &str) -> Result<(Revoke, Option<store::Backups>)> {
    let req = ipc::Request::Logout {
        account: account.to_owned(),
    };
    let revoked = daemon_request(paths, req, |r| match r {
        ipc::Response::LoggedOut { network } => Ok(network),
        other => Err(Box::new(other)),
    })
    .await?;
    if let Some(network) = revoked {
        return Ok((Revoke::Daemon(network), None));
    }
    // A daemon that does not answer still owns the store and the files of the adapter. The lock
    // that it holds says so. While we hold the lock ourselves, no daemon can start.
    paths.ensure_dirs()?;
    let _lock = daemon::single_instance(paths).await.map_err(|e| {
        anyhow::anyhow!("{e}. Stop the daemon (`schnattr daemon stop`) or the login first.")
    })?;
    let store = store::Store::open(&paths.store_db()).await?;
    let deleted = store.delete_account(account).await;
    let backups = match deleted {
        Ok(()) => Some(daemon::replace_backups(&store, paths).await),
        Err(_) => None,
    };
    store.close().await;
    deleted?;
    daemon::remove_account_dirs(paths, account)?;
    Ok((Revoke::NoDaemon, backups))
}

/// The line about the network side. When nothing revoked the link, the line says where to
/// unlink by hand.
fn network_line(revoke: &Revoke, network: Network) -> String {
    let by_hand = |reason: &str| match network.unlink_hint() {
        Some(hint) => format!("network: not revoked ({reason}). Unlink by hand: {hint}."),
        None => "network: nothing to revoke".to_owned(),
    };
    match revoke {
        Revoke::Daemon(Ok(line)) => format!("network: {line}"),
        Revoke::Daemon(Err(e)) => by_hand(e),
        Revoke::NoDaemon => by_hand("no daemon running"),
    }
}

/// The last line. The config section stays, so the line says how to remove it or link again.
fn done_line(paths: &Paths, account: &str) -> String {
    format!(
        "removed account {account}. Delete [accounts.{account}] from {} or run `schnattr login \
         {account}` to link again.",
        paths.config_file().display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cli::tests::fake_daemon,
        model::{ConvId, fixtures},
    };

    /// One conversation with one message each for `signal` and `telegram`, plus the data and
    /// media directories of both.
    async fn seed(paths: &Paths) {
        paths.ensure_dirs().unwrap();
        let store = store::Store::open(&paths.store_db()).await.unwrap();
        for id in ["signal:+49", "telegram:42"] {
            store
                .upsert_conversation(&fixtures::conv(id))
                .await
                .unwrap();
            let m = fixtures::message(&format!("{id}:1"), id, 10, false, "hi");
            store.upsert_message(&m).await.unwrap();
        }
        store.close().await;
        for account in ["signal", "telegram"] {
            for dir in [paths.account_dir(account), paths.media_dir(account)] {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("file"), b"x").unwrap();
            }
        }
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(
            paths.config_file(),
            "[accounts.signal]\n[accounts.telegram]\n",
        )
        .unwrap();
    }

    #[test]
    fn without_a_daemon_the_local_parts_go_and_the_config_stays() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(seed(&paths));
        assert_eq!(rt.block_on(counts(&paths, "signal")).unwrap(), (1, 1));

        run(&paths, "signal", true).unwrap();

        assert_eq!(rt.block_on(counts(&paths, "signal")).unwrap(), (0, 0));
        assert_eq!(rt.block_on(counts(&paths, "telegram")).unwrap(), (1, 1));
        assert!(!paths.account_dir("signal").exists());
        assert!(!paths.media_dir("signal").exists());
        assert!(paths.account_dir("telegram").exists());
        let backups = std::fs::read_dir(store::backup_dir(&paths.store_db())).unwrap();
        assert_eq!(backups.count(), 1, "one fresh store copy");
        assert_eq!(
            std::fs::read_to_string(paths.config_file()).unwrap(),
            "[accounts.signal]\n[accounts.telegram]\n",
            "the config section is the user's"
        );
        // Gone already: nothing to count, nothing to remove, no error.
        run(&paths, "signal", true).unwrap();
        let err = run(&paths, "whatsapp", true).unwrap_err().to_string();
        assert!(err.starts_with("no account \"whatsapp\" in "), "{err}");
    }

    #[test]
    fn without_a_daemon_a_failed_store_copy_fails_the_command_after_the_removal() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(seed(&paths));
        let backups = store::backup_dir(&paths.store_db());
        std::fs::create_dir_all(&backups).unwrap();
        std::fs::write(backups.join("schnattr-2020-01-01.db"), b"old").unwrap();
        std::fs::set_permissions(&backups, std::fs::Permissions::from_mode(0o500)).unwrap();
        // Root writes anyway, so there is nothing to show.
        if std::fs::write(backups.join("probe"), b"").is_ok() {
            return;
        }

        let failed = run(&paths, "signal", true);
        std::fs::set_permissions(&backups, std::fs::Permissions::from_mode(0o700)).unwrap();
        let err = failed.unwrap_err().to_string();
        assert!(
            err.contains("can still hold the history of signal"),
            "{err}"
        );
        assert_eq!(rt.block_on(counts(&paths, "signal")).unwrap(), (0, 0));
        assert!(!paths.account_dir("signal").exists());
        assert!(backups.join("schnattr-2020-01-01.db").exists());
    }

    #[tokio::test]
    async fn replies_of_the_wrong_kind_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        fake_daemon(&paths, |_| ipc::Response::Hello {
            protocol: 0,
            version: String::new(),
            build: String::new(),
            pid: 1,
        });
        let err = counts(&paths, "signal").await.unwrap_err().to_string();
        assert!(err.starts_with("unexpected reply"), "{err}");
        let err = remove(&paths, "signal").await.unwrap_err().to_string();
        assert!(err.starts_with("unexpected reply"), "{err}");
    }

    #[test]
    fn an_imessage_logout_removes_its_data_and_keeps_the_config() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(paths.config_file(), "[accounts.imessage]\n").unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            paths.ensure_dirs().unwrap();
            let store = store::Store::open(&paths.store_db()).await.unwrap();
            let id = "imessage:chat1";
            store
                .upsert_conversation(&fixtures::conv(id))
                .await
                .unwrap();
            let m = fixtures::message(&format!("{id}:1"), id, 10, false, "hi");
            store.upsert_message(&m).await.unwrap();
            store.close().await;
        });
        std::fs::create_dir_all(paths.account_dir("imessage")).unwrap();
        std::fs::write(paths.account_dir("imessage").join("state"), b"x").unwrap();
        assert_eq!(rt.block_on(counts(&paths, "imessage")).unwrap(), (1, 1));

        run(&paths, "imessage", true).unwrap();

        assert!(!paths.account_dir("imessage").exists());
        assert_eq!(rt.block_on(counts(&paths, "imessage")).unwrap(), (0, 0));
        assert!(
            std::fs::read_to_string(paths.config_file())
                .unwrap()
                .contains("[accounts.imessage]")
        );
    }

    #[test]
    fn networks_without_keychain_items_never_reach_the_keychain() {
        for network in [Network::Signal, Network::Imessage, Network::Whatsapp] {
            assert!(
                config::secret_names(network).is_empty(),
                "{network:?} has Keychain items now: this test calls `security`"
            );
            forget_secrets("account", network).unwrap();
        }
    }

    #[test]
    fn a_locked_keychain_names_every_item_that_stays() {
        let asked = std::sync::Mutex::new(Vec::new());
        let locked = |key: &str| {
            asked.lock().unwrap().push(key.to_owned());
            anyhow::bail!("keychain delete failed (exit code 36): locked")
        };
        let err = forget_secrets_with("telegram", Network::Telegram, locked).unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "Keychain items schnattr/telegram.api_id, schnattr/telegram.api_hash stay (keychain \
             delete failed (exit code 36): locked), delete them in Keychain Access"
        );
        assert_eq!(
            *asked.lock().unwrap(),
            ["telegram.api_id", "telegram.api_hash"],
            "the first refusal does not stop the second item"
        );
        // One refused item of two: the other goes, and the message names the one that stays.
        let half = |key: &str| {
            anyhow::ensure!(!key.ends_with("api_id"), "locked");
            Ok(true)
        };
        let err = forget_secrets_with("telegram", Network::Telegram, half).unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "Keychain item schnattr/telegram.api_id stays (locked), delete it in Keychain Access"
        );
        // A missing item is no failure: the logout of a half-set-up account goes through.
        forget_secrets_with("slack.acme", Network::Slack, |_| Ok(false)).unwrap();
    }

    #[tokio::test]
    async fn a_daemon_that_holds_the_lock_but_does_not_answer_stops_the_removal() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        seed(&paths).await;
        let _held = daemon::single_instance(&paths).await.unwrap();
        let err = remove(&paths, "signal").await.unwrap_err().to_string();
        assert!(
            err.contains("a daemon or a `schnattr login` holds"),
            "{err}"
        );
        assert!(
            err.ends_with("Stop the daemon (`schnattr daemon stop`) or the login first."),
            "{err}"
        );
        assert_eq!(counts(&paths, "signal").await.unwrap(), (1, 1));
        assert!(paths.account_dir("signal").exists());
    }

    #[tokio::test]
    async fn with_a_daemon_the_daemon_counts_and_removes() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        seed(&paths).await;
        fake_daemon(&paths, |req| match req {
            ipc::Request::AccountCounts { account } if account == "signal" => {
                ipc::Response::AccountCounts {
                    conversations: 3,
                    messages: 70,
                }
            }
            ipc::Request::Logout { account } if account == "signal" => ipc::Response::LoggedOut {
                network: Ok("unlinked this device".into()),
            },
            ipc::Request::Logout { .. } => ipc::Response::Error("no account telegram".into()),
            _ => ipc::Response::Ok,
        });
        assert_eq!(counts(&paths, "signal").await.unwrap(), (3, 70));
        assert_eq!(
            remove(&paths, "signal").await.unwrap(),
            (Revoke::Daemon(Ok("unlinked this device".into())), None)
        );
        assert!(
            paths.account_dir("signal").exists(),
            "the daemon removes the directories, not the client"
        );
        let err = remove(&paths, "telegram").await.unwrap_err().to_string();
        assert_eq!(err, "daemon: no account telegram");
        let err = counts(&paths, "telegram").await.unwrap_err().to_string();
        assert!(err.starts_with("unexpected reply"), "{err}");
        let conv: ConvId = "signal:+49".parse().unwrap();
        let store = store::Store::open(&paths.store_db()).await.unwrap();
        assert!(store.conversation(&conv).await.unwrap().is_some());
    }

    #[test]
    fn the_network_line_says_where_to_unlink_by_hand() {
        let done = Revoke::Daemon(Ok("unlinked this device".into()));
        assert_eq!(
            network_line(&done, Network::Signal),
            "network: unlinked this device"
        );
        let refused = Revoke::Daemon(Err("unauthorized".into()));
        assert_eq!(
            network_line(&refused, Network::Signal),
            "network: not revoked (unauthorized). Unlink by hand: remove the device under Signal > \
             Settings > Linked devices."
        );
        assert_eq!(
            network_line(&Revoke::NoDaemon, Network::Slack),
            "network: not revoked (no daemon running). Unlink by hand: remove the schnattr app from the \
             workspace."
        );
        assert_eq!(
            network_line(&Revoke::NoDaemon, Network::Imessage),
            "network: nothing to revoke"
        );
        let paths = Paths::temp(std::path::Path::new("/tmp/x"));
        assert_eq!(
            done_line(&paths, "slack.acme"),
            format!(
                "removed account slack.acme. Delete [accounts.slack.acme] from {} or run \
                 `schnattr login slack.acme` to link again.",
                paths.config_file().display()
            )
        );
    }
}
