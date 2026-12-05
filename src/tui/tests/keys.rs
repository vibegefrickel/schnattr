//! Key bindings per focus.

use super::*;

fn alt(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::ALT)
}

#[test]
fn timeline_keys_move_the_cursor_and_switch_focus() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    app.timeline.oldest_reached = true;
    app.timeline.cursor = 0;
    let moves = [
        (key(KeyCode::Char('j')), 1),
        (key(KeyCode::Down), 2),
        (key(KeyCode::Char('k')), 1),
        (key(KeyCode::Up), 0),
        (key(KeyCode::Up), 0),
        (ctrl('d'), 5),
        (key(KeyCode::Char('j')), 5),
        (ctrl('u'), 0),
        (key(KeyCode::Char('G')), 5),
        (key(KeyCode::Char('g')), 5),
        (key(KeyCode::Char('g')), 0),
        (key(KeyCode::Char('?')), 0),
    ];
    for (k, cursor) in moves {
        handle_key(&mut app, k);
        assert_eq!(app.timeline.cursor, cursor, "{k:?}");
    }
    assert!(app.show_help);
    handle_key(&mut app, key(KeyCode::Char('j')));
    assert!(!app.show_help, "any key closes the help");
    assert_eq!(app.timeline.cursor, 0, "and does nothing else");

    for back in [
        KeyCode::Esc,
        KeyCode::Tab,
        KeyCode::Char('h'),
        KeyCode::Left,
    ] {
        app.focus = Focus::Timeline;
        app.composer.reply_to = Some("m1".into());
        handle_key(&mut app, key(back));
        assert_eq!(
            (app.focus, app.composer.reply_to.as_deref()),
            (Focus::Sidebar, Some("m1")),
            "the reply target is part of the draft"
        );
    }
    app.composer.reply_to = None;
    app.focus = Focus::Timeline;
    handle_key(&mut app, key(KeyCode::Char('i')));
    assert_eq!(app.focus, Focus::Composer);
    app.focus = Focus::Timeline;
    app.timeline.cursor = 2;
    handle_key(&mut app, key(KeyCode::Char('r')));
    assert_eq!(
        (app.focus, app.composer.reply_to.as_deref()),
        (Focus::Composer, Some("m3"))
    );
    app.focus = Focus::Timeline;
    app.timeline.messages.clear();
    app.composer.reply_to = None;
    for k in ['r', '+', 'e', 'D', 'o', 's', 'y', 'z'] {
        handle_key(&mut app, key(KeyCode::Char(k)));
    }
    assert_eq!(
        app.focus,
        Focus::Timeline,
        "nothing selected, nothing to do"
    );
    assert!(app.composer.reply_to.is_none());
    handle_key(&mut app, ctrl('c'));
    assert!(app.quit);
}

#[tokio::test]
async fn retry_resends_only_failed_messages() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.focus = Focus::Timeline;
    app.timeline.cursor = 0;
    press(&mut app, "s");
    assert_eq!(app.status.text, "Only failed messages can be re-sent");
    app.timeline.cursor = 5;
    press(&mut app, "s");
    fake.settle(&mut app).await;
    assert_eq!(app.status.text, "Re-queued");
    assert!(
        matches!(&fake.requests()[..], [Request::Retry { message_id }] if message_id == "m6"),
        "{:?}",
        fake.requests()
    );
}

