//! Odd daemon answers, guards and the small branches of the listings.

use super::*;

// ---------------------------------------------------------------------------------------------
// Odd daemon answers and helpers

#[tokio::test]
async fn unexpected_answers_change_nothing() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.sidebar_sel = 1;
    actions::open_selected(&mut app);
    actions::reload_conversations(&mut app);
    actions::run_search(&mut app, "x".into(), 5);
    actions::mark_all_read(&app);
    app.status.text.clear();
    app.timeline.messages = vec![fixtures::message("f", "imessage:chat1", 1, false, "")];
    app.timeline.messages[0].attachments.push(Attachment {
        remote_ref: Some("r".into()),
        ..Attachment::new("f:a0".into(), "application/zip")
    });
    actions::open_attachment(&mut app);
    assert_eq!(fake.settle(&mut app).await, 0, "no message for any of them");
    assert_eq!(app.timeline.messages.len(), 1);
    assert_eq!(app.status.text, "Downloading application/zip…");
    assert_eq!(fake.requests().len(), 5);
}

#[test]
fn links_and_launches() {
    use crate::tui::actions::{first_link, launch};
    use std::os::unix::fs::PermissionsExt as _;
    assert_eq!(
        first_link("see https://example.org and http://x.y"),
        Some("https://example.org")
    );
    assert_eq!(first_link("ftp://nope www.example.org"), None);
    assert_eq!(
        first_link("read https://example.org/a,b, then"),
        Some("https://example.org/a,b"),
        "the comma of the sentence is not part of the link"
    );
    assert_eq!(
        first_link("(see https://example.org/x?q=1)."),
        Some("https://example.org/x?q=1")
    );
    assert_eq!(
        first_link("https://en.wikipedia.org/wiki/Heat_(film)"),
        Some("https://en.wikipedia.org/wiki/Heat_(film)"),
        "a bracket that the link opens stays"
    );
    assert_eq!(launch("true", &["arg", "two"]), "true arg two");
    assert!(launch("/nonexistent/opener", &["arg"]).starts_with("/nonexistent/opener arg: "));
    assert_eq!(
        launch("true --force-window=immediate", &["a.m4a"]),
        "true --force-window=immediate a.m4a",
        "an opener can carry its own arguments"
    );
    // The arguments of the opener come before the file.
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("argv");
    let script = dir.path().join("opener");
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho \"$@\" > {}\n", out.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    launch(&format!("{} --flag", script.display()), &["file"]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !out.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "--flag file\n");
}

#[tokio::test]
async fn a_new_responder_takes_over_every_later_request() {
    let mut tasks = Tasks::detached();
    tasks.request(Request::Accounts, |_| None);
    let (fresh, fake) = fake_tasks(|_| Ok(Response::Ok));
    let responder: Responder = {
        let fresh = Arc::new(fresh);
        Arc::new(move |req| {
            fresh.request(req, |_| None);
            Box::pin(std::future::ready(Ok(Response::Ok)))
        })
    };
    tasks.set_responder(responder);
    tasks.request(Request::Conversations, |_| None);
    assert!(
        matches!(&fake.requests()[..], [Request::Conversations]),
        "{:?}",
        fake.requests()
    );
}

#[tokio::test]
async fn block_asks_only_in_the_sidebar() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::Block { conv } if conv.account == "signal" => {
            Ok(Response::Blocked { on_network: true })
        }
        Request::Block { .. } => Ok(Response::Blocked { on_network: false }),
        _ => anyhow::bail!("unexpected {req:?}"),
    });
    app.focus = Focus::Timeline;
    command(&mut app, "block");
    assert!(app.status.question.is_none(), "only the sidebar blocks");

    app.focus = Focus::Sidebar;
    app.sidebar_sel = 0;
    let first = app.sidebar_items()[0].clone();
    command(&mut app, "block");
    assert_eq!(app.status.asks(), Some(&Ask::Block(first.id.clone())));
    assert_eq!(
        app.status.text,
        format!("report {} as spam, block and delete it? y/n", first.title)
    );
    press(&mut app, "j");
    assert!(app.status.question.is_none());
    assert_eq!(app.status.text, "block cancelled");
    assert_eq!(app.sidebar_sel, 1, "the cancelling key still does its job");
    assert!(fake.requests().is_empty());

    for sel in 0..app.sidebar_items().len() {
        app.sidebar_sel = sel;
        let target = app.sidebar_items()[sel].id.clone();
        command(&mut app, "block");
        press(&mut app, "y");
        assert_eq!(fake.settle(&mut app).await, 1);
        let expected = if target.account == "signal" {
            "Reported, blocked and deleted"
        } else {
            "The network did not block the chat. The chat is hidden here only."
        };
        assert_eq!(app.status.text, expected, "{target}");
    }
    let reqs = fake.requests();
    assert_eq!(reqs.len(), app.sidebar_items().len(), "{reqs:?}");
    assert!(
        reqs.iter()
            .zip(app.sidebar_items())
            .all(|(r, c)| matches!(r, Request::Block { conv } if *conv == c.id)),
        "{reqs:?}"
    );
}

