//! Drafts per chat.

use super::*;

#[tokio::test]
async fn switching_chats_saves_the_draft_left_and_restores_the_one_opened() {
    let (_dir, mut app, mut fake) = drafting();
    app.focus = Focus::Composer;
    press(&mut app, "see you");
    app.composer.reply_to = Some("m2".into());
    actions::click_conversation(&mut app, 1);
    assert_eq!(app.open, Some(conv("imessage:chat1")));
    assert_eq!(composer_state(&app), ("for the family", Some("m1"), 14));
    fake.settle(&mut app).await;
    assert_eq!(
        saved_drafts(&fake),
        [("signal:alice".into(), "see you".into(), Some("m2".into()))]
    );
    assert_eq!(
        app.convs[0].draft,
        Some(crate::model::Draft::of("see you", Some("m2"))),
        "the list has it before the daemon's push"
    );
    // Back again: Alice's draft returns. Family's draft is untouched, and the TUI does not send it.
    actions::click_conversation(&mut app, 0);
    assert_eq!(composer_state(&app), ("see you", Some("m2"), 7));
    fake.settle(&mut app).await;
    assert_eq!(saved_drafts(&fake).len(), 1);
    // A chat without a draft opens with an empty composer. The TUI drops the emptied one.
    app.convs[1].draft = None;
    compose::clear(&mut app);
    app.composer.reply_to = None;
    actions::click_conversation(&mut app, 1);
    assert_eq!(composer_state(&app), ("", None, 0));
    fake.settle(&mut app).await;
    assert_eq!(
        saved_drafts(&fake)[1],
        ("signal:alice".into(), String::new(), None)
    );
    assert_eq!(app.convs[0].draft, None);
}

#[tokio::test]
async fn every_way_to_another_chat_saves_and_restores_drafts() {
    use crate::tui::actions::OPEN_DEBOUNCE;
    type Path = (&'static str, fn(&mut App));
    let later = || Instant::now() + OPEN_DEBOUNCE;
    let paths: [Path; 6] = [
        ("list", |app| {
            app.focus = Focus::Sidebar;
            handle_key(app, key(KeyCode::Char('j')));
            actions::flush_pending_open(app, Instant::now() + OPEN_DEBOUNCE);
        }),
        ("click", |app| actions::click_conversation(app, 1)),
        ("u", |app| {
            app.focus = Focus::Timeline;
            press(app, "u");
        }),
        ("f", |app| {
            app.focus = Focus::Sidebar;
            press(app, "ffam");
            handle_key(app, key(KeyCode::Enter));
        }),
        ("search", |app| {
            searching(app);
            if let Some(s) = &mut app.search {
                s.sel = 1;
            }
            actions::jump_to_result(app);
        }),
        ("tab", |app| {
            actions::select_tab(app, Some(Network::Imessage));
            actions::flush_pending_open(app, Instant::now() + OPEN_DEBOUNCE);
        }),
    ];
    for (name, go) in paths {
        let (_dir, mut app, mut fake) = drafting();
        compose::insert(&mut app, "left behind");
        go(&mut app);
        actions::flush_pending_open(&mut app, later());
        let opened = app.open.clone().unwrap();
        let expected = app
            .convs
            .iter()
            .find(|c| c.id == opened)
            .and_then(|c| c.draft.clone())
            .unwrap_or_default();
        assert_ne!(opened, conv("signal:alice"), "{name}");
        assert_eq!(app.composer.field.text(), expected.body, "{name}");
        assert_eq!(app.composer.reply_to, expected.reply_to, "{name}");
        fake.settle(&mut app).await;
        assert_eq!(
            saved_drafts(&fake),
            [("signal:alice".into(), "left behind".into(), None)],
            "{name}"
        );
    }
}

#[tokio::test]
async fn a_reload_of_the_open_chat_keeps_the_composer() {
    let (_dir, mut app, mut fake) = drafting();
    compose::insert(&mut app, "typing");
    app.composer.reply_to = Some("m1".into());
    actions::reopen(&mut app);
    assert_eq!(composer_state(&app), ("typing", Some("m1"), 6));
    fake.settle(&mut app).await;
    assert!(saved_drafts(&fake).is_empty());
}

#[tokio::test]
async fn a_draft_saved_while_the_daemon_was_down_is_sent_again_after_the_reload() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let down = Arc::new(AtomicBool::new(true));
    let is_down = Arc::clone(&down);
    let (_dir, mut app, mut fake) = fixture_with_fake(move |req| match req {
        Request::SetDraft { .. } if is_down.load(Ordering::SeqCst) => {
            Err(anyhow::anyhow!("daemon gone"))
        }
        _ => Ok(Response::Ok),
    });
    app.drafts.conv = app.open.clone();
    let t0 = Instant::now();
    compose::insert(&mut app, "kept");
    crate::tui::drafts::flush(&mut app, t0);
    assert!(crate::tui::drafts::flush(
        &mut app,
        t0 + crate::tui::drafts::DRAFT_DEBOUNCE
    ));
    fake.settle(&mut app).await;
    assert!(
        app.status.text.contains("Saving the draft failed"),
        "{}",
        app.status.text
    );
    // Reconnected: the reloaded rows hold the daemon's old (no) draft.
    down.store(false, Ordering::SeqCst);
    let rows = app
        .convs
        .iter()
        .cloned()
        .map(|c| Conversation { draft: None, ..c })
        .collect();
    crate::tui::apply_load(&mut app, Response::Ok, Response::Conversations(rows));
    assert_eq!(
        app.convs[0].draft,
        Some(crate::model::Draft::of("kept", None))
    );
    fake.settle(&mut app).await;
    let alice = ("signal:alice".to_owned(), "kept".to_owned(), None);
    assert_eq!(saved_drafts(&fake), [alice.clone(), alice]);
    // Nothing new afterwards: a switch away and back restores it without another save.
    actions::click_conversation(&mut app, 1);
    actions::click_conversation(&mut app, 0);
    assert_eq!(composer_state(&app), ("kept", None, 4));
    fake.settle(&mut app).await;
    assert_eq!(saved_drafts(&fake).len(), 2);
}

