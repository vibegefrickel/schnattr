//! Event loop steps (`mod.rs`) and the event loop against a daemon on a real socket.

use super::*;

// ---------------------------------------------------------------------------------------------
// Event loop steps (`mod.rs`)

#[tokio::test]
async fn terminal_events_drive_keys_pastes_and_focus() {
    use crossterm::event::{Event as CEvent, KeyEventKind};
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.focus = Focus::Composer;
    crate::tui::on_terminal_event(&mut app, CEvent::Key(key(KeyCode::Char('a'))));
    let mut release = key(KeyCode::Char('b'));
    release.kind = KeyEventKind::Release;
    crate::tui::on_terminal_event(&mut app, CEvent::Key(release));
    crate::tui::on_terminal_event(&mut app, CEvent::Paste("cd".into()));
    assert_eq!(app.composer.field.text(), "acd", "releases are not keys");
    app.focus = Focus::Timeline;
    crate::tui::on_terminal_event(&mut app, CEvent::Paste("ef".into()));
    crate::tui::on_terminal_event(&mut app, CEvent::Resize(10, 10));
    assert_eq!(
        app.composer.field.text(),
        "acd",
        "pastes only into the composer"
    );

    crate::tui::on_terminal_event(&mut app, CEvent::FocusLost);
    assert!(!app.terminal_focused);
    actions::start_search(&mut app);
    crate::tui::on_terminal_event(&mut app, CEvent::FocusGained);
    assert!(app.terminal_focused);
    assert!(fake.requests().is_empty(), "no read marker behind a search");
    app.search = None;
    crate::tui::on_terminal_event(&mut app, CEvent::FocusGained);
    fake.settle(&mut app).await;
    assert!(
        matches!(&fake.requests()[..], [Request::MarkRead { .. }]),
        "{:?}",
        fake.requests()
    );
}

#[test]
fn the_tick_flushes_the_debounced_open() {
    let (_dir, mut app) = fixture();
    let now = Instant::now();
    assert!(!crate::tui::on_tick(&mut app, now), "nothing to do");
    app.sidebar_sel = 1;
    app.pending_open = Some(now);
    assert!(crate::tui::on_tick(&mut app, now + Duration::from_secs(1)));
    assert_eq!(app.open, Some(conv("imessage:chat1")));
}

#[tokio::test]
async fn a_fresh_load_replaces_the_lists_and_opens_a_chat() {
    let (_dir, mut app, mut fake) = fixture_with_fake(history_fake(Vec::new()));
    let accounts = app.accounts[..1].to_vec();
    let convs = app.convs.clone();
    crate::tui::apply_load(&mut app, Response::Ok, Response::Ok);
    assert_eq!(app.accounts.len(), 2, "unexpected answers change nothing");
    crate::tui::apply_load(
        &mut app,
        Response::Accounts(accounts),
        Response::Conversations(convs.clone()),
    );
    assert_eq!((app.accounts.len(), app.convs.len()), (1, 3));
    assert!(
        app.status.alerts.is_empty(),
        "a connected account raises no alert"
    );
    assert_eq!(
        app.open,
        Some(conv("signal:alice")),
        "the open chat is fetched again"
    );
    assert!(app.timeline.messages.is_empty());
    // The daemon no longer lists the open chat (logged out meanwhile): it closes.
    app.sidebar_sel = 2;
    crate::tui::apply_load(
        &mut app,
        Response::Ok,
        Response::Conversations(convs[1..].to_vec()),
    );
    assert_eq!(app.convs.len(), 2);
    assert_eq!(app.sidebar_sel, 0, "the selection goes to the first chat");
    assert_eq!(app.open, Some(conv("imessage:chat1")), "which opens");
    app.open = None;
    app.sidebar_sel = 0;
    crate::tui::apply_load(&mut app, Response::Ok, Response::Ok);
    assert_eq!(
        app.open,
        Some(conv("imessage:chat1")),
        "else the first one opens"
    );
    app.open = None;
    app.convs.clear();
    crate::tui::apply_load(&mut app, Response::Ok, Response::Ok);
    assert_eq!(app.open, None);
    let failed = vec![Account {
        state: ConnState::Error("no access to Messages data".into()),
        ..app.accounts[0].clone()
    }];
    crate::tui::apply_load(&mut app, Response::Accounts(failed), Response::Ok);
    assert_eq!(
        app.status.text, "signal: no access to Messages data",
        "an earlier failure is shown"
    );
    fake.settle(&mut app).await;
    assert_eq!(
        fake.requests()
            .iter()
            .filter(|r| matches!(r, Request::History { .. }))
            .count(),
        4,
        "reopen, the first chat after the close, and the two explicit opens"
    );
}

