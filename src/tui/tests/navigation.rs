//! The next unread chat (`u`), the "new" separator and the chat finder (`f`).

use super::*;

// ---------------------------------------------------------------------------------------------
// Next unread chat (`u`) and the "new" separator

#[tokio::test]
async fn u_opens_the_next_unread_chat_of_the_tab_and_skips_muted_ones() {
    let (_dir, mut app, _fake) = fixture_with_fake(history_fake(Vec::new()));
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 0;
    press(&mut app, "u");
    assert_eq!(
        app.open,
        Some(conv("signal:g:abcd")),
        "the read chat is skipped"
    );
    assert_eq!((app.sidebar_sel, app.focus), (2, Focus::Timeline));
    assert!(app.pending_open.is_none(), "opened at once, no debounce");

    press(&mut app, "u");
    assert_eq!(app.open, Some(conv("signal:alice")), "wraps around");
    assert_eq!(app.sidebar_sel, 0);

    // ctrl+u still pages up in the chat.
    app.timeline.messages = page_of("signal:alice", 30);
    app.timeline.cursor = 29;
    handle_key(&mut app, ctrl('u'));
    assert_eq!(app.timeline.cursor, 19);
    assert_eq!(app.open, Some(conv("signal:alice")));

    // The open chat and muted chats are not "next".
    app.convs[2].muted = true;
    press(&mut app, "u");
    assert_eq!(app.open, Some(conv("signal:alice")));
    assert_eq!(app.status.text, "no unread chats");

    app.convs[2].muted = false;
    app.tab = Some(Network::Imessage);
    app.sidebar_sel = 0;
    press(&mut app, "u");
    assert_eq!(app.status.text, "no unread chats in this tab");
    assert_eq!(app.open, Some(conv("signal:alice")));
}

#[test]
fn the_first_unread_message_is_counted_from_the_newest_incoming_one() {
    use crate::tui::app::first_unread;
    let m = |id: &str, from_me| fixtures::message(id, "signal:alice", 1, from_me, "x");
    let messages = [
        m("me0", true),
        m("in1", false),
        m("me1", true),
        m("in2", false),
        m("in3", false),
        m("me2", true),
    ];
    let first = |n| first_unread(&messages, n).map(|m| m.id.as_str());
    assert_eq!(first(0), None);
    assert_eq!(first(1), Some("in3"));
    assert_eq!(first(2), Some("in2"), "own messages do not count");
    assert_eq!(first(3), Some("in1"));
    assert_eq!(first(9), Some("me0"), "more unread than loaded: the oldest");
    assert_eq!(first_unread(&[], 3).map(|m| m.id.as_str()), None);
}

/// Incoming and own messages of `conv`, alternating, oldest first, with the ids `<prefix><i>`.
fn mixed_page(conv: &str, prefix: &str, n: usize) -> Vec<Message> {
    (0..n)
        .map(|i| {
            let ts = 1_000 + index_ts(i) * 10;
            fixtures::message(&format!("{prefix}{i}"), conv, ts, i % 2 == 1, "x")
        })
        .collect()
}

