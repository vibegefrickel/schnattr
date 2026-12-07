//! Task results (`handle_msg`), daemon pushes (`handle_push`) and merged chats.

use super::*;

// ---------------------------------------------------------------------------------------------
// Task results (`handle_msg`)

#[tokio::test]
async fn a_conversation_list_clamps_the_selection_and_opens_the_first_chat() {
    let (_dir, mut app, mut fake) = fixture_with_fake(history_fake(Vec::new()));
    let convs = app.convs.clone();
    app.open = None;
    app.sidebar_sel = 9;
    app.conversations_refresh_pending = true;
    handle_msg(&mut app, Msg::Conversations(Vec::new()));
    assert!(!app.conversations_refresh_pending);
    assert_eq!(
        (app.sidebar_sel, app.open.as_ref()),
        (0, None),
        "nothing to open"
    );

    app.sidebar_sel = 9;
    handle_msg(&mut app, Msg::Conversations(convs));
    assert_eq!(app.sidebar_sel, 2, "clamped to the last of three");
    assert_eq!(app.open, Some(app.convs[2].id.clone()));
    fake.settle(&mut app).await;
    assert!(
        matches!(&fake.requests()[..], [Request::History { .. }]),
        "{:?}",
        fake.requests()
    );

    let convs = app.convs.clone();
    handle_msg(&mut app, Msg::Conversations(convs));
    fake.settle(&mut app).await;
    assert_eq!(fake.requests().len(), 1, "an open chat is not opened again");
}

#[test]
fn status_send_and_search_results_land_in_the_state() {
    let (_dir, mut app) = fixture();
    handle_msg(&mut app, Msg::Status("hello".into()));
    assert_eq!(app.status.text, "hello");
    let unsent = || Unsent {
        conv: conv("signal:bob"),
        left: String::new(),
        body: "hi".into(),
        reply_to: None,
    };
    handle_msg(
        &mut app,
        Msg::Sent {
            result: Ok(()),
            unsent: unsent(),
        },
    );
    assert_eq!(app.status.text, "Queued");
    handle_msg(
        &mut app,
        Msg::Sent {
            result: Err(anyhow::anyhow!("offline")),
            unsent: unsent(),
        },
    );
    assert_eq!(app.status.text, "Send failed: offline");

    let results = app.timeline.messages[..2].to_vec();
    let found = |generation, results: &[Message]| Msg::Search {
        generation,
        results: results.to_vec(),
    };
    handle_msg(&mut app, found(0, &results));
    assert_eq!(
        app.status.text, "Send failed: offline",
        "no search open: dropped"
    );
    actions::start_search(&mut app);
    actions::run_search(&mut app, "x".into(), 5);
    app.search.as_mut().unwrap().sel = 4;
    let generation = app.search_generation;
    handle_msg(&mut app, found(generation, &results));
    let s = app.search.as_ref().unwrap();
    assert_eq!((s.results.len(), s.sel, s.editing), (2, 0, false));
    assert_eq!(app.status.text, "2 results");
}

#[test]
fn a_late_search_reply_fills_neither_a_newer_search_nor_one_being_typed() {
    let (_dir, mut app) = fixture();
    let found = |generation| Msg::Search {
        generation,
        results: vec![fixtures::message("h", "signal:alice", 0, false, "x")],
    };
    actions::start_search(&mut app);
    actions::run_search(&mut app, "old".into(), 5);
    let old = app.search_generation;
    // Closed and opened again: the old answer belongs to the search that is gone.
    actions::close_search(&mut app);
    actions::start_search(&mut app);
    handle_msg(&mut app, found(old));
    assert!(app.search.as_ref().unwrap().results.is_empty());
    // A newer request supersedes the older one.
    actions::run_search(&mut app, "a".into(), 5);
    actions::run_search(&mut app, "b".into(), 5);
    let older = app.search_generation - 1;
    handle_msg(&mut app, found(older));
    assert!(app.search.as_ref().unwrap().results.is_empty());
    // Typing on after enter: the answer is for the query as it was, the editing stays.
    app.focus = Focus::Search;
    press(&mut app, "c");
    let generation = app.search_generation;
    handle_msg(&mut app, found(generation));
    let s = app.search.as_ref().unwrap();
    assert!(s.results.is_empty() && s.editing);
    // The answer to what is asked now fills it.
    handle_key(&mut app, key(KeyCode::Enter));
    let generation = app.search_generation;
    handle_msg(&mut app, found(generation));
    let s = app.search.as_ref().unwrap();
    assert_eq!((s.results.len(), s.editing, s.asked), (1, false, None));
}

