//! The command line: argument definitions and dispatch. Each non-trivial command has its own
//! file.

#![expect(clippy::print_stdout, reason = "command-line output")]

mod doctor;
mod folder_move;
mod login;
mod logout;

use anyhow::Result;
use clap::{Parser, Subcommand};

use crate::{
    config, daemon, ipc,
    model::ConvId,
    paths::{OldFolders, Paths},
    store, tui,
};

#[derive(Parser)]
#[command(name = "schnattr", version, about = "Unified chat TUI")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum DaemonAction {
    /// Start the daemon in the background, unless a daemon of this build runs
    Start,
    /// Stop the running daemon of any build, then start this build in the background
    Restart,
    /// Ask a running daemon to exit (a running TUI starts a new daemon at once)
    Stop,
}

#[derive(Subcommand)]
enum Command {
    /// Run the background daemon in the foreground, or start, restart or stop it
    Daemon {
        #[command(subcommand)]
        action: Option<DaemonAction>,
    },
    /// Link or sign in an account
    Login {
        account: String,
        /// Forget the Keychain credentials or the local link of this account and log in anew
        #[arg(long)]
        reset: bool,
    },
    /// Remove an account: revoke on the network where the network can, delete its link,
    /// history and media. The config section stays for you to delete
    Logout {
        account: String,
        /// Do not ask for confirmation
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// List the blocked chats
    Blocked,
    /// Lift a block (on the network where the network has the block). The chat returns with its
    /// next message or listing
    Unblock {
        /// A chat id as `schnattr blocked` lists it
        conv: String,
    },
    /// Open a chat in the running TUI (a click on a notification runs this)
    Open {
        /// A chat id, for example `signal:+4917612345678`
        conv: String,
    },
    /// Examine the config, the permissions, the stores and the daemon socket
    Doctor,
}

/// Parse the command line and run the chosen command (without a command, the TUI). First the
/// folders of an older build move to the XDG folders, before anything opens a file in them.
pub(crate) fn run() -> Result<()> {
    let command = Cli::parse().command;
    let dirs = crate::paths::app_dirs()?;
    let paths = Paths::from_dirs(&dirs);
    folder_move::run(&paths, &OldFolders::in_home(&dirs.home))?;
    run_command(command, paths)
}

/// Run `future` to completion on a fresh runtime. The commands that talk to the daemon are
/// async, and `main` is not.
fn block_on<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::runtime::Runtime::new()?.block_on(future)
}

/// The chat id that the user typed, or an error that names it.
fn parse_chat_id(conv: &str) -> Result<ConvId> {
    conv.parse()
        .map_err(|e| anyhow::anyhow!("{conv:?} is not a chat id: {e}"))
}

/// Run one parsed command against the directories in `paths`.
fn run_command(command: Option<Command>, paths: Paths) -> Result<()> {
    match command {
        Some(Command::Doctor) => doctor::run(&paths),
        Some(Command::Daemon { action: None }) => {
            let (cfg, _) = config::load(&paths)?;
            paths.ensure_dirs()?;
            init_logging(&paths, std::io::IsTerminal::is_terminal(&std::io::stderr()))?;
            log_panics();
            block_on(daemon::run(paths, cfg))
        }
        Some(Command::Daemon {
            action: Some(DaemonAction::Stop),
        }) => {
            println!("{}", block_on(stop_daemon(&paths))?);
            Ok(())
        }
        Some(Command::Daemon {
            action: Some(action @ (DaemonAction::Start | DaemonAction::Restart)),
        }) => {
            let (_, created) = config::load(&paths)?;
            paths.ensure_dirs()?;
            if let Some(note) = first_run_note(&paths, created) {
                println!("{note}");
            }
            let restart = matches!(action, DaemonAction::Restart);
            println!("{}", block_on(start_daemon(&paths, restart))?);
            Ok(())
        }
        Some(Command::Login { account, reset }) => login::run(&paths, &account, reset),
        Some(Command::Logout { account, yes }) => logout::run(&paths, &account, yes),
        Some(Command::Blocked) => {
            for line in block_on(blocked_lines(&paths))? {
                println!("{line}");
            }
            Ok(())
        }
        Some(Command::Unblock { conv }) => {
            println!("{}", block_on(unblock(&paths, &conv))?);
            Ok(())
        }
        Some(Command::Open { conv }) => {
            println!("{}", block_on(open_chat(&paths, &conv))?);
            Ok(())
        }
        None => run_tui(paths),
    }
}

