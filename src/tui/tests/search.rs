//! Scoped search and the history window around old hits.

use super::*;

#[test]
fn slash_searches_the_tab_from_the_list_and_the_chat_from_the_chat() {
    let (_dir, mut app) = fixture();
    let scope = |app: &App| app.search.as_ref().map(|s| s.scope.clone());
    for (focus, back) in [
        (Focus::Sidebar, Focus::Sidebar),
        (Focus::Timeline, Focus::Timeline),
    ] {
        app.focus = focus;
        press(&mut app, "/");
        let in_conversation = focus == Focus::Timeline;
        let want = if in_conversation {
            SearchScope::Conversation(conv("signal:alice"))
        } else {
            SearchScope::All
        };
        assert_eq!(scope(&app), Some(want), "{focus:?}");
        let label = if in_conversation {
            "in Alice Example  enter searches"
        } else {
            "all chats  enter searches"
        };
        assert!(render(&mut app, 100, 30).contains(label), "{focus:?}");
        handle_key(&mut app, key(KeyCode::Esc));
        assert_eq!((app.focus, scope(&app)), (back, None), "esc goes back");
    }

    actions::select_tab(&mut app, Some(Network::Imessage));
    app.focus = Focus::Sidebar;
    press(&mut app, "/");
    assert_eq!(scope(&app), Some(SearchScope::Network(Network::Imessage)));
    assert!(render(&mut app, 100, 30).contains("iMessage  enter searches"));
    handle_key(&mut app, key(KeyCode::Esc));

    // The timeline without an open chat searches its tab.
    app.open = None;
    app.focus = Focus::Timeline;
    press(&mut app, "/");
    assert_eq!(scope(&app), Some(SearchScope::Network(Network::Imessage)));
    handle_key(&mut app, key(KeyCode::Esc));
    assert_eq!(app.focus, Focus::Sidebar);
}

#[test]
fn slash_is_text_in_the_composer_and_the_finder() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    press(&mut app, "/");
    assert!(app.search.is_none());
    assert!(app.composer.field.text().ends_with('/'));
    app.focus = Focus::Sidebar;
    crate::tui::find::start(&mut app);
    press(&mut app, "/");
    assert!(app.search.is_none());
    assert_eq!(app.find.as_ref().map(|f| f.query.text()), Some("/"));
}

#[tokio::test]
async fn a_search_asks_the_daemon_for_its_scope() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(empty_page()));
    app.focus = Focus::Timeline;
    press(&mut app, "/x");
    handle_key(&mut app, key(KeyCode::Enter));
    fake.settle(&mut app).await;
    assert!(
        matches!(
            &fake.requests()[..],
            [Request::Search { scope: SearchScope::Conversation(c), .. }] if *c == conv("signal:alice")
        ),
        "{:?}",
        fake.requests()
    );
}

/// `n` messages of signal:alice with ids `<prefix><i>` and `ts` from `from` in steps of 10.
fn alice_page(prefix: &str, from: i64, n: usize) -> Vec<Message> {
    (0..n)
        .map(|i| {
            let ts = from + index_ts(i) * 10;
            fixtures::message(&format!("{prefix}{i}"), "signal:alice", ts, false, "x")
        })
        .collect()
}

/// A daemon holding `history` (oldest first) for signal:alice, paged as the store pages it.
fn paging_fake(history: Vec<Message>) -> impl Fn(&Request) -> Result<Response> {
    move |req| {
        let page = HISTORY_PAGE as usize;
        let Request::History {
            before_ts,
            after_ts,
            ..
        } = req
        else {
            return Ok(Response::Ok);
        };
        let (messages, more): (Vec<Message>, bool) = if let Some(after) = after_ts {
            let rest: Vec<_> = history.iter().filter(|m| m.ts > *after).collect();
            (
                rest.iter().take(page).map(|m| (*m).clone()).collect(),
                rest.len() > page,
            )
        } else {
            let before: Vec<_> = history
                .iter()
                .filter(|m| m.ts < before_ts.unwrap_or(i64::MAX))
                .cloned()
                .collect();
            (
                before[before.len().saturating_sub(page)..].to_vec(),
                before.len() > page,
            )
        };
        Ok(Response::Messages { messages, more })
    }
}