// ---------------------------------------------------------------------------------------------
// The event loop against a daemon on a real socket

#[tokio::test]
async fn a_daemon_of_this_build_is_used_and_loads_everything() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let daemon = Running::start(&paths);
    let client = crate::tui::ensure_daemon(&paths).await.unwrap();
    let (tasks, mut rx) = Tasks::new(crate::tui::tasks::client_responder(Arc::new(client)));
    let (_dir, mut app) = fixture_with(tasks);
    app.open = None;
    crate::tui::start_load(&mut app);
    assert_eq!(app.status.text, crate::tui::events::CONNECTING);
    for _ in 0..2 {
        let msg = rx.recv().await.expect("an answer");
        handle_msg(&mut app, msg);
    }
    assert!(app.accounts.is_empty());
    assert_eq!(app.open, Some(conv("signal:alice")), "the only chat opens");
    assert_eq!(
        app.status.text, "",
        "the list is in, the connecting line goes"
    );

    app.tasks.request(Request::Hello, |res| {
        Some(Msg::Status(res.map_or("failed", |_| "answered").into()))
    });
    let answered = loop {
        if let Some(Msg::Status(s)) = rx.recv().await {
            break s;
        }
    };
    assert_eq!(answered, "answered");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the fake daemon can end first, and then nothing needs the stop"
    )]
    let _ = daemon.stop.send(true);
}

/// The event loop at `width` x 24 that connects through `connect`, fed with terminal events by
/// `drive`. Returns the result of the loop, the result of `drive` and the screen at its end.
async fn run_event_loop_with<F: Future>(
    paths: &Paths,
    width: u16,
    connect: impl Future<Output = Result<crate::tui::Connection>> + Send + 'static,
    drive: impl FnOnce(
        tokio::sync::mpsc::UnboundedSender<std::io::Result<crossterm::event::Event>>,
    ) -> F,
) -> (Result<()>, F::Output, String) {
    let (tasks, msg_rx) = Tasks::unconnected();
    let (_app_dir, mut app) = fixture_with(tasks);
    app.paths = paths.clone();
    app.open = None;
    let (key_tx, key_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
    let (result, driven) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(
            crate::tui::event_loop(
                &mut terminal,
                connect,
                msg_rx,
                app,
                move || key_rx,
                |_, _| Ok(Ok(String::new()))
            ),
            drive(key_tx)
        )
    })
    .await
    .expect("the loop ends");
    let screen: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect();
    (result, driven, screen)
}

/// A first connect that greets the daemon and then waits for `gate` before the subscribe: a
/// daemon that answers the subscribe late (a start, a store migration).
fn connect_after(
    paths: &Paths,
    gate: tokio::sync::oneshot::Receiver<()>,
) -> impl Future<Output = Result<crate::tui::Connection>> + Send + 'static {
    let paths = paths.clone();
    async move {
        let client = crate::tui::ensure_daemon(&paths).await?;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the test opens the gate or drops it, and both let the connect go on"
        )]
        let _ = gate.await;
        crate::tui::subscribed(client).await
    }
}