#[tokio::test]
async fn delete_chat_asks_in_the_sidebar_and_says_what_the_network_did() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::DeleteConversation { conv } if conv.account == "signal" => {
            Ok(Response::ConversationDeleted {
                network: NetworkDelete::Done,
            })
        }
        Request::DeleteConversation { .. } => Ok(Response::ConversationDeleted {
            network: NetworkDelete::Unsupported,
        }),
        _ => anyhow::bail!("unexpected {req:?}"),
    });
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 0;
    let first = app.sidebar_items()[0].clone();
    command(&mut app, "delete");
    assert_eq!(
        app.status.asks(),
        Some(&Ask::DeleteConversation(first.id.clone())),
        "not the message delete"
    );
    assert_eq!(
        app.status.text,
        format!("delete {} for you? y/n", first.title)
    );
    press(&mut app, "j");
    assert!(app.status.question.is_none());
    assert_eq!(app.status.text, "delete cancelled");
    assert!(fake.requests().is_empty());

    for sel in 0..app.sidebar_items().len() {
        app.sidebar_sel = sel;
        let target = app.sidebar_items()[sel].id.clone();
        command(&mut app, "delete");
        press(&mut app, "y");
        if !app.sidebar_items()[sel].network.can_delete_chats() {
            assert!(
                app.status.question.is_none(),
                "{target}: nothing to confirm"
            );
            assert_eq!(
                app.status.text,
                crate::model::CANNOT_DELETE_CHATS,
                "{target}"
            );
            continue;
        }
        assert_eq!(fake.settle(&mut app).await, 1);
        let expected = if target.account == "signal" {
            "Chat deleted, here and on signal".to_owned()
        } else {
            format!(
                "Chat deleted here only. The network of {} cannot delete it, so your other devices keep it.",
                target.account
            )
        };
        assert_eq!(app.status.text, expected, "{target}");
    }
    let deletable = app
        .sidebar_items()
        .into_iter()
        .filter(|c| c.network.can_delete_chats());
    assert!(
        fake.requests()
            .iter()
            .zip(deletable)
            .all(|(r, c)| matches!(r, Request::DeleteConversation { conv } if *conv == c.id)),
    );
}

#[tokio::test]
async fn a_chat_deleted_here_but_not_on_the_network_stays_as_an_alert() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| {
        Ok(Response::ConversationDeleted {
            network: NetworkDelete::Failed("not linked".into()),
        })
    });
    app.focus = Focus::Sidebar;
    command(&mut app, "delete");
    press(&mut app, "y");
    assert_eq!(fake.settle(&mut app).await, 1);
    assert!(app.status.alerts_shown(), "{}", app.status.text);
    assert!(
        app.status.text.contains("Chat deleted here, but not on")
            && app.status.text.contains("not linked"),
        "{}",
        app.status.text
    );
}

#[tokio::test]
async fn a_refused_block_is_reported() {
    let (_dir, mut app, mut fake) =
        fixture_with_fake(|_| anyhow::bail!("telegram block: FLOOD_WAIT"));
    app.focus = Focus::Sidebar;
    command(&mut app, "block");
    press(&mut app, "y");
    assert_eq!(fake.settle(&mut app).await, 1);
    assert!(
        app.status.text.contains("FLOOD_WAIT"),
        "{}",
        app.status.text
    );
}