/// Run the TUI. It starts and replaces the daemon, so its lines go to the same log.
fn run_tui(paths: Paths) -> Result<()> {
    let (cfg, created) = config::load(&paths)?;
    paths.ensure_dirs()?;
    // The TUI says this twice on purpose. Its alternate screen hides the first lines at once.
    // The user reads the second ones after the quit.
    let notes: Vec<String> = [first_run_note(&paths, created), tui_logging(&paths)]
        .into_iter()
        .flatten()
        .collect();
    for note in &notes {
        println!("{note}");
    }
    let run = tui::run(paths, cfg);
    for note in &notes {
        println!("{note}");
    }
    run
}

/// The log of the TUI. If the TUI cannot open the log, the line to print. A log is secondary
/// for the TUI, so it starts without one (a `daemon.log` of another user, a directory at the
/// path).
fn tui_logging(paths: &Paths) -> Option<String> {
    let e = init_logging(paths, false).err()?;
    Some(format!(
        "schnattr cannot write {}: {e:#}. The TUI runs without a log.",
        paths.log_file().display()
    ))
}

/// What a command says about the config file that it wrote, and nothing for an existing one.
fn first_run_note(paths: &Paths, created: bool) -> Option<String> {
    created.then(|| {
        format!(
            "wrote {} (Signal and iMessage enabled). Add Telegram, WhatsApp or Slack there, then \
             run `schnattr login <account>`. Every program that runs as your user can read and \
             send through the daemon.",
            paths.config_file().display()
        )
    })
}

/// Send `req` to a running daemon of this build and pick the reply. Without a running daemon,
/// `None`. If the daemon refuses, runs another build, or `pick` hands the reply back as the
/// wrong kind, an error. postcard encodes a variant by its index, so a daemon of another build
/// can read `req` as another request.
async fn daemon_request<T>(
    paths: &Paths,
    req: ipc::Request,
    pick: impl FnOnce(ipc::Response) -> Result<T, Box<ipc::Response>>,
) -> Result<Option<T>> {
    let Ok(client) = ipc::client::Client::connect(&paths.socket()).await else {
        return Ok(None);
    };
    same_build(&client).await?;
    ask(&client, req, pick).await.map(Some)
}

/// Greet the daemon behind `client` and refuse it with [`OtherBuild`] when it runs another
/// build. Each request after the greeting depends on the variant indexes of this build.
async fn same_build(client: &ipc::client::Client) -> Result<()> {
    let build = ask(client, ipc::Request::Hello, |r| match r {
        ipc::Response::Hello { build, .. } => Ok(build),
        other => Err(Box::new(other)),
    })
    .await?;
    if build == ipc::build_id() {
        Ok(())
    } else {
        Err(OtherBuild(build_age(&build)).into())
    }
}

/// The daemon runs a build that is "newer" or "older" than this binary.
#[derive(Debug)]
struct OtherBuild(&'static str);

impl std::fmt::Display for OtherBuild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the running daemon is from a {} build of schnattr than this binary. Run `schnattr \
             daemon stop`, then start `schnattr` from the binary that you want.",
            self.0
        )
    }
}

impl std::error::Error for OtherBuild {}

/// [`daemon_request`] without the build check, for the requests that every build reads alike:
/// the greeting (variant 0) and `Shutdown` (variant 23), both pinned in
/// `ipc::tests::hello_frames_keep_their_bytes`.
async fn daemon_request_any_build<T>(
    paths: &Paths,
    req: ipc::Request,
    pick: impl FnOnce(ipc::Response) -> Result<T, Box<ipc::Response>>,
) -> Result<Option<T>> {
    let Ok(client) = ipc::client::Client::connect(&paths.socket()).await else {
        return Ok(None);
    };
    ask(&client, req, pick).await.map(Some)
}

