//! The backfill: its steps, its progress in `slack.json` and its loop.

use super::*;

#[test]
fn the_first_page_starts_the_walk_and_a_late_restart_leaves_a_gap() {
    let mut p = Progress::default();
    p.imported(&history(&["1700000003.000000", "1700000002.000000"], true));
    assert_eq!(
        (p.newest.as_str(), p.oldest.as_str(), p.complete),
        ("1700000003.000000", "1700000002.000000", false)
    );
    assert_eq!(p.last_activity, 1_700_000_003_000);
    assert_eq!(p.next_step(), Some(Step::Older("1700000002.000000".into())));
    // Back after a long time: the newest page does not reach the last message seen.
    p.imported(&history(&["1700000009.000000", "1700000008.000000"], true));
    let gap = Gap {
        after: "1700000003.000000".into(),
        before: "1700000008.000000".into(),
    };
    assert_eq!(p.gaps, std::slice::from_ref(&gap));
    assert_eq!(p.newest, "1700000009.000000");
    assert_eq!(
        p.oldest, "1700000002.000000",
        "the walk back stays where it was"
    );
    assert_eq!(p.next_step(), Some(Step::Gap(gap.clone())), "gaps first");
    p.gap_filled(
        &gap,
        &history(&["1700000007.000000", "1700000006.000000"], true),
    );
    let rest = Gap {
        after: "1700000003.000000".into(),
        before: "1700000006.000000".into(),
    };
    assert_eq!(p.gaps, std::slice::from_ref(&rest));
    p.gap_filled(&rest, &history(&["1700000005.000000"], false));
    assert!(p.gaps.is_empty());
    // Back soon: everything new fits the page.
    p.imported(&history(&["1700000010.000000"], false));
    assert!(p.gaps.is_empty());
    assert_eq!(p.newest, "1700000010.000000");
    // An empty conversation has nothing to walk.
    let mut empty = Progress::default();
    empty.imported(&history(&[], false));
    assert!(empty.complete && empty.next_step().is_none());
}

#[test]
fn the_walk_back_queues_threads_once_and_ends_at_the_first_message() {
    let mut p = Progress::default();
    let mut first = history(&["1700000003.000000", "1700000002.000000"], true);
    first.messages[1].reply_count = 2;
    first.messages[1].thread_ts = "1700000002.000000".into();
    p.imported(&first);
    assert_eq!(p.threads, ["1700000002.000000"]);
    assert_eq!(
        p.next_step(),
        Some(Step::Thread("1700000002.000000".into())),
        "threads before older pages"
    );
    p.thread_done("1700000002.000000");
    let mut older = history(&["1700000001.000000", "1700000000.500000"], true);
    older.messages[0].reply_count = 1;
    p.walked_back(&older);
    assert_eq!(
        (p.oldest.as_str(), p.complete),
        ("1700000000.500000", false)
    );
    assert_eq!(p.threads, ["1700000001.000000"]);
    // A page seen again (a retried step) queues nothing twice.
    p.gap_filled(&Gap::default(), &older);
    assert_eq!(p.threads, ["1700000001.000000"], "queued once");
    p.thread_done("1700000001.000000");
    p.walked_back(&history(&["1700000000.100000"], false));
    assert!(p.complete && p.next_step().is_none());
    assert_eq!(p.oldest, "1700000000.100000");
    let mut stuck = Progress {
        oldest: "5.0".into(),
        ..Progress::default()
    };
    stuck.walked_back(&history(&["6.0"], true));
    assert!(stuck.complete, "a page with nothing older ends the walk");
}

#[test]
fn the_backfill_walks_the_most_recent_known_conversation_first() {
    let progress = BTreeMap::from([
        (
            "C1".to_owned(),
            Progress {
                last_activity: 5,
                oldest: "5.0".into(),
                ..Progress::default()
            },
        ),
        (
            "D1".to_owned(),
            Progress {
                last_activity: 9,
                oldest: "9.0".into(),
                ..Progress::default()
            },
        ),
        (
            "G1".to_owned(),
            Progress {
                last_activity: 7,
                complete: true,
                ..Progress::default()
            },
        ),
        (
            "C9".to_owned(),
            Progress {
                last_activity: 99,
                ..Progress::default()
            },
        ),
    ]);
    let known = BTreeSet::from(["C1", "D1", "G1"].map(String::from));
    let mut skipped = BTreeSet::new();
    assert_eq!(
        next_conversation(&progress, &known, &skipped),
        Some(("D1".to_owned(), Step::Older("9.0".into())))
    );
    skipped.insert("D1".to_owned());
    assert_eq!(
        next_conversation(&progress, &known, &skipped),
        Some(("C1".to_owned(), Step::Older("5.0".into())))
    );
    skipped.insert("C1".to_owned());
    assert_eq!(
        next_conversation(&progress, &known, &skipped),
        None,
        "G1 is complete, C9 not imported this run"
    );
}