/// An open in-chat search with `hit` as its only result.
fn searching_for(app: &mut App, hit: Message) {
    app.search = Some(Search {
        query: "x".into(),
        results: vec![hit],
        sel: 0,
        editing: false,
        asked: None,
        scope: SearchScope::Conversation(conv("signal:alice")),
    });
    app.focus = Focus::Search;
}

#[tokio::test]
async fn k_at_the_top_pages_older_only_while_the_daemon_has_more() {
    let (_dir, mut app, mut fake) = fixture_with_fake(history_fake(alice_page("o", 10, 3)));
    app.focus = Focus::Timeline;
    app.timeline.cursor = 0;
    let generation = app.timeline.open_generation;
    let newest = |more| Msg::History {
        conv: conv("signal:alice"),
        generation,
        page: Page::Newest,
        messages: alice_page("n", 1000, 3),
        more,
    };

    // The daemon says the history ended: nothing to ask for, no hint line.
    let history_requests = |fake: &Fake| {
        fake.requests()
            .into_iter()
            .filter(|r| matches!(r, Request::History { .. }))
            .collect::<Vec<_>>()
    };
    app.timeline.messages.clear();
    handle_msg(&mut app, newest(false));
    app.timeline.cursor = 0;
    assert!(app.timeline.oldest_reached);
    handle_key(&mut app, key(KeyCode::Char('k')));
    assert!(history_requests(&fake).is_empty(), "{:?}", fake.requests());
    assert!(!render(&mut app, 100, 30).contains("load older messages"));

    // A short page the daemon cut (or one of exactly the limit) still has more: `k` pages on.
    handle_msg(&mut app, newest(true));
    app.timeline.cursor = 0;
    assert!(!app.timeline.oldest_reached);
    assert!(render(&mut app, 100, 30).contains("k / gg: load older messages"));
    handle_key(&mut app, key(KeyCode::Char('k')));
    fake.settle(&mut app).await;
    assert!(
        matches!(
            &history_requests(&fake)[..],
            [Request::History {
                before_ts: Some(1000),
                ..
            }]
        ),
        "{:?}",
        fake.requests()
    );
    assert_eq!(
        app.timeline.messages.first().map(|m| m.id.as_str()),
        Some("o0")
    );
    assert!(
        app.timeline.oldest_reached,
        "the short older page came with more = false"
    );
}

#[tokio::test]
async fn jumping_to_an_unloaded_hit_loads_the_page_around_it() {
    let history = alice_page("h", 10, 300);
    let hit = history[49].clone();
    let (_dir, mut app, mut fake) = fixture_with_fake(paging_fake(history.clone()));
    searching_for(&mut app, hit.clone());
    handle_key(&mut app, key(KeyCode::Enter));
    assert!(
        !app.timeline.newest_reached,
        "a jump starts away from the newest"
    );
    fake.settle(&mut app).await;
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[0], Request::History { before_ts: Some(t), after_ts: None, .. } if *t == hit.ts + 1),
        "{reqs:?}"
    );
    assert!(
        matches!(&reqs[1], Request::History { before_ts: None, after_ts: Some(t), .. } if *t == hit.ts),
        "the newer neighbours follow: {reqs:?}"
    );
    assert_eq!(
        app.timeline.messages.first().map(|m| m.id.as_str()),
        Some("h0")
    );
    assert_eq!(
        app.timeline.messages.len(),
        250,
        "50 up to the hit, 200 after it"
    );
    assert_eq!(
        app.timeline.selected_message().map(|m| m.id.as_str()),
        Some("h49")
    );
    assert!(app.timeline.oldest_reached);
    assert!(
        !app.timeline.newest_reached,
        "a full newer page: more may follow"
    );
    assert_eq!(app.focus, Focus::Timeline);
    app.timeline.cursor = app.timeline.messages.len() - 1;
    app.timeline.top_line = None;
    assert!(render(&mut app, 100, 30).contains("j: load newer messages"));
    app.timeline.loading_newer = true;
    assert!(render(&mut app, 100, 30).contains("loading newer messages…"));
}