#[tokio::test]
async fn a_newest_page_replaces_the_timeline_jumps_and_marks_read() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let alice = conv("signal:alice");
    app.timeline.open_generation = 3;
    app.timeline.jump_to = Some("p1".into());
    handle_msg(
        &mut app,
        Msg::History {
            conv: conv("imessage:chat1"),
            generation: 3,
            page: Page::Newest,
            messages: page_of("imessage:chat1", 2),
            more: false,
        },
    );
    assert_eq!(
        app.timeline.messages.len(),
        6,
        "a page for another chat is dropped"
    );

    app.timeline.messages.clear();
    app.timeline.cursor = 0;
    app.timeline.top_line = Some(4);
    handle_msg(
        &mut app,
        Msg::History {
            conv: alice.clone(),
            generation: 3,
            page: Page::Newest,
            messages: page_of("signal:alice", 3),
            more: false,
        },
    );
    assert_eq!(ids(&app), ["p0", "p1", "p2"]);
    assert_eq!(
        (app.timeline.cursor, app.timeline.top_line),
        (1, None),
        "cursor on the jump target"
    );
    assert!(app.timeline.jump_to.is_none());
    assert!(app.timeline.oldest_reached);
    fake.settle(&mut app).await;
    assert!(
        matches!(&fake.requests()[..], [Request::MarkRead { conv: c, upto_ts: 102 }] if *c == alice),
        "{:?}",
        fake.requests()
    );

    app.timeline.jump_to = Some("gone".into());
    handle_msg(
        &mut app,
        Msg::History {
            conv: alice,
            generation: 3,
            page: Page::Newest,
            messages: page_of("signal:alice", HISTORY_PAGE as usize),
            more: true,
        },
    );
    assert_eq!(
        app.timeline.cursor,
        HISTORY_PAGE as usize - 1,
        "unknown target: bottom"
    );
    assert!(
        !app.timeline.oldest_reached,
        "the daemon has more before it"
    );
}

#[tokio::test]
async fn a_push_before_the_first_history_page_stays_in_the_open_chat() {
    let page = page_of("signal:alice", 2);
    let (_dir, mut app, mut fake) = fixture_with_fake(history_fake(page));
    actions::reopen(&mut app);
    assert!(app.timeline.messages.is_empty());
    let pushed = fixtures::message("live", "signal:alice", now_ms(), false, "pushed");
    daemon_push(&mut app, "signal", Push::Message(pushed));
    assert_eq!(ids(&app), ["live"]);
    fake.settle(&mut app).await;
    assert_eq!(ids(&app), ["p0", "p1", "live"]);
}

#[tokio::test]
async fn the_read_marker_never_moves_past_now() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let now = (app.now)().as_millisecond();
    // A sender clock 20 hours ahead of ours.
    app.timeline.messages.last_mut().unwrap().ts = now + 20 * 3_600_000;
    actions::mark_read(&mut app);
    fake.settle(&mut app).await;
    assert!(
        matches!(&fake.requests()[..], [Request::MarkRead { upto_ts, .. }] if *upto_ts == now),
        "{:?}",
        fake.requests()
    );
}

#[tokio::test]
async fn the_tick_reads_the_open_chat_again_when_the_clock_passes_a_future_message() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let ahead = timestamp("2023-11-16T22:14:00Z").as_millisecond();
    app.timeline.messages.last_mut().unwrap().ts = ahead;
    actions::mark_read(&mut app);
    crate::tui::on_tick(&mut app, Instant::now());
    fake.settle(&mut app).await;
    assert_eq!(fake.requests().len(), 1, "the clock did not pass it yet");
    app.now = || timestamp("2023-11-16T22:14:00Z");
    crate::tui::on_tick(&mut app, Instant::now());
    crate::tui::on_tick(&mut app, Instant::now());
    fake.settle(&mut app).await;
    assert!(
        matches!(&fake.requests()[1..], [Request::MarkRead { upto_ts, .. }] if *upto_ts == ahead),
        "one read up to the message: {:?}",
        fake.requests()
    );
    assert_eq!(app.read_due, None);
}

#[test]
fn another_chat_drops_the_wait_for_a_future_message() {
    let (_dir, mut app) = fixture();
    let conv = app.open.clone().unwrap();
    app.read_due = Some((conv.clone(), i64::MAX));
    app.open = None;
    actions::mark_read_when_due(&mut app);
    assert_eq!(app.read_due, None);
    // A read of an empty timeline has no future message to wait for.
    app.open = Some(conv.clone());
    app.timeline.messages.clear();
    app.read_due = Some((conv, i64::MAX));
    actions::mark_read(&mut app);
    assert_eq!(app.read_due, None);
}

#[test]
fn an_older_page_of_known_rows_means_the_start_was_reached() {
    let (_dir, mut app) = fixture();
    let conv = app.open.clone().unwrap();
    app.timeline.loading_older = true;
    app.timeline.cursor = 2;
    let known = vec![app.timeline.messages[0].clone()];
    handle_msg(
        &mut app,
        Msg::History {
            conv: conv.clone(),
            generation: 0,
            page: Page::Older,
            messages: known,
            more: true,
        },
    );
    assert!(app.timeline.oldest_reached, "only rows we already have");
    assert!(!app.timeline.loading_older);
    assert_eq!(app.timeline.cursor, 2);

    app.timeline.top_line = Some(3);
    handle_msg(
        &mut app,
        Msg::History {
            conv,
            generation: 0,
            page: Page::Older,
            messages: page_of("signal:alice", 2),
            more: false,
        },
    );
    assert_eq!(
        (app.timeline.cursor, app.timeline.top_line),
        (4, None),
        "the cursor stays on its message"
    );
}

// ---------------------------------------------------------------------------------------------
// Daemon pushes (`handle_push`)

