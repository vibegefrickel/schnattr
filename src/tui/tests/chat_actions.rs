//! Actions against a fake daemon, the composer modes and the conversation toggles.

use super::*;

// ---------------------------------------------------------------------------------------------
// Actions against a fake daemon

#[tokio::test]
async fn opening_a_conversation_fetches_history_and_marks_it_read() {
    let page = vec![
        fixtures::message("h1", "imessage:chat1", 10, false, "first"),
        fixtures::message("h2", "imessage:chat1", 20, true, "second"),
    ];
    let (_dir, mut app, mut fake) = fixture_with_fake(history_fake(page));
    app.sidebar_sel = 1;
    actions::open_selected(&mut app);
    assert_eq!(app.open, Some(conv("imessage:chat1")));
    assert!(
        app.timeline.messages.is_empty(),
        "cleared until the page arrives"
    );
    assert_eq!(fake.settle(&mut app).await, 1);
    assert_eq!(
        app.timeline
            .messages
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        ["h1", "h2"]
    );
    assert_eq!(app.timeline.cursor, 1);
    assert!(
        app.timeline.oldest_reached,
        "the daemon said no more: the whole history"
    );
    fake.settle(&mut app).await;
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[0], Request::History { conv: c, before_ts: None, .. } if *c == conv("imessage:chat1")),
        "{reqs:?}"
    );
    assert!(
        matches!(&reqs[1], Request::MarkRead { conv: c, upto_ts: 20 } if *c == conv("imessage:chat1")),
        "{reqs:?}"
    );
}

#[tokio::test]
async fn send_composer_sends_the_trimmed_body_and_clears_the_composer() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.focus = Focus::Composer;
    compose::insert(&mut app, "  hello there \n");
    app.composer.reply_to = Some("m1".into());
    actions::send_composer(&mut app);
    assert_eq!(
        (app.composer.field.text(), app.composer.field.cursor()),
        ("", 0)
    );
    assert!(app.composer.reply_to.is_none());
    assert_eq!(fake.settle(&mut app).await, 1);
    assert_eq!(app.status.text, "Queued");
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [Request::SendText { conv: c, body, reply_to: Some(r) }]
            if *c == conv("signal:alice") && body == "hello there" && r == "m1"),
        "{reqs:?}"
    );
    actions::send_composer(&mut app);
    assert_eq!(fake.requests().len(), 1, "an empty composer sends nothing");
}

#[tokio::test]
async fn a_refused_send_gives_the_text_and_the_reply_target_back() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| anyhow::bail!("offline"));
    app.focus = Focus::Composer;
    compose::insert(&mut app, "hello");
    app.composer.reply_to = Some("m1".into());
    actions::send_composer(&mut app);
    assert_eq!(composer_state(&app), ("", None, 0));
    fake.settle(&mut app).await;
    assert_eq!(composer_state(&app), ("hello", Some("m1"), 5));
    assert_eq!(app.status.text, "Send failed: offline");

    // Typed since: the new text stays, and the error still shows.
    app.status.dismiss();
    actions::send_composer(&mut app);
    compose::insert(&mut app, "next");
    fake.settle(&mut app).await;
    assert_eq!(composer_state(&app), ("next", None, 4));
    assert_eq!(app.status.text, "Send failed: offline");

    // Another chat open: its composer is not touched.
    actions::send_composer(&mut app);
    app.open = Some(conv("imessage:chat1"));
    fake.settle(&mut app).await;
    assert_eq!(composer_state(&app), ("", None, 0));
}