/// Wait (five seconds at most) until `daemon` saw a request that `wanted` accepts.
async fn until_seen(daemon: &Running, wanted: impl Fn(&Request) -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !daemon.seen().iter().any(&wanted) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the daemon is asked");
}

#[tokio::test]
async fn the_first_frame_draws_and_q_quits_before_the_daemon_answers_the_subscribe() {
    use crossterm::event::Event as CEvent;
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let daemon = Running::start(&paths);
    let (gate, gate_rx) = tokio::sync::oneshot::channel();
    let (result, (), screen) = run_event_loop_with(
        &paths,
        120,
        connect_after(&paths, gate_rx),
        async move |keys| {
            tokio::time::sleep(Duration::from_millis(200)).await;
            // No chat is loaded: other keys do nothing, `q` quits.
            for c in ['j', '?', ':'] {
                keys.send(Ok(CEvent::Key(key(KeyCode::Char(c))))).unwrap();
            }
            keys.send(Ok(CEvent::Key(key(KeyCode::Char('q'))))).unwrap();
            // The quit waits for the connect, so the subscribe can answer now.
            tokio::time::sleep(Duration::from_millis(100)).await;
            gate.send(()).unwrap();
        },
    )
    .await;
    result.unwrap();
    assert!(
        matches!(&daemon.seen()[..], [Request::Hello]),
        "nothing is loaded before the subscribe or after the quit: {:?}",
        daemon.seen()
    );
    assert!(screen.contains("Connecting to the daemon"), "{screen}");
    assert!(
        !screen.contains("any key closes"),
        "no help while connecting: {screen}"
    );
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the fake daemon can end first, and then nothing needs the stop"
    )]
    let _ = daemon.stop.send(true);
}

#[tokio::test]
async fn a_quit_while_connecting_waits_for_the_connect_to_end() {
    use crossterm::event::Event as CEvent;
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    // A connect that replaces an older daemon: it asked it to stop and starts the new one.
    let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done = Arc::clone(&ended);
    let connect = async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        anyhow::bail!("the new daemon did not greet")
    };
    let (result, (), screen) = run_event_loop_with(&paths, 120, connect, async move |keys| {
        keys.send(Ok(CEvent::Key(key(KeyCode::Char('q'))))).unwrap();
    })
    .await;
    result.unwrap();
    assert!(
        ended.load(std::sync::atomic::Ordering::SeqCst),
        "q returns only after the connect"
    );
    assert!(screen.contains("Connecting to the daemon"), "{screen}");
}

#[tokio::test]
async fn the_subscribe_answer_installs_the_client_and_starts_the_load() {
    use crossterm::event::Event as CEvent;
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let daemon = Running::start(&paths);
    let running = &daemon;
    let (gate, gate_rx) = tokio::sync::oneshot::channel();
    let (result, (), screen) = run_event_loop_with(
        &paths,
        120,
        connect_after(&paths, gate_rx),
        async move |keys| {
            tokio::time::sleep(Duration::from_millis(200)).await;
            gate.send(()).unwrap();
            // The list opens its first chat: its page is the last request of the load.
            until_seen(running, |r| matches!(r, Request::History { .. })).await;
            keys.send(Ok(CEvent::Key(key(KeyCode::Char('q'))))).unwrap();
        },
    )
    .await;
    result.unwrap();
    assert!(
        matches!(
            &daemon.seen()[..],
            [
                Request::Hello,
                Request::Accounts,
                Request::Conversations,
                Request::History { .. }
            ]
        ),
        "loaded, and the first chat opened: {:?}",
        daemon.seen()
    );
    assert!(!screen.contains("Connecting to the daemon"), "{screen}");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the fake daemon can end first, and then nothing needs the stop"
    )]
    let _ = daemon.stop.send(true);
}

/// A daemon of this build that greets and takes the subscribe, but never answers the load: a
/// daemon that migrates its store.
struct SlowLoad {
    seen: Arc<Mutex<Vec<Request>>>,
    pushes: tokio::sync::broadcast::Sender<Pushed>,
}