#[test]
fn the_rows_of_a_batch_go_in_before_a_push_that_reads_them() {
    let (_dir, mut app) = fixture();
    let account_push = |push| {
        Pushed::Account(AccountPush {
            account: "signal".into(),
            push,
        })
    };
    let mut new = fixtures::conv("signal:new");
    new.muted = true;
    handle_push(&mut app, account_push(Push::Conversation(new.clone())));
    new.title = "renamed".into();
    handle_push(&mut app, account_push(Push::Conversation(new)));
    let m = fixtures::message("n1", "signal:new", now_ms(), false, "hi");
    handle_push(&mut app, account_push(Push::Message(m)));
    assert!(
        !app.conversations_refresh_pending,
        "the message finds its chat"
    );
    assert!(app.notified.shown.is_empty(), "the row says muted");
    let rows: Vec<_> = app
        .convs
        .iter()
        .filter(|c| c.id == conv("signal:new"))
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, "renamed");
}

#[test]
fn a_notification_click_opens_its_chat_over_the_finder_and_the_help() {
    let (_dir, mut app) = fixture();
    crate::tui::find::start(&mut app);
    app.show_help = true;
    let family: crate::model::ConvId = "imessage:chat1".parse().unwrap();
    daemon_push(
        &mut app,
        "imessage",
        Push::OpenChat {
            conv: family.clone(),
        },
    );
    assert_eq!(app.open, Some(family));
    assert!(app.find.is_none() && !app.show_help);
    assert_eq!(
        app.focus,
        Focus::Timeline,
        "normal mode: only the user enters insert mode"
    );

    let gone: crate::model::ConvId = "signal:nobody".parse().unwrap();
    daemon_push(&mut app, "signal", Push::OpenChat { conv: gone });
    assert_eq!(
        app.open,
        Some("imessage:chat1".parse().unwrap()),
        "a chat that is not listed changes nothing"
    );
}

#[test]
fn a_notification_click_leaves_a_mode_that_the_timeline_focus_hides() {
    let (_dir, mut app) = fixture();
    let family: crate::model::ConvId = "imessage:chat1".parse().unwrap();
    let open_family = |app: &mut App| {
        daemon_push(
            app,
            "imessage",
            Push::OpenChat {
                conv: family.clone(),
            },
        );
    };
    open_family(&mut app);
    app.composer.mode = ComposerMode::Edit {
        message_id: "imessage:chat1:m1".into(),
    };
    app.composer.field.set_text("old text".into());
    app.focus = Focus::Composer;
    open_family(&mut app);
    assert_eq!(app.composer.mode, ComposerMode::Write, "the same chat");
    assert_eq!(app.composer.field.text(), "", "the draft comes back");

    app.composer.mode = ComposerMode::Attach;
    app.focus = Focus::Composer;
    daemon_push(
        &mut app,
        "signal",
        Push::OpenChat {
            conv: "signal:alice".parse().unwrap(),
        },
    );
    assert_eq!(app.composer.mode, ComposerMode::Write, "another chat");
}

#[test]
fn connection_states_update_the_account_and_report_errors() {
    let (_dir, mut app) = fixture();
    daemon_push(&mut app, "imessage", Push::State(ConnState::Connected));
    assert_eq!(app.accounts[1].state, ConnState::Connected);
    assert!(app.status.text.is_empty());
    daemon_push(
        &mut app,
        "signal",
        Push::State(ConnState::Error("gone".into())),
    );
    assert_eq!(app.accounts[0].state, ConnState::Error("gone".into()));
    assert_eq!(app.status.text, "signal: gone");
    daemon_push(&mut app, "telegram", Push::State(ConnState::Connected));
    assert_eq!(app.accounts.len(), 2, "unknown accounts are not added");
    daemon_push(&mut app, "telegram", Push::LoginRequired);
    assert_eq!(
        app.status.text, "signal: gone · telegram: not linked, run `schnattr login telegram`",
        "both alerts stay in view"
    );
}

#[test]
fn a_connection_that_comes_back_removes_its_old_error() {
    let (_dir, mut app) = fixture();
    let error = |text: &str| Push::State(ConnState::Error(text.into()));
    daemon_push(&mut app, "signal", error("dns error"));
    daemon_push(&mut app, "imessage", error("no access"));
    assert_eq!(app.status.text, "signal: dns error · imessage: no access");
    daemon_push(&mut app, "signal", Push::State(ConnState::Connecting));
    assert_eq!(
        app.status.text, "signal: dns error · imessage: no access",
        "a new attempt is no success yet"
    );
    daemon_push(&mut app, "signal", Push::State(ConnState::Connected));
    assert_eq!(
        app.status.text, "imessage: no access",
        "the other alert stays"
    );
    daemon_push(&mut app, "imessage", Push::State(ConnState::Connected));
    assert!(app.status.text.is_empty());

    // A line that replaced the alerts stays when the account connects.
    daemon_push(&mut app, "signal", error("dns error"));
    app.status.notice("3 chats marked read");
    daemon_push(&mut app, "signal", Push::State(ConnState::Connected));
    assert_eq!(app.status.text, "3 chats marked read");
}