#[tokio::test]
async fn a_draft_left_for_another_chat_while_the_daemon_was_down_survives_the_reload() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let down = Arc::new(AtomicBool::new(true));
    let is_down = Arc::clone(&down);
    let (_dir, mut app, mut fake) = fixture_with_fake(move |req| match req {
        Request::SetDraft { .. } if is_down.load(Ordering::SeqCst) => {
            Err(anyhow::anyhow!("daemon gone"))
        }
        _ => Ok(Response::Ok),
    });
    app.drafts.conv = app.open.clone();
    compose::insert(&mut app, "hello");
    actions::click_conversation(&mut app, 1);
    fake.settle(&mut app).await;
    assert!(app.status.text.contains("Saving the draft failed"));
    // Reconnected: the reloaded rows hold the daemon's old (no) draft.
    down.store(false, Ordering::SeqCst);
    let rows = app
        .convs
        .iter()
        .cloned()
        .map(|c| Conversation { draft: None, ..c })
        .collect();
    crate::tui::apply_load(&mut app, Response::Ok, Response::Conversations(rows));
    fake.settle(&mut app).await;
    let alice = ("signal:alice".to_owned(), "hello".to_owned(), None);
    assert_eq!(saved_drafts(&fake), [alice.clone(), alice]);
    assert!(app.drafts.unconfirmed.is_empty());
    let back = app
        .sidebar_items()
        .iter()
        .position(|c| c.id == conv("signal:alice"))
        .unwrap();
    actions::click_conversation(&mut app, back);
    assert_eq!(composer_state(&app), ("hello", None, 5));
}

#[tokio::test]
async fn sending_clears_the_draft_without_another_save() {
    let (_dir, mut app, mut fake) = drafting();
    app.convs[0].draft = Some(crate::model::Draft::of("hello", None));
    app.drafts.saved = crate::model::Draft::of("hello", None);
    app.restore_draft();
    actions::send_composer(&mut app);
    assert_eq!(app.convs[0].draft, None);
    assert!(!crate::tui::drafts::flush(&mut app, Instant::now()));
    fake.settle(&mut app).await;
    assert!(saved_drafts(&fake).is_empty(), "{:?}", fake.requests());
    assert!(
        fake.requests()
            .iter()
            .any(|r| matches!(r, Request::SendText { body, .. } if body == "hello"))
    );
}