#[test]
fn failing_steps_are_retried_then_left_for_the_next_pass() {
    let mut pass = Pass::default();
    let flaky = anyhow::anyhow!("connection reset");
    for _ in 0..3 {
        assert_eq!(pass.failed("C1", &flaky), Some(Duration::from_secs(30)));
    }
    assert_eq!(pass.failed("C1", &flaky), None);
    assert!(pass.skipped.contains("C1"));
    assert_eq!(
        pass.failed("C2", &error_of("not_in_channel", "slack.acme")),
        None,
        "no retry helps"
    );
    assert!(pass.skipped.contains("C2"));
}

#[test]
fn an_unreadable_conversation_has_no_step_until_a_page_or_a_live_message() {
    let mut p = Progress {
        oldest: "5.0".into(),
        unreadable: true,
        ..Progress::default()
    };
    assert_eq!(p.next_step(), None);
    p.saw("6.0");
    assert!(!p.unreadable, "a live message");
    assert_eq!(p.next_step(), Some(Step::Older("5.0".into())));
    p.unreadable = true;
    p.imported(&history(&[], false));
    assert!(!p.unreadable, "an empty start-up page");
}

#[test]
fn backfill_progress_survives_a_restart_in_slack_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("slack.json");
    let mut file = own_file();
    file.conversations.insert(
        "C1".into(),
        Progress {
            newest: "1700000009.000000".into(),
            oldest: "1700000002.000000".into(),
            complete: false,
            gaps: vec![Gap {
                after: "1700000003.000000".into(),
                before: "1700000008.000000".into(),
            }],
            threads: vec!["1700000002.000000".into()],
            rechecks: BTreeMap::from([("1700000001.000000".into(), "1700000001.500000".into())]),
            last_activity: 1_700_000_009_000,
            active: BTreeMap::from([("1700000002.000000".into(), "1700000007.000000".into())]),
            unreadable: true,
        },
    );
    file.save(&path).unwrap();
    assert_eq!(AccountFile::load(&path).unwrap(), Some(file));
    std::fs::write(
        &path,
        br#"{"team":"ACME","conversations":{"D1":{"oldest":"1.0"}}}"#,
    )
    .unwrap();
    let old = AccountFile::load(&path).unwrap().unwrap();
    let p = &old.conversations["D1"];
    assert_eq!(p.oldest, "1.0");
    assert!(!p.complete && p.gaps.is_empty() && p.threads.is_empty() && p.newest.is_empty());
    assert!(!p.unreadable, "a file from before the field is readable");
}

#[test]
fn a_page_with_one_unreadable_message_keeps_the_others() {
    let page: HistoryPage = serde_json::from_str(
        r#"{"messages":[
            {"ts":"1712345678.000100","user":"U1","text":"one"},
            {"ts":"1712345678.000200","user":"U1","text":"odd","reply_count":"many"},
            {"ts":"1712345678.000300","user":"U1","text":"three"}
        ],"has_more":false}"#,
    )
    .unwrap();
    let texts: Vec<&str> = page.messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(
        texts,
        ["one", "three"],
        "the odd one is dropped, not the page"
    );
}