// ---------------------------------------------------------------------------------------------
// Coverage of the small branches: answers, guards and listings

#[tokio::test]
async fn a_chat_delete_says_when_the_network_cannot_or_takes_longer() {
    for (network, expected) in [
        (
            NetworkDelete::Unsupported,
            "Chat deleted here only. The network of signal cannot delete it, so your other devices keep it.",
        ),
        (
            NetworkDelete::Pending,
            "Chat deleted here. The network of signal takes longer, and the daemon finishes it in the background.",
        ),
    ] {
        let (_dir, mut app, mut fake) = fixture_with_fake(move |_| {
            Ok(Response::ConversationDeleted {
                network: network.clone(),
            })
        });
        app.focus = Focus::Sidebar;
        app.sidebar_sel = 0;
        command(&mut app, "delete");
        press(&mut app, "y");
        assert_eq!(fake.settle(&mut app).await, 1);
        assert_eq!(app.status.text, expected);
    }
}

#[tokio::test]
async fn a_slow_block_says_it_finishes_in_the_background_and_odd_answers_say_nothing() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Blocking));
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 0;
    command(&mut app, "block");
    press(&mut app, "y");
    assert_eq!(fake.settle(&mut app).await, 1);
    assert!(
        app.status
            .text
            .starts_with("Blocking takes longer than usual"),
        "{}",
        app.status.text
    );

    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 0;
    command(&mut app, "block");
    press(&mut app, "y");
    command(&mut app, "delete");
    press(&mut app, "y");
    assert_eq!(fake.settle(&mut app).await, 0, "no message for either");
    assert_eq!(fake.requests().len(), 2);
}

#[test]
fn selecting_the_current_tab_or_a_hidden_chat_changes_nothing() {
    let (_dir, mut app) = fixture();
    app.tab = Some(Network::Signal);
    app.sidebar_sel = 1;
    actions::select_tab(&mut app, Some(Network::Signal));
    assert_eq!(app.sidebar_sel, 1, "the same tab is not left and entered");
    assert!(app.tab_selection.is_empty());
    assert!(app.pending_open.is_none());

    // A Signal contact without a message is in the data but not in the list.
    let ghost = Conversation::new(
        conv("signal:ghost"),
        Network::Signal,
        ConvKind::Dm,
        "Ghost Contact",
    );
    app.update_convs(|convs| convs.push(ghost));
    assert!(app.position_of(&conv("signal:ghost")).is_none());
    assert!(!actions::select_conv_anywhere(
        &mut app,
        &conv("signal:ghost")
    ));
    assert!(!actions::select_conv_anywhere(
        &mut app,
        &conv("signal:unknown")
    ));
    assert_eq!(app.sidebar_sel, 1);
}

#[tokio::test]
async fn the_command_line_does_nothing_when_it_is_not_open() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::MarkAllRead { account: None } => Ok(Response::Count(3)),
        _ => anyhow::bail!("unexpected {req:?}"),
    });
    app.status.text = "untouched".into();
    actions::complete_command(&mut app);
    actions::run_command(&mut app);
    assert!(app.command.is_none());
    assert_eq!(app.status.text, "untouched");

    app.focus = Focus::Sidebar;
    press(&mut app, ":read-all");
    handle_key(&mut app, key(KeyCode::Enter));
    assert!(app.command.is_none(), "the line closes");
    assert_eq!(fake.settle(&mut app).await, 1);
    assert_eq!(app.status.text, "3 chats marked read");
    assert!(matches!(
        &fake.requests()[..],
        [Request::MarkAllRead { account: None }]
    ));
}

#[test]
fn keys_without_a_meaning_leave_the_command_line_and_the_finder_alone() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    press(&mut app, ":pi");
    handle_key(&mut app, key(KeyCode::F(5)));
    handle_key(&mut app, ctrl('x'));
    assert_eq!(app.command.as_ref().map(|c| c.text.as_str()), Some("pi"));
    handle_key(&mut app, key(KeyCode::Esc));

    press(&mut app, "fal");
    handle_key(&mut app, key(KeyCode::F(5)));
    handle_key(&mut app, ctrl('x'));
    assert_eq!(app.find.as_ref().map(|f| f.query.as_str()), Some("al"));
}

