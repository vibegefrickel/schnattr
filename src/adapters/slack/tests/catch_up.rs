//! Which conversations are complete, and the catch-up after a fresh connection.

use super::*;

#[test]
fn active_threads_are_kept_and_asked_again_after_time_away() {
    let mut p = Progress::default();
    for i in 0..12 {
        p.thread_activity(
            &format!("17123400{i:02}.000000"),
            &format!("17123450{i:02}.000000"),
        );
    }
    assert_eq!(p.active.len(), 10);
    assert!(
        !p.active.contains_key("1712340000.000000"),
        "the stalest went"
    );
    p.thread_activity("1712340011.000000", "1712345005.000000");
    assert_eq!(
        p.active["1712340011.000000"], "1712345011.000000",
        "never back"
    );
    // Four days before the newest message: too old to ask again.
    p.thread_activity("1712000000.000000", "1712000001.000000");
    p.active
        .insert("1712000000.000000".into(), "1712000001.000000".into());
    p.newest = "1712345900.000000".into();
    p.imported(&history(&["1712345950.000000"], false));
    assert_eq!(p.rechecks.len(), 10);
    assert!(!p.rechecks.contains_key("1712000000.000000"));
    assert!(p.threads.is_empty(), "not fetched whole again");
    assert_eq!(
        p.next_step(),
        Some(Step::Recheck(
            "1712340002.000000".into(),
            "1712345002.000000".into()
        )),
        "asked from the newest reply seen"
    );
    p.imported(&history(&[], false));
    assert_eq!(p.rechecks.len(), 10, "queued once");
    p.thread_done("1712340002.000000");
    assert_eq!(p.rechecks.len(), 9);
    // A page that cannot be fetched leaves a gap up to now.
    p.missed("1712346000.000000");
    assert_eq!(
        p.gaps,
        [Gap {
            after: "1712345950.000000".into(),
            before: "1712346000.000000".into()
        }]
    );
}

#[test]
fn repeated_catch_up_failures_leave_one_gap() {
    let gap = |after: &str, before: &str| Gap {
        after: after.into(),
        before: before.into(),
    };
    let mut p = Progress {
        newest: "1712345900.000000".into(),
        ..Progress::default()
    };
    p.missed("1712346000.000000");
    p.missed("1712346100.000000");
    assert_eq!(
        p.gaps,
        [gap("1712345900.000000", "1712346100.000000")],
        "an overlapping gap grows"
    );
    // A gap of the backfill that the new one touches, and one apart from it.
    p.gaps = vec![
        gap("1712300000.000000", "1712345000.000000"),
        gap("1712346200.000000", "1712346300.000000"),
    ];
    p.newest = "1712346300.000000".into();
    p.missed("1712346400.000000");
    p.newest = "1712346400.000000".into();
    p.missed("1712346500.000000");
    assert_eq!(
        p.gaps,
        [
            gap("1712300000.000000", "1712345000.000000"),
            gap("1712346200.000000", "1712346500.000000"),
        ],
        "touching gaps become one"
    );
    p.missed("1712346400.000000");
    assert_eq!(p.gaps.len(), 2, "nothing past the newest message seen");
}

#[test]
fn a_page_of_a_gap_that_a_catch_up_merged_meanwhile_still_shrinks_it() {
    let gap = |after: &str, before: &str| Gap {
        after: after.into(),
        before: before.into(),
    };
    let mut p = Progress {
        newest: "1712345900.000000".into(),
        ..Progress::default()
    };
    p.missed("1712346000.000000");
    let Some(Step::Gap(fetched)) = p.next_step() else {
        panic!("a gap first")
    };
    // The catch-up fails again while the page of the gap is on its way.
    p.missed("1712346100.000000");
    p.gap_filled(
        &fetched,
        &history(&["1712345990.000000", "1712345950.000000"], true),
    );
    assert_eq!(
        p.gaps,
        [
            gap("1712346000.000000", "1712346100.000000"),
            gap("1712345900.000000", "1712345950.000000"),
        ],
        "the page filled the middle; above and below it stay"
    );
    // The last page of what remains below closes that part.
    let below = gap("1712345900.000000", "1712345950.000000");
    p.gap_filled(&below, &history(&["1712345920.000000"], false));
    assert_eq!(p.gaps, [gap("1712346000.000000", "1712346100.000000")]);
}