#[tokio::test]
async fn scrolling_down_from_an_old_hit_pages_in_newer_messages_until_the_newest() {
    let mut history = alice_page("h", 10, 2 * HISTORY_PAGE as usize + 60);
    let newest_ts = history.last().unwrap().ts + 10;
    let live = fixtures::message("live", "signal:alice", newest_ts, false, "new");
    history.push(live.clone());
    let (_dir, mut app, mut fake) = fixture_with_fake(paging_fake(history));
    searching_for(
        &mut app,
        fixtures::message("h9", "signal:alice", 100, false, "x"),
    );
    handle_key(&mut app, key(KeyCode::Enter));
    fake.settle(&mut app).await;
    assert_eq!(app.timeline.messages.len(), 10 + HISTORY_PAGE as usize);

    // A live message while away from the newest: the row updates, the timeline stays put.
    let loaded = app.timeline.messages.len();
    daemon_push(&mut app, "signal", Push::Message(live.clone()));
    assert_eq!(
        app.timeline.messages.len(),
        loaded,
        "not appended out of order"
    );
    let mut row = app.convs[0].clone();
    row.last_activity = live.ts;
    daemon_push(&mut app, "signal", Push::Conversation(row));
    let alice = app.convs.iter().find(|c| c.id == conv("signal:alice"));
    assert_eq!(alice.map(|c| c.last_activity), Some(live.ts));

    // `j` at the bottom pages in newer messages, the cursor moving on through them.
    let mut pages = 0;
    while !app.timeline.newest_reached && pages < 5 {
        app.timeline.cursor = app.timeline.messages.len() - 1;
        handle_key(&mut app, key(KeyCode::Char('j')));
        fake.settle(&mut app).await;
        pages += 1;
    }
    assert_eq!(pages, 2, "a full page, then the short last one");
    assert_eq!(app.timeline.messages.len(), 2 * HISTORY_PAGE as usize + 61);
    assert_eq!(
        app.timeline.messages.last().map(|m| m.id.as_str()),
        Some("live")
    );
    assert!(
        app.timeline.messages.windows(2).all(|w| w[0].ts < w[1].ts),
        "in order, without gaps or doubles"
    );
    let more = fake.requests().len();
    app.timeline.cursor = app.timeline.messages.len() - 1;
    handle_key(&mut app, key(KeyCode::Char('j')));
    assert_eq!(fake.requests().len(), more, "nothing newer to ask for");
    assert!(!render(&mut app, 100, 30).contains("load newer"));

    // At the newest again, live messages join at the end.
    let later = fixtures::message("later", "signal:alice", newest_ts + 10, false, "x");
    daemon_push(&mut app, "signal", Push::Message(later));
    assert_eq!(
        app.timeline.messages.last().map(|m| m.id.as_str()),
        Some("later")
    );
}

#[tokio::test]
async fn g_away_from_the_newest_opens_the_newest_page() {
    let history = alice_page("h", 10, 3 * HISTORY_PAGE as usize);
    let (_dir, mut app, mut fake) = fixture_with_fake(paging_fake(history));
    searching_for(
        &mut app,
        fixtures::message("h9", "signal:alice", 100, false, "x"),
    );
    handle_key(&mut app, key(KeyCode::Enter));
    fake.settle(&mut app).await;
    assert!(!app.timeline.newest_reached);
    handle_key(&mut app, key(KeyCode::Char('G')));
    fake.settle(&mut app).await;
    assert!(app.timeline.newest_reached);
    let last = format!("h{}", 3 * HISTORY_PAGE - 1);
    assert_eq!(
        app.timeline.messages.last().map(|m| m.id.clone()),
        Some(last)
    );
    assert_eq!(app.timeline.messages.len(), HISTORY_PAGE as usize);
}

#[test]
fn the_loaded_window_stays_bounded_in_both_directions() {
    use crate::tui::app::MAX_LOADED_MESSAGES;
    let (_dir, mut app) = fixture();
    let generation = app.timeline.open_generation;
    let page = |page, messages| Msg::History {
        conv: conv("signal:alice"),
        generation,
        page,
        messages,
        more: true,
    };
    let n = HISTORY_PAGE as usize;
    // An older page in front drops the newest end, which then has to be paged in again.
    app.timeline.messages = alice_page("w", 1_000_000, MAX_LOADED_MESSAGES);
    app.timeline.cursor = 0;
    handle_msg(&mut app, page(Page::Older, alice_page("o", 0, n)));
    assert_eq!(app.timeline.messages.len(), MAX_LOADED_MESSAGES);
    assert_eq!(
        app.timeline.selected_message().map(|m| m.id.as_str()),
        Some("w0")
    );
    assert!(!app.timeline.newest_reached);
    let kept = app.timeline.messages.len();
    daemon_push(
        &mut app,
        "signal",
        Push::Message(fixtures::message(
            "live",
            "signal:alice",
            i64::MAX,
            false,
            "x",
        )),
    );
    assert_eq!(
        app.timeline.messages.len(),
        kept,
        "beyond the window: left out"
    );

    // A newer page behind drops the oldest end.
    app.timeline.cursor = app.timeline.messages.len() - 1;
    let at = app.timeline.selected_message().map(|m| m.id.clone());
    let newer = alice_page("n", app.timeline.messages.last().unwrap().ts + 10, n);
    handle_msg(&mut app, page(Page::Newer, newer));
    assert_eq!(app.timeline.messages.len(), MAX_LOADED_MESSAGES);
    assert_eq!(app.timeline.selected_message().map(|m| m.id.clone()), at);
    assert!(!app.timeline.oldest_reached);
    assert_eq!(
        app.timeline.messages.last().map(|m| m.id.as_str()),
        Some("n199")
    );
}