#[tokio::test]
async fn a_refused_file_gives_the_reply_target_back() {
    let (dir, mut app, mut fake) = fixture_with_fake(|_| anyhow::bail!("offline"));
    let file = dir.path().join("photo.jpg");
    std::fs::write(&file, b"jpg").unwrap();
    compose::insert(&mut app, "draft");
    app.composer.reply_to = Some("m1".into());
    crate::tui::attach::send_files(&mut app, &conv("signal:alice"), vec![file.clone(), file]);
    assert_eq!(composer_state(&app), ("draft", None, 5));
    assert_eq!(fake.settle(&mut app).await, 2);
    assert_eq!(composer_state(&app), ("draft", Some("m1"), 5));
    assert_eq!(app.status.text, "Send failed: offline");
}

#[tokio::test]
async fn every_file_of_a_picker_batch_answers_the_reply_target() {
    let (dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let files = ["one.jpg", "two.jpg"].map(|name| dir.path().join(name));
    for file in &files {
        std::fs::write(file, b"jpg").unwrap();
    }
    app.composer.reply_to = Some("m1".into());
    crate::tui::attach::send_files(&mut app, &conv("signal:alice"), files.to_vec());
    assert_eq!(
        app.composer.reply_to, None,
        "the batch took the reply target"
    );
    assert_eq!(fake.settle(&mut app).await, 2);
    let sent: Vec<_> = fake
        .requests()
        .into_iter()
        .filter_map(|r| match r {
            Request::SendFile { path, reply_to, .. } => Some((path, reply_to)),
            _ => None,
        })
        .collect();
    assert_eq!(
        sent,
        files.map(|file| (file, Some("m1".to_owned()))),
        "both files go as replies, in the picked order"
    );
}

#[tokio::test]
async fn the_files_of_a_picker_batch_reach_the_daemon_in_their_order() {
    // The fake records a request when it answers, and it answers the first file late. The
    // second file is refused, and the third file goes all the same.
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&sent);
    let responder: Responder = Arc::new(move |req| {
        let log = Arc::clone(&log);
        Box::pin(async move {
            let Request::SendFile { path, .. } = req else {
                return Ok(Response::Ok);
            };
            if path.ends_with("one.jpg") {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let refused = path.ends_with("two.jpg");
            log.lock().unwrap().push(path);
            if refused {
                anyhow::bail!("too large");
            }
            Ok(Response::Ok)
        })
    });
    let (tasks, rx) = Tasks::new(responder);
    let (dir, mut app) = fixture_with(tasks);
    let mut fake = Fake {
        sent: Arc::default(),
        rx,
    };
    let files = ["one.jpg", "two.jpg", "three.jpg"].map(|name| dir.path().join(name));
    for file in &files {
        std::fs::write(file, b"jpg").unwrap();
    }
    crate::tui::attach::send_files(&mut app, &conv("signal:alice"), files.to_vec());
    let mut answers = 0;
    for _ in 0..10 {
        answers += fake.settle(&mut app).await;
        if answers == 3 {
            break;
        }
    }
    assert_eq!(answers, 3, "one answer per file");
    assert_eq!(*sent.lock().unwrap(), files, "the picked order");
    assert_eq!(
        app.status.alerts,
        ["Send failed: too large"],
        "the refused file has its own status line"
    );
}

#[tokio::test]
async fn a_failed_request_lands_in_the_status_line() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| anyhow::bail!("socket closed"));
    actions::reload_conversations(&mut app);
    assert_eq!(fake.settle(&mut app).await, 1);
    assert_eq!(app.status.text, "Reload failed: socket closed");
    assert!(
        matches!(fake.requests()[..], [Request::Conversations]),
        "{:?}",
        fake.requests()
    );
}

#[tokio::test]
async fn load_older_pages_before_the_first_message_once_at_a_time() {
    let older = vec![fixtures::message("m0", "signal:alice", 1, false, "older")];
    let (_dir, mut app, mut fake) = fixture_with_fake(history_fake(older));
    let first_ts = app.timeline.messages[0].ts;
    app.timeline.loading_older = true;
    actions::load_older(&mut app);
    assert!(
        fake.requests().is_empty(),
        "no second page while one is in flight"
    );
    app.timeline.loading_older = false;
    actions::load_older(&mut app);
    assert!(app.timeline.loading_older);
    assert_eq!(fake.settle(&mut app).await, 1);
    assert!(!app.timeline.loading_older);
    assert_eq!(app.timeline.messages[0].id, "m0");
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [Request::History { before_ts: Some(ts), .. }] if *ts == first_ts),
        "{reqs:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Composer modes and conversation toggles