/// Send `req` and pick the reply. A reply of the wrong kind is an error.
async fn ask<T>(
    client: &ipc::client::Client,
    req: ipc::Request,
    pick: impl FnOnce(ipc::Response) -> Result<T, Box<ipc::Response>>,
) -> Result<T> {
    match pick(client.request(req).await?) {
        Ok(picked) => Ok(picked),
        Err(other) => anyhow::bail!("unexpected reply {other:?}"),
    }
}

/// "newer" or "older": the daemon `build` against this binary, by the mtime in the build ids.
fn build_age(build: &str) -> &'static str {
    if ipc::is_newer_build(build, &ipc::build_id()) {
        "newer"
    } else {
        "older"
    }
}

/// The blocked conversation ids, one per line. While the daemon runs, they come through it.
async fn blocked_lines(paths: &Paths) -> Result<Vec<String>> {
    let listed = daemon_request(paths, ipc::Request::BlockedConversations, |r| match r {
        ipc::Response::ConversationIds(ids) => Ok(ids),
        other => Err(Box::new(other)),
    })
    .await?;
    let ids = match listed {
        Some(ids) => ids,
        None => {
            store::Store::open(&paths.store_db())
                .await?
                .blocked_conversations()
                .await?
        }
    };
    if ids.is_empty() {
        return Ok(vec!["nothing is blocked".to_owned()]);
    }
    Ok(ids.iter().map(ToString::to_string).collect())
}

/// Lift a block through the daemon. The network side needs the adapter, so no daemon means
/// no unblock.
async fn unblock(paths: &Paths, conv: &str) -> Result<String> {
    let conv = parse_chat_id(conv)?;
    let req = ipc::Request::Unblock { conv: conv.clone() };
    let lifted = daemon_request(paths, req, |r| match r {
        ipc::Response::Unblocked { on_network } => Ok(on_network),
        other => Err(Box::new(other)),
    })
    .await?;
    Ok(match lifted {
        Some(true) => format!("unblocked {conv}. The chat returns with its next message."),
        Some(false) => {
            format!("unblocked {conv} here. The network had no block. The chat was only hidden.")
        }
        None => "the daemon is not running: start `schnattr` first, then unblock".to_owned(),
    })
}

/// Ask the TUIs to open `conv`, through the daemon that they are connected to. Return the line
/// to print.
async fn open_chat(paths: &Paths, conv: &str) -> Result<String> {
    let conv = parse_chat_id(conv)?;
    let req = ipc::Request::OpenChat { conv: conv.clone() };
    let asked = daemon_request(paths, req, |r| match r {
        ipc::Response::Ok => Ok(()),
        other => Err(Box::new(other)),
    })
    .await?;
    Ok(if asked.is_some() {
        format!("asked the TUI to open {conv}")
    } else {
        "the daemon is not running: start `schnattr` first".to_owned()
    })
}

/// Ask a running daemon to exit. Return the line to print.
async fn stop_daemon(paths: &Paths) -> Result<&'static str> {
    let asked = match daemon_request_any_build(paths, ipc::Request::Shutdown, |_| Ok(())).await {
        // The daemon can close the connection before it writes the reply. It stops either way.
        Err(e) if e.is::<ipc::client::Closed>() => Some(()),
        other => other?,
    };
    Ok(if asked.is_some() {
        "daemon asked to stop"
    } else {
        "daemon not running"
    })
}

/// Start the daemon of this build, or restart it with `restart`. Return the line to print.
async fn start_daemon(paths: &Paths, restart: bool) -> Result<String> {
    let started = if restart {
        tui::restart_for_cli(paths).await
    } else {
        tui::start_for_cli(paths).await
    };
    let (pid, ran) = started.map_err(|e| {
        if e.is::<tui::NewerDaemon>() {
            anyhow::anyhow!(
                "a daemon of a newer build runs. Run `schnattr daemon restart` to replace it \
                 with this binary."
            )
        } else {
            e
        }
    })?;
    Ok(start_line(pid, ran, restart))
}

/// What `schnattr daemon start` or `restart` says. `ran` means that a daemon ran before.
fn start_line(pid: u32, ran: bool, restart: bool) -> String {
    match (ran, restart) {
        (true, true) => format!("daemon restarted (pid {pid})"),
        (true, false) => format!("daemon already running (pid {pid})"),
        (false, _) => format!("daemon started (pid {pid})"),
    }
}