#[tokio::test]
async fn a_text_send_waits_for_the_in_flight_draft_save_of_its_chat() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let log = Arc::clone(&sent);
    let save_started = Arc::clone(&started);
    let release_save = Arc::clone(&release);
    let responder: Responder = Arc::new(move |req| {
        let sent = Arc::clone(&log);
        let started = Arc::clone(&save_started);
        let release = Arc::clone(&release_save);
        Box::pin(async move {
            sent.lock().unwrap().push(req.clone());
            if matches!(req, Request::SetDraft { .. }) {
                started.notify_one();
                release.notified().await;
            }
            Ok(Response::Ok)
        })
    });
    let (tasks, rx) = Tasks::new(responder);
    let (_dir, mut app) = fixture_with(tasks);
    let mut fake = Fake { sent, rx };
    app.drafts.conv = app.open.clone();
    let t0 = Instant::now();
    compose::insert(&mut app, "hello");
    assert!(!crate::tui::drafts::flush(&mut app, t0));
    assert!(crate::tui::drafts::flush(
        &mut app,
        t0 + crate::tui::drafts::DRAFT_DEBOUNCE
    ));
    tokio::time::timeout(Duration::from_secs(1), started.notified())
        .await
        .unwrap();
    actions::send_composer(&mut app);
    tokio::task::yield_now().await;
    assert!(
        matches!(&fake.requests()[..], [Request::SetDraft { .. }]),
        "the send waits: {:?}",
        fake.requests()
    );
    release.notify_one();
    fake.settle(&mut app).await;
    assert!(
        matches!(&fake.requests()[..], [
            Request::SetDraft { body: draft, .. },
            Request::SendText { body: sent, .. },
        ] if draft == "hello" && sent == "hello"),
        "{:?}",
        fake.requests()
    );
}

#[tokio::test]
async fn typing_is_saved_once_it_rests_and_clearing_at_once() {
    use crate::tui::drafts::{DRAFT_DEBOUNCE, flush};
    let (_dir, mut app, mut fake) = drafting();
    app.focus = Focus::Composer;
    let t0 = Instant::now();
    press(&mut app, "hel");
    assert!(!flush(&mut app, t0));
    press(&mut app, "lo");
    assert!(
        !flush(&mut app, t0 + DRAFT_DEBOUNCE),
        "a change starts the wait again"
    );
    assert!(!flush(
        &mut app,
        t0 + DRAFT_DEBOUNCE + Duration::from_millis(900)
    ));
    assert!(flush(&mut app, t0 + 2 * DRAFT_DEBOUNCE));
    assert!(!flush(&mut app, t0 + 3 * DRAFT_DEBOUNCE), "saved already");
    // The tick does the same.
    press(&mut app, "!");
    assert!(!crate::tui::on_tick(&mut app, t0 + 4 * DRAFT_DEBOUNCE));
    assert!(
        crate::tui::on_tick(&mut app, t0 + 5 * DRAFT_DEBOUNCE),
        "the save redraws: the pencil shows at once"
    );
    // ctrl+u empties the composer: dropped on the next tick, no waiting.
    handle_key(&mut app, ctrl('u'));
    assert!(flush(&mut app, t0 + 5 * DRAFT_DEBOUNCE));
    fake.settle(&mut app).await;
    let alice = |body: &str| ("signal:alice".to_owned(), body.to_owned(), None);
    assert_eq!(
        saved_drafts(&fake),
        [alice("hello"), alice("hello!"), alice("")]
    );
}

#[tokio::test]
async fn a_mode_puts_the_draft_aside_and_gives_it_back() {
    let (_dir, mut app, mut fake) = drafting();
    compose::insert(&mut app, "half");
    app.composer.reply_to = Some("m1".into());
    app.focus = Focus::Timeline;
    app.timeline.cursor = 0;
    press(&mut app, "+");
    assert_eq!(composer_state(&app), ("", None, 0));
    press(&mut app, "1");
    assert_eq!(composer_state(&app), ("half", Some("m1"), 4));
    app.focus = Focus::Timeline;
    app.timeline.cursor = 1;
    press(&mut app, "e");
    assert_eq!(
        app.composer.mode,
        ComposerMode::Edit {
            message_id: "m2".into()
        }
    );
    handle_key(&mut app, key(KeyCode::Esc));
    assert_eq!(composer_state(&app), ("half", Some("m1"), 4));
    fake.settle(&mut app).await;
    assert_eq!(
        saved_drafts(&fake),
        [("signal:alice".into(), "half".into(), Some("m1".into()))],
        "saved once, when the first mode took the composer"
    );
    // A path to attach stays across a switch. The new chat's draft follows when it ends.
    app.focus = Focus::Timeline;
    press(&mut app, "a/tmp/x");
    actions::click_conversation(&mut app, 1);
    assert_eq!(
        (app.composer.field.text(), &app.composer.mode),
        ("/tmp/x", &ComposerMode::Attach)
    );
    app.focus = Focus::Composer;
    handle_key(&mut app, key(KeyCode::Esc));
    assert_eq!(composer_state(&app), ("for the family", Some("m1"), 14));
    fake.settle(&mut app).await;
    assert_eq!(saved_drafts(&fake).len(), 1, "nothing else changed");
}