impl crate::ipc::server::Handler for SlowLoad {
    fn handle(
        &self,
        req: Request,
    ) -> std::pin::Pin<Box<dyn Future<Output = Response> + Send + '_>> {
        self.seen.lock().unwrap().push(req.clone());
        Box::pin(async move {
            if !matches!(req, Request::Hello) {
                std::future::pending::<()>().await;
            }
            Response::Hello {
                protocol: crate::ipc::PROTOCOL_VERSION,
                version: "test".into(),
                build: crate::ipc::build_id(),
                pid: 1,
            }
        })
    }

    fn subscribe(&self) -> tokio::sync::broadcast::Receiver<Pushed> {
        self.pushes.subscribe()
    }
}

#[tokio::test]
async fn keys_work_while_the_load_waits_for_the_daemon() {
    use crossterm::event::Event as CEvent;
    use interprocess::local_socket::traits::tokio::Listener as _;
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let mut listener = crate::ipc::server::bind(&paths.socket()).unwrap();
    listener.do_not_reclaim_name_on_drop();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (pushes, _) = tokio::sync::broadcast::channel(1);
    let handler = Arc::new(SlowLoad {
        seen: Arc::clone(&seen),
        pushes,
    });
    let (stop, stopped) = tokio::sync::watch::channel(false);
    tokio::spawn(crate::ipc::server::serve(listener, handler, stopped));
    let asked = Arc::clone(&seen);
    let connect = crate::tui::connect_first(paths.clone());
    let (result, (), screen) = run_event_loop_with(&paths, 120, connect, async move |keys| {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !asked
                .lock()
                .unwrap()
                .iter()
                .any(|r| matches!(r, Request::Conversations))
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the load asks");
        // The client is installed: `?` opens the help, and ctrl+c quits from it.
        keys.send(Ok(CEvent::Key(key(KeyCode::Char('?'))))).unwrap();
        keys.send(Ok(CEvent::Key(ctrl('c')))).unwrap();
    })
    .await;
    result.unwrap();
    assert!(
        matches!(
            &seen.lock().unwrap()[..],
            [Request::Hello, Request::Accounts, Request::Conversations]
        ),
        "{:?}",
        seen.lock().unwrap()
    );
    assert!(screen.contains("any key closes"), "{screen}");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the fake daemon can end first, and then nothing needs the stop"
    )]
    let _ = stop.send(true);
}

#[tokio::test]
async fn a_first_connect_that_fails_ends_the_loop_with_its_error() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let newer = Running::start_build(&paths, Some(format!("1-{}", u64::MAX)));
    let connect = crate::tui::connect_first(paths.clone());
    let (result, (), _) = run_event_loop_with(&paths, 120, connect, async |_keys| {}).await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "This schnattr is older than the daemon that runs. Start the newer schnattr, or stop the \
         daemon with `schnattr daemon stop`."
    );
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the fake daemon can end first, and then nothing needs the stop"
    )]
    let _ = newer.stop.send(true);
}

#[tokio::test]
async fn connecting_stays_until_the_list_comes_or_fails() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| anyhow::bail!("socket closed"));
    app.convs.clear();
    crate::tui::start_load(&mut app);
    let start = Instant::now();
    actions::expire_status(&mut app, start);
    actions::expire_status(
        &mut app,
        start + actions::STATUS_SHOWN_FOR + Duration::from_secs(1),
    );
    assert_eq!(app.status.text, crate::tui::events::CONNECTING);
    assert!(app.loading);

    fake.settle(&mut app).await;
    assert!(!app.loading, "a failed list ends the start-up");
    assert!(
        !app.conversations_refresh_pending,
        "the next reload can ask"
    );
    assert_eq!(
        app.status.alerts,
        [
            "Loading the accounts failed: socket closed",
            "Reload failed: socket closed"
        ]
    );
}