#[test]
fn conversation_pushes_are_applied() {
    let (_dir, mut app) = fixture();
    let mut family = app.convs[1].clone();
    family.last_activity = 1_900_000_000_000;
    family.unread = 4;
    daemon_push(&mut app, "imessage", Push::Conversation(family));
    assert_eq!(
        (app.convs[0].title.as_str(), app.convs[0].unread),
        ("Family", 4)
    );
    assert_eq!(app.sidebar_sel, 1, "selection follows the open chat");

    let before = (
        app.convs.len(),
        app.status.text.clone(),
        ids(&app).join(","),
    );
    daemon_push(&mut app, "signal", Push::Log("line".into()));
    assert_eq!(
        (
            app.convs.len(),
            app.status.text.clone(),
            ids(&app).join(",")
        ),
        before,
        "log lines stay in daemon.log"
    );
}

#[tokio::test]
async fn rows_pushed_during_a_list_fetch_stay_over_its_answer() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let old_list = app.convs.clone();
    let mut family = old_list[1].clone();
    family.unread = 1;
    let gone = old_list[2].id.clone();
    actions::reload_conversations(&mut app);
    daemon_push(&mut app, "imessage", Push::Conversation(family.clone()));
    daemon_push(
        &mut app,
        &gone.account,
        Push::ConversationRemoved { conv: gone.clone() },
    );
    // The daemon built this list before the pushes.
    handle_msg(&mut app, Msg::Conversations(old_list.clone()));
    let unread = app.convs.iter().find(|c| c.id == family.id).unwrap().unread;
    assert_eq!(unread, 1);
    assert!(
        app.convs.iter().all(|c| c.id != gone),
        "removed stays removed"
    );
    assert!(app.pushed_during_reload.is_empty());

    // Without a fetch in flight, the list is the newest state.
    handle_msg(&mut app, Msg::Conversations(old_list));
    assert_eq!(app.convs.len(), 3);
    fake.settle(&mut app).await;
}

#[tokio::test]
async fn a_resync_during_a_list_fetch_fetches_the_list_once_more() {
    let (_dir, mut app, mut fake) = fixture_with_fake({
        let convs = fixture().1.convs;
        move |req| match req {
            Request::Conversations => Ok(Response::Conversations(convs.clone())),
            Request::Accounts => Ok(Response::Accounts(Vec::new())),
            _ => Ok(Response::Ok),
        }
    });
    actions::reload_conversations(&mut app);
    handle_push(&mut app, Pushed::Resync);
    fake.settle(&mut app).await;
    let lists = fake
        .requests()
        .iter()
        .filter(|r| matches!(r, Request::Conversations))
        .count();
    assert_eq!(lists, 2, "{:?}", fake.requests());
    assert!(!app.conversations_refresh_pending && !app.reload_again);
}

#[test]
fn a_state_pushed_during_an_account_fetch_stays_over_its_answer() {
    let (_dir, mut app) = fixture();
    let old_list = app.accounts.clone();
    actions::reload_accounts(&mut app);
    daemon_push(&mut app, "signal", Push::State(ConnState::Connecting));
    handle_msg(&mut app, Msg::Accounts(old_list.clone()));
    assert_eq!(app.accounts[0].state, ConnState::Connecting);
    assert!(app.states_during_reload.is_none());
    handle_msg(&mut app, Msg::Accounts(old_list.clone()));
    assert_eq!(
        app.accounts[0].state, old_list[0].state,
        "no fetch, no kept state"
    );
}

#[tokio::test]
async fn a_failed_account_fetch_keeps_no_pushed_states() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| anyhow::bail!("busy"));
    actions::reload_accounts(&mut app);
    fake.settle(&mut app).await;
    assert!(app.states_during_reload.is_none());
    assert_eq!(app.status.text, "Loading the accounts failed: busy");
    // A later list is the newest state: no old push goes over it.
    daemon_push(&mut app, "signal", Push::State(ConnState::Connecting));
    let list = fixture().1.accounts;
    handle_msg(&mut app, Msg::Accounts(list.clone()));
    assert_eq!(app.accounts[0].state, list[0].state);
}

#[tokio::test]
async fn a_message_for_the_open_chat_is_shown_and_marked_read_when_seen() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let new = fixtures::message("n1", "signal:alice", now_ms(), false, "hi");
    daemon_push(&mut app, "signal", Push::Message(new.clone()));
    assert_eq!(app.timeline.messages.last().unwrap().id, "n1");
    assert_eq!(app.timeline.cursor, 6, "the cursor follows to the bottom");
    fake.settle(&mut app).await;
    // The pinned clock of the TUI is older than `now_ms()`: the marker stops at it.
    let pinned = (app.now)().as_millisecond();
    assert!(
        matches!(&fake.requests()[..], [Request::MarkRead { upto_ts, .. }] if *upto_ts == pinned),
        "{:?}",
        fake.requests()
    );

    // Unfocused terminal, open search, or an update of a known message: no read marker.
    let with_id = |id: &str| Message {
        id: id.into(),
        ..new.clone()
    };
    app.terminal_focused = false;
    daemon_push(&mut app, "signal", Push::Message(with_id("n2")));
    app.terminal_focused = true;
    actions::start_search(&mut app);
    daemon_push(&mut app, "signal", Push::Message(with_id("n3")));
    app.search = None;
    let edited = Message {
        body: "edited".into(),
        ..new.clone()
    };
    daemon_push(&mut app, "signal", Push::Message(edited));
    fake.settle(&mut app).await;
    assert_eq!(fake.requests().len(), 1, "{:?}", fake.requests());
    assert_eq!(app.timeline.messages.len(), 9);
    assert_eq!(app.timeline.messages[6].body, "edited");
}

