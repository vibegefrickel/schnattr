//! `schnattr login <account>`: link or sign in one account. A running daemon pauses that
//! account for the length of the login and starts it again afterwards. Without a daemon, the
//! login holds the daemon lock, so that no daemon starts during it.

#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "command-line output"
)]

use anyhow::{Context as _, Result, bail};

use crate::{
    adapters, config, daemon,
    ipc::{self, Push},
    paths::Paths,
    prompt::{prompt, prompt_hidden},
    secrets,
};

/// Link or sign in `account` in the way of its network. `reset` forgets the old credentials
/// first.
pub(super) fn run(paths: &Paths, account: &str, reset: bool) -> Result<()> {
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
    if reset {
        super::logout::forget_secrets(account, acc.network())?;
    }
    match acc {
        config::AccountConfig::Signal { .. } => {
            let store_path = adapters::signal_store(paths, account);
            with_account_paused(paths, account, || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?;
                let local = tokio::task::LocalSet::new();
                local.block_on(
                    &rt,
                    adapters::signal::link(store_path, format!("schnattr ({})", hostname()), reset),
                )
            })
        }
        config::AccountConfig::Imessage { .. } => {
            println!("{}", adapters::imessage::requirements());
            Ok(())
        }
        config::AccountConfig::Telegram { .. } => {
            let (api_id, api_hash) = match config::telegram_credentials(account, secrets::get)? {
                Some(c) => c,
                None => telegram_credentials_prompt(account)?,
            };
            with_account_paused(paths, account, || {
                let rt = tokio::runtime::Runtime::new()?;
                rt.block_on(adapters::telegram::login(
                    adapters::telegram_session(paths, account),
                    api_id,
                    api_hash,
                ))
            })
        }
        config::AccountConfig::Whatsapp {
            acknowledge_unofficial,
            ..
        } => {
            if !acknowledge_unofficial {
                bail!("{}", adapters::whatsapp::TOS_NOTICE);
            }
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(link_through_daemon(paths, account, reset))
        }
        config::AccountConfig::Slack { .. } => with_account_paused(paths, account, || {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(adapters::slack::login(
                &adapters::slack_account_file(paths, account),
                account,
                &format!("schnattr ({})", hostname()),
            ))
        }),
    }
}

/// Run `login` with `account` paused in a running daemon. Then nothing opens its store or
/// session twice. The daemon reads the new link as soon as the login ends, failed or not.
fn with_account_paused(
    paths: &Paths,
    account: &str,
    login: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let pause = ipc::Request::PauseAccount {
        account: account.to_owned(),
    };
    let (paused, _lock) = match rt.block_on(daemon_accepts(paths, pause)) {
        Ok(true) => (true, None),
        // No daemon: hold its lock, so that a TUI cannot start one that opens the account
        // without the new session and never opens it again. A lock that another process holds
        // stops the login.
        Ok(false) => {
            paths.ensure_dirs()?;
            (false, Some(rt.block_on(daemon::single_instance(paths))?))
        }
        Err(e) if e.is::<ipc::client::Refused>() => {
            eprintln!(
                "note: the daemon did not pause {account} ({e:#}). Restart it after the login \
                 (`schnattr daemon restart`)"
            );
            (false, None)
        }
        // A daemon of another build can read the pause as another request. A daemon that did
        // not answer can still have the account open: an adapter in its import stops after it.
        Err(e) if e.is::<super::OtherBuild>() => return Err(e),
        Err(e) => {
            return Err(e.context(format!(
                "the daemon did not pause {account} in time. The daemon can keep {account} paused \
                 until the next login or until `schnattr daemon restart`. Run the login again \
                 later"
            )));
        }
    };
    let res = login();
    if paused {
        let resume = ipc::Request::ResumeAccount {
            account: account.to_owned(),
        };
        match rt.block_on(daemon_accepts(paths, resume)) {
            Ok(_) => println!("daemon: {account} started again"),
            Err(e) => eprintln!("note: the daemon did not restart {account}: {e:#}"),
        }
    }
    res
}

/// Send `req` to a running daemon. Without a running daemon, `Ok(false)`. If the daemon
/// refuses, an error.
async fn daemon_accepts(paths: &Paths, req: ipc::Request) -> Result<bool> {
    let accepted = super::daemon_request(paths, req, |r| match r {
        ipc::Response::Ok => Ok(()),
        other => Err(Box::new(other)),
    })
    .await?;
    Ok(accepted.is_some())
}