#[tokio::test]
async fn sidebar_keys_move_the_selection_and_open_chats() {
    let (_dir, mut app, _fake) = fixture_with_fake(history_fake(Vec::new()));
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 0;
    for (k, sel) in [
        (KeyCode::Down, 1),
        (KeyCode::Char('j'), 2),
        (KeyCode::Char('j'), 2),
        (KeyCode::Up, 1),
        (KeyCode::Char('k'), 0),
        (KeyCode::Char('k'), 0),
        (KeyCode::Char('G'), 2),
    ] {
        app.pending_open = None;
        handle_key(&mut app, key(k));
        assert_eq!(app.sidebar_sel, sel, "{k:?}");
        assert!(app.pending_open.is_some(), "{k:?} debounces the open");
    }
    app.pending_open = None;
    press(&mut app, "gg");
    assert_eq!(app.sidebar_sel, 0);
    assert!(app.pending_open.is_some(), "gg debounces the open");
    for k in [KeyCode::Tab, KeyCode::Char('l'), KeyCode::Right] {
        app.focus = Focus::Sidebar;
        app.sidebar_sel = 1;
        handle_key(&mut app, key(k));
        assert_eq!(app.focus, Focus::Timeline, "{k:?}");
        assert_eq!(app.open, Some(conv("imessage:chat1")));
    }
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 2;
    press(&mut app, "i");
    assert_eq!(app.focus, Focus::Composer);
    assert_eq!(app.open, Some(conv("signal:g:abcd")));

    app.focus = Focus::Sidebar;
    app.convs.clear();
    app.open = None;
    app.pending_open = None;
    for k in [
        KeyCode::Char('j'),
        KeyCode::Enter,
        KeyCode::Char('i'),
        KeyCode::Char('z'),
    ] {
        handle_key(&mut app, key(k));
    }
    assert_eq!(
        (app.focus, app.pending_open),
        (Focus::Sidebar, None),
        "no chats: nothing moves or opens"
    );
    press(&mut app, "q");
    assert!(app.quit);
}