#[tokio::test]
async fn opening_an_unread_chat_marks_the_first_unread_message_and_keeps_it() {
    let page = mixed_page("imessage:chat1", "a", 5);
    let (_dir, mut app, mut fake) = fixture_with_fake(history_fake(page));
    app.convs[1].unread = 2;
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 1;
    handle_key(&mut app, key(KeyCode::Enter));
    fake.settle(&mut app).await;
    assert_eq!(app.timeline.unread_marker.as_deref(), Some("a2"));
    assert_eq!(
        app.timeline.cursor, 2,
        "the cursor waits on the first unread message"
    );
    assert!(render(&mut app, 100, 30).contains("─ new ─"));

    // Opening marks the chat read. The separator stays while it is open.
    let mut read = app.convs[1].clone();
    read.unread = 0;
    app.upsert_convs(vec![read]);
    assert_eq!(app.timeline.unread_marker.as_deref(), Some("a2"));

    // An older page goes in front. The separator follows its message, and so does the cursor.
    let older = mixed_page("imessage:chat1", "o", 3)
        .into_iter()
        .map(|m| Message {
            ts: m.ts - 900,
            ..m
        })
        .collect();
    let generation = app.timeline.open_generation;
    handle_msg(
        &mut app,
        Msg::History {
            conv: conv("imessage:chat1"),
            generation,
            page: Page::Older,
            messages: older,
            more: false,
        },
    );
    assert_eq!(app.timeline.messages[app.timeline.cursor].id, "a2");
    assert_eq!(app.timeline.unread_marker.as_deref(), Some("a2"));
    assert!(render(&mut app, 100, 30).contains("─ new ─"));

    // Another chat without unread: gone. Back to this one, read by now: still gone.
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 0;
    app.convs[0].unread = 0;
    handle_key(&mut app, key(KeyCode::Enter));
    fake.settle(&mut app).await;
    assert_eq!(app.timeline.unread_marker, None);
    assert_eq!(app.timeline.cursor, 4, "no unread: the bottom");
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 1;
    handle_key(&mut app, key(KeyCode::Enter));
    fake.settle(&mut app).await;
    assert_eq!(app.open, Some(conv("imessage:chat1")));
    assert_eq!(app.timeline.unread_marker, None);
    assert!(!render(&mut app, 100, 30).contains("─ new ─"));
}

#[test]
fn a_search_jump_keeps_its_target_and_draws_no_separator() {
    let (_dir, mut app) = fixture();
    app.timeline.unread_at_open = 3;
    app.timeline.jump_to = Some("a0".into());
    let generation = app.timeline.open_generation;
    handle_msg(
        &mut app,
        Msg::History {
            conv: conv("signal:alice"),
            generation,
            page: Page::Newest,
            messages: mixed_page("signal:alice", "a", 5),
            more: false,
        },
    );
    assert_eq!(
        (app.timeline.cursor, app.timeline.unread_marker.as_deref()),
        (0, None)
    );
}

#[test]
fn the_separator_scrolls_into_view_with_the_first_unread_message() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    app.timeline.messages.clear();
    app.timeline.unread_at_open = 50;
    let generation = app.timeline.open_generation;
    handle_msg(
        &mut app,
        Msg::History {
            conv: conv("signal:alice"),
            generation,
            page: Page::Newest,
            messages: page_of("signal:alice", 60),
            more: false,
        },
    );
    assert_eq!(app.timeline.unread_marker.as_deref(), Some("p10"));
    assert_eq!(app.timeline.cursor, 10);
    let screen = render(&mut app, 100, 30);
    let rows: Vec<&str> = screen.lines().collect();
    let rule = rows
        .iter()
        .position(|r| r.contains("─ new ─"))
        .expect("separator on screen");
    assert!(rows[rule + 1].contains("│ Alice  "), "{screen}");
}

#[test]
fn snapshot_unread_separator() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    app.timeline.unread_marker = Some("m3".into());
    app.timeline.cursor = 2;
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

// ---------------------------------------------------------------------------------------------
// Chat finder (`f`)

/// Chats titled `titles`, the later ones with newer activity.
fn titled(titles: &[&str]) -> Vec<Conversation> {
    titles
        .iter()
        .enumerate()
        .map(|(i, title)| Conversation {
            last_activity: index_ts(i),
            ..Conversation::new(
                format!("signal:c{i}").parse().unwrap(),
                Network::Signal,
                ConvKind::Dm,
                *title,
            )
        })
        .collect()
}

#[test]
fn the_finder_ranks_title_starts_then_word_starts_then_initials_then_the_rest() {
    let convs = titled(&[
        "Admiral Ost",
        "Mila Rose",
        "Anna Miriam Schulz",
        "Nobody Here",
        "Mira Muster",
    ]);
    assert_eq!(
        found(&convs, "mir"),
        [
            "Mira Muster",
            "Anna Miriam Schulz",
            "Mila Rose",
            "Admiral Ost"
        ]
    );
    assert_eq!(
        found(&convs, "MIR"),
        found(&convs, "mir"),
        "case-insensitive"
    );
    assert_eq!(found(&convs, "miriam sch"), ["Anna Miriam Schulz"]);
    assert_eq!(
        found(&convs, "nh"),
        ["Nobody Here", "Anna Miriam Schulz"],
        "initials before a scattered match"
    );
    assert!(found(&convs, "xyz").is_empty());
}