#[test]
fn the_finder_folds_every_accent_it_knows_and_has_nothing_to_close_or_open_when_idle() {
    use crate::tui::find::fold;
    assert_eq!(fold("àáâãäåāăą"), "aaaaaaaaa");
    assert_eq!(fold("çćč ďđð èéêëēėęě ğ"), "ccc ddd eeeeeeee g");
    assert_eq!(fold("ìíîïīįı łľĺ ñńň"), "iiiiiii lll nnn");
    assert_eq!(fold("òóôõöøōő œ ŕř śšşș"), "oooooooo oe rr ssss");
    assert_eq!(fold("ťţț ùúûüūůűų ýÿ źżž"), "ttt uuuuuuuu yy zzz");
    assert_eq!(fold("Æ ß œ"), "ae ss oe");

    let (_dir, mut app) = fixture();
    app.sidebar_sel = 1;
    let focus = app.focus;
    crate::tui::find::close(&mut app);
    assert_eq!((app.sidebar_sel, app.focus), (1, focus));

    // Nothing listed, nothing to open.
    app.update_convs(Vec::clear);
    press(&mut app, "fzzz");
    crate::tui::find::open(&mut app);
    assert!(app.find.is_some(), "still finding");
    assert!(app.selected_conv().is_none());
}

#[tokio::test]
async fn a_merge_leaves_a_search_without_hits_of_the_merged_chat_alone() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(empty_page()));
    let hit = fixtures::message("imessage:chat1:1", "imessage:chat1", 5, false, "hit");
    app.search = Some(Search {
        query: "hit".into(),
        results: vec![hit],
        sel: 0,
        editing: false,
        asked: None,
        scope: SearchScope::Conversation(conv("imessage:chat1")),
    });
    merge_alice(&mut app, None);
    fake.settle(&mut app).await;
    let search = app.search.as_ref().unwrap();
    assert_eq!(search.results.len(), 1);
    assert_eq!(
        search.scope,
        SearchScope::Conversation(conv("imessage:chat1"))
    );
    assert!(
        !fake
            .requests()
            .iter()
            .any(|r| matches!(r, Request::Search { .. })),
        "{:?}",
        fake.requests()
    );
}

#[tokio::test]
async fn loading_newer_needs_an_open_chat_and_a_page_for_an_answer() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.timeline.newest_reached = false;
    app.open = None;
    actions::load_newer(&mut app);
    assert!(!app.timeline.loading_newer, "no chat, no request");
    assert!(fake.requests().is_empty());

    app.open = Some(conv("signal:alice"));
    actions::load_newer(&mut app);
    assert!(app.timeline.loading_newer);
    fake.settle(&mut app).await;
    assert!(!app.timeline.loading_newer, "an odd answer ends the wait");
    assert_eq!(fake.requests().len(), 1);
}

#[tokio::test]
async fn an_odd_answer_to_a_picture_download_opens_no_viewer() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.timeline.messages = vec![fixtures::message("p", "signal:alice", 1, false, "")];
    app.timeline.messages[0].attachments.push(Attachment {
        remote_ref: Some("r".into()),
        ..Attachment::new("p:a0".into(), "image/png")
    });
    app.timeline.cursor = 0;
    actions::open_attachment(&mut app);
    assert_eq!(app.status.text, "Downloading 1 of 1 pictures…");
    assert_eq!(fake.settle(&mut app).await, 0, "no picture set arrives");
    assert_eq!(fake.requests().len(), 1);
    assert_eq!(
        app.status.text, "Downloading 1 of 1 pictures…",
        "no viewer launch replaced the progress line"
    );
}