#[tokio::test]
async fn a_message_for_another_chat_stays_out_of_the_timeline() {
    let (_dir, mut app, fake) = fixture_with_fake(|req| match req {
        Request::Conversations => Ok(Response::Conversations(Vec::new())),
        _ => Ok(Response::Ok),
    });
    let other = fixtures::message("o1", "imessage:chat1", now_ms(), false, "psst");
    daemon_push(&mut app, "imessage", Push::Message(other));
    assert_eq!(app.timeline.messages.len(), 6);
    assert!(
        fake.requests().is_empty(),
        "a known chat: no reload, no read marker"
    );

    let unknown = fixtures::message("u1", "signal:bob", now_ms(), false, "hi");
    daemon_push(&mut app, "signal", Push::Message(unknown.clone()));
    daemon_push(&mut app, "signal", Push::Message(unknown));
    assert!(app.conversations_refresh_pending);
    tokio::task::yield_now().await;
    assert!(
        matches!(&fake.requests()[..], [Request::Conversations]),
        "one reload for an unknown chat, however many messages: {:?}",
        fake.requests()
    );
}

#[test]
fn a_message_in_a_closed_chat_notifies_once_whatever_pushes_its_row_again() {
    let (_dir, mut app) = fixture();
    let fresh = fixtures::message("o1", "imessage:chat1", now_ms(), false, "psst");
    daemon_push(&mut app, "imessage", Push::Message(fresh.clone()));
    let reacted = Message {
        reactions: vec![Reaction::new("👍", crate::model::Author::Me, now_ms())],
        ..fresh.clone()
    };
    daemon_push(&mut app, "imessage", Push::Message(reacted));
    let edited = Message {
        body: "psst, edited".into(),
        ..fresh
    };
    daemon_push(&mut app, "imessage", Push::Message(edited));
    assert_eq!(app.notified.shown.len(), 1, "{:?}", app.notified.shown);

    let next = fixtures::message("o2", "imessage:chat1", now_ms(), false, "again");
    daemon_push(&mut app, "imessage", Push::Message(next));
    assert_eq!(app.notified.shown.len(), 2, "another message notifies");
}

#[test]
fn a_message_seen_in_the_open_chat_never_notifies_later() {
    let (_dir, mut app) = fixture();
    let seen = fixtures::message("n1", "signal:alice", now_ms(), false, "hi");
    daemon_push(&mut app, "signal", Push::Message(seen.clone()));
    app.open = Some(conv("imessage:chat1"));
    let reacted = Message {
        reactions: vec![Reaction::new("👍", crate::model::Author::Me, now_ms())],
        ..seen
    };
    daemon_push(&mut app, "signal", Push::Message(reacted));
    assert!(app.notified.shown.is_empty(), "{:?}", app.notified.shown);
}

#[test]
fn nothing_notifies_before_the_first_conversation_list() {
    let (_dir, mut app) = fixture();
    app.loading = true;
    let early = fixtures::message("o1", "imessage:chat1", now_ms(), false, "psst");
    daemon_push(&mut app, "imessage", Push::Message(early.clone()));
    let convs = app.convs.clone();
    handle_msg(&mut app, Msg::Conversations(convs));
    assert!(!app.loading);
    let edited = Message {
        body: "psst, edited".into(),
        ..early
    };
    daemon_push(&mut app, "imessage", Push::Message(edited));
    assert!(
        app.notified.shown.is_empty(),
        "mutes are unknown until the list is in: {:?}",
        app.notified.shown
    );
}

#[test]
fn notified_ids_go_when_they_leave_the_window() {
    use crate::tui::notify::{NOTIFY_WINDOW_MS, Notified};
    let mut notified = Notified::default();
    assert!(notified.first("a", 1_000, 1_000));
    assert!(
        !notified.first("a", 1_000, 1_000),
        "a second push stays quiet"
    );
    assert!(notified.first("b", 1_000 + NOTIFY_WINDOW_MS, 1_000 + NOTIFY_WINDOW_MS));
    assert!(
        notified.first("a", 1_000, 1_000 + NOTIFY_WINDOW_MS),
        "the old id is gone"
    );
}

#[test]
fn notifications_are_for_fresh_unseen_messages_of_others() {
    use crate::tui::events::should_notify;
    let theirs = fixtures::message("n", "signal:alice", 100_000, false, "hi");
    let ours = Message {
        from_me: true,
        ..theirs.clone()
    };
    // (message, now, muted, unseen) -> notify
    for (m, now, muted, unseen, want) in [
        (&theirs, 100_000, false, true, true),
        (&theirs, 159_999, false, true, true),
        (&ours, 100_000, false, true, false),
        (&theirs, 160_000, false, true, false),
        (&theirs, 100_000, true, true, false),
        (&theirs, 100_000, false, false, false),
    ] {
        assert_eq!(
            should_notify(m, now, muted, unseen),
            want,
            "now {now} muted {muted} unseen {unseen}"
        );
    }
}