#[tokio::test]
async fn a_daemon_of_another_build_is_asked_to_shut_down() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let err = crate::tui::ensure_daemon(&paths).await.err().unwrap();
    assert_eq!(err.to_string(), "no daemon is started from tests");
    let old = Running::start_build(&paths, Some("an older build".into()));
    assert!(crate::tui::ensure_daemon(&paths).await.is_err());
    assert!(
        matches!(&old.seen()[..], [Request::Hello, Request::Shutdown]),
        "{:?}",
        old.seen()
    );
    let stranger = Running::start_build(&paths, None);
    assert!(crate::tui::ensure_daemon(&paths).await.is_err());
    assert!(
        matches!(&stranger.seen()[..], [Request::Hello]),
        "a stranger is left alone: {:?}",
        stranger.seen()
    );
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the fake daemon can end first, and then nothing needs the stop"
    )]
    let _ = stranger.stop.send(true);
}

#[tokio::test]
async fn the_event_loop_draws_handles_input_and_reconnects() {
    use crossterm::event::Event as CEvent;
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let first = Running::start(&paths);
    let at = &paths;
    let connect = crate::tui::connect_first(paths.clone());
    let (result, second, screen) = run_event_loop_with(&paths, 80, connect, async move |keys| {
        first.asked_for_conversations().await;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the test checks the screen, not the send"
        )]
        let _ = first.bcast.send(Pushed::Account(AccountPush {
            account: "signal".into(),
            push: Push::LoginRequired,
        }));
        keys.send(Ok(CEvent::FocusLost)).unwrap();
        keys.send(Ok(CEvent::Key(key(KeyCode::Char('?'))))).unwrap();
        // The daemon goes away. A few ticks find nobody, then a new one takes the socket.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the fake daemon can end first, and then nothing needs the stop"
        )]
        let _ = first.stop.send(true);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let second = Running::start(at);
        second.asked_for_conversations().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        keys.send(Ok(CEvent::Key(key(KeyCode::Esc)))).unwrap();
        keys.send(Ok(CEvent::Key(key(KeyCode::Char('q'))))).unwrap();
        second
    })
    .await;
    result.unwrap();
    assert!(
        matches!(&second.seen()[..2], [Request::Hello, Request::Accounts]),
        "the new daemon is greeted and asked for everything: {:?}",
        second.seen()
    );
    assert!(screen.contains("Reconnected to the daemon"), "{screen}");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the fake daemon can end first, and then nothing needs the stop"
    )]
    let _ = second.stop.send(true);
}

#[tokio::test]
async fn reconnect_returns_the_accounts_and_chats_of_a_running_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let daemon = Running::start(&paths);
    let done = crate::tui::reconnect(&paths).await.unwrap();
    let Response::Accounts(accounts) = done.accounts else {
        panic!("accounts expected");
    };
    let Response::Conversations(convs) = done.convs else {
        panic!("conversations expected");
    };
    assert!(accounts.is_empty());
    assert_eq!(convs.len(), 1);
    assert!(matches!(
        &daemon.seen()[..],
        [Request::Hello, Request::Accounts, Request::Conversations]
    ));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the fake daemon can end first, and then nothing needs the stop"
    )]
    let _ = daemon.stop.send(true);
}

/// The event loop against a daemon of this build on `paths`, fed with terminal events by
/// `drive`. Returns the result of the loop and the screen at its end.
async fn run_event_loop<F: Future>(
    paths: &Paths,
    drive: impl FnOnce(
        tokio::sync::mpsc::UnboundedSender<std::io::Result<crossterm::event::Event>>,
    ) -> F,
) -> (Result<()>, F::Output, String) {
    run_event_loop_with(paths, 120, crate::tui::connect_first(paths.clone()), drive).await
}