#[tokio::test]
async fn shared_keys_reload_and_start_a_search() {
    let (_dir, mut app, _fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.focus = Focus::Timeline;
    command(&mut app, "reload");
    assert_eq!(app.status.text, "Reloading…");
    assert!(app.conversations_refresh_pending);
    press(&mut app, "/");
    assert_eq!(app.focus, Focus::Search);
    assert!(app.search.as_ref().is_some_and(|s| s.editing));
}

#[tokio::test]
async fn search_keys_edit_run_browse_and_jump() {
    let mut hit = fixtures::message("h9", "imessage:chat1", 5, false, "found it");
    hit.sender = "Bob".into();
    let results = vec![app_message("m2"), hit];
    let (_dir, mut app, mut fake) = fixture_with_fake(move |req| match req {
        Request::Search { .. } | Request::History { .. } => Ok(Response::Messages {
            messages: results.clone(),
            more: false,
        }),
        _ => Ok(Response::Ok),
    });
    app.focus = Focus::Timeline;
    press(&mut app, "/hellox");
    handle_key(&mut app, key(KeyCode::Backspace));
    assert_eq!(app.search.as_ref().unwrap().query.text(), "hello");
    handle_key(&mut app, ctrl('u'));
    handle_key(&mut app, ctrl('x'));
    handle_key(&mut app, key(KeyCode::Tab));
    assert_eq!(app.search.as_ref().unwrap().query.text(), "");
    press(&mut app, " ");
    handle_key(&mut app, key(KeyCode::Enter));
    assert!(app.search.is_none(), "a blank query closes the search");
    assert_eq!(app.focus, Focus::Timeline);

    press(&mut app, "/");
    handle_key(&mut app, key(KeyCode::Esc));
    assert!(app.search.is_none());

    press(&mut app, "/ found ");
    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!(app.status.text, "Searching…");
    fake.settle(&mut app).await;
    assert!(
        matches!(&fake.requests()[..], [Request::Search { query, limit: SEARCH_LIMIT, .. }] if query == "found"),
        "{:?}",
        fake.requests()
    );
    let sel = |app: &App| app.search.as_ref().unwrap().sel;
    for (k, want) in [
        (KeyCode::Char('j'), 1),
        (KeyCode::Down, 1),
        (KeyCode::Char('k'), 0),
        (KeyCode::Up, 0),
        (KeyCode::Char('z'), 0),
    ] {
        handle_key(&mut app, key(k));
        assert_eq!(sel(&app), want, "{k:?}");
    }
    for edit in ['/', 'i'] {
        app.search.as_mut().unwrap().editing = false;
        press(&mut app, &edit.to_string());
        assert!(app.search.as_ref().unwrap().editing);
    }
    // Editing again: ctrl+w cuts a word, a paste goes in on one line, esc goes back to the
    // results instead of closing them.
    handle_key(&mut app, ctrl('w'));
    crate::tui::on_terminal_event(
        &mut app,
        crossterm::event::Event::Paste("two\nlines".into()),
    );
    assert_eq!(
        app.search.as_ref().unwrap().query.text(),
        " two lines",
        "was \" found \""
    );
    handle_key(&mut app, key(KeyCode::Esc));
    let s = app.search.as_ref().unwrap();
    assert_eq!((s.editing, s.results.len()), (false, 2));
    app.search.as_mut().unwrap().query = "found".into();

    // A hit in the open chat moves the cursor there.
    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!((app.focus, app.timeline.cursor), (Focus::Timeline, 1));
    assert!(app.search.is_none());

    // A hit elsewhere opens that chat and lands on the message once its page arrives.
    app.search = Some(Search {
        query: "found".into(),
        results: vec![fixtures::message("h9", "imessage:chat1", 5, false, "x")],
        sel: 0,
        editing: false,
        asked: None,
        scope: SearchScope::All,
    });
    app.focus = Focus::Search;
    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!(app.open, Some(conv("imessage:chat1")));
    assert_eq!(app.timeline.jump_to.as_deref(), Some("h9"));
    fake.settle(&mut app).await;
    assert_eq!(
        (app.timeline.cursor, app.timeline.jump_to.as_deref()),
        (1, None)
    );

    for close in [KeyCode::Esc, KeyCode::Char('q')] {
        actions::start_search(&mut app);
        app.search.as_mut().unwrap().editing = false;
        handle_key(&mut app, key(close));
        assert!(app.search.is_none(), "{close:?}");
    }
    app.focus = Focus::Search;
    handle_key(&mut app, key(KeyCode::Char('j')));
    assert_eq!(
        app.focus,
        Focus::Sidebar,
        "no search state: back to the sidebar"
    );
}

/// A message of the fixture's open chat, by id.
fn app_message(id: &str) -> Message {
    fixtures::message(id, "signal:alice", 0, false, "")
}

#[test]
fn a_hit_in_a_chat_that_is_gone_only_reports() {
    let (_dir, mut app) = fixture();
    app.search = Some(Search {
        query: "x".into(),
        results: vec![fixtures::message("z", "signal:zed", 0, false, "x")],
        sel: 0,
        editing: false,
        asked: None,
        scope: SearchScope::All,
    });
    actions::jump_to_result(&mut app);
    assert_eq!(app.status.text, "Chat signal:zed is not listed any more");
    assert_eq!(app.open, Some(conv("signal:alice")));
    actions::jump_to_result(&mut app);
    app.open = None;
    actions::close_search(&mut app);
    assert_eq!(
        app.focus,
        Focus::Sidebar,
        "nothing open: back to the sidebar"
    );
}

#[test]
fn composer_keys_edit_and_ignore_other_control_keys() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    press(&mut app, "a1");
    handle_key(&mut app, alt(KeyCode::Enter));
    press(&mut app, "b");
    handle_key(&mut app, ctrl('x'));
    handle_key(&mut app, key(KeyCode::F(2)));
    assert_eq!(
        app.composer.field.text(),
        "a1\nb",
        "digits are text outside react mode"
    );
    handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    assert_eq!(
        app.composer.field.text(),
        "a1\nb\n",
        "shift+enter is a new line too"
    );
    app.focus = Focus::Timeline;
    handle_key(&mut app, alt(KeyCode::Enter));
    handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    assert_eq!(
        app.composer.field.text(),
        "a1\nb\n",
        "alt/shift+enter only in the composer"
    );
}