#[tokio::test]
async fn attach_sends_an_existing_file_and_refuses_a_missing_one() {
    let (dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let file = dir.path().join("photo.jpg");
    std::fs::write(&file, b"jpg").unwrap();
    app.focus = Focus::Timeline;
    press(&mut app, "a");
    assert_eq!(
        (app.focus, &app.composer.mode),
        (Focus::Composer, &ComposerMode::Attach)
    );
    assert!(render(&mut app, 100, 30).contains("attach: path to a file"));

    press(&mut app, "~/surely-not-here.bin");
    handle_key(&mut app, key(KeyCode::Enter));
    assert!(fake.requests().is_empty(), "a missing file sends nothing");
    assert!(
        app.status.text.starts_with("Not a file: /") && !app.status.text.contains('~'),
        "the status shows the expanded path: {}",
        app.status.text
    );
    assert_eq!(app.composer.mode, ComposerMode::Attach, "still attaching");

    compose::paste(&mut app, &format!("{}\n", file.display()));
    assert_eq!(
        app.composer.field.text(),
        file.display().to_string(),
        "paste replaces"
    );
    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!(
        (app.focus, &app.composer.mode),
        (Focus::Timeline, &ComposerMode::Write)
    );
    fake.settle(&mut app).await;
    assert_eq!(app.status.text, "Queued");
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [Request::SendFile { conv: c, path, caption: None, reply_to: None, voice: false }]
            if *c == conv("signal:alice") && *path == file),
        "{reqs:?}"
    );
}

#[tokio::test]
async fn a_reply_target_outside_the_page_shows_and_both_attach_paths_answer_it() {
    let (dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let file = dir.path().join("photo.jpg");
    std::fs::write(&file, b"jpg").unwrap();
    app.drafts.conv = app.open.clone();
    app.drafts.saved = crate::model::Draft::of("caption", Some("old"));
    app.restore_draft();
    app.focus = Focus::Composer;
    assert!(render(&mut app, 100, 30).contains("replying to (not loaded)"));
    let files = |fake: &Fake| {
        fake.requests()
            .into_iter()
            .filter_map(|r| match r {
                Request::SendFile { reply_to, .. } => Some(reply_to),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    // Typed: attach mode puts the draft aside. The file answers its target all the same.
    app.focus = Focus::Timeline;
    press(&mut app, "a");
    compose::paste(&mut app, &file.display().to_string());
    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!(composer_state(&app), ("caption", None, 7), "the text stays");
    // The picker: the same.
    app.composer.reply_to = Some("old".into());
    crate::tui::attach::send_files(&mut app, &conv("signal:alice"), vec![file]);
    assert_eq!(composer_state(&app), ("caption", None, 7));
    fake.settle(&mut app).await;
    assert_eq!(files(&fake), [Some("old".into()), Some("old".into())]);
}

#[tokio::test]
async fn mute_toggles_the_selected_or_open_conversation() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 1;
    command(&mut app, "mute");
    app.convs[0].muted = true;
    app.focus = Focus::Timeline;
    command(&mut app, "mute");
    fake.settle(&mut app).await;
    assert_eq!(app.status.text, "unmuted");
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [
            Request::SetMuted { conv: a, muted: true },
            Request::SetMuted { conv: b, muted: false },
        ] if *a == conv("imessage:chat1") && *b == conv("signal:alice")),
        "{reqs:?}"
    );
    let s = render(&mut app, 100, 30);
    assert!(
        s.contains("\u{F0B79}  2 days ago") && s.contains("\u{F0581} │"),
        "the muted glyph at the right edge of the second row:\n{s}"
    );
    app.cfg.icons = crate::config::Icons::Text;
    assert!(render(&mut app, 100, 30).contains("(muted)"));
}

#[tokio::test]
async fn mute_on_a_network_without_one_says_so_and_changes_nothing() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::SetMuted { .. } => Err(anyhow::anyhow!(
            "daemon: {}",
            crate::adapters::common::CANNOT_MUTE
        )),
        _ => Ok(Response::Ok),
    });
    app.focus = Focus::Timeline;
    command(&mut app, "mute");
    fake.settle(&mut app).await;
    assert!(
        app.status.text.starts_with("Mute failed: ") && app.status.text.contains(":delete"),
        "{}",
        app.status.text
    );
    assert!(
        !app.convs.iter().any(|c| c.muted),
        "the row waits for the daemon"
    );
}