#[tokio::test]
async fn the_event_loop_quits_with_an_error_of_the_terminal_reader() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let daemon = Running::start(&paths);
    let running = &daemon;
    let (result, (), _) = run_event_loop(&paths, async move |keys| {
        running.asked_for_conversations().await;
        keys.send(Err(std::io::Error::other("tty gone"))).unwrap();
    })
    .await;
    let err = format!("{:#}", result.unwrap_err());
    assert_eq!(err, "Reading the terminal failed: tty gone");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the fake daemon can end first, and then nothing needs the stop"
    )]
    let _ = daemon.stop.send(true);
}

#[tokio::test]
async fn a_newer_daemon_is_left_alone_and_the_reconnects_stop() {
    use crossterm::event::Event as CEvent;
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let first = Running::start(&paths);
    let at = &paths;
    let (result, newer, screen) = run_event_loop(&paths, async move |keys| {
        first.asked_for_conversations().await;
        // `just install` in another tab: a newer TUI replaces our daemon with its own.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the fake daemon can end first, and then nothing needs the stop"
        )]
        let _ = first.stop.send(true);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let newer = Running::start_build(at, Some(format!("1-{}", u64::MAX)));
        // Many ticks: without the stop, each one tries again.
        tokio::time::sleep(Duration::from_millis(800)).await;
        keys.send(Ok(CEvent::Key(key(KeyCode::Char('q'))))).unwrap();
        newer
    })
    .await;
    result.unwrap();
    assert!(
        matches!(&newer.seen()[..], [Request::Hello]),
        "greeted once, never asked to shut down: {:?}",
        newer.seen()
    );
    assert!(screen.contains("A newer schnattr runs."), "{screen}");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the fake daemon can end first, and then nothing needs the stop"
    )]
    let _ = newer.stop.send(true);
}

#[tokio::test]
async fn the_newer_daemon_alert_comes_back_with_each_failed_request() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| anyhow::bail!("socket closed"));
    let newer = crate::tui::start::NewerDaemon.to_string();
    crate::tui::reconnect_failed(
        &mut app,
        &anyhow::Error::new(crate::tui::start::NewerDaemon),
    );
    assert!(app.tasks.newer_daemon());
    assert_eq!(
        app.status.alerts.last().map(String::as_str),
        Some(newer.as_str())
    );
    // Esc removes every alert, the newer daemon one included.
    while !app.status.alerts.is_empty() {
        app.status.dismiss();
    }
    actions::reload_conversations(&mut app);
    fake.settle(&mut app).await;
    assert_eq!(
        app.status.alerts,
        ["Reload failed: socket closed".to_owned(), newer]
    );
}

#[tokio::test]
async fn a_start_next_to_a_newer_daemon_names_the_way_out() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let newer = Running::start_build(&paths, Some(format!("1-{}", u64::MAX)));
    let err = crate::tui::connect_at_start(&paths).await.err().unwrap();
    assert_eq!(
        err.to_string(),
        "This schnattr is older than the daemon that runs. Start the newer schnattr, or stop the \
         daemon with `schnattr daemon stop`."
    );
    assert!(
        matches!(&newer.seen()[..], [Request::Hello]),
        "not asked to shut down: {:?}",
        newer.seen()
    );
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the fake daemon can end first, and then nothing needs the stop"
    )]
    let _ = newer.stop.send(true);
}

#[test]
fn a_focus_gain_sends_every_picture_again() {
    use crossterm::event::Event as CEvent;
    let (_dir, mut app) = fixture();
    let flushed = |app: &mut App| {
        render_buffer(app, 100, 30);
        let mut out = Vec::new();
        app.images.flush(&mut out).unwrap();
        String::from_utf8_lossy(&out).into_owned()
    };
    let first = flushed(&mut app);
    assert!(first.contains("a=T,"), "the first frame sends the pictures");
    assert!(
        flushed(&mut app).is_empty(),
        "the next frame keeps the placements and sends no pixels"
    );
    crate::tui::on_terminal_event(&mut app, CEvent::FocusGained);
    assert!(
        flushed(&mut app).contains("a=T,"),
        "after the focus gain, the pictures go out again"
    );
}