#[test]
fn notification_text_names_the_sender_and_previews_the_content() {
    use crate::tui::events::notification_text;
    let (_dir, mut app) = fixture();
    let m = fixtures::message("n", "signal:alice", 0, false, "hi");
    app.cfg.notification_preview = false;
    assert_eq!(
        notification_text(&app, &m),
        ("Alice Example".into(), "Alice: new message".into()),
        "preview off: the sender, never the text"
    );
    app.cfg.notification_preview = true;
    let text = |m: &Message| notification_text(&app, m);
    assert_eq!(text(&m), ("Alice Example".into(), "Alice: hi".into()));

    let mut file = Message {
        body: String::new(),
        sender: "Alice Example".into(),
        ..m
    };
    assert_eq!(text(&file).1, "new message", "the sender is the chat");
    file.attachments.push(Attachment {
        filename: Some("cat.jpg".into()),
        ..Attachment::new("n:a0".into(), "image/jpeg")
    });
    assert_eq!(text(&file).1, "cat.jpg");
    let stranger = fixtures::message("s", "signal:bob", 0, false, "yo");
    assert_eq!(text(&stranger), ("bob".into(), "Alice: yo".into()));
}

#[tokio::test]
async fn resync_reloads_the_list_and_then_the_open_chat() {
    // The daemon's list is the fixture's: the open chat still exists.
    let list = Arc::new(Mutex::new(Vec::new()));
    let daemon_list = Arc::clone(&list);
    let (_dir, mut app, mut fake) = fixture_with_fake(move |req| match req {
        Request::Conversations => Ok(Response::Conversations(daemon_list.lock().unwrap().clone())),
        _ => Ok(empty_page()),
    });
    *list.lock().unwrap() = app.convs.clone();
    handle_push(&mut app, Pushed::Resync);
    assert_eq!(app.status.text, "Resynced with the daemon");
    assert_eq!(
        fake.requests().len(),
        2,
        "the list and the accounts; the chat is fetched only once the list confirmed it"
    );
    assert_eq!(app.open, Some(conv("signal:alice")));
    fake.settle(&mut app).await;
    assert!(app.timeline.messages.is_empty(), "refetched from scratch");
    let reqs = fake.requests();
    assert!(
        matches!(reqs[0], Request::Conversations)
            && reqs.iter().any(|r| matches!(
                r,
                Request::History {
                    before_ts: None,
                    ..
                }
            )),
        "{reqs:?}"
    );
    // A plain `:reload` keeps the timeline as it is.
    app.timeline.messages = page_of("signal:alice", 3);
    app.focus = Focus::Sidebar;
    command(&mut app, "reload");
    fake.settle(&mut app).await;
    assert_eq!(
        app.timeline.messages.len(),
        3,
        "no refetch without a resync"
    );
}

#[tokio::test]
async fn resync_closes_an_open_chat_the_reloaded_list_no_longer_has() {
    // After `logout signal` the daemon lists only iMessage. Alice, open in the TUI, is gone.
    let (_dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::Conversations => Ok(Response::Conversations(vec![Conversation::new(
            conv("imessage:chat1"),
            Network::Imessage,
            ConvKind::Group,
            "Family",
        )])),
        Request::History { conv, .. } if conv.account == "signal" => {
            Err(anyhow::anyhow!("unknown chat"))
        }
        Request::History { .. } => Ok(empty_page()),
        _ => Ok(Response::Ok),
    });
    app.focus = Focus::Composer;
    app.sidebar_sel = 2;
    handle_push(&mut app, Pushed::Resync);
    fake.settle(&mut app).await;
    assert_eq!(
        app.open,
        Some(conv("imessage:chat1")),
        "the first chat opens"
    );
    assert_eq!(app.sidebar_sel, 0);
    assert!(
        app.status.alerts.is_empty(),
        "no stale history request: {}",
        app.status.text
    );
    assert!(
        !fake.requests().iter().any(|r| matches!(
            r,
            Request::History { conv, .. } if conv == &"signal:alice".parse().unwrap()
        )),
        "{:?}",
        fake.requests()
    );

    // With nothing left to open: empty timeline, the list focused.
    let (_dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::Conversations => Ok(Response::Conversations(Vec::new())),
        Request::Accounts => Ok(Response::Accounts(Vec::new())),
        _ => Err(anyhow::anyhow!("unknown chat")),
    });
    app.focus = Focus::Timeline;
    handle_push(&mut app, Pushed::Resync);
    fake.settle(&mut app).await;
    assert_eq!(
        (app.open, app.timeline.messages.len(), app.focus),
        (None, 0, Focus::Sidebar)
    );
    assert!(app.status.alerts.is_empty(), "{}", app.status.text);
    assert!(app.pending_open.is_none());
}