#[test]
fn a_page_where_no_message_parses_does_not_end_the_walk_back() {
    let page = |json: &str| serde_json::from_str::<HistoryPage>(json).unwrap();
    let mut p = Progress::default();
    p.imported(&page(
        r#"{"messages":[{"ts":"1700000003.000000","text":"new"}],"has_more":true}"#,
    ));
    let unreadable =
        page(r#"{"messages":[{"ts":"1700000002.000000","reply_count":"many"}],"has_more":true}"#);
    assert!(unreadable.messages.is_empty());
    p.walked_back(&unreadable);
    assert_eq!(
        (p.oldest.as_str(), p.complete),
        ("1700000002.000000", false),
        "the walk goes on below the unreadable page"
    );
    assert_eq!(p.next_step(), Some(Step::Older("1700000002.000000".into())));
    p.walked_back(&page(
        r#"{"messages":[{"ts":"1700000001.000000","text":"old"}],"has_more":false}"#,
    ));
    assert_eq!((p.oldest.as_str(), p.complete), ("1700000001.000000", true));
}

#[tokio::test]
async fn a_restart_resumes_the_backfill_where_it_stopped() {
    let routes = Routes::start().await;
    let mut file = own_file();
    file.conversations.insert(
        "D1".into(),
        Progress {
            newest: "1712345700.000200".into(),
            oldest: "1712345500.000000".into(),
            last_activity: 1,
            ..Progress::default()
        },
    );
    file.conversations.insert(
        "C1".into(),
        Progress {
            complete: true,
            ..Progress::default()
        },
    );
    let (state, _rx, _dir) = state(&routes, file);
    state
        .known
        .lock()
        .unwrap()
        .extend(["D1".to_owned(), "C1".to_owned()]);
    routes.ok(
        "conversations.history",
        r#"{"ok":true,"has_more":false,"messages":[]}"#,
    );
    let pass = state.backfill_pass().await;
    assert_eq!(pass.steps, 1);
    let request = routes.requests().pop().unwrap();
    assert!(
        request.ends_with("channel=d1&limit=200&latest=1712345500.000000"),
        "{request}"
    );
    assert!(state.progress_of("D1").complete);
}

#[tokio::test]
async fn a_backfill_that_slack_answers_with_channel_not_found_stops_until_the_next_start() {
    let routes = Routes::start().await;
    let mut file = own_file();
    file.conversations.insert(
        "D1".into(),
        Progress {
            newest: "1712345700.000200".into(),
            oldest: "1712345500.000000".into(),
            ..Progress::default()
        },
    );
    let (state, _rx, dir) = state(&routes, file);
    state.known.lock().unwrap().insert("D1".to_owned());
    failed(&routes, "conversations.history", "channel_not_found");
    let pass = state.backfill_pass().await;
    assert_eq!(pass.steps, 0);
    assert!(
        pass.skipped.is_empty(),
        "marked, not left for the next pass"
    );
    assert_eq!(requests_to(&routes, "/api/conversations.history").len(), 1);
    assert!(state.progress_of("D1").unreadable);
    state.flush().await;
    let saved = AccountFile::load(&dir.path().join("slack.json"))
        .unwrap()
        .unwrap();
    assert!(saved.conversations["D1"].unreadable);
    let again = state.backfill_pass().await;
    assert_eq!(again.steps, 0);
    assert_eq!(
        requests_to(&routes, "/api/conversations.history").len(),
        1,
        "not asked again"
    );
}

#[tokio::test]
async fn a_thread_that_slack_refuses_leaves_the_backfill() {
    let routes = Routes::start().await;
    let mut file = own_file();
    file.conversations.insert(
        "C1".into(),
        Progress {
            complete: true,
            threads: vec!["1712345600.000100".into()],
            ..Progress::default()
        },
    );
    let (state, _rx, _dir) = state(&routes, file);
    state.known.lock().unwrap().insert("C1".to_owned());
    failed(&routes, "conversations.replies", "access_denied");
    let pass = state.backfill_pass().await;
    assert_eq!(pass.steps, 1, "the step is done, not failed");
    assert!(state.progress_of("C1").threads.is_empty());
    assert_eq!(requests_to(&routes, "/api/conversations.replies").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn progress_is_written_a_little_after_it_changed_one_write_at_a_time() {
    let routes = Routes::start().await;
    let (state, _rx, dir) = state(&routes, own_file());
    let path = dir.path().join("slack.json");
    let _saver = AbortOnDrop(tokio::spawn(Arc::clone(&state).saver()));
    state.file.lock().unwrap().conversations.insert(
        "D1".into(),
        Progress {
            newest: "1.0".into(),
            ..Progress::default()
        },
    );
    for _ in 0..3 {
        state.save_progress();
    }
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(!path.exists(), "not yet");
    tokio::time::sleep(Duration::from_secs(6)).await;
    for _ in 0..1000 {
        if path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let saved = AccountFile::load(&path).unwrap().unwrap();
    assert_eq!(saved.conversations["D1"].newest, "1.0");
    // Writes at the same time take turns on the temporary file.
    futures::future::join_all((0..8).map(|_| state.flush())).await;
    assert_eq!(AccountFile::load(&path).unwrap(), Some(saved));
    assert!(!path.with_extension("tmp").exists());
}

/// Wait until `routes` has seen `count` requests to `path` (at most five seconds).
async fn wait_for_requests(routes: &Routes, path: &str, count: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while requests_to(routes, path).len() < count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {count} requests to {path}: {:?}", routes.lines()));
}

#[tokio::test]
async fn a_gap_and_an_active_thread_are_filled_page_by_page() {
    let routes = Routes::start().await;
    let mut file = own_file();
    file.conversations.insert(
        "C1".into(),
        Progress {
            complete: true,
            newest: "1712345900.000000".into(),
            gaps: vec![Gap {
                after: "1712345700.000000".into(),
                before: "1712345800.000000".into(),
            }],
            rechecks: BTreeMap::from([(
                "1712345600.000100".to_owned(),
                "1712345650.000000".to_owned(),
            )]),
            ..Progress::default()
        },
    );
    let (state, mut rx, _dir) = state(&routes, file);
    state.known.lock().unwrap().insert("C1".to_owned());
    routes.ok(
        "conversations.history",
        r#"{"ok":true,"has_more":false,"messages":[{"user":"U1","text":"in the gap",
            "ts":"1712345750.000000"}]}"#,
    );
    routes.ok(
        "conversations.replies",
        r#"{"ok":true,"has_more":true,"response_metadata":{"next_cursor":"more"},"messages":[
            {"user":"U1","text":"parent","ts":"1712345600.000100","thread_ts":"1712345600.000100"},
            {"user":"U2","text":"late reply","ts":"1712345660.000000","thread_ts":"1712345600.000100"}]}"#,
    );
    routes.ok(
        "conversations.replies",
        r#"{"ok":true,"has_more":false,"response_metadata":{"next_cursor":""},"messages":[
            {"user":"U1","text":"later still","ts":"1712345670.000000","thread_ts":"1712345600.000100"}]}"#,
    );
    let pass = state.backfill_pass().await;
    assert_eq!((pass.steps, pass.messages), (2, 3), "{:?}", routes.lines());

    let history = requests_to(&routes, "/api/conversations.history");
    let asked = form_of(&history[0]);
    assert_eq!(asked["oldest"], "1712345700.000000");
    assert_eq!(asked["latest"], "1712345800.000000");
    let replies = requests_to(&routes, "/api/conversations.replies");
    let (first, second) = (form_of(&replies[0]), form_of(&replies[1]));
    assert_eq!(first["oldest"], "1712345650.000000", "only what is new");
    assert!(!first.contains_key("cursor"));
    assert_eq!(second["cursor"], "more");

    let bodies: Vec<String> = messages(&drain_events(&mut rx))
        .into_iter()
        .map(|m| m.body.clone())
        .collect();
    assert_eq!(bodies, ["in the gap", "late reply", "later still"]);
    let progress = state.progress_of("C1");
    assert!(progress.gaps.is_empty() && progress.rechecks.is_empty());
}