#[test]
fn the_finder_prefers_short_titles_then_recent_activity_within_a_tier() {
    let convs = titled(&["Max Old", "Max Mustermann", "Max New", "Max"]);
    assert_eq!(
        found(&convs, "max"),
        ["Max", "Max New", "Max Old", "Max Mustermann"]
    );
    // Empty (or blank) queries list everything as the list has it.
    let all = ["Max Old", "Max Mustermann", "Max New", "Max"];
    assert_eq!(found(&convs, ""), all);
    assert_eq!(found(&convs, "  "), all);
}

#[test]
fn the_finder_stays_fast_on_a_title_of_many_one_letter_words() {
    let many = vec!["a"; 64].join(" ");
    let convs = titled(&[&many, &format!("{many} xb")]);
    let started = Instant::now();
    let hits = found(&convs, "aaaaab");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        hits,
        [format!("{many} xb")],
        "a subsequence, no word starts"
    );
    assert_eq!(found(&convs, "aaaa"), [many.clone(), format!("{many} xb")]);
}

#[test]
fn the_finder_ignores_accents() {
    use crate::tui::find::fold;
    assert_eq!(fold("Ünïcödé Straße ÆØ"), "unicode strasse aeo");
    let convs = titled(&["José Müller", "Straßenfest", "Łódź"]);
    assert_eq!(found(&convs, "jose mu"), ["José Müller"]);
    assert_eq!(found(&convs, "muller"), ["José Müller"]);
    assert_eq!(found(&convs, "MÜL"), ["José Müller"]);
    assert_eq!(found(&convs, "strasse"), ["Straßenfest"]);
    assert_eq!(found(&convs, "lodz"), ["Łódź"]);
}

const LONG_GROUP: &str = "Very long group name that does not fit anywhere at all";

#[test]
fn f_finds_across_tabs_and_enter_opens_the_chat_ready_to_write() {
    let (_dir, mut app) = fixture();
    app.tab = Some(Network::Imessage);
    app.sidebar_sel = 0;
    app.focus = Focus::Timeline;
    press(&mut app, "f");
    assert_eq!(app.focus, Focus::Sidebar);
    assert_eq!(listed(&app).len(), 3, "every network, whatever the tab");

    // j and k are text here. ctrl+w and ctrl+u edit the query.
    press(&mut app, "jk");
    assert_eq!(app.find.as_ref().unwrap().query.text(), "jk");
    assert!(listed(&app).is_empty());
    handle_key(&mut app, ctrl('w'));
    press(&mut app, "fam");
    assert_eq!(listed(&app), ["Family"]);
    handle_key(&mut app, ctrl('u'));
    press(&mut app, "al");
    assert_eq!(listed(&app), ["Alice Example", LONG_GROUP, "Family"]);

    for (k, sel) in [
        (key(KeyCode::Down), 1),
        (ctrl('n'), 2),
        (ctrl('n'), 2),
        (key(KeyCode::Up), 1),
        (ctrl('p'), 0),
        (ctrl('p'), 0),
        (ctrl('n'), 1),
    ] {
        handle_key(&mut app, k);
        assert_eq!(app.sidebar_sel, sel, "{k:?}");
    }
    handle_key(&mut app, key(KeyCode::Enter));
    assert!(app.find.is_none());
    assert_eq!(app.open, Some(conv("signal:g:abcd")));
    assert_eq!(app.focus, Focus::Timeline, "normal mode");
    assert_eq!(app.tab, None, "the chat is on another network: All");
    assert_eq!(app.selected_conv().unwrap().title, LONG_GROUP);
    assert!(app.pending_open.is_none());

    // After `i`, f is text in the composer.
    press(&mut app, "if");
    assert_eq!(app.composer.field.text(), "f");
    assert!(app.find.is_none());
}