/// The filter without `RUST_LOG`. The protocol crates log ids and key names at `info`, and the
/// `grammers` and `whatsapp_rust` crates fill the log with connection noise.
const DEFAULT_FILTER: &str = "info,sqlx=warn,presage=info,libsignal_service=warn,\
    libsignal_protocol=warn,spqr=warn,grammers_mtproto=warn,grammers_mtsender=warn,\
    whatsapp_rust=warn";

/// The daemon log through the capped file. When `stderr` is a terminal, also to stderr.
fn init_logging(paths: &Paths, stderr: bool) -> Result<()> {
    use tracing_subscriber::{
        EnvFilter, fmt, layer::SubscriberExt as _, util::SubscriberInitExt as _,
    };
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(DEFAULT_FILTER));
    let file =
        tuilibr::log_file::CappedLog::open(paths.log_file(), tuilibr::log_file::DEFAULT_CAP)?;
    let file_layer = fmt::layer()
        .with_ansi(false)
        .with_writer(std::sync::Arc::new(file));
    let registry = tracing_subscriber::registry().with(filter).with(file_layer);
    if stderr {
        registry
            .with(fmt::layer().with_writer(std::io::stderr))
            .init();
    } else {
        registry.init();
    }
    folder_move::log_notes();
    Ok(())
}