#[tokio::test]
async fn a_removed_chat_takes_its_draft_along() {
    let (_dir, mut app, mut fake) = drafting();
    compose::insert(&mut app, "doomed");
    daemon_push(
        &mut app,
        "signal",
        Push::ConversationRemoved {
            conv: conv("signal:alice"),
        },
    );
    assert_eq!(composer_state(&app), ("", None, 0));
    actions::flush_pending_open(&mut app, Instant::now() + actions::OPEN_DEBOUNCE);
    let opened = app.open.clone().unwrap();
    let expected = app
        .convs
        .iter()
        .find(|c| c.id == opened)
        .unwrap()
        .draft
        .clone();
    assert_eq!(
        Some(app.composer.field.text().to_owned()),
        expected.map(|d| d.body)
    );
    fake.settle(&mut app).await;
    assert!(
        saved_drafts(&fake).is_empty(),
        "the daemon dropped it already"
    );
}

#[tokio::test]
async fn quitting_waits_for_the_last_draft() {
    let (_dir, mut app, mut fake) = drafting();
    compose::insert(&mut app, "until tomorrow");
    crate::tui::drafts::save_before_quit(&mut app).await;
    assert_eq!(
        saved_drafts(&fake),
        [("signal:alice".into(), "until tomorrow".into(), None)]
    );
    // The answer confirms the save, so it is not unconfirmed any more.
    fake.settle(&mut app).await;
    crate::tui::drafts::save_before_quit(&mut app).await;
    assert_eq!(saved_drafts(&fake).len(), 1, "nothing new to save");
}

#[tokio::test]
async fn quitting_sends_the_unconfirmed_drafts_of_other_chats_too() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let down = Arc::new(AtomicBool::new(true));
    let is_down = Arc::clone(&down);
    let (_dir, mut app, mut fake) = fixture_with_fake(move |req| match req {
        Request::SetDraft { .. } if is_down.load(Ordering::SeqCst) => {
            Err(anyhow::anyhow!("daemon gone"))
        }
        _ => Ok(Response::Ok),
    });
    app.drafts.conv = app.open.clone();
    compose::insert(&mut app, "hello");
    actions::click_conversation(&mut app, 1);
    fake.settle(&mut app).await;
    down.store(false, Ordering::SeqCst);
    compose::insert(&mut app, "bye");
    crate::tui::drafts::save_before_quit(&mut app).await;
    let mut saved = saved_drafts(&fake);
    saved.sort();
    let alice = ("signal:alice".to_owned(), "hello".to_owned(), None);
    let family = ("imessage:chat1".to_owned(), "bye".to_owned(), None);
    assert_eq!(saved, [family, alice.clone(), alice]);
}

#[tokio::test]
async fn the_event_loop_saves_the_draft_on_quit() {
    use crossterm::event::Event as CEvent;
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let daemon = Running::start(&paths);
    let (tasks, msg_rx) = Tasks::unconnected();
    let (_app_dir, mut app) = fixture_with(tasks);
    app.paths = paths.clone();
    app.open = None;
    let (key_tx, key_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let driver = async {
        daemon.asked_for_conversations().await;
        for c in "ibye".chars() {
            key_tx.send(Ok(CEvent::Key(key(KeyCode::Char(c))))).unwrap();
        }
        key_tx.send(Ok(CEvent::Key(ctrl('c')))).unwrap();
    };
    let (result, ()) = tokio::join!(
        crate::tui::event_loop(
            &mut terminal,
            crate::tui::connect_first(paths.clone()),
            msg_rx,
            app,
            move || key_rx,
            NO_LOAN
        ),
        driver
    );
    result.unwrap();
    assert!(
        daemon.seen().iter().any(|r| matches!(r,
            Request::SetDraft { conv, body, reply_to: None }
                if conv.to_string() == "signal:alice" && body == "bye")),
        "{:?}",
        daemon.seen()
    );
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the fake daemon can end first, and then nothing needs the stop"
    )]
    let _ = daemon.stop.send(true);
}