#[tokio::test]
async fn the_catch_up_asks_from_the_newest_message_seen_and_leaves_the_rest_to_the_backfill() {
    let routes = Routes::start().await;
    let mut file = own_file();
    let progress = |newest: &str, last_activity| Progress {
        newest: newest.into(),
        oldest: "1712000000.000000".into(),
        last_activity,
        ..Progress::default()
    };
    let mut d1 = progress("1712345700.000000", 2);
    d1.active
        .insert("1712345600.000000".into(), "1712345690.000000".into());
    file.conversations.insert("D1".into(), d1);
    file.conversations
        .insert("C1".into(), progress("1712345800.000000", 5));
    file.conversations
        .insert("C2".into(), progress("1712345800.000000", 9));
    let (state, mut rx, dir) = state(&routes, file);
    follow(&state, &["D1", "C1"]);
    routes.ok(
        "conversations.history",
        r#"{"ok":true,"has_more":true,"messages":[
            {"user":"U1","text":"newest","ts":"1712345950.000000"},
            {"user":"U1","text":"older","ts":"1712345900.000000"}]}"#,
    );
    routes.ok(
        "conversations.history",
        r#"{"ok":true,"has_more":false,"messages":[{"user":"U1","text":"dm","ts":"1712345750.000000"}]}"#,
    );
    state.coverage.lock().unwrap().connected();
    state.catch_up().await;
    let asked: Vec<BTreeMap<String, String>> = requests_to(&routes, "/api/conversations.history")
        .iter()
        .map(|r| form_of(r))
        .collect();
    let bounds: Vec<(&str, &str)> = asked
        .iter()
        .map(|f| (f["channel"].as_str(), f["oldest"].as_str()))
        .collect();
    assert_eq!(
        bounds,
        [("c1", "1712345800.000000"), ("d1", "1712345700.000000")],
        "the most recent first; C2 still waits for its start-up page"
    );
    assert_eq!(messages(&drain_events(&mut rx)).len(), 3);
    let c1 = state.progress_of("C1");
    assert_eq!(c1.newest, "1712345950.000000");
    assert_eq!(
        c1.gaps,
        [Gap {
            after: "1712345800.000000".into(),
            before: "1712345900.000000".into()
        }]
    );
    let d1 = state.progress_of("D1");
    assert!(d1.gaps.is_empty());
    assert_eq!(
        d1.rechecks,
        BTreeMap::from([("1712345600.000000".into(), "1712345690.000000".into())]),
        "the active thread is asked again from its newest reply"
    );
    assert!(state.coverage.lock().unwrap().is_current("C1"));
    state.flush().await;
    let saved = AccountFile::load(&dir.path().join("slack.json"))
        .unwrap()
        .unwrap();
    assert_eq!(saved.conversations["C1"].gaps.len(), 1);

    // Unreachable pages leave a gap from the newest message seen up to now.
    state.coverage.lock().unwrap().connected();
    state.catch_up().await;
    let d1 = state.progress_of("D1");
    assert_eq!(d1.gaps.len(), 1);
    assert_eq!(d1.gaps[0].after, "1712345750.000000");
    assert!(state.coverage.lock().unwrap().is_current("D1"));

    // Without a connection there is nothing to catch up to.
    state.coverage.lock().unwrap().connected();
    state.coverage.lock().unwrap().disconnected();
    let before = routes.requests().len();
    state.catch_up().await;
    assert_eq!(routes.requests().len(), before);
}