#[tokio::test]
async fn several_files_are_sent_and_the_missing_ones_counted() {
    let (dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let one = dir.path().join("one.txt");
    let two = dir.path().join("two.txt");
    std::fs::write(&one, b"1").unwrap();
    std::fs::write(&two, b"2").unwrap();
    crate::tui::attach::send_files(&mut app, &conv("signal:alice"), vec![one.clone(), two]);
    assert_eq!(app.status.text, "Sending 2 files…");

    let gone = |name: &str| dir.path().join(name);
    crate::tui::attach::send_files(
        &mut app,
        &conv("signal:alice"),
        vec![gone("a.txt"), one, gone("b.txt")],
    );
    assert!(app.status.alerts_shown());
    assert_eq!(
        app.status.text,
        format!("not a file, skipped: {} (+1 more)", gone("a.txt").display())
    );
    fake.settle(&mut app).await;
    let sent: Vec<String> = fake
        .requests()
        .iter()
        .filter_map(|r| match r {
            Request::SendFile { path, .. } => {
                Some(path.file_name()?.to_string_lossy().into_owned())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        sent,
        ["one.txt", "two.txt", "one.txt"],
        "both of the first batch, the found one of the mixed batch"
    );
}

#[test]
fn tab_lists_at_most_six_names_and_shift_tab_starts_at_the_last_match() {
    let (dir, mut app) = fixture();
    let root = dir.path().join("many");
    std::fs::create_dir_all(&root).unwrap();
    for n in 1..=8 {
        std::fs::write(root.join(format!("fa{n}.txt")), b"x").unwrap();
    }
    let base = format!("{}/", root.display());
    app.composer.mode = ComposerMode::Attach;
    app.focus = Focus::Composer;
    app.composer.field.set_text(format!("{base}f"));
    handle_key(&mut app, key(KeyCode::Tab));
    assert_eq!(
        app.composer.field.text(),
        format!("{base}fa"),
        "the shared start"
    );
    assert_eq!(
        app.status.text,
        "fa1.txt  fa2.txt  fa3.txt  fa4.txt  fa5.txt  fa6.txt  +2 more"
    );
    handle_key(&mut app, key(KeyCode::BackTab));
    assert_eq!(
        app.composer.field.text(),
        format!("{base}fa8.txt"),
        "backwards from nothing selected: the last"
    );
}

#[tokio::test]
async fn saving_the_draft_on_quit_survives_a_failed_request() {
    let (_dir, mut app, fake) = fixture_with_fake(|_| anyhow::bail!("daemon gone"));
    app.drafts.conv = Some(conv("signal:alice"));
    app.composer.field.set_text("unsent".into());
    crate::tui::drafts::save_before_quit(&mut app).await;
    assert!(
        matches!(&fake.requests()[..], [Request::SetDraft { body, .. }] if body == "unsent"),
        "{:?}",
        fake.requests()
    );
}

#[tokio::test]
async fn a_draft_for_a_chat_that_left_the_list_is_still_sent() {
    let (_dir, mut app, fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let rows: Vec<_> = app.convs.iter().map(|c| c.draft.clone()).collect();
    app.drafts.conv = Some(conv("signal:unknown"));
    app.composer.field.set_text("orphan".into());
    crate::tui::drafts::save_before_quit(&mut app).await;
    assert!(
        matches!(&fake.requests()[..], [Request::SetDraft { conv: target, .. }]
            if *target == conv("signal:unknown")),
        "{:?}",
        fake.requests()
    );
    let after: Vec<_> = app.convs.iter().map(|c| c.draft.clone()).collect();
    assert_eq!(rows, after, "no row to mirror it into");
}

#[test]
fn the_picker_needs_a_command_and_the_reader_pauses_until_it_says_it_is_idle() {
    use std::sync::atomic::Ordering;
    let err = crate::tui::attach::picker_program(&[]).unwrap_err();
    assert!(format!("{err:#}").contains("empty attach_picker command"));

    // A reader that sees the pause says so: the wait ends at once, not after half a second.
    let reader = std::thread::spawn(|| {
        while !crate::tui::READER_PAUSED.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        crate::tui::READER_IDLE.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();
    crate::tui::pause_reader();
    let answered = started.elapsed();
    assert!(crate::tui::READER_PAUSED.load(Ordering::SeqCst));
    reader.join().unwrap();

    // Nobody answers: it gives up after half a second but stays paused.
    let started = Instant::now();
    crate::tui::pause_reader();
    let gave_up = started.elapsed();
    assert!(gave_up >= Duration::from_millis(400), "{gave_up:?}");
    assert!(answered < gave_up, "{answered:?} against {gave_up:?}");
    assert!(crate::tui::READER_PAUSED.load(Ordering::SeqCst));
    crate::tui::resume_reader();
    assert!(!crate::tui::READER_PAUSED.load(Ordering::SeqCst));
}