/// A writer that fails each write and flush once `gone` is set, as a closed terminal tab does.
struct ClosedTab(Arc<std::sync::atomic::AtomicBool>);

impl std::io::Write for ClosedTab {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.0.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("the terminal is gone"));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.write(&[]).map(drop)
    }
}

/// A draw that fails (the tab closed while a push or the editor came first) ends the loop with
/// the error, but the typed draft still reaches the daemon.
#[tokio::test]
async fn a_failed_draw_still_saves_the_draft() {
    use crossterm::event::Event as CEvent;
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let daemon = Running::start(&paths);
    let (tasks, msg_rx) = Tasks::unconnected();
    let (_app_dir, mut app) = fixture_with(tasks);
    app.paths = paths.clone();
    app.open = None;
    let (key_tx, key_rx) = tokio::sync::mpsc::unbounded_channel();
    let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let backend = crate::tui::backend::WideCells(ratatui::backend::CrosstermBackend::new(
        ClosedTab(Arc::clone(&gone)),
    ));
    let options = ratatui::TerminalOptions {
        viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 80, 24)),
    };
    let mut terminal = Terminal::with_options(backend, options).unwrap();
    let driver = async {
        daemon.asked_for_conversations().await;
        for c in "ibye".chars() {
            key_tx.send(Ok(CEvent::Key(key(KeyCode::Char(c))))).unwrap();
        }
        // `:pin` saves no draft, and its request shows that the loop took every key before it.
        key_tx.send(Ok(CEvent::Key(key(KeyCode::Esc)))).unwrap();
        for c in ":pin".chars() {
            key_tx.send(Ok(CEvent::Key(key(KeyCode::Char(c))))).unwrap();
        }
        key_tx.send(Ok(CEvent::Key(key(KeyCode::Enter)))).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !daemon
                .seen()
                .iter()
                .any(|r| matches!(r, Request::SetPinned { .. }))
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        gone.store(true, std::sync::atomic::Ordering::SeqCst);
    };
    let (result, ()) = tokio::join!(
        crate::tui::event_loop(
            &mut terminal,
            crate::tui::connect_first(paths.clone()),
            msg_rx,
            app,
            move || key_rx,
            NO_LOAN
        ),
        driver
    );
    result.unwrap_err();
    assert!(
        daemon.seen().iter().any(|r| matches!(r,
            Request::SetDraft { conv, body, reply_to: None }
                if conv.to_string() == "signal:alice" && body == "bye")),
        "{:?}",
        daemon.seen()
    );
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the fake daemon can end first, and then nothing needs the stop"
    )]
    let _ = daemon.stop.send(true);
}

/// A closed terminal tab sends SIGHUP. Without a handler, the process ends and loses the draft.
#[tokio::test]
async fn the_event_loop_saves_the_draft_on_a_hangup() {
    use crossterm::event::Event as CEvent;
    // The signal reaches every event loop of the process: only nextest gives this test its own.
    if std::env::var_os("NEXTEST").is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let daemon = Running::start(&paths);
    let (tasks, msg_rx) = Tasks::unconnected();
    let (_app_dir, mut app) = fixture_with(tasks);
    app.paths = paths.clone();
    app.open = None;
    let (key_tx, key_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let driver = async {
        daemon.asked_for_conversations().await;
        for c in "ibye".chars() {
            key_tx.send(Ok(CEvent::Key(key(KeyCode::Char(c))))).unwrap();
        }
        // `:pin` saves no draft, and its request shows that the loop took every key before it.
        key_tx.send(Ok(CEvent::Key(key(KeyCode::Esc)))).unwrap();
        for c in ":pin".chars() {
            key_tx.send(Ok(CEvent::Key(key(KeyCode::Char(c))))).unwrap();
        }
        key_tx.send(Ok(CEvent::Key(key(KeyCode::Enter)))).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !daemon
                .seen()
                .iter()
                .any(|r| matches!(r, Request::SetPinned { .. }))
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let status = std::process::Command::new("kill")
            .args(["-HUP", &std::process::id().to_string()])
            .status()
            .unwrap();
        assert!(status.success());
    };
    let (result, ()) = tokio::join!(
        crate::tui::event_loop(
            &mut terminal,
            crate::tui::connect_first(paths.clone()),
            msg_rx,
            app,
            move || key_rx,
            NO_LOAN
        ),
        driver
    );
    result.unwrap();
    assert!(
        daemon.seen().iter().any(|r| matches!(r,
            Request::SetDraft { conv, body, reply_to: None }
                if conv.to_string() == "signal:alice" && body == "bye")),
        "{:?}",
        daemon.seen()
    );
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the fake daemon can end first, and then nothing needs the stop"
    )]
    let _ = daemon.stop.send(true);
}