#[tokio::test]
async fn an_unlisted_chat_refuses_sends_before_the_request() {
    const GONE: &str =
        "This chat is gone on the network. Unpin it or clear the draft to let it go.";
    let (_dir, mut app, fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.convs[0].unlisted = true;
    app.open = Some(conv("signal:alice"));
    app.focus = Focus::Timeline;
    press(&mut app, "a");
    assert_eq!(app.status.text, GONE);
    assert_eq!(app.focus, Focus::Timeline, "no attach mode");
    press(&mut app, "itext");
    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!(app.status.text, GONE);
    assert_eq!(app.composer.field.text(), "text", "the draft stays");
    let s = render(&mut app, 100, 30);
    assert!(s.contains("This chat is gone on the network."), "{s}");
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn read_only_chats_refuse_sends_and_attachments() {
    let (_dir, mut app, fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.convs[1].can_send = false;
    app.open = Some(conv("imessage:chat1"));
    app.focus = Focus::Timeline;
    press(&mut app, "a");
    assert_eq!(app.status.text, "This chat is read-only");
    assert_eq!(app.focus, Focus::Timeline);
    press(&mut app, "itext");
    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!(app.status.text, "This chat is read-only");
    assert_eq!(app.composer.field.text(), "text", "the draft stays");
    // A path typed in a chat that can send, then a switch: attach mode stays, the send not.
    app.open = Some(conv("signal:alice"));
    app.focus = Focus::Timeline;
    press(&mut app, "a/etc/hosts");
    app.open = Some(conv("imessage:chat1"));
    app.focus = Focus::Composer;
    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!(app.status.text, "This chat is read-only");
    assert_eq!(app.composer.mode, ComposerMode::Attach);
    app.open = None;
    actions::send_composer(&mut app);
    actions::start_attach(&mut app);
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn empty_edits_reactions_and_paths_send_nothing() {
    let (_dir, mut app, fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.focus = Focus::Timeline;
    app.timeline.cursor = 1;
    press(&mut app, "e");
    handle_key(&mut app, ctrl('u'));
    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!(
        app.status.text,
        "An edit needs text. Use :delete to delete the message."
    );
    handle_key(&mut app, key(KeyCode::Esc));
    press(&mut app, "+ ");
    handle_key(&mut app, key(KeyCode::Enter));
    assert!(
        matches!(app.composer.mode, ComposerMode::React { .. }),
        "still reacting"
    );
    handle_key(&mut app, key(KeyCode::Esc));
    press(&mut app, "a ");
    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!(app.composer.mode, ComposerMode::Attach, "still attaching");
    app.open = None;
    compose::insert(&mut app, "/tmp");
    actions::submit_composer(&mut app);
    assert!(fake.requests().is_empty(), "{:?}", fake.requests());
}

#[test]
fn opening_another_chat_drops_a_reaction_but_keeps_a_path() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    press(&mut app, "+");
    app.sidebar_sel = 1;
    actions::open_selected(&mut app);
    assert_eq!(app.composer.mode, ComposerMode::Write);
    app.sidebar_sel = 0;
    actions::open_selected(&mut app);
    app.focus = Focus::Timeline;
    press(&mut app, "a~/x");
    app.sidebar_sel = 2;
    actions::open_selected(&mut app);
    assert_eq!(
        (&app.composer.mode, app.composer.field.text()),
        (&ComposerMode::Attach, "~/x")
    );
    actions::reopen(&mut app);
    assert_eq!(app.open, Some(conv("signal:g:abcd")));
    app.open = None;
    actions::reopen(&mut app);
    assert_eq!(app.open, None);
    app.convs.clear();
    actions::open_selected(&mut app);
    actions::load_older(&mut app);
    assert!(!app.timeline.loading_older, "nothing loaded, nothing older");
}

#[tokio::test]
async fn a_failed_older_page_reports_and_lets_k_ask_again() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| anyhow::bail!("gone"));
    app.timeline.oldest_reached = false;
    actions::load_older(&mut app);
    fake.settle(&mut app).await;
    assert!(!app.timeline.loading_older);
    assert!(!app.timeline.oldest_reached, "an error is not the start");
    assert_eq!(app.status.text, "History failed: gone");
    actions::load_older(&mut app);
    fake.settle(&mut app).await;
    assert_eq!(fake.requests().len(), 2, "the next `k` asks again");
}

#[tokio::test]
async fn open_attachment_downloads_then_opens_with_the_configured_command() {
    let (dir, mut app, mut fake) = fixture_with_fake({
        let path = std::path::PathBuf::from("/tmp/schnattr-test/invoice.pdf");
        move |req| match req {
            Request::Download { .. } => Ok(Response::Path(path.clone())),
            _ => Ok(Response::Ok),
        }
    });
    // A command that cannot exist: the attempt shows up in the status, nothing launches.
    let missing = dir.path().join("no-such-opener");
    let missing = missing.display().to_string();
    app.cfg
        .open
        .insert("application/pdf".into(), missing.clone());
    app.cfg.open.insert("image/*".into(), missing.clone());
    app.focus = Focus::Timeline;
    app.timeline.cursor = 2;
    press(&mut app, "o");
    assert_eq!(app.status.text, "Downloading invoice.pdf…");
    fake.settle(&mut app).await;
    assert!(
        app.status
            .text
            .starts_with(&format!("{missing} /tmp/schnattr-test/invoice.pdf: ")),
        "{}",
        app.status.text
    );
    assert!(
        matches!(&fake.requests()[..], [Request::Download { message_id, attachment_id }]
            if message_id == "m3" && attachment_id == "m3:a0"),
        "{:?}",
        fake.requests()
    );

    // Only a file on disk opens directly. A missing one downloads again.
    std::fs::write(dir.path().join("does-not-exist.png"), b"png").unwrap();
    app.timeline.cursor = 3;
    handle_key(&mut app, key(KeyCode::Enter));
    assert!(
        app.status.text.starts_with(&format!("{missing} "))
            && app.status.text.contains("does-not-exist.png"),
        "the local file opens directly: {}",
        app.status.text
    );
    for code in [KeyCode::Char('l'), KeyCode::Right] {
        app.status.text.clear();
        handle_key(&mut app, key(code));
        assert!(
            app.status.text.contains("does-not-exist.png"),
            "{code:?} opens like enter: {}",
            app.status.text
        );
        assert_eq!(app.focus, Focus::Timeline);
    }

    app.timeline.messages[2].attachments[0].remote_ref = None;
    app.timeline.cursor = 2;
    press(&mut app, "o");
    assert_eq!(app.status.text, "Attachment is not available");
    app.timeline.cursor = 0;
    app.status.text.clear();
    press(&mut app, "o");
    assert_eq!(app.status.text, "", "no attachment and no link");
}

#[test]
fn o_picks_the_opener_by_type_open_entry_and_gallery() {
    use crate::tui::actions::{Opening, opening, video_player};
    let message = |mimes: &[&str]| {
        let mut m = fixtures::message("m", "signal:alice", 1, false, "see https://example.org");
        for (i, mime) in mimes.iter().enumerate() {
            m.attachments.push(Attachment {
                remote_ref: Some("r".into()),
                ..Attachment::new(format!("m:a{i}"), *mime)
            });
        }
        m
    };
    let file = |index: usize, cmd: &str| {
        Some(Opening::File {
            index,
            cmd: cmd.into(),
        })
    };
    let gallery = |index: usize| {
        Some(Opening::Gallery {
            index,
            cmd: "gallery".into(),
        })
    };
    let mut cfg = Config::default();
    let quick_look = || Some(Opening::Pictures("qlmanage -p".into()));
    assert_eq!(opening(&cfg, true, &message(&["image/png"])), quick_look());
    assert_eq!(
        opening(&cfg, true, &message(&["video/mp4"])),
        file(0, video_player()),
        "without a gallery, a video plays: Quick Look ends with an exception on a video"
    );
    assert!(["mpv --force-window", "open"].contains(&video_player()));

    cfg.gallery = Some("gallery".into());
    for mime in ["application/pdf", "audio/ogg", "application/zip"] {
        assert_eq!(
            opening(&cfg, true, &message(&[mime])),
            file(0, "qlmanage -p"),
            "{mime}"
        );
    }
    assert_eq!(
        opening(
            &cfg,
            true,
            &message(&["application/pdf", "video/mp4", "image/png"])
        ),
        gallery(1),
        "the first picture or video"
    );
    // `o` opens outside schnattr: no gallery, also when the config names one.
    assert_eq!(opening(&cfg, false, &message(&["image/png"])), quick_look());
    assert_eq!(
        opening(&cfg, false, &message(&["video/mp4"])),
        file(0, video_player())
    );
    // A picture without a file and without a way to download it gives way to the next one.
    let mut gone = message(&["application/pdf", "image/png", "video/mp4"]);
    gone.attachments[1].remote_ref = None;
    gone.attachments[1].local_path = Some("/nonexistent/schnattr/gone.png".into());
    assert_eq!(opening(&cfg, true, &gone), gallery(2));
    gone.attachments[2].remote_ref = None;
    assert_eq!(
        opening(&cfg, true, &gone),
        file(0, "qlmanage -p"),
        "no picture or video is available: the first attachment"
    );
    assert_eq!(
        opening(&cfg, true, &message(&[])),
        Some(Opening::Link("https://example.org".into()))
    );
    let mut silent = message(&[]);
    silent.body = "no link".into();
    assert_eq!(opening(&cfg, true, &silent), None);

    cfg.open.insert("image/*".into(), "viewer".into());
    cfg.open.insert("image/gif".into(), "gifplayer".into());
    cfg.open.insert("application/pdf".into(), "reader".into());
    cfg.open.insert("video/*".into(), "player".into());
    let pictures = |cmd: &str| Some(Opening::Pictures(cmd.into()));
    assert_eq!(
        opening(&cfg, true, &message(&["image/png"])),
        pictures("viewer")
    );
    assert_eq!(
        opening(&cfg, true, &message(&["image/gif"])),
        pictures("gifplayer")
    );
    assert_eq!(
        opening(&cfg, true, &message(&["application/pdf"])),
        file(0, "reader")
    );
    assert_eq!(
        opening(&cfg, true, &message(&["video/mp4"])),
        file(0, "player")
    );
    assert_eq!(
        opening(&cfg, true, &message(&["image/svg+xml"])),
        file(0, "viewer"),
        "an svg is no picture"
    );
}

#[test]
fn the_arrows_move_the_cursor_in_the_finder() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    press(&mut app, "ffmly");
    let query = |app: &App| app.find.as_ref().unwrap().query.text().to_owned();
    for _ in 0..3 {
        handle_key(&mut app, key(KeyCode::Left));
    }
    press(&mut app, "a");
    handle_key(&mut app, key(KeyCode::Right));
    press(&mut app, "i");
    assert_eq!(query(&app), "family");
    assert_eq!(listed(&app), ["Family"]);
    // Ctrl+u clears the whole query, also with the cursor inside it.
    handle_key(&mut app, key(KeyCode::Left));
    handle_key(&mut app, ctrl('u'));
    assert_eq!(query(&app), "");
    assert!(
        app.find.is_some(),
        "only backspace on an empty query leaves the finder"
    );
}

#[test]
fn the_arrows_move_the_cursor_in_the_search_query() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    press(&mut app, "/wrld");
    for _ in 0..3 {
        handle_key(&mut app, key(KeyCode::Left));
    }
    press(&mut app, "o");
    handle_key(&mut app, key(KeyCode::Right));
    handle_key(&mut app, key(KeyCode::Delete));
    assert_eq!(app.search.as_ref().unwrap().query.text(), "word");
    assert!(app.search.as_ref().unwrap().editing);
}