/// A full newer page where no row parses comes as an empty page with `more`. It ends the walk,
/// so live messages show again and `j` does not ask for the same page forever.
#[test]
fn an_empty_newer_page_reaches_the_newest() {
    let (_dir, mut app) = fixture();
    app.timeline.newest_reached = false;
    let generation = app.timeline.open_generation;
    handle_msg(
        &mut app,
        Msg::History {
            conv: conv("signal:alice"),
            generation,
            page: Page::Newer,
            messages: Vec::new(),
            more: true,
        },
    );
    assert!(app.timeline.newest_reached);
}

#[tokio::test]
async fn a_failed_newer_page_lets_the_next_j_ask_again() {
    let history = alice_page("h", 10, 3 * HISTORY_PAGE as usize);
    let failed_once = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pages = paging_fake(history);
    let (_dir, mut app, mut fake) = fixture_with_fake({
        let failed_once = Arc::clone(&failed_once);
        move |req| {
            let newer = matches!(
                req,
                Request::History {
                    after_ts: Some(_),
                    ..
                }
            );
            if newer && !failed_once.swap(true, std::sync::atomic::Ordering::SeqCst) {
                anyhow::bail!("daemon busy");
            }
            pages(req)
        }
    });
    searching_for(
        &mut app,
        fixtures::message("h9", "signal:alice", 100, false, "x"),
    );
    handle_key(&mut app, key(KeyCode::Enter));
    fake.settle(&mut app).await;
    assert!(failed_once.load(std::sync::atomic::Ordering::SeqCst));
    assert!(
        app.status.text.contains("daemon busy"),
        "{}",
        app.status.text
    );
    assert!(
        !app.timeline.loading_newer,
        "the failure frees the next request"
    );
    let loaded = app.timeline.messages.len();
    app.timeline.cursor = loaded - 1;
    handle_key(&mut app, key(KeyCode::Char('j')));
    fake.settle(&mut app).await;
    assert!(
        app.timeline.messages.len() > loaded,
        "the next j pages in newer messages"
    );
}

#[tokio::test]
async fn sending_from_older_history_jumps_to_the_newest() {
    let history = alice_page("h", 10, 3 * HISTORY_PAGE as usize);
    let (_dir, mut app, mut fake) = fixture_with_fake(paging_fake(history));
    searching_for(
        &mut app,
        fixtures::message("h9", "signal:alice", 100, false, "x"),
    );
    handle_key(&mut app, key(KeyCode::Enter));
    fake.settle(&mut app).await;
    assert!(!app.timeline.newest_reached);
    app.focus = Focus::Composer;
    press(&mut app, "hello");
    handle_key(&mut app, key(KeyCode::Enter));
    fake.settle(&mut app).await;
    assert!(
        fake.requests()
            .iter()
            .any(|r| matches!(r, Request::SendText { body, .. } if body == "hello"))
    );
    assert!(
        app.timeline.newest_reached,
        "the newest page, where our message lands"
    );
    let last = format!("h{}", 3 * HISTORY_PAGE - 1);
    assert_eq!(
        app.timeline.messages.last().map(|m| m.id.clone()),
        Some(last)
    );
}