#[tokio::test]
async fn a_catch_up_asks_once_more_after_a_broken_connection() {
    let routes = Routes::start().await;
    let mut file = own_file();
    let newest = "1712345800.000000";
    file.conversations.insert(
        "C1".into(),
        Progress {
            newest: newest.into(),
            oldest: "1712000000.000000".into(),
            ..Progress::default()
        },
    );
    let (state, mut rx, _dir) = state(&routes, file);
    follow(&state, &["C1"]);
    // An empty answer closes the connection before a response, as a dead pooled one does.
    routes.on("/api/conversations.history", String::new());
    routes.ok(
        "conversations.history",
        r#"{"ok":true,"has_more":false,"messages":[{"user":"U1","text":"hi","ts":"1712345900.000000"}]}"#,
    );
    state.coverage.lock().unwrap().connected();
    state.catch_up().await;
    assert_eq!(requests_to(&routes, "/api/conversations.history").len(), 2);
    assert_eq!(messages(&drain_events(&mut rx)).len(), 1);
    let c1 = state.progress_of("C1");
    assert_eq!(c1.newest, "1712345900.000000");
    assert!(c1.gaps.is_empty(), "the second answer leaves no gap");

    // A Slack error is an answer: the catch-up does not ask again.
    state.coverage.lock().unwrap().connected();
    state.catch_up().await;
    assert_eq!(requests_to(&routes, "/api/conversations.history").len(), 3);
    assert_eq!(state.progress_of("C1").gaps.len(), 1);
}

#[tokio::test]
async fn a_catch_up_marks_a_chat_slack_cannot_find_and_then_skips_it() {
    let routes = Routes::start().await;
    let mut file = own_file();
    file.conversations.insert(
        "D1".into(),
        Progress {
            newest: "1712345800.000000".into(),
            oldest: "1712000000.000000".into(),
            ..Progress::default()
        },
    );
    let (state, _rx, _dir) = state(&routes, file);
    follow(&state, &["D1"]);
    failed(&routes, "conversations.history", "channel_not_found");
    state.coverage.lock().unwrap().connected();
    state.catch_up().await;
    let d1 = state.progress_of("D1");
    assert!(d1.unreadable);
    assert!(d1.gaps.is_empty(), "no gap for the backfill");
    assert_eq!(requests_to(&routes, "/api/conversations.history").len(), 1);

    // The next catch-up covers it without a request.
    state.coverage.lock().unwrap().connected();
    state.catch_up().await;
    assert_eq!(requests_to(&routes, "/api/conversations.history").len(), 1);
    let coverage = state.coverage.lock().unwrap();
    assert!(coverage.is_current("D1") && !coverage.is_due("D1"));
}

#[tokio::test]
async fn a_fresh_connection_starts_a_catch_up_and_a_refresh_does_not() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = live_state(&routes, &["D1"]);
    state.update("D1", |p| p.newest = "1712345700.000000".into());
    follow(&state, &["D1"]);
    routes.ok(
        "conversations.history",
        r#"{"ok":true,"has_more":false,"messages":[{"user":"U1","text":"missed","ts":"1712345750.000000"}]}"#,
    );
    let (first, first_remote) = fake_socket();
    let (second, second_remote) = fake_socket();
    first_remote.push(HELLO);
    first_remote.push(r#"{"type":"disconnect","reason":"warning"}"#);
    second_remote.push(HELLO);
    let link = FakeLink::with(vec![Ok(first), Ok(second)]);
    let refreshed = async {
        events_until(&mut rx, |e| messages(e).len() == 1).await;
        while link.connects() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Time for a catch-up the refresh must not start.
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    tokio::select! {
        _ = state.live(&link) => panic!("the live loop ended"),
        () = refreshed => {}
    }
    assert_eq!(
        requests_to(&routes, "/api/conversations.history").len(),
        1,
        "{:?}",
        routes.lines()
    );
    drop((first_remote, second_remote));
}