#[test]
fn enter_in_the_finder_opens_a_signal_contact_that_the_list_hides() {
    let (_dir, mut app) = fixture();
    app.convs.push(Conversation::new(
        conv("signal:quiet"),
        Network::Signal,
        ConvKind::Dm,
        "Quiet Contact",
    ));
    app.tab = Some(Network::Imessage);
    app.sidebar_sel = 0;
    assert!(
        !listed(&app).contains(&"Quiet Contact"),
        "a contact without a message is not in the list"
    );
    press(&mut app, "fquiet");
    assert_eq!(
        listed(&app)[0],
        "Quiet Contact",
        "the finder shows it first"
    );
    handle_key(&mut app, key(KeyCode::Enter));
    assert!(app.find.is_none());
    assert_eq!(app.open, Some(conv("signal:quiet")));
    assert_eq!(app.focus, Focus::Timeline);
    assert_eq!(app.tab, None);
    assert_eq!(
        app.selected_conv().unwrap().title,
        "Quiet Contact",
        "the open chat is listed and selected"
    );
}

#[test]
fn esc_and_backspace_leave_the_finder_without_changing_anything() {
    let (_dir, mut app) = fixture();
    app.tab = Some(Network::Signal);
    app.sidebar_sel = 1;
    app.focus = Focus::Timeline;
    press(&mut app, "fvery");
    handle_key(&mut app, key(KeyCode::Down));
    handle_key(&mut app, key(KeyCode::Esc));
    assert!(app.find.is_none());
    assert_eq!(
        (app.tab, app.sidebar_sel, app.focus),
        (Some(Network::Signal), 1, Focus::Timeline)
    );
    assert_eq!(app.open, Some(conv("signal:alice")));
    assert_eq!(listed(&app), ["Alice Example", LONG_GROUP]);

    app.focus = Focus::Sidebar;
    press(&mut app, "fa");
    handle_key(&mut app, key(KeyCode::Backspace));
    assert_eq!(app.find.as_ref().map(|f| f.query.text()), Some(""));
    handle_key(&mut app, key(KeyCode::Backspace));
    assert!(app.find.is_none(), "backspace on an empty query leaves");
    assert_eq!((app.sidebar_sel, app.focus), (1, Focus::Sidebar));

    // Enter without a match does nothing. In a search, f is text.
    press(&mut app, "fzzz");
    handle_key(&mut app, key(KeyCode::Enter));
    assert!(app.find.is_some());
    handle_key(&mut app, key(KeyCode::Esc));
    press(&mut app, "/f");
    assert_eq!(app.search.as_ref().unwrap().query.text(), "f");
    assert!(app.find.is_none());
}

#[test]
fn a_click_on_a_tab_leaves_the_finder_and_selects_the_tab() {
    let (_dir, mut app) = fixture();
    app.tab = Some(Network::Imessage);
    press(&mut app, "fal");
    let _ = render(&mut app, 100, 30);
    let (rect, _) = *app.hits.tabs.iter().find(|(_, t)| t.is_none()).unwrap();
    mouse(&mut app, LEFT, (rect.x + 1, rect.y));
    assert!(app.find.is_none());
    assert_eq!(app.tab, None);
}

#[test]
fn clicks_and_the_wheel_work_on_the_matches() {
    let (_dir, mut app) = fixture();
    app.tab = Some(Network::Imessage);
    press(&mut app, "fal");
    let screen = render(&mut app, 100, 30);
    assert!(screen.contains("❯ al"), "{screen}");
    assert!(!screen.contains("find:"), "the tabs show no query");
    assert!(
        !app.hits.tabs.is_empty(),
        "the tabs stay clickable while finding"
    );
    let list = app.hits.list;
    mouse(&mut app, MouseEventKind::ScrollDown, (list.x + 3, list.y));
    mouse(&mut app, MouseEventKind::ScrollDown, (list.x + 3, list.y));
    assert_eq!(app.sidebar_sel, 2);
    mouse(&mut app, MouseEventKind::ScrollUp, (list.x + 3, list.y));
    assert_eq!(app.sidebar_sel, 1);
    mouse(&mut app, LEFT, (list.x + 3, list.y + 5));
    assert!(app.find.is_some(), "below the last match: nothing");
    mouse(&mut app, LEFT, (list.x + 3, list.y + 2));
    assert!(app.find.is_none());
    assert_eq!(app.open, Some(conv("imessage:chat1")));
    assert_eq!(
        (app.focus, app.tab),
        (Focus::Timeline, Some(Network::Imessage)),
        "on the current tab: the tab stays"
    );

    // A click outside the matches leaves find mode and does what it always does.
    app.focus = Focus::Sidebar;
    press(&mut app, "f");
    render(&mut app, 100, 30);
    let main = app.hits.main;
    mouse(&mut app, LEFT, (main.x + 5, main.y + 5));
    assert!(app.find.is_none());
    assert_eq!(app.focus, Focus::Timeline);
}