#[test]
fn the_draft_marker_leads_the_markers_and_keeps_the_pill_on_the_edge() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    app.convs[0].draft = Some(crate::model::Draft::of("x", None));
    let row = |s: &str, needle: &str| {
        s.lines()
            .find(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no row with {needle:?}:\n{s}"))
            .to_owned()
    };
    let s = render(&mut app, 100, 30);
    let alice = row(&s, "\u{F03EB}");
    let name = row(&s, "Alice Example");
    assert!(
        alice.contains("\u{F03EB} │") && name.contains(" 3 │"),
        "{alice}\n{name}"
    );
    app.convs[0].pinned = true;
    app.convs[0].muted = true;
    let s = render(&mut app, 100, 30);
    let alice = row(&s, "\u{F03EB}");
    assert!(alice.contains("\u{F03EB} \u{F0403} \u{F0581} │"), "{alice}");
    assert!(
        row(&s, "Alice Example").contains(" 3 │"),
        "pill on the right edge"
    );
    app.cfg.icons = crate::config::Icons::Text;
    let s = render(&mut app, 100, 30);
    let alice = row(&s, "(draft)");
    assert!(
        alice.contains("sign… (draft) (pinned) (muted) │"),
        "the network gives way to the markers: {alice}"
    );
    app.convs[0].pinned = false;
    let s = render(&mut app, 100, 30);
    let alice = row(&s, "(draft)");
    assert!(alice.contains("(draft) (muted) │"), "{alice}");
    let lines: Vec<&str> = s.lines().collect();
    let family = lines.iter().position(|l| l.contains("Family")).unwrap();
    assert!(
        !lines[family + 1].contains("(draft)"),
        "{}",
        lines[family + 1]
    );
}

#[test]
fn clearing_a_draft_keeps_the_selection_on_a_shown_row() {
    let (_dir, mut app) = fixture();
    let ghost = Conversation {
        draft: Some(crate::model::Draft {
            body: "hi".into(),
            reply_to: None,
        }),
        ..Conversation::new(
            "signal:ghost".parse().unwrap(),
            Network::Signal,
            ConvKind::Dm,
            "Ghost",
        )
    };
    let id = ghost.id.clone();
    app.update_convs(|convs| convs.push(ghost));
    app.tab = None;
    app.sidebar_sel = app.position_of(&id).unwrap();
    app.drafts.conv = Some(id);
    // An empty Signal contact leaves the list once its draft is gone.
    crate::tui::drafts::sent(&mut app);
    assert!(
        app.selected_conv().is_some(),
        "the selection is on a row that is shown"
    );
}

/// The Ctrl+G editor with a fake loan of the terminal: `run` says whether the child runs, and
/// the loan then fails with `error`.
fn edit_with_loan(app: &mut App, run: bool, error: &'static str) {
    app.composer.pending_editor = true;
    let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
    let mut lend = FailedLoan { run, error };
    crate::tui::editor::run_pending_with(app, &mut terminal, &mut lend, |text, _| {
        Ok(format!("{text} edited"))
    });
}

#[test]
fn a_failed_take_back_of_the_terminal_keeps_the_edited_draft_and_says_so() {
    let (_dir, mut app) = fixture();
    app.composer.field.set_text("draft".to_owned());
    edit_with_loan(&mut app, true, "no raw mode");
    assert_eq!(app.composer.field.text(), "draft edited");
    assert!(
        app.status.alert_line().contains("no raw mode"),
        "{}",
        app.status.alert_line()
    );
}

#[test]
fn a_failed_release_of_the_terminal_starts_no_editor_and_keeps_the_draft() {
    let (_dir, mut app) = fixture();
    app.composer.field.set_text("draft".to_owned());
    edit_with_loan(&mut app, false, "no cooked mode");
    assert_eq!(app.composer.field.text(), "draft");
    assert!(
        app.status.alert_line().contains("no cooked mode"),
        "{}",
        app.status.alert_line()
    );
}