#[tokio::test]
async fn pin_toggles_the_selected_or_open_conversation() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 1;
    command(&mut app, "pin");
    app.convs[0].pinned = true;
    app.focus = Focus::Timeline;
    command(&mut app, "pin");
    fake.settle(&mut app).await;
    assert_eq!(app.status.text, "unpinned");
    // Text everywhere else: the composer types it.
    app.focus = Focus::Composer;
    press(&mut app, ":pin");
    assert_eq!(app.composer.field.text(), ":pin");
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [
            Request::SetPinned { conv: a, pinned: true },
            Request::SetPinned { conv: b, pinned: false },
        ] if *a == conv("imessage:chat1") && *b == conv("signal:alice")),
        "{reqs:?}"
    );
}

#[test]
fn pinned_chats_lead_the_list_on_every_tab() {
    let (_dir, mut app) = fixture();
    app.convs[1].pinned = true; // Family, imessage
    app.convs[1].last_activity = 1_600_000_000_000;
    app.convs[2].pinned = true; // the long signal group, newer than Family
    app.update_convs(|_| {});
    let titles = |app: &App| {
        app.sidebar_items()
            .iter()
            .map(|c| c.title.chars().take(6).collect::<String>())
            .collect::<Vec<_>>()
    };
    assert_eq!(titles(&app), ["Very l", "Family", "Alice "]);
    assert_eq!(app.sidebar_sel, 2, "selection follows the open chat");
    app.tab = Some(Network::Signal);
    app.update_convs(|_| {});
    assert_eq!(titles(&app), ["Very l", "Alice "]);
    app.tab = Some(Network::Imessage);
    app.update_convs(|_| {});
    assert_eq!(titles(&app), ["Family"]);
    // A newer unpinned chat stays below the pins.
    app.tab = None;
    app.update_convs(|convs| convs[2].last_activity = 1_900_000_000_000);
    assert_eq!(titles(&app), ["Very l", "Family", "Alice "]);
}

#[test]
fn pinned_marker_sits_before_the_muted_one_and_keeps_the_pill_on_the_edge() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    app.convs[0].pinned = true;
    app.convs[0].muted = true;
    let row = |s: &str, needle: &str| {
        s.lines()
            .find(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no row with {needle:?}:\n{s}"))
            .to_owned()
    };
    let s = render(&mut app, 100, 30);
    let alice = row(&s, "\u{F0403}");
    assert!(
        alice.contains("\u{F0B79}  2 days ago") && alice.contains("\u{F0403} \u{F0581} │"),
        "{alice}"
    );
    let name = row(&s, "Alice Example");
    assert!(name.contains(" 3 │"), "pill on the right edge: {name}");
    app.cfg.icons = crate::config::Icons::Text;
    let s = render(&mut app, 100, 30);
    let alice = row(&s, "(pinned)");
    assert!(
        alice.contains("signal  2 da… (pinned) (muted) │"),
        "the age gives way to the markers: {alice}"
    );
    // Narrow: the network gives way too, the markers and the pill stay.
    let s = render(&mut app, 60, 16);
    let alice = row(&s, "(pinned)");
    let name = row(&s, "Alice");
    assert!(
        alice.contains("(pinned) (muted) │") && name.contains(" 3 │"),
        "{alice}\n{name}"
    );
}