#[tokio::test]
async fn a_file_sent_from_old_history_jumps_to_the_newest_on_both_attach_paths() {
    let history = alice_page("h", 10, 3 * HISTORY_PAGE as usize);
    let last = format!("h{}", 3 * HISTORY_PAGE - 1);
    for typed in [false, true] {
        let (dir, mut app, mut fake) = fixture_with_fake(paging_fake(history.clone()));
        let file = dir.path().join("photo.jpg");
        std::fs::write(&file, b"jpg").unwrap();
        searching_for(
            &mut app,
            fixtures::message("h9", "signal:alice", 100, false, "x"),
        );
        handle_key(&mut app, key(KeyCode::Enter));
        fake.settle(&mut app).await;
        assert!(!app.timeline.newest_reached);
        if typed {
            app.focus = Focus::Timeline;
            press(&mut app, "a");
            compose::paste(&mut app, &file.display().to_string());
            handle_key(&mut app, key(KeyCode::Enter));
        } else {
            crate::tui::attach::send_files(&mut app, &conv("signal:alice"), vec![file]);
        }
        fake.settle(&mut app).await;
        assert!(
            fake.requests()
                .iter()
                .any(|r| matches!(r, Request::SendFile { .. })),
            "typed: {typed}"
        );
        assert!(app.timeline.newest_reached, "typed: {typed}");
        assert_eq!(app.timeline.messages.last().map(|m| &m.id), Some(&last));
    }
}

#[tokio::test]
async fn a_resync_keeps_an_edit_in_progress() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(empty_page()));
    let convs = app.convs.clone();
    app.focus = Focus::Timeline;
    app.timeline.cursor = 1;
    press(&mut app, "e");
    compose::insert(&mut app, " now");
    handle_push(&mut app, Pushed::Resync);
    handle_msg(&mut app, Msg::Conversations(convs));
    fake.settle(&mut app).await;
    let edit = ComposerMode::Edit {
        message_id: "m2".into(),
    };
    assert_eq!(
        (&app.composer.mode, app.composer.field.text()),
        (&edit, "reply with\nmultiple\nlines now")
    );
    // Another chat opened: the edit, about a message of the one left, ends.
    actions::click_conversation(&mut app, 1);
    assert_eq!(app.composer.mode, ComposerMode::Write);
}

#[test]
fn a_live_message_older_than_the_window_is_left_for_paging() {
    let (_dir, mut app) = fixture();
    let first = app.timeline.messages[0].ts;
    let older = fixtures::message("old", "signal:alice", first - 1, false, "backfill");
    app.timeline.oldest_reached = false;
    assert!(
        !app.timeline.upsert_message(older.clone()),
        "not new to the view: it stays out of it"
    );
    assert_eq!(
        app.timeline.messages.len(),
        6,
        "not inserted: paging brings it"
    );
    // With nothing older to page in, it goes in front.
    app.timeline.oldest_reached = true;
    app.timeline.upsert_message(older);
    assert_eq!(app.timeline.messages[0].id, "old");
}

#[tokio::test]
async fn pages_shown_unfocused_or_behind_a_search_are_not_marked_read() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let generation = app.timeline.open_generation;
    let page = |kind| Msg::History {
        conv: conv("signal:alice"),
        generation,
        page: kind,
        messages: page_of("signal:alice", 3),
        more: false,
    };
    app.terminal_focused = false;
    handle_msg(&mut app, page(Page::Newest));
    app.timeline.newest_reached = false;
    handle_msg(&mut app, page(Page::Newer));
    app.terminal_focused = true;
    actions::start_search(&mut app);
    handle_msg(&mut app, page(Page::Newest));
    fake.settle(&mut app).await;
    assert!(fake.requests().is_empty(), "{:?}", fake.requests());
    // Focused, no search: read.
    app.search = None;
    handle_msg(&mut app, page(Page::Newest));
    fake.settle(&mut app).await;
    assert!(matches!(&fake.requests()[..], [Request::MarkRead { .. }]));
}

#[tokio::test]
async fn a_plain_open_drops_a_jump_meant_for_another_page() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::History { conv, .. } => Ok(Response::Messages {
            messages: page_of(&conv.to_string(), 3),
            more: false,
        }),
        _ => Ok(Response::Ok),
    });
    app.timeline.jump_to = Some("p0".into());
    actions::click_conversation(&mut app, 1);
    assert!(app.timeline.jump_to.is_none());
    fake.settle(&mut app).await;
    assert_eq!(
        app.timeline.cursor, 2,
        "at the bottom, not on the stale target"
    );
}

#[test]
fn a_paste_with_carriage_returns_keeps_its_line_breaks() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    compose::paste(&mut app, "one\r\ntwo\rthree\n");
    assert_eq!(app.composer.field.text(), "one\ntwo\nthree\n");
}