/// How long a pairing can go without a new code or an outcome.
const PAIRING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Pair an account inside the running daemon and show the codes that it sends. The connection
/// of the daemon then receives what the network sends once after pairing (the history of
/// `WhatsApp`). `reset` drops the current link first.
async fn link_through_daemon(paths: &Paths, account: &str, reset: bool) -> Result<()> {
    let mut client = ipc::client::Client::connect(&paths.socket())
        .await
        .with_context(|| {
            format!(
                "the daemon is not running: start `schnattr` (press q, the daemon keeps \
                 running), then run `schnattr login {account}` again"
            )
        })?;
    super::same_build(&client).await?;
    if reset {
        let store = adapters::whatsapp_store(paths, account);
        let pause = ipc::Request::PauseAccount {
            account: account.to_owned(),
        };
        client.request(pause).await?;
        let removed = adapters::whatsapp::remove_store(&store);
        let resume = ipc::Request::ResumeAccount {
            account: account.to_owned(),
        };
        client.request(resume).await?;
        removed?;
        println!("removed the local link. Remove the old entry under Linked devices on the phone.");
    }
    let mut pushes = client.take_pushes().context("push channel")?;
    client.request(ipc::Request::Subscribe).await?;
    let login = ipc::Request::Login {
        account: account.to_owned(),
    };
    client.request(login).await?;
    loop {
        let pushed = tokio::time::timeout(PAIRING_TIMEOUT, pushes.recv())
            .await
            .context("no pairing progress for two minutes")?
            .context("the daemon closed the connection")?;
        let ipc::Pushed::Account(pushed) = pushed else {
            continue;
        };
        if pushed.account != account {
            continue;
        }
        match pushed.push {
            Push::LoginCode { code, valid_secs } => {
                adapters::whatsapp::show_code(&code, valid_secs);
            }
            Push::Linked => {
                println!("linked. The daemon imports the history now.");
                return Ok(());
            }
            Push::LoginFailed(reason) => bail!("pairing failed: {reason}"),
            _ => {}
        }
    }
}

/// Ask for the Telegram app credentials once and store them in the macOS Keychain.
fn telegram_credentials_prompt(account: &str) -> Result<(i32, String)> {
    println!(
        "Telegram app credentials (register at https://my.telegram.org, API development tools)."
    );
    println!(
        "They are stored in the macOS Keychain (service \"schnattr\"), never in the config file."
    );
    let api_id = loop {
        match parse_api_id(&prompt("api_id: ")?) {
            Some(id) => break id,
            None => println!("api_id is a positive number"),
        }
    };
    let api_hash = loop {
        match parse_api_hash(&prompt_hidden("api_hash (hidden): ")?) {
            Some(hash) => break hash,
            None => println!("api_hash is 32 hex characters"),
        }
    };
    secrets::set(&secrets::key(account, "api_id"), &api_id.to_string())?;
    secrets::set(&secrets::key(account, "api_hash"), &api_hash)?;
    println!(
        "stored in the Keychain as schnattr/{}",
        secrets::key(account, "api_id")
    );
    Ok((api_id, api_hash))
}

/// A Telegram `api_id` is a positive number.
fn parse_api_id(input: &str) -> Option<i32> {
    input.parse::<i32>().ok().filter(|id| *id > 0)
}

/// A Telegram `api_hash` is 32 hex characters. The Keychain holds it in lower case.
fn parse_api_hash(input: &str) -> Option<String> {
    let hash = input.to_lowercase();
    (hash.len() == 32 && hash.chars().all(|c| c.is_ascii_hexdigit())).then_some(hash)
}