#[tokio::test]
async fn mark_all_read_reports_the_count() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::MarkAllRead { account: None } => Ok(Response::Count(7)),
        _ => anyhow::bail!("unexpected {req:?}"),
    });
    app.focus = Focus::Sidebar;
    command(&mut app, "read-all");
    assert_eq!(fake.settle(&mut app).await, 1);
    assert_eq!(app.status.text, "7 chats marked read");
}

#[test]
fn ctrl_a_attaches_from_the_composer_and_keeps_the_reply() {
    let (_dir, mut app) = fixture();
    let open = app.open.clone().expect("a chat is open");
    app.composer.picker = Some(vec!["yazi".into()]);
    app.composer.reply_to = Some("m1".into());
    app.focus = Focus::Composer;
    press(&mut app, "draft");
    handle_key(&mut app, ctrl('a'));
    assert_eq!(app.composer.pending_picker, Some(open));
    assert_eq!(
        app.composer.reply_to.as_deref(),
        Some("m1"),
        "the reply stays"
    );
    assert_eq!(app.composer.field.text(), "draft", "ctrl+a types no letter");
}

#[tokio::test]
async fn react_quick_pick_sends_and_toggles_our_own_reaction_off() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.focus = Focus::Timeline;
    app.timeline.cursor = 2;
    press(&mut app, "+");
    assert!(matches!(&app.composer.mode, ComposerMode::React { message_id } if message_id == "m3"));
    assert!(render(&mut app, 100, 30).contains("react: type an emoji"));
    press(&mut app, "5");
    assert_eq!(
        (app.focus, &app.composer.mode),
        (Focus::Timeline, &ComposerMode::Write)
    );
    // m1 already carries our ❤️: the same pick takes it back.
    app.timeline.cursor = 0;
    press(&mut app, "+5");
    // Anything typed is sent as is.
    app.timeline.cursor = 2;
    press(&mut app, "+🎉");
    handle_key(&mut app, key(KeyCode::Enter));
    fake.settle(&mut app).await;
    assert_eq!(app.status.text, "Reacted");
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [
            Request::React { message_id: a, emoji: e1, remove: false },
            Request::React { message_id: b, emoji: e2, remove: true },
            Request::React { message_id: c, emoji: e3, remove: false },
        ] if a == "m3" && e1 == "❤️" && b == "m1" && e2 == "❤️" && c == "m3" && e3 == "🎉"),
        "{reqs:?}"
    );
}

#[tokio::test]
async fn vote_prefills_our_pick_and_sends_the_typed_numbers() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.focus = Focus::Timeline;
    app.timeline.messages.push(poll_message("p1", true, false));
    app.timeline.cursor = app.timeline.messages.len() - 1;
    press(&mut app, "v");
    assert_eq!(app.mode(), crate::tui::app::Mode::Vote);
    assert_eq!(app.composer.field.text(), "3", "our vote is prefilled");
    let s = render(&mut app, 140, 30);
    assert!(
        s.contains(
            "vote, numbers: Lunch where?  enter votes, empty takes back  1 Pizza  2 Sushi  3 Tacos"
        ),
        "{s}"
    );
    // The hint has the width between the icons and the time. At 128 columns the last option
    // drops.
    let short = render(&mut app, 128, 30);
    assert!(
        short.contains("empty takes back  1 Pizza  2 Sushi") && !short.contains("3 Tacos"),
        "the last options drop first, the keys stay:\n{short}"
    );
    handle_key(&mut app, ctrl('u'));
    press(&mut app, "1, 3 1");
    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!(
        (app.focus, &app.composer.mode),
        (Focus::Timeline, &ComposerMode::Write)
    );
    fake.settle(&mut app).await;
    assert_eq!(app.status.text, "Voted");
    // An empty input takes our vote back.
    press(&mut app, "v");
    handle_key(&mut app, ctrl('u'));
    handle_key(&mut app, key(KeyCode::Enter));
    fake.settle(&mut app).await;
    assert_eq!(app.status.text, "Vote removed");
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [
            Request::Vote { message_id: a, options: first },
            Request::Vote { message_id: b, options: second },
        ] if a == "p1" && first == &[0, 2] && b == "p1" && second.is_empty()),
        "{reqs:?}"
    );
}