/// Panics go through the capped log too. The raw stderr of the daemon is a file descriptor on
/// `daemon.log`, and after a rotation it writes into `daemon.log.1`, past the cap. A panic
/// inside the log writer goes only to the previous hook, because the writer holds its lock.
fn log_panics() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if tuilibr::log_file::writing() {
            previous(info);
            return;
        }
        let place = info
            .location()
            .map_or_else(|| "an unknown place".to_owned(), ToString::to_string);
        let message = info.payload_as_str().unwrap_or("no message");
        tracing::error!("panic at {place}: {message}");
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use std::{pin::Pin, sync::Arc};

    use clap::{CommandFactory as _, error::ErrorKind};
    use tokio::sync::{broadcast, watch};

    use super::*;
    use crate::ipc::Pushed;

    fn parse(args: &[&str]) -> Option<Command> {
        Cli::try_parse_from(std::iter::once("schnattr").chain(args.iter().copied()))
            .unwrap_or_else(|e| panic!("{args:?}: {e}"))
            .command
    }

    #[test]
    fn definition_passes_clap_self_checks() {
        Cli::command().debug_assert();
    }

    #[test]
    fn no_subcommand_means_the_tui() {
        assert!(parse(&[]).is_none());
    }

    #[test]
    fn daemon_runs_in_the_foreground_without_an_action() {
        assert!(matches!(
            parse(&["daemon"]),
            Some(Command::Daemon { action: None })
        ));
    }

    #[test]
    fn the_daemon_actions_are_start_restart_and_stop() {
        for (word, action) in [
            ("start", DaemonAction::Start),
            ("restart", DaemonAction::Restart),
            ("stop", DaemonAction::Stop),
        ] {
            let Some(Command::Daemon {
                action: Some(parsed),
            }) = parse(&["daemon", word])
            else {
                panic!("daemon {word} did not parse");
            };
            assert_eq!(
                std::mem::discriminant(&parsed),
                std::mem::discriminant(&action)
            );
        }
        assert!(Cli::try_parse_from(["schnattr", "daemon", "reload"]).is_err());
    }

    #[test]
    fn start_lines_tell_a_start_from_a_running_daemon_and_a_restart() {
        assert_eq!(start_line(7, false, false), "daemon started (pid 7)");
        assert_eq!(start_line(7, false, true), "daemon started (pid 7)");
        assert_eq!(start_line(7, true, false), "daemon already running (pid 7)");
        assert_eq!(start_line(7, true, true), "daemon restarted (pid 7)");
    }

    #[test]
    fn login_takes_an_account_and_an_optional_reset() {
        let Some(Command::Login { account, reset }) = parse(&["login", "telegram", "--reset"])
        else {
            panic!("login did not parse");
        };
        assert_eq!(account, "telegram");
        assert!(reset);
        assert!(matches!(
            parse(&["login", "signal"]),
            Some(Command::Login { account, reset: false }) if account == "signal"
        ));
        assert!(
            Cli::try_parse_from(["schnattr", "login"]).is_err(),
            "the account is required"
        );
    }

    #[test]
    fn blocked_lists_and_unblock_takes_a_conversation_id() {
        assert!(matches!(parse(&["blocked"]), Some(Command::Blocked)));
        assert!(matches!(
            parse(&["unblock", "telegram:666"]),
            Some(Command::Unblock { conv }) if conv == "telegram:666"
        ));
    }

    #[test]
    fn logout_takes_an_account_and_an_optional_yes() {
        let Some(Command::Logout { account, yes }) = parse(&["logout", "slack.acme", "--yes"])
        else {
            panic!("logout did not parse");
        };
        assert_eq!(account, "slack.acme");
        assert!(yes);
        assert!(matches!(
            parse(&["logout", "signal"]),
            Some(Command::Logout { account, yes: false }) if account == "signal"
        ));
        assert!(matches!(
            parse(&["logout", "-y", "telegram"]),
            Some(Command::Logout { yes: true, .. })
        ));
        assert!(
            Cli::try_parse_from(["schnattr", "logout"]).is_err(),
            "the account is required"
        );
    }

    #[test]
    fn doctor_has_no_arguments() {
        assert!(matches!(parse(&["doctor"]), Some(Command::Doctor)));
        assert!(Cli::try_parse_from(["schnattr", "doctor", "signal"]).is_err());
    }

    #[test]
    fn removed_commands_are_rejected() {
        for args in [
            &["spaces"][..],
            &["conversations"],
            &["read-all"],
            &["daemon", "install"],
            &["daemon", "status"],
        ] {
            let Err(err) =
                Cli::try_parse_from(std::iter::once("schnattr").chain(args.iter().copied()))
            else {
                panic!("{args:?} parsed");
            };
            assert_eq!(err.kind(), ErrorKind::InvalidSubcommand, "{args:?}");
        }
    }

    /// A daemon that answers every request through `answer`. When it `greets`, it answers the
    /// greeting itself, as a daemon of this build.
    struct Canned {
        answer: fn(ipc::Request) -> ipc::Response,
        greets: bool,
        bcast: broadcast::Sender<Pushed>,
    }

    impl ipc::server::Handler for Canned {
        fn handle(
            &self,
            req: ipc::Request,
        ) -> Pin<Box<dyn Future<Output = ipc::Response> + Send + '_>> {
            let answer = match req {
                ipc::Request::Hello if self.greets => ipc::Response::Hello {
                    protocol: ipc::PROTOCOL_VERSION,
                    version: env!("CARGO_PKG_VERSION").to_owned(),
                    build: ipc::build_id(),
                    pid: std::process::id(),
                },
                req => (self.answer)(req),
            };
            Box::pin(async move { answer })
        }

        fn subscribe(&self) -> broadcast::Receiver<Pushed> {
            self.bcast.subscribe()
        }
    }

    /// Serve `answer` on the socket of `paths` for the rest of the test, as a daemon of this
    /// build.
    pub(super) fn fake_daemon(paths: &Paths, answer: fn(ipc::Request) -> ipc::Response) {
        fake_daemon_with_pushes(paths, answer);
    }

    /// `fake_daemon`, plus the sender of the pushes that its subscribers follow.
    pub(super) fn fake_daemon_with_pushes(
        paths: &Paths,
        answer: fn(ipc::Request) -> ipc::Response,
    ) -> broadcast::Sender<Pushed> {
        serve_canned(paths, answer, true)
    }

    /// A fake daemon that leaves the greeting to `answer` too: a daemon of another build.
    pub(super) fn fake_daemon_of_any_build(
        paths: &Paths,
        answer: fn(ipc::Request) -> ipc::Response,
    ) {
        serve_canned(paths, answer, false);
    }

    /// Serve `answer` on the socket of `paths`. Return the sender of the pushes.
    fn serve_canned(
        paths: &Paths,
        answer: fn(ipc::Request) -> ipc::Response,
        greets: bool,
    ) -> broadcast::Sender<Pushed> {
        let listener = ipc::server::bind(&paths.socket()).unwrap();
        let bcast = broadcast::channel(16).0;
        let handler: Arc<dyn ipc::server::Handler> = Arc::new(Canned {
            answer,
            greets,
            bcast: bcast.clone(),
        });
        let (shutdown, rx) = watch::channel(false);
        tokio::spawn(async move {
            let _keep = shutdown;
            ipc::server::serve(listener, handler, rx).await
        });
        bcast
    }

    #[tokio::test]
    async fn daemon_requests_tell_no_daemon_from_a_refusal_and_a_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        let count = |r| match r {
            ipc::Response::Count(n) => Ok(n),
            other => Err(Box::new(other)),
        };
        let none = daemon_request(&paths, ipc::Request::Accounts, count).await;
        assert!(none.unwrap().is_none(), "no daemon");
        fake_daemon(&paths, |req| match req {
            ipc::Request::Accounts => ipc::Response::Count(3),
            ipc::Request::Shutdown => ipc::Response::Error("busy".into()),
            _ => ipc::Response::Ok,
        });
        let some = daemon_request(&paths, ipc::Request::Accounts, count).await;
        assert_eq!(some.unwrap(), Some(3));
        let err = daemon_request(&paths, ipc::Request::Shutdown, count).await;
        assert_eq!(err.unwrap_err().to_string(), "daemon: busy");
        let err = daemon_request(&paths, ipc::Request::Conversations, count).await;
        assert!(err.unwrap_err().to_string().starts_with("unexpected reply"));
    }

    #[tokio::test]
    async fn stop_tells_a_running_daemon_from_none() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        assert_eq!(stop_daemon(&paths).await.unwrap(), "daemon not running");
        fake_daemon(&paths, |_| ipc::Response::Ok);
        assert_eq!(stop_daemon(&paths).await.unwrap(), "daemon asked to stop");
    }

    #[tokio::test]
    async fn requests_refuse_a_daemon_of_another_build_but_stop_and_the_greeting_pass() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        fake_daemon_of_any_build(&paths, |req| match req {
            ipc::Request::Hello => ipc::Response::Hello {
                protocol: ipc::PROTOCOL_VERSION,
                version: "0.0.1".into(),
                build: format!("1-{}", u64::MAX),
                pid: 7,
            },
            _ => ipc::Response::Ok,
        });
        let err = daemon_request(&paths, ipc::Request::Accounts, |_| Ok(()))
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .starts_with("the running daemon is from a newer build of schnattr"),
            "{err}"
        );
        assert_eq!(stop_daemon(&paths).await.unwrap(), "daemon asked to stop");
    }

    #[tokio::test]
    async fn stop_takes_a_connection_closed_before_the_reply_as_a_stop() {
        use interprocess::local_socket::tokio::prelude::*;
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        let listener = ipc::server::bind(&paths.socket()).unwrap();
        let daemon = tokio::spawn(async move {
            let conn = listener.accept().await.unwrap();
            let read: Option<ipc::Frame<ipc::Request>> = ipc::read_frame(&mut &conn).await.unwrap();
            assert!(matches!(read.unwrap().payload, ipc::Request::Shutdown));
        });
        assert_eq!(stop_daemon(&paths).await.unwrap(), "daemon asked to stop");
        daemon.await.unwrap();
    }

    #[test]
    fn a_build_is_newer_or_older_than_this_binary() {
        assert_eq!(build_age(&format!("1-{}", u64::MAX)), "newer");
        assert_eq!(build_age("1-0"), "older");
        assert_eq!(build_age("0.1.0"), "older", "the crate version fallback");
    }

    #[tokio::test]
    async fn blocked_chats_come_from_the_daemon_or_else_from_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        assert_eq!(blocked_lines(&paths).await.unwrap(), ["nothing is blocked"]);

        let id: ConvId = "signal:+49".parse().unwrap();
        store::Store::open(&paths.store_db())
            .await
            .unwrap()
            .block_conversation(&id)
            .await
            .unwrap();
        assert_eq!(blocked_lines(&paths).await.unwrap(), ["signal:+49"]);

        fake_daemon(&paths, |_| {
            ipc::Response::ConversationIds(vec!["telegram:7".parse().unwrap()])
        });
        assert_eq!(blocked_lines(&paths).await.unwrap(), ["telegram:7"]);
    }

    #[tokio::test]
    async fn blocked_lines_refuse_a_reply_of_the_wrong_kind() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        fake_daemon(&paths, |_| ipc::Response::Ok);
        let err = blocked_lines(&paths).await.unwrap_err();
        assert!(err.to_string().starts_with("unexpected reply"), "{err}");
    }

    #[tokio::test]
    async fn unblock_says_what_the_daemon_did() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        let err = unblock(&paths, "nonsense").await.unwrap_err();
        assert!(err.to_string().contains("is not a chat id"), "{err}");

        let none = unblock(&paths, "signal:+49").await.unwrap();
        assert!(none.contains("daemon is not running"), "{none}");

        fake_daemon(&paths, |_| ipc::Response::Unblocked { on_network: true });
        let on_network = unblock(&paths, "signal:+49").await.unwrap();
        assert!(
            on_network.starts_with("unblocked signal:+49."),
            "{on_network}"
        );
        assert!(on_network.contains("returns with its next message"));
    }

    #[tokio::test]
    async fn open_asks_the_daemon_to_pass_the_chat_on() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        let err = open_chat(&paths, "nonsense").await.unwrap_err();
        assert!(err.to_string().contains("is not a chat id"), "{err}");
        let none = open_chat(&paths, "signal:+49").await.unwrap();
        assert!(none.contains("daemon is not running"), "{none}");
        fake_daemon(&paths, |req| match req {
            ipc::Request::OpenChat { conv } if conv.to_string() == "signal:+49" => {
                ipc::Response::Ok
            }
            _ => ipc::Response::Error("wrong request".into()),
        });
        let line = open_chat(&paths, "signal:+49").await.unwrap();
        assert_eq!(line, "asked the TUI to open signal:+49");
    }

    #[tokio::test]
    async fn open_refuses_a_reply_of_the_wrong_kind() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        fake_daemon(&paths, |_| ipc::Response::Unblocked { on_network: true });
        let err = open_chat(&paths, "signal:+49").await.unwrap_err();
        assert!(err.to_string().starts_with("unexpected reply"), "{err}");
    }

    #[tokio::test]
    async fn unblock_refuses_a_reply_of_the_wrong_kind() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        fake_daemon(&paths, |_| ipc::Response::Ok);
        let err = unblock(&paths, "signal:+49").await.unwrap_err();
        assert!(err.to_string().starts_with("unexpected reply"), "{err}");
    }

    #[test]
    fn logout_runs_as_a_command_and_refuses_unknown_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(paths.config_file(), "[accounts.signal]\n").unwrap();
        run_command(parse(&["logout", "signal", "--yes"]), paths.clone()).unwrap();
        let err = run_command(parse(&["logout", "telegram", "--yes"]), paths).unwrap_err();
        assert!(
            err.to_string().starts_with("no account \"telegram\""),
            "{err}"
        );
    }

    #[tokio::test]
    async fn unblock_without_a_network_block_says_the_chat_was_only_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        fake_daemon(&paths, |_| ipc::Response::Unblocked { on_network: false });
        let line = unblock(&paths, "signal:+49").await.unwrap();
        assert!(line.contains("only hidden"), "{line}");
    }

    #[test]
    fn blocked_and_unblock_run_as_commands_without_a_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        run_command(parse(&["blocked"]), paths.clone()).unwrap();
        run_command(parse(&["unblock", "signal:+49"]), paths.clone()).unwrap();
        let err = run_command(parse(&["unblock", "nonsense"]), paths).unwrap_err();
        assert!(err.to_string().contains("is not a chat id"), "{err}");
    }

    #[test]
    fn the_first_run_note_names_the_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        assert!(first_run_note(&paths, false).is_none());
        let note = first_run_note(&paths, true).unwrap();
        assert!(
            note.contains(&paths.config_file().display().to_string()),
            "{note}"
        );
        assert!(note.contains("schnattr login <account>"));
    }

    #[test]
    fn a_log_that_cannot_be_opened_does_not_stop_the_tui() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        // The open fails before a subscriber is set, so this test stays in the shared process.
        std::fs::create_dir(paths.log_file()).unwrap();
        let note = tui_logging(&paths).unwrap();
        assert!(note.contains("daemon.log"), "{note}");
        assert!(note.ends_with("The TUI runs without a log."), "{note}");
    }

    /// The variable that the test sets in the child process that runs the body of
    /// `logging_goes_to_the_daemon_log`.
    const LOGGING_CHILD: &str = "SCHNATTR_TEST_LOGGING_CHILD";

    /// The global subscriber and the panic hook stay out of the shared test process. Plain
    /// `cargo test` runs all tests in one process. Then tracing caches the `debug` lines of
    /// other tests as disabled. So the test binary runs the body again in a child process.
    #[test]
    fn logging_goes_to_the_daemon_log() {
        if std::env::var_os(LOGGING_CHILD).is_some() {
            logging_goes_to_the_daemon_log_in_this_process();
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["cli::tests::logging_goes_to_the_daemon_log", "--exact"])
            .env(LOGGING_CHILD, "1")
            .env_remove("RUST_LOG")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{stderr}"
        );
    }

    /// The body of `logging_goes_to_the_daemon_log`: a second `init` in one process panics.
    fn logging_goes_to_the_daemon_log_in_this_process() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        init_logging(&paths, false).unwrap();
        tracing::warn!("logging test line");
        let log = std::fs::read_to_string(paths.log_file()).unwrap();
        assert!(log.contains("logging test line"), "{log}");
        the_default_filter_quiets_the_protocol_crates(&paths);

        log_panics();
        assert!(
            std::thread::spawn(|| panic!("panic test line"))
                .join()
                .is_err()
        );
        let log = std::fs::read_to_string(paths.log_file()).unwrap();
        assert!(
            log.contains("ERROR")
                && log.contains("panic at src/cli/mod.rs:")
                && log.contains("panic test line"),
            "{log}"
        );

        // A panic inside the log writer does not log again. A second log locks the log twice.
        assert!(
            std::thread::spawn(|| {
                let _writing = tuilibr::log_file::Writing::enter();
                panic!("writer panic line")
            })
            .join()
            .is_err()
        );
        let log = std::fs::read_to_string(paths.log_file()).unwrap();
        assert!(!log.contains("writer panic line"), "{log}");
    }

    /// Part of `logging_goes_to_the_daemon_log`: without `RUST_LOG`, `info` of a protocol crate
    /// stays out of the log, and its warnings go in.
    fn the_default_filter_quiets_the_protocol_crates(paths: &Paths) {
        tracing::info!(target: "libsignal_protocol", "protocol info line");
        tracing::warn!(target: "grammers_mtsender", "sender warn line");
        let log = std::fs::read_to_string(paths.log_file()).unwrap();
        assert!(!log.contains("protocol info line"), "{log}");
        assert!(log.contains("sender warn line"), "{log}");
    }

    #[test]
    fn the_default_filter_parses_and_quiets_the_protocol_crates() {
        let directives: Vec<&str> = DEFAULT_FILTER.split(',').collect();
        for quiet in [
            "libsignal_service=warn",
            "libsignal_protocol=warn",
            "spqr=warn",
            "grammers_mtproto=warn",
            "grammers_mtsender=warn",
            "whatsapp_rust=warn",
        ] {
            assert!(directives.contains(&quiet), "{quiet} in {DEFAULT_FILTER}");
        }
        tracing_subscriber::EnvFilter::try_new(DEFAULT_FILTER).unwrap();
    }

    #[test]
    fn commands_run_without_a_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        run_command(parse(&["daemon", "stop"]), paths.clone()).unwrap();
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(paths.config_file(), "[accounts.imessage]\n").unwrap();
        run_command(parse(&["login", "imessage"]), paths).unwrap();
    }

    #[test]
    fn version_and_help_are_reported_as_such() {
        for (flag, kind) in [
            ("--version", ErrorKind::DisplayVersion),
            ("--help", ErrorKind::DisplayHelp),
        ] {
            let Err(err) = Cli::try_parse_from(["schnattr", flag]) else {
                panic!("{flag} parsed as a run");
            };
            assert_eq!(err.kind(), kind, "{flag}");
        }
    }
}