/// Alt and a letter type the letter in a one-line input, as the terminal of a keyboard with
/// Option as Alt sends some letters. Alt-B and Alt-F stay the word moves.
#[test]
fn alt_and_a_letter_type_the_letter_in_the_command_line_the_finder_and_the_search() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    press(&mut app, ":");
    handle_key(&mut app, alt(KeyCode::Char('x')));
    assert_eq!(app.command.as_ref().unwrap().field.text(), "x");
    handle_key(&mut app, key(KeyCode::Esc));
    press(&mut app, "f");
    handle_key(&mut app, alt(KeyCode::Char('x')));
    assert_eq!(app.find.as_ref().unwrap().query.text(), "x");
    handle_key(&mut app, key(KeyCode::Esc));
    press(&mut app, "/");
    handle_key(&mut app, alt(KeyCode::Char('x')));
    assert_eq!(app.search.as_ref().unwrap().query.text(), "x");
}

#[test]
fn a_prefix_shows_its_keys_and_another_key_cancels_it() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    app.timeline.cursor = 2;
    press(&mut app, "g");
    assert!(render(&mut app, 100, 30).contains("g top"));
    press(&mut app, "j");
    assert_eq!(
        (app.prefix, app.timeline.cursor),
        (None, 2),
        "j cancels the prefix and does not move"
    );
    assert!(!render(&mut app, 100, 30).contains("g top"));
}

#[test]
fn a_key_that_another_branch_takes_still_ends_the_prefix() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    app.timeline.cursor = 0;
    press(&mut app, "g");
    handle_key(&mut app, ctrl('b'));
    assert_eq!(app.prefix, None);
    press(&mut app, "j");
    assert_eq!(app.timeline.cursor, 1, "j moves again");
}