#[tokio::test]
async fn vote_refuses_what_the_daemon_would_refuse_and_reports_its_error() {
    let (_dir, mut app, mut fake) =
        fixture_with_fake(|_| Err(anyhow::anyhow!("daemon: the poll is closed")));
    app.focus = Focus::Timeline;
    press(&mut app, "v");
    assert_eq!(app.status.text, "Only polls take votes");
    assert_eq!(app.composer.mode, ComposerMode::Write);
    app.timeline
        .messages
        .push(poll_message("closed", false, true));
    app.timeline
        .messages
        .push(poll_message("single", false, false));
    app.timeline.cursor = app.timeline.messages.len() - 2;
    press(&mut app, "v");
    assert_eq!(app.status.text, "This poll is closed");
    assert_eq!(app.composer.mode, ComposerMode::Write);

    app.timeline.cursor += 1;
    press(&mut app, "v");
    assert!(render(&mut app, 120, 30).contains("vote, one number: Lunch where?"));
    handle_key(&mut app, ctrl('u'));
    press(&mut app, "4");
    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!(app.status.text, "No option 4: the options are 1–3");
    handle_key(&mut app, ctrl('u'));
    press(&mut app, "1 2");
    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!(app.status.text, "This poll takes one option");
    assert_eq!(
        app.mode(),
        crate::tui::app::Mode::Vote,
        "a typo keeps the mode"
    );
    assert!(fake.requests().is_empty());

    handle_key(&mut app, key(KeyCode::Esc));
    assert_eq!(app.composer.mode, ComposerMode::Write, "esc cancels");
    assert!(fake.requests().is_empty());

    press(&mut app, "v");
    handle_key(&mut app, key(KeyCode::Enter));
    fake.settle(&mut app).await;
    assert_eq!(app.status.text, "Vote failed: daemon: the poll is closed");

    // A push closes the poll while VOTE is open: enter ends the mode and sends nothing.
    let sent = fake.requests().len();
    press(&mut app, "v");
    let closed = poll_message("single", false, true);
    app.timeline.upsert_message(closed);
    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!(app.status.text, "This poll is closed");
    assert_eq!(app.composer.mode, ComposerMode::Write);
    assert_eq!(fake.requests().len(), sent);
}

#[tokio::test]
async fn edit_prefills_our_own_text_and_refuses_the_rest() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.focus = Focus::Timeline;
    app.timeline.cursor = 0;
    press(&mut app, "e");
    assert_eq!(app.focus, Focus::Timeline, "not ours");
    assert_eq!(app.status.text, "Only your own text messages can be edited");
    app.timeline.cursor = 1;
    press(&mut app, "e");
    assert!(matches!(&app.composer.mode, ComposerMode::Edit { message_id } if message_id == "m2"));
    assert_eq!(app.composer.field.text(), "reply with\nmultiple\nlines");
    assert_eq!(
        app.composer.field.cursor(),
        app.composer.field.text().len(),
        "cursor at the end"
    );
    // The refusal above still leads the bar. Without it, the hint has the room.
    app.status.dismiss();
    let s = render(&mut app, 100, 30);
    assert!(s.contains("edit message, enter saves"), "{s}");
    press(&mut app, " now");
    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!(
        (app.focus, &app.composer.mode),
        (Focus::Timeline, &ComposerMode::Write)
    );
    fake.settle(&mut app).await;
    assert_eq!(app.status.text, "Edited");
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [Request::Edit { message_id, body }]
            if message_id == "m2" && body == "reply with\nmultiple\nlines now"),
        "{reqs:?}"
    );
}