#[test]
fn removing_the_open_conversation_closes_it() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    app.sidebar_sel = 2;
    daemon_push(
        &mut app,
        "imessage",
        Push::ConversationRemoved {
            conv: conv("imessage:chat1"),
        },
    );
    assert_eq!(app.convs.len(), 2);
    assert_eq!(
        app.open,
        Some(conv("signal:alice")),
        "another chat stays open"
    );
    assert_eq!(app.focus, Focus::Timeline);

    daemon_push(
        &mut app,
        "signal",
        Push::ConversationRemoved {
            conv: conv("signal:alice"),
        },
    );
    assert_eq!(app.open, None);
    assert!(app.timeline.messages.is_empty());
    assert_eq!((app.timeline.cursor, app.focus), (0, Focus::Sidebar));
    assert_eq!(app.sidebar_sel, 0);
}

#[test]
fn a_removed_message_keeps_the_cursor_on_its_message() {
    let (_dir, mut app) = fixture();
    let remove = |app: &mut App, conv: &str, id: &str| {
        daemon_push(
            app,
            "signal",
            Push::MessageRemoved {
                conv: crate::tui::tests::conv(conv),
                message_id: id.into(),
            },
        );
    };
    app.timeline.cursor = 3;
    remove(&mut app, "imessage:chat1", "m1");
    remove(&mut app, "signal:alice", "nope");
    assert_eq!(
        app.timeline.messages.len(),
        6,
        "other chat or unknown id: untouched"
    );
    remove(&mut app, "signal:alice", "m1");
    assert_eq!(ids(&app), ["m2", "m3", "m4", "m5", "m6"]);
    assert_eq!(
        app.timeline.cursor, 2,
        "before the cursor: it moves up with its message"
    );
    remove(&mut app, "signal:alice", "m5");
    assert_eq!(app.timeline.cursor, 2, "after the cursor: no move");
    app.timeline.cursor = 3;
    app.timeline.top_line = Some(1);
    remove(&mut app, "signal:alice", "m6");
    assert_eq!(
        (app.timeline.cursor, app.timeline.top_line),
        (2, None),
        "the last one: back onto the end"
    );
    for id in ["m2", "m3", "m4"] {
        remove(&mut app, "signal:alice", id);
    }
    assert_eq!((app.timeline.messages.len(), app.timeline.cursor), (0, 0));
}

#[tokio::test]
async fn a_push_batch_of_the_open_chat_is_marked_read_once() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    // The batch ends before now, so the read marker reaches its newest message.
    app.now = jiff::Timestamp::now;
    let now = now_ms() - 1_000;
    let batch: Vec<_> = (0..50)
        .map(|i| fixtures::message(&format!("n{i}"), "signal:alice", now + i, false, "hi"))
        .collect();
    for m in &batch {
        handle_push(
            &mut app,
            Pushed::Account(AccountPush {
                account: "signal".into(),
                push: Push::Message(m.clone()),
            }),
        );
    }
    crate::tui::events::after_pushes(&mut app);
    fake.settle(&mut app).await;
    let newest = batch.last().unwrap().ts;
    assert!(
        matches!(&fake.requests()[..], [Request::MarkRead { upto_ts, .. }] if *upto_ts == newest),
        "{:?}",
        fake.requests()
    );
}

#[tokio::test]
async fn a_backfill_of_the_open_chat_sends_no_read() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.timeline.oldest_reached = false;
    let first = app.timeline.messages[0].ts;
    for i in 1..=50 {
        let old = fixtures::message(&format!("b{i}"), "signal:alice", first - i, false, "old");
        daemon_push(&mut app, "signal", Push::Message(old));
    }
    fake.settle(&mut app).await;
    assert!(fake.requests().is_empty(), "{:?}", fake.requests());
    assert_eq!(app.timeline.messages.len(), 6, "left for paging");
}

#[tokio::test]
async fn resync_fetches_the_account_states_again() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::Accounts => Ok(Response::Accounts(vec![
            Account {
                id: "signal".into(),
                network: Network::Signal,
                label: "signal".into(),
                state: ConnState::Error("token revoked".into()),
            },
            Account {
                id: "imessage".into(),
                network: Network::Imessage,
                label: "imessage".into(),
                state: ConnState::Connected,
            },
        ])),
        _ => Ok(empty_page()),
    });
    // The pushes of both changes were dropped: the TUI still knows the old states.
    app.status.alert("imessage: boom");
    handle_push(&mut app, Pushed::Resync);
    assert!(
        fake.requests()
            .iter()
            .any(|r| matches!(r, Request::Accounts)),
        "{:?}",
        fake.requests()
    );
    fake.settle(&mut app).await;
    let states: Vec<_> = app.accounts.iter().map(|a| a.state.clone()).collect();
    assert_eq!(
        states,
        [
            ConnState::Error("token revoked".into()),
            ConnState::Connected
        ]
    );
    assert_eq!(app.status.alerts, ["signal: token revoked"]);
}

// ---------------------------------------------------------------------------------------------
// Merged chats