#[test]
fn nothing_opens_behind_the_finder_and_esc_opens_the_held_back_selection() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 0;
    press(&mut app, "jf");
    assert!(app.pending_open.is_some(), "f right after j keeps the open");
    let later = Instant::now() + Duration::from_secs(1);
    assert!(!actions::flush_pending_open(&mut app, later));
    assert_eq!(
        app.open,
        Some(conv("signal:alice")),
        "not the highlighted match"
    );
    handle_key(&mut app, key(KeyCode::Esc));
    assert_eq!(
        app.selected_conv().map(|c| c.id.clone()),
        Some(conv("imessage:chat1"))
    );
    assert!(actions::flush_pending_open(&mut app, later));
    assert_eq!(app.open, Some(conv("imessage:chat1")));

    // A list push or a fresh load without an open chat waits for the finder too.
    app.open = None;
    press(&mut app, "f");
    let convs = app.convs.clone();
    handle_msg(&mut app, Msg::Conversations(convs));
    crate::tui::apply_load(&mut app, Response::Ok, Response::Ok);
    assert_eq!(app.open, None);
    let later = later + Duration::from_secs(1);
    assert!(!actions::flush_pending_open(&mut app, later));
    handle_key(&mut app, key(KeyCode::Esc));
    assert!(actions::flush_pending_open(&mut app, later));
    assert_eq!(app.open, Some(conv("imessage:chat1")));

    // So does the next chat after the open one is removed. The finder started from the chat,
    // but with nothing open esc leaves the focus on the list.
    app.focus = Focus::Timeline;
    press(&mut app, "f");
    daemon_push(
        &mut app,
        "imessage",
        Push::ConversationRemoved {
            conv: conv("imessage:chat1"),
        },
    );
    let later = later + Duration::from_secs(1);
    assert!(!actions::flush_pending_open(&mut app, later));
    assert_eq!(app.open, None);
    handle_key(&mut app, key(KeyCode::Esc));
    assert_eq!(app.focus, Focus::Sidebar);
    assert!(actions::flush_pending_open(&mut app, later));
    assert_eq!(app.open, Some(conv("signal:alice")));
}

#[test]
fn the_separator_moves_back_with_older_pages_while_unread_ones_remain() {
    let (_dir, mut app) = fixture();
    app.timeline.messages.clear();
    app.timeline.unread_at_open = 7;
    let generation = app.timeline.open_generation;
    let page = |prefix: &str, n, shift: i64, older| Msg::History {
        conv: conv("signal:alice"),
        generation,
        page: if older { Page::Older } else { Page::Newest },
        messages: mixed_page("signal:alice", prefix, n)
            .into_iter()
            .map(|m| Message {
                ts: m.ts - shift,
                ..m
            })
            .collect(),
        more: true,
    };
    handle_msg(&mut app, page("a", 5, 0, false));
    assert_eq!(
        app.timeline.unread_marker.as_deref(),
        Some("a0"),
        "3 of 7 loaded: the oldest"
    );
    // A live message after opening does not shift the count.
    app.timeline.upsert_message(fixtures::message(
        "live",
        "signal:alice",
        10_000,
        false,
        "x",
    ));
    handle_msg(&mut app, page("o", 6, 1_000, true));
    assert_eq!(
        app.timeline.unread_marker.as_deref(),
        Some("o0"),
        "3 more, one still before"
    );
    handle_msg(&mut app, page("p", 4, 2_000, true));
    assert_eq!(
        app.timeline.unread_marker.as_deref(),
        Some("p2"),
        "the newest incoming one of this page"
    );
    handle_msg(&mut app, page("q", 4, 3_000, true));
    assert_eq!(
        app.timeline.unread_marker.as_deref(),
        Some("p2"),
        "none left: it stays"
    );
}