#[tokio::test]
async fn imessage_refuses_to_enter_edit_mode() {
    let (_dir, mut app, fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.open = Some(conv("imessage:chat1"));
    app.focus = Focus::Timeline;
    app.timeline.cursor = 1;
    press(&mut app, "e");
    assert_eq!(app.status.text, "This network cannot edit messages");
    assert_eq!(app.composer.mode, ComposerMode::Write);
    assert_eq!(app.composer.field.text(), "");
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn a_failed_edit_restores_the_mode_and_text() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::Edit { .. } => Err(anyhow::anyhow!("daemon refused")),
        _ => Ok(Response::Ok),
    });
    app.focus = Focus::Timeline;
    app.timeline.cursor = 1;
    press(&mut app, "e");
    handle_key(&mut app, ctrl('u'));
    press(&mut app, "replacement");
    handle_key(&mut app, key(KeyCode::Enter));
    fake.settle(&mut app).await;
    assert_eq!(app.status.text, "Edit failed: daemon refused");
    assert!(matches!(&app.composer.mode, ComposerMode::Edit { message_id } if message_id == "m2"));
    assert_eq!(app.composer.field.text(), "replacement");
    assert_eq!(app.focus, Focus::Composer);
}

#[tokio::test]
async fn a_failed_edit_stays_closed_after_timeline_navigation() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::Edit { .. } => Err(anyhow::anyhow!("daemon refused")),
        _ => Ok(Response::Ok),
    });
    app.focus = Focus::Timeline;
    app.timeline.cursor = 1;
    press(&mut app, "e");
    handle_key(&mut app, ctrl('u'));
    press(&mut app, "replacement");
    handle_key(&mut app, key(KeyCode::Enter));
    press(&mut app, "j");
    assert_eq!(app.timeline.cursor, 2);
    fake.settle(&mut app).await;
    assert_eq!(app.status.text, "Edit failed: daemon refused");
    assert_eq!(app.composer.mode, ComposerMode::Write);
    assert_eq!(app.composer.field.text(), "");
    assert_eq!(app.focus, Focus::Timeline);
}

#[tokio::test]
async fn delete_asks_first_and_y_confirms() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.focus = Focus::Timeline;
    app.timeline.cursor = 0;
    command(&mut app, "delete");
    assert_eq!(app.status.text, "Only your own messages can be deleted");
    app.timeline.cursor = 1;
    command(&mut app, "delete");
    assert_eq!(app.status.asks(), Some(&Ask::DeleteMessage("m2".into())));
    assert_eq!(app.status.text, "delete for everyone?");
    press(&mut app, "j");
    assert!(app.status.question.is_none());
    assert_eq!(
        app.timeline.cursor, 2,
        "the cancelling key still does its job"
    );
    assert!(fake.requests().is_empty());
    app.timeline.cursor = 1;
    command(&mut app, "delete");
    press(&mut app, "y");
    assert_eq!(fake.settle(&mut app).await, 1);
    assert_eq!(app.status.text, "Deleted");
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [Request::Delete { message_id }] if message_id == "m2"),
        "{reqs:?}"
    );
}