#[tokio::test]
async fn a_merged_open_chat_is_followed_with_its_selection_and_unsaved_draft() {
    let (_dir, mut app, mut fake) = drafting();
    app.tab_selection
        .insert(Some(Network::Signal), conv("signal:alice"));
    app.sidebar_sel = 0;
    app.focus = Focus::Composer;
    press(&mut app, "half typed");

    merge_alice(&mut app, None);

    let into = conv("signal:alice-pn");
    assert_eq!(app.open, Some(into.clone()));
    assert_eq!(app.selected_id(), Some(into.clone()));
    assert!(!app.convs.iter().any(|c| c.id == conv("signal:alice")));
    assert_eq!(app.tab_selection.get(&Some(Network::Signal)), Some(&into));
    assert!(
        app.timeline.messages.is_empty(),
        "reopened at the newest page"
    );
    assert_eq!(
        app.composer.field.text(),
        "half typed",
        "the unsaved text stays"
    );
    assert_eq!(app.drafts.conv, Some(into.clone()));
    fake.settle(&mut app).await;
    assert!(
        fake.requests().iter().any(|r| matches!(r,
            Request::History { conv: c, before_ts: None, after_ts: None, .. } if *c == into)),
        "{:?}",
        fake.requests()
    );
    let t0 = Instant::now();
    assert!(
        !crate::tui::drafts::flush(&mut app, t0),
        "unsaved, not yet rested"
    );
    assert!(crate::tui::drafts::flush(
        &mut app,
        t0 + crate::tui::drafts::DRAFT_DEBOUNCE
    ));
    fake.settle(&mut app).await;
    assert_eq!(
        saved_drafts(&fake),
        [("signal:alice-pn".into(), "half typed".into(), None)],
        "saved to the new key"
    );
}

#[tokio::test]
async fn a_merge_brings_the_merged_draft_and_leaves_other_chats_alone() {
    let (_dir, mut app, _fake) = drafting();
    merge_alice(
        &mut app,
        Some(crate::model::Draft::of("from the old key", None)),
    );
    assert_eq!(
        app.composer.field.text(),
        "from the old key",
        "nothing unsaved: the merged one"
    );
    assert_eq!(app.drafts.saved.body, "from the old key");

    // Neither open nor selected: only the row goes. A merge into a chat not listed is a removal.
    app.sidebar_sel = app.position_of(&conv("imessage:chat1")).unwrap();
    daemon_push(
        &mut app,
        "signal",
        Push::ConversationMerged {
            from: conv("signal:g:abcd"),
            into: conv("signal:g:unknown"),
        },
    );
    assert_eq!(app.open, Some(conv("signal:alice-pn")));
    assert_eq!(app.selected_id(), Some(conv("imessage:chat1")));
    assert!(!app.convs.iter().any(|c| c.id == conv("signal:g:abcd")));
}

#[tokio::test]
async fn a_search_showing_hits_of_a_merged_chat_follows_it() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::Search { .. } => Ok(Response::Messages {
            messages: vec![fixtures::message(
                "signal:alice-pn:1",
                "signal:alice-pn",
                5,
                false,
                "hit",
            )],
            more: false,
        }),
        _ => Ok(empty_page()),
    });
    let hit = |conv: &str| fixtures::message(&format!("{conv}:1"), conv, 5, false, "hit");
    app.search = Some(Search {
        query: "hit".into(),
        results: vec![hit("signal:alice"), hit("imessage:chat1")],
        sel: 1,
        editing: false,
        asked: None,
        scope: SearchScope::Conversation(conv("signal:alice")),
    });
    merge_alice(&mut app, None);
    let scope = app.search.as_ref().map(|s| s.scope.clone());
    assert_eq!(
        scope,
        Some(SearchScope::Conversation(conv("signal:alice-pn")))
    );
    fake.settle(&mut app).await;
    assert!(
        fake.requests().iter().any(|r| matches!(r,
            Request::Search { query, scope: SearchScope::Conversation(c), .. }
                if query == "hit" && *c == conv("signal:alice-pn"))),
        "asked again: {:?}",
        fake.requests()
    );
    let results: Vec<String> = app
        .search
        .as_ref()
        .unwrap()
        .results
        .iter()
        .map(|m| m.id.clone())
        .collect();
    assert_eq!(results, ["signal:alice-pn:1"]);

    // While a new query is typed, the old key's hits go.
    let search = app.search.as_mut().unwrap();
    search.editing = true;
    search.results = vec![hit("imessage:chat1"), hit("signal:g:abcd")];
    search.sel = 1;
    let mut row = app.convs[0].clone();
    row.id = conv("signal:g:new");
    daemon_push(&mut app, "signal", Push::Conversation(row));
    daemon_push(
        &mut app,
        "signal",
        Push::ConversationMerged {
            from: conv("signal:g:abcd"),
            into: conv("signal:g:new"),
        },
    );
    let s = app.search.as_ref().unwrap();
    assert_eq!((s.results.len(), s.sel), (1, 0));
    assert_eq!(s.results[0].conv, conv("imessage:chat1"));
}

#[test]
fn a_run_with_notifications_off_shows_none_and_one_with_them_on_shows_them() {
    let (_dir, mut app) = fixture();
    app.notifications = Notifications::Off;
    let hushed = fixtures::message("q1", "imessage:chat1", now_ms(), false, "psst");
    daemon_push(&mut app, "imessage", Push::Message(hushed));
    assert!(app.notified.shown.is_empty(), "{:?}", app.notified.shown);
    app.notifications = Notifications::Osascript;
    let loud = fixtures::message("q2", "imessage:chat1", now_ms(), false, "hey");
    daemon_push(&mut app, "imessage", Push::Message(loud));
    assert_eq!(app.notified.shown.len(), 1, "{:?}", app.notified.shown);
}