#[tokio::test]
async fn the_backfill_loop_walks_what_it_is_given_and_wakes_for_new_conversations() {
    let routes = Routes::start().await;
    let mut file = own_file();
    file.conversations.insert(
        "D1".into(),
        Progress {
            newest: "1712345700.000200".into(),
            oldest: "1712345500.000000".into(),
            ..Progress::default()
        },
    );
    let (state, mut rx, _dir) = state(&routes, file);
    state.known.lock().unwrap().insert("D1".to_owned());
    routes.ok(
        "conversations.history",
        r#"{"ok":true,"has_more":false,"messages":[{"user":"U1","text":"first","ts":"1712345400.000000"}]}"#,
    );
    let looping = Arc::clone(&state);
    let task = tokio::spawn(async move { looping.backfill().await });
    wait_for_requests(&routes, "/api/conversations.history", 1).await;
    events_until(&mut rx, |events| {
        events.iter().any(|e| matches!(e, Event::Message(_)))
    })
    .await;
    assert!(!task.is_finished(), "it idles until something wakes it");

    // A conversation met live starts the next pass at once, not after the idle time.
    routes.ok(
        "conversations.history",
        r#"{"ok":true,"has_more":false,"messages":[{"user":"U1","text":"second","ts":"1712345300.000000"}]}"#,
    );
    state.track("D2");
    wait_for_requests(&routes, "/api/conversations.history", 2).await;
    let bodies = events_until(&mut rx, |events| {
        events.iter().any(|e| matches!(e, Event::Message(_)))
    })
    .await;
    assert!(
        messages(&bodies).iter().any(|m| m.body == "second"),
        "{bodies:?}"
    );
    task.abort();
}

#[test]
fn progress_of_a_conversation_that_is_not_followed_is_not_started() {
    let (ctx, _rx, dir) = context();
    let adapter = SlackAdapter {
        account_file: dir.path().join("slack.json"),
        api_base: String::new(),
        credentials: BOTH_TOKENS,
    };
    let state = State::new(ctx, api("http://127.0.0.1:9/api/"), adapter, own_file());
    let mut touched = false;
    assert!(
        state.update("C404", |_| touched = true),
        "nothing to walk counts as complete"
    );
    assert!(!touched);
    assert!(
        !state
            .file
            .lock()
            .unwrap()
            .conversations
            .contains_key("C404")
    );
}