#[tokio::test]
async fn delete_of_an_unsent_message_asks_that_it_never_goes_out() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.focus = Focus::Timeline;
    let mut queued = fixtures::message(
        "signal:local:7",
        "signal:alice",
        1_700_300_000_000,
        true,
        "oops",
    );
    queued.delivery = Delivery::Pending;
    app.timeline.messages.push(queued);
    app.timeline.cursor = app.timeline.messages.len() - 1;
    command(&mut app, "delete");
    assert_eq!(
        app.status.asks(),
        Some(&Ask::DeleteUnsent("signal:local:7".into()))
    );
    assert_eq!(app.status.text, "delete the unsent message?");
    press(&mut app, "y");
    assert_eq!(fake.settle(&mut app).await, 1);
    assert_eq!(app.status.text, "Deleted before the send");
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [Request::Delete { message_id }] if message_id == "signal:local:7"),
        "{reqs:?}"
    );
}

#[test]
fn a_question_replaced_on_the_status_line_is_no_longer_armed() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    app.timeline.cursor = 1;
    // Replaced before the next key: `y` does not delete, it does what it always does.
    command(&mut app, "delete");
    app.status.alert("signal: connection lost");
    actions::drop_hidden_question(&mut app);
    assert!(
        app.status.question.is_none(),
        "an unshown question is dropped"
    );
    command(&mut app, "delete");
    assert_eq!(app.status.asks(), Some(&Ask::DeleteMessage("m2".into())));
    assert_eq!(app.status.text, "delete for everyone?");
    // Replaced, then the tick: dropped, and the notice expires as any other.
    app.status.notice("Queued");
    assert!(!actions::expire_status(&mut app, Instant::now()));
    assert!(app.status.question.is_none());
    assert_eq!(app.status.text, "Queued");
    // The same for `:block`. A push that renames the chat leaves the question armed, because
    // the text on screen is still the one that was asked.
    app.focus = Focus::Sidebar;
    command(&mut app, "block");
    assert!(matches!(app.status.asks(), Some(&Ask::Block(_))));
    actions::expire_status(&mut app, Instant::now());
    assert!(
        matches!(app.status.asks(), Some(&Ask::Block(_))),
        "still shown"
    );
    let selected = app.selected_id().unwrap();
    app.convs
        .iter_mut()
        .find(|c| c.id == selected)
        .unwrap()
        .title = "Renamed".into();
    actions::expire_status(&mut app, Instant::now());
    assert!(
        matches!(app.status.asks(), Some(&Ask::Block(_))),
        "a rename keeps the question that is on screen"
    );
    app.status.notice("Queued");
    actions::expire_status(&mut app, Instant::now());
    assert!(app.status.question.is_none());
}

#[test]
fn esc_leaves_every_mode_but_keeps_a_plain_draft() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    app.timeline.cursor = 1;
    for (enter, text) in [("a", "/tmp/x"), ("+", "🎉"), ("e", " more")] {
        press(&mut app, enter);
        assert_eq!(app.focus, Focus::Composer);
        assert_ne!(app.composer.mode, ComposerMode::Write);
        press(&mut app, text);
        handle_key(&mut app, key(KeyCode::Esc));
        assert_eq!(
            (app.focus, &app.composer.mode),
            (Focus::Timeline, &ComposerMode::Write)
        );
        assert_eq!(
            app.composer.field.text(),
            "",
            "{enter}: the mode's text goes with it"
        );
    }
    press(&mut app, "i");
    press(&mut app, "draft");
    handle_key(&mut app, key(KeyCode::Esc));
    assert_eq!(
        app.composer.field.text(),
        "draft",
        "a plain draft survives esc"
    );
}

#[test]
fn a_click_that_leaves_the_composer_ends_react_mode() {
    let (_dir, mut app) = fixture();
    render(&mut app, 100, 30);
    app.focus = Focus::Timeline;
    press(&mut app, "+");
    assert!(matches!(app.composer.mode, ComposerMode::React { .. }));
    let main = app.hits.main;
    mouse(&mut app, LEFT, (main.x + 5, main.y + 5));
    assert_eq!(app.focus, Focus::Timeline);
    assert_eq!(app.composer.mode, ComposerMode::Write);
    press(&mut app, "i");
    assert_eq!(app.mode(), crate::tui::app::Mode::Insert);
}