#[test]
fn a_message_with_several_pictures_fits_the_viewport() {
    let (dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    let ts = 1_700_000_000_000 + 3 * 86_400_000;
    let mut m = fixtures::message("pics", "signal:alice", ts, false, "three pictures");
    m.kind = MsgKind::Media;
    for i in 0..3 {
        let id = format!("pics:a{i}");
        app.images
            .insert_decoded(id.clone(), Some(image::DynamicImage::new_rgb8(100, 100)));
        m.attachments.push(Attachment {
            filename: Some(format!("pic{i}.png")),
            local_path: Some(dir.path().join(format!("pic{i}.png"))),
            ..Attachment::new(id, "image/png")
        });
    }
    m.attachments.push(Attachment {
        filename: Some("notes.pdf".into()),
        remote_ref: Some("x".into()),
        ..Attachment::new("pics:a3".into(), "application/pdf")
    });
    app.timeline.messages.push(m);
    app.timeline.cursor = app.timeline.messages.len() - 1;
    for h in [20, 30, 50] {
        app.timeline.top_line = None;
        let s = render(&mut app, 100, h);
        assert!(
            s.contains("three pictures") && s.contains("notes.pdf"),
            "{s}"
        );
    }
}

#[test]
fn the_finder_drops_combining_marks() {
    use crate::tui::find::fold;
    assert_eq!(fold("Jose\u{301} Mu\u{308}ller"), "jose muller");
    assert_eq!(fold("İstanbul"), "istanbul");
    let convs = titled(&["Jose\u{301}", "İzmir"]);
    assert_eq!(found(&convs, "josé"), ["Jose\u{301}"]);
    assert_eq!(found(&convs, "izm"), ["İzmir"]);
}

#[test]
fn a_paste_types_into_the_finder_without_newlines() {
    use crossterm::event::Event as CEvent;
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    press(&mut app, "f");
    crate::tui::on_terminal_event(&mut app, CEvent::Paste("fam\nily\r\n".into()));
    assert_eq!(app.find.as_ref().unwrap().query.text(), "family");
    assert_eq!(listed(&app), ["Family"]);
    assert!(app.composer.field.text().is_empty());
}

#[test]
fn opening_a_chat_elsewhere_remembers_the_tabs_selection() {
    let (_dir, mut app) = fixture();
    actions::select_tab(&mut app, Some(Network::Signal));
    app.sidebar_sel = 1;
    press(&mut app, "ffam");
    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!(
        (app.tab, app.open.clone()),
        (None, Some(conv("imessage:chat1")))
    );
    assert_eq!(
        app.tab_selection.get(&Some(Network::Signal)),
        Some(&conv("signal:g:abcd")),
        "the finder"
    );

    actions::select_tab(&mut app, Some(Network::Imessage));
    app.search = Some(Search {
        query: "x".into(),
        results: vec![fixtures::message(
            "signal:alice:1",
            "signal:alice",
            0,
            false,
            "x",
        )],
        sel: 0,
        editing: false,
        asked: None,
        scope: SearchScope::All,
    });
    actions::jump_to_result(&mut app);
    assert_eq!(
        (app.tab, app.open.clone()),
        (None, Some(conv("signal:alice")))
    );
    assert_eq!(
        app.tab_selection.get(&Some(Network::Imessage)),
        Some(&conv("imessage:chat1")),
        "a search jump"
    );
    assert!(app.pending_open.is_none());
}

#[test]
fn the_finder_ranks_again_when_the_chats_change() {
    let (_dir, mut app) = fixture();
    crate::tui::find::start(&mut app);
    crate::tui::find::edit(&mut app, |q| q.insert_text("zed"));
    assert!(app.sidebar_items().is_empty());
    let zed = Conversation {
        last_activity: 1_700_000_000_000,
        ..Conversation::new(
            "signal:zed".parse().unwrap(),
            Network::Signal,
            ConvKind::Dm,
            "Zed Example",
        )
    };
    app.update_convs(|convs| convs.push(zed));
    let titles: Vec<_> = app
        .sidebar_items()
        .iter()
        .map(|c| c.title.clone())
        .collect();
    assert_eq!(titles, ["Zed Example"]);
}