/// The name of the Mac, for the name `schnattr (<name>)` that the network shows for this link.
fn hostname() -> String {
    std::process::Command::new("scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "mac".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{
        OtherBuild,
        tests::{fake_daemon, fake_daemon_of_any_build, fake_daemon_with_pushes},
    };

    /// Run the daemon-side login against a fake daemon that keeps sending `pushes`. A broadcast
    /// only reaches subscribers, so the pushes repeat until the login ends.
    async fn link_with(paths: &Paths, reset: bool, pushes: Vec<Push>) -> Result<()> {
        paths.ensure_dirs().unwrap();
        let bcast = fake_daemon_with_pushes(paths, |req| match req {
            ipc::Request::Login { account } if account == "whatsapp" => ipc::Response::Ok,
            ipc::Request::Login { .. } => ipc::Response::Error("no adapter".into()),
            _ => ipc::Response::Ok,
        });
        let login = link_through_daemon(paths, "whatsapp", reset);
        let pushing = async {
            loop {
                // A resync is for the TUI and must not end or confuse the pairing.
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the pushes only stress the pairing, and a push without a listener is fine"
                )]
                let _ = bcast.send(ipc::Pushed::Resync);
                for push in &pushes {
                    for account in ["telegram", "whatsapp"] {
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "the pushes only stress the pairing, and a push without a listener is fine"
                        )]
                        let _ = bcast.send(ipc::Pushed::Account(ipc::AccountPush {
                            account: account.into(),
                            push: push.clone(),
                        }));
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            res = login => res,
            () = pushing => unreachable!(),
        }
    }

    #[tokio::test]
    async fn linking_through_the_daemon_shows_codes_until_linked_or_failed() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        let err = link_through_daemon(&paths, "whatsapp", false)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("daemon is not running"), "{err:#}");

        let code = Push::LoginCode {
            code: "2@abc".into(),
            valid_secs: 20,
        };
        let unrelated = Push::Log("history sync".into());
        link_with(&paths, false, vec![code.clone(), unrelated, Push::Linked])
            .await
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        let failed = Push::LoginFailed("no code was scanned in time".into());
        let err = link_with(&paths, false, vec![code, failed])
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "pairing failed: no code was scanned in time"
        );
    }

    #[tokio::test]
    async fn a_daemon_that_refuses_the_login_ends_the_pairing() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let _bcast = fake_daemon_with_pushes(&paths, |req| match req {
            ipc::Request::Login { .. } => ipc::Response::Error("no adapter".into()),
            _ => ipc::Response::Ok,
        });
        let err = link_through_daemon(&paths, "telegram", false)
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "daemon: no adapter");
    }

    #[test]
    fn whatsapp_needs_the_acknowledgement_before_it_links() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(paths.config_file(), "[accounts.whatsapp]\n").unwrap();
        let err = run(&paths, "whatsapp", false).unwrap_err();
        assert_eq!(err.to_string(), adapters::whatsapp::TOS_NOTICE);
    }

    #[test]
    fn a_reset_of_an_account_without_keychain_items_still_logs_in() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(paths.config_file(), "[accounts.imessage]\n").unwrap();
        assert!(
            config::secret_names(crate::model::Network::Imessage).is_empty(),
            "iMessage has Keychain items now: this test calls `security`"
        );
        run(&paths, "imessage", true).unwrap();
    }

    #[test]
    fn an_unknown_account_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(paths.config_file(), "[accounts.imessage]\n").unwrap();
        let err = run(&paths, "signal", false).unwrap_err();
        assert!(
            err.to_string().starts_with("no account \"signal\" in "),
            "{err}"
        );
    }

    #[tokio::test]
    async fn a_reset_removes_the_local_store_before_pairing() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        let store = adapters::whatsapp_store(&paths, "whatsapp");
        std::fs::create_dir_all(store.parent().unwrap()).unwrap();
        std::fs::write(&store, b"old link").unwrap();
        link_with(&paths, true, vec![Push::Linked]).await.unwrap();
        assert!(!store.exists());
    }

    #[tokio::test]
    async fn daemon_requests_tell_no_daemon_from_a_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        let pause = || ipc::Request::PauseAccount {
            account: "whatsapp".into(),
        };
        assert!(
            !daemon_accepts(&paths, pause()).await.unwrap(),
            "none running"
        );
        paths.ensure_dirs().unwrap();
        fake_daemon(&paths, |req| match req {
            ipc::Request::PauseAccount { account } if account == "whatsapp" => ipc::Response::Ok,
            ipc::Request::PauseAccount { .. } => ipc::Response::Error("no adapter".into()),
            _ => ipc::Response::Count(1),
        });
        assert!(daemon_accepts(&paths, pause()).await.unwrap(), "paused");
        let other = ipc::Request::PauseAccount {
            account: "telegram".into(),
        };
        let err = daemon_accepts(&paths, other).await.unwrap_err();
        assert_eq!(err.to_string(), "daemon: no adapter");
        let err = daemon_accepts(&paths, ipc::Request::Hello)
            .await
            .unwrap_err();
        assert!(err.to_string().starts_with("unexpected reply"), "{err}");
    }

    #[test]
    fn a_refused_pause_or_resume_still_runs_the_login() {
        let ran = std::sync::atomic::AtomicU32::new(0);
        let login = || {
            ran.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        };
        let refusing: [fn(ipc::Request) -> ipc::Response; 2] = [
            |_| ipc::Response::Error("older daemon".into()),
            |req| match req {
                ipc::Request::ResumeAccount { .. } => ipc::Response::Error("gone".into()),
                _ => ipc::Response::Ok,
            },
        ];
        for answer in refusing {
            let dir = tempfile::tempdir().unwrap();
            let paths = Paths::temp(dir.path());
            paths.ensure_dirs().unwrap();
            let rt = tokio::runtime::Runtime::new().unwrap();
            {
                let _inside = rt.enter();
                fake_daemon(&paths, answer);
            }
            with_account_paused(&paths, "telegram", login).unwrap();
        }
        assert_eq!(ran.load(std::sync::atomic::Ordering::Relaxed), 2);
    }

    #[test]
    fn a_daemon_lock_that_the_login_cannot_take_stops_the_login() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        // A directory in place of the lock file: the lock fails at once, as a held lock does
        // after its wait.
        std::fs::create_dir(paths.lock_file()).unwrap();
        let err = with_account_paused(&paths, "telegram", || panic!("the login ran")).unwrap_err();
        assert!(!err.is::<ipc::client::Refused>(), "{err:#}");
    }

    #[test]
    fn a_daemon_of_another_build_stops_the_login_before_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        {
            let _inside = rt.enter();
            fake_daemon_of_any_build(&paths, |req| match req {
                ipc::Request::Hello => ipc::Response::Hello {
                    protocol: ipc::PROTOCOL_VERSION,
                    version: "0.0.1".into(),
                    build: "1-0".into(),
                    pid: 7,
                },
                _ => ipc::Response::Ok,
            });
        }
        let err = with_account_paused(&paths, "telegram", || panic!("the login ran")).unwrap_err();
        assert!(err.is::<OtherBuild>(), "{err:#}");
        let store = adapters::whatsapp_store(&paths, "whatsapp");
        std::fs::create_dir_all(store.parent().unwrap()).unwrap();
        std::fs::write(&store, b"").unwrap();
        let err = rt
            .block_on(link_through_daemon(&paths, "whatsapp", true))
            .unwrap_err();
        assert!(err.is::<OtherBuild>(), "{err:#}");
        assert!(store.exists(), "the reset removed nothing");
    }

    #[test]
    fn a_login_pauses_and_resumes_the_account_around_itself() {
        static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        let res = with_account_paused(&paths, "whatsapp", || {
            SEEN.lock().unwrap().push("login".into());
            assert!(
                daemon::lock_is_held(&paths).unwrap(),
                "no daemon starts during the login"
            );
            Ok(())
        });
        assert!(res.is_ok(), "no daemon: the login just runs");
        assert_eq!(*SEEN.lock().unwrap(), ["login"]);
        assert!(
            !daemon::lock_is_held(&paths).unwrap(),
            "the lock goes with the login"
        );
        SEEN.lock().unwrap().clear();

        paths.ensure_dirs().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        {
            let _inside = rt.enter();
            fake_daemon(&paths, |req| {
                SEEN.lock().unwrap().push(format!("{req:?}"));
                ipc::Response::Ok
            });
        }
        let err = with_account_paused(&paths, "whatsapp", || {
            SEEN.lock().unwrap().push("login".into());
            bail!("scan timed out")
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "scan timed out", "the login's own result");
        assert_eq!(
            *SEEN.lock().unwrap(),
            [
                r#"PauseAccount { account: "whatsapp" }"#,
                "login",
                r#"ResumeAccount { account: "whatsapp" }"#
            ],
            "resumed even after a failed login"
        );
    }

    #[test]
    fn api_credentials_are_validated() {
        assert_eq!(parse_api_id("12345"), Some(12345));
        assert_eq!(parse_api_id("0"), None);
        assert_eq!(parse_api_id("-3"), None);
        assert_eq!(parse_api_id("abc"), None);
        let hash = "0123456789ABCDEF0123456789abcdef";
        assert_eq!(parse_api_hash(hash), Some(hash.to_lowercase()));
        assert_eq!(parse_api_hash("0123"), None);
        assert_eq!(parse_api_hash(&"g".repeat(32)), None);
    }

    #[test]
    fn accounts_without_a_link_flow_explain_why() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(
            paths.config_file(),
            "[accounts.imessage]\n[accounts.whatsapp]\nacknowledge_unofficial = false\n",
        )
        .unwrap();
        run(&paths, "imessage", false).unwrap();
        let err = run(&paths, "signal", false).unwrap_err().to_string();
        assert!(err.starts_with("no account \"signal\" in "), "{err}");
        let err = run(&paths, "whatsapp", false).unwrap_err().to_string();
        assert_eq!(err, adapters::whatsapp::TOS_NOTICE);
    }

    #[test]
    fn the_hostname_is_never_empty() {
        assert!(!hostname().is_empty());
    }
}
