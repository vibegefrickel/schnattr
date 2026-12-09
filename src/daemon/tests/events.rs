//! Events stored or passed through without a merge: states, rows, listings and pushes.

use super::*;

#[tokio::test]
async fn complete_list_drops_stale_conversations_and_read_moves_the_marker() {
    let mut h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    h.daemon.put_conv("signal:+1").await;
    h.daemon
        .event(
            "signal",
            Event::Message(incoming("signal:+49:1", "signal:+49", 10, "a")),
        )
        .await;
    h.daemon
        .event(
            "signal",
            Event::Message(incoming("signal:+49:2", "signal:+49", 20, "b")),
        )
        .await;
    // The sweep deletes it beside the event loop, at a listing a day after the first miss. After
    // the rows are gone, the daemon pushes the removal.
    let listed = ["signal:+49".parse().unwrap()];
    assert!(listing(&mut h, &listed).await.is_empty());
    h.daemon
        .store
        .age_first_miss(&"signal:+1".parse().unwrap())
        .await;
    assert_eq!(
        listing(&mut h, &listed).await,
        HashSet::from(["signal:+1".parse().unwrap()])
    );
    assert!(
        h.daemon
            .store
            .conversation(&"signal:+1".parse().unwrap())
            .await
            .unwrap()
            .is_none()
    );

    let id: ConvId = "signal:+49".parse().unwrap();
    assert_eq!(h.daemon.stored_row(&id).await.unread, 2);
    h.daemon
        .event(
            "signal",
            Event::Read {
                conv: id.clone(),
                upto_ts: 10,
            },
        )
        .await;
    assert_eq!(h.daemon.stored_row(&id).await.unread, 1);
    h.daemon
        .event(
            "signal",
            Event::Read {
                conv: id.clone(),
                upto_ts: 5,
            },
        )
        .await;
    assert_eq!(
        h.daemon.stored_row(&id).await.unread,
        1,
        "markers never move back"
    );
}

#[tokio::test]
async fn a_read_in_the_future_hides_no_later_message() {
    let h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let id: ConvId = "signal:+49".parse().unwrap();
    let year = 365 * 24 * 3_600_000;
    let read = Event::Read {
        conv: id.clone(),
        upto_ts: crate::model::now_ms() + year,
    };
    h.daemon.event("signal", read).await;
    let later = crate::model::now_ms() + 1_000;
    let m = incoming("signal:+49:1", "signal:+49", later, "new");
    h.daemon.event("signal", Event::Message(m)).await;
    assert_eq!(h.daemon.stored_row(&id).await.unread, 1);
}

#[tokio::test]
async fn adapter_states_are_recorded_and_broadcast() {
    let mut h = harness().await;
    for (account, state) in [
        ("signal", ConnState::LoggedOut),
        ("nobody", ConnState::Connected),
    ] {
        h.daemon.event(account, Event::State(state)).await;
    }
    assert!(!h.daemon.connected("signal").await);
    assert!(
        !h.daemon.connected("nobody").await,
        "unknown accounts stay unknown"
    );
    expect_push(&mut h.pushes, |e| {
        matches!(e, Push::State(ConnState::LoggedOut))
    });
    expect_push(&mut h.pushes, |e| {
        matches!(e, Push::State(ConnState::Connected))
    });
}

#[tokio::test]
async fn conversation_rows_keep_real_titles_and_lose_control_characters() {
    let mut h = harness().await;
    let id: ConvId = "signal:+49".parse().unwrap();
    h.daemon.put_conv("signal:+49").await;
    let mut placeholder = conv("signal:+49");
    placeholder.title = "(group)".into();
    h.daemon
        .event("signal", Event::Conversation(placeholder))
        .await;
    let stored = h.daemon.stored_row(&id).await;
    assert_eq!(
        stored.title, "Alice",
        "a placeholder never replaces a real title"
    );
    expect_push(
        &mut h.pushes,
        |e| matches!(e, Push::Conversation(c) if c.title == "Alice"),
    );

    let mut number = conv("signal:+49");
    number.title = "+4915100000002".into();
    h.daemon.event("signal", Event::Conversation(number)).await;
    assert_eq!(
        h.daemon.stored_row(&id).await.title,
        "Alice",
        "a bare phone number never replaces a real title"
    );

    let mut renamed = conv("signal:+49");
    renamed.title = "Bob\x1b[31m".into();
    h.daemon.event("signal", Event::Conversation(renamed)).await;
    let stored = h.daemon.stored_row(&id).await;
    assert_eq!(stored.title, "Bob[31m");

    let mut reversed = conv("signal:+49");
    reversed.title = "Bob".into();
    reversed.participants = fixtures::members(&[
        "Eve\u{202E}gpj.exe",
        "Carol\u{202D}\x07",
        "\u{2067}דנה\u{2069} \u{202B}נועם\u{202C}",
    ]);
    h.daemon
        .event("signal", Event::Conversation(reversed))
        .await;
    assert_eq!(
        fixtures::names_of(&h.daemon.stored_row(&id).await.participants),
        [
            "Evegpj.exe",
            "Carol",
            "\u{2067}דנה\u{2069} \u{202B}נועם\u{202C}"
        ],
        "no bidi override or control character reaches the store, embeddings and isolates do"
    );
}

#[tokio::test]
async fn a_row_parked_for_a_deleted_chat_is_sanitized_before_it_comes_back() {
    let mut h = harness().await;
    let id = deleted_thread(&mut h).await;
    let mut listed = conv("signal:+49");
    listed.title = "Eve\u{202E}".into();
    listed.participants = fixtures::members(&["Eve\u{202E}gpj.exe"]);
    listed.last_activity = 30;
    h.daemon.event("signal", Event::Conversation(listed)).await;
    // A merge into the deleted chat brings the parked row back past `apply`.
    let fresh = incoming("signal:old:5", "signal:old", 40, "hello again");
    h.daemon.event("signal", Event::Message(fresh)).await;
    let merge = Event::MergeConversation {
        from: "signal:old".parse().unwrap(),
        into: id.clone(),
    };
    h.daemon.event("signal", merge).await;
    let back = h.daemon.stored_row(&id).await;
    assert_eq!(
        (back.title.as_str(), fixtures::names_of(&back.participants)),
        ("Eve", vec!["Evegpj.exe"])
    );
}

#[test]
fn an_adapter_log_line_keeps_no_full_id() {
    use crate::daemon::events::redact_ids;
    assert_eq!(
        redact_ids("signal: decryption error from 1b0a7d9e-0000-4000-8000-000000000002"),
        "signal: decryption error from 1b0a…"
    );
    assert_eq!(
        redact_ids("whatsapp: 4915100000002@s.whatsapp.net left"),
        "whatsapp: 4915… left"
    );
    assert_eq!(
        redact_ids("telegram: imported 1200 messages from 12 chats"),
        "telegram: imported 1200 messages from 12 chats",
        "counts stay"
    );
    assert_eq!(
        redact_ids("slack.work: no access to U01ABCDEF, slack.work:C024BE7LH or HISTORY"),
        "slack.work: no access to U01A… slac… or HISTORY",
        "Slack ids carry few digits"
    );
}

#[tokio::test]
async fn transient_events_pass_through_and_removals_reach_the_store() {
    let mut h = harness().await;
    let id: ConvId = "signal:+49".parse().unwrap();
    h.daemon.put_conv("signal:+49").await;
    h.daemon
        .event(
            "signal",
            Event::Message(incoming("signal:+49:1", "signal:+49", 10, "hi")),
        )
        .await;
    for event in [
        Event::LoginRequired,
        Event::Log("relinked".into()),
        Event::ConversationRemoved { conv: id.clone() },
    ] {
        h.daemon.event("signal", event).await;
    }
    let mut pushed = Vec::new();
    while let Ok(ev) = h.pushes.try_recv() {
        if let Pushed::Account(ev) = ev {
            pushed.push(ev.push);
        }
    }
    assert!(pushed.iter().any(|e| matches!(e, Push::LoginRequired)));
    assert!(
        pushed
            .iter()
            .any(|e| matches!(e, Push::Log(s) if s == "relinked"))
    );
    assert!(
        pushed
            .iter()
            .any(|e| matches!(e, Push::ConversationRemoved { .. }))
    );
    assert!(
        h.daemon
            .store
            .message("signal:+49:1")
            .await
            .unwrap()
            .is_none()
    );
    assert!(h.daemon.store.conversation(&id).await.unwrap().is_none());
}

/// A signal chat `id` with one message, pinned or holding a draft as asked.
async fn chat_the_user_keeps(h: &Harness, id: &str, pinned: bool, draft: bool) -> ConvId {
    let conv: ConvId = id.parse().unwrap();
    h.daemon.put_conv(id).await;
    h.daemon
        .event(
            "signal",
            Event::Message(incoming(&format!("{id}:1"), id, 10, "hi")),
        )
        .await;
    if pinned {
        assert!(h.daemon.store.set_pinned(&conv, true).await.unwrap());
    }
    if draft {
        let later = crate::model::Draft::of("later", None);
        assert!(h.daemon.store.set_draft(&conv, &later).await.unwrap());
    }
    conv
}

#[tokio::test]
async fn a_complete_list_spares_the_pinned_and_the_drafted_chats() {
    let mut h = harness().await;
    let pinned = chat_the_user_keeps(&h, "signal:+1", true, false).await;
    let drafted = chat_the_user_keeps(&h, "signal:+2", false, true).await;
    let plain = chat_the_user_keeps(&h, "signal:+3", false, false).await;
    // The first listing that misses the chats marks them all and removes none.
    assert!(listing(&mut h, &[]).await.is_empty());
    for id in [&pinned, &drafted, &plain] {
        assert_eq!(h.daemon.store.unlisted_mark(id).await, 1, "{id}");
        let first = h.daemon.store.message(&format!("{id}:1")).await.unwrap();
        assert!(first.is_some(), "{id} keeps its messages after one listing");
        h.daemon.store.age_first_miss(id).await;
    }

    // The second one, a day later, removes the plain chat only.
    assert_eq!(listing(&mut h, &[]).await, HashSet::from([plain.clone()]));
    assert!(h.daemon.store.conversation(&plain).await.unwrap().is_none());
    for id in [&pinned, &drafted] {
        assert!(h.daemon.stored_row(id).await.unlisted, "{id}");
        let first = h.daemon.store.message(&format!("{id}:1")).await.unwrap();
        assert!(first.is_some(), "{id} keeps its messages");
    }
}

/// Send a listing of `ids` and wait until its sweep ends. Returns the chats that it removed.
/// The daemon pushes every removal before the sweep lifts its mark.
async fn listing(h: &mut Harness, ids: &[ConvId]) -> HashSet<ConvId> {
    let ids = ids.to_vec();
    h.daemon
        .event("signal", Event::ConversationsComplete { ids })
        .await;
    let mut removed = HashSet::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let done = !h.daemon.sweeping.lock().unwrap().contains("signal");
            removed.extend(removed_chats(&mut h.pushes));
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the sweep ends");
    removed
}

/// Wait until the sweep of the signal account ends, and leave its pushes in the queue.
async fn sweep_ends(h: &Harness) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while h.daemon.sweeping.lock().unwrap().contains("signal") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the sweep ends");
}

#[tokio::test]
async fn a_marked_chat_looks_listed_and_a_listing_in_between_starts_the_count_again() {
    let mut h = harness().await;
    tokio::spawn(Arc::clone(&h.daemon).flush_touched());
    let plain = chat_the_user_keeps(&h, "signal:+1", false, false).await;
    while h.pushes.try_recv().is_ok() {}

    // The first miss marks the chat in the store only: the clients get no row and no removal.
    h.daemon
        .event("signal", Event::ConversationsComplete { ids: Vec::new() })
        .await;
    sweep_ends(&h).await;
    assert!(h.pushes.try_recv().is_err(), "nothing to push");
    assert_eq!(h.daemon.store.unlisted_mark(&plain).await, 1);
    assert!(!h.daemon.stored_row(&plain).await.unlisted);
    h.daemon.store.age_first_miss(&plain).await;

    // A listing that names the chat clears the mark, so the next miss is a first miss again.
    // A miss right after it changes nothing.
    for (ids, mark) in [(vec![plain.clone()], 0), (Vec::new(), 1), (Vec::new(), 1)] {
        assert!(listing(&mut h, &ids).await.is_empty());
        assert_eq!(h.daemon.store.unlisted_mark(&plain).await, mark);
    }
    let first = h.daemon.store.message("signal:+1:1").await.unwrap();
    assert!(first.is_some(), "the messages stay");
    assert!(
        h.daemon.kept_logged.lock().unwrap().is_empty(),
        "a marked chat is not a kept one"
    );

    // A miss a day after the first one forgets it.
    h.daemon.store.age_first_miss(&plain).await;
    assert_eq!(listing(&mut h, &[]).await, HashSet::from([plain.clone()]));
    assert!(h.daemon.store.conversation(&plain).await.unwrap().is_none());
}

#[tokio::test]
async fn a_message_between_two_listings_clears_the_mark() {
    let mut h = harness().await;
    let plain = chat_the_user_keeps(&h, "signal:+1", false, false).await;
    assert!(listing(&mut h, &[]).await.is_empty());
    assert_eq!(h.daemon.store.unlisted_mark(&plain).await, 1);
    h.daemon.store.age_first_miss(&plain).await;
    // The message clears the mark, so the next miss only marks the chat again.
    h.daemon
        .event(
            "signal",
            Event::Message(incoming("signal:+1:2", "signal:+1", 20, "back")),
        )
        .await;
    assert_eq!(h.daemon.store.unlisted_mark(&plain).await, 0);
    assert!(listing(&mut h, &[]).await.is_empty());
    assert_eq!(h.daemon.store.unlisted_mark(&plain).await, 1);
}

/// The chats named by the `ConversationRemoved` pushes that wait in `rx`.
fn removed_chats(rx: &mut broadcast::Receiver<Pushed>) -> Vec<ConvId> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|p| match p {
            Pushed::Account(AccountPush {
                push: Push::ConversationRemoved { conv },
                ..
            }) => Some(conv),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_kept_chat_is_pushed_unlisted_and_the_next_listing_that_names_it_clears_it() {
    let mut h = harness().await;
    tokio::spawn(Arc::clone(&h.daemon).flush_touched());
    let pinned = chat_the_user_keeps(&h, "signal:+1", true, false).await;
    let removed = chat_the_user_keeps(&h, "signal:+2", false, true).await;
    while h.pushes.try_recv().is_ok() {}
    let row_of = |conv: &ConvId| {
        let conv = conv.clone();
        move |p: &Push| matches!(p, Push::Conversation(c) if c.id == conv)
    };
    // The sweep of a listing a day after the first miss pushes its row with the mark.
    assert!(listing(&mut h, &[]).await.is_empty());
    h.daemon.store.age_first_miss(&pinned).await;
    h.daemon
        .event("signal", Event::ConversationsComplete { ids: Vec::new() })
        .await;
    let Push::Conversation(c) = wait_push(&mut h.pushes, row_of(&pinned)).await else {
        unreachable!()
    };
    assert!(c.unlisted && c.pinned);
    sweep_ends(&h).await;
    while h.pushes.try_recv().is_ok() {}
    // A network removal pushes the row at once.
    let removal = Event::ConversationRemoved {
        conv: removed.clone(),
    };
    h.daemon.event("signal", removal).await;
    let Push::Conversation(c) = expect_push(&mut h.pushes, row_of(&removed)) else {
        unreachable!()
    };
    assert!(c.unlisted && c.draft.is_some());

    // The next listing names the pinned chat: the mark goes, the other chat keeps it.
    let ids = vec![pinned.clone()];
    h.daemon
        .event("signal", Event::ConversationsComplete { ids })
        .await;
    let Push::Conversation(c) = wait_push(&mut h.pushes, row_of(&pinned)).await else {
        unreachable!()
    };
    assert!(!c.unlisted);
    let stored = h
        .daemon
        .store
        .conversation(&removed)
        .await
        .unwrap()
        .unwrap();
    assert!(stored.unlisted);
}

#[tokio::test]
async fn an_unlisted_chat_goes_when_the_user_takes_its_last_pin_or_draft_away() {
    let mut h = harness().await;
    let both = chat_the_user_keeps(&h, "signal:+1", true, true).await;
    let pinned = chat_the_user_keeps(&h, "signal:+2", true, false).await;
    let drafted = chat_the_user_keeps(&h, "signal:+3", false, true).await;
    for conv in [&both, &pinned, &drafted] {
        let removal = Event::ConversationRemoved { conv: conv.clone() };
        h.daemon.event("signal", removal).await;
    }
    while h.pushes.try_recv().is_ok() {}
    let unpin = |conv: &ConvId| Request::SetPinned {
        conv: conv.clone(),
        pinned: false,
    };

    // The draft still keeps an unpinned chat, with its mark, and so does a bare reply target.
    assert!(matches!(h.daemon.handle(unpin(&both)).await, Response::Ok));
    let Push::Conversation(c) = expect_push(&mut h.pushes, |p| matches!(p, Push::Conversation(_)))
    else {
        unreachable!()
    };
    assert!(c.unlisted && !c.pinned && c.draft.is_some());
    let reply = set_draft(&both, "", Some("signal:+1:1"));
    assert!(matches!(h.daemon.handle(reply).await, Response::Ok));
    assert!(removed_chats(&mut h.pushes).is_empty());

    // The last pin and the last draft: each chat goes at once, with its messages.
    for (conv, request) in [
        (&pinned, unpin(&pinned)),
        (&drafted, set_draft(&drafted, "", None)),
    ] {
        assert!(matches!(h.daemon.handle(request).await, Response::Ok));
        assert_eq!(removed_chats(&mut h.pushes), std::slice::from_ref(conv));
        assert!(h.daemon.store.conversation(conv).await.unwrap().is_none());
        let first = h.daemon.store.message(&format!("{conv}:1")).await.unwrap();
        assert!(first.is_none(), "{conv} goes with its messages");
    }

    // When its pin goes, a listed chat stays.
    let listed = chat_the_user_keeps(&h, "signal:+4", true, false).await;
    assert!(matches!(
        h.daemon.handle(unpin(&listed)).await,
        Response::Ok
    ));
    assert!(removed_chats(&mut h.pushes).is_empty());
    assert!(
        h.daemon
            .store
            .conversation(&listed)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn a_network_removal_spares_a_pinned_chat() {
    let mut h = harness().await;
    let pinned = chat_the_user_keeps(&h, "signal:+1", true, false).await;
    while h.pushes.try_recv().is_ok() {}
    // Twice, as Signal does on each start for Note to Self: the line is logged once.
    for _ in 0..2 {
        let removal = Event::ConversationRemoved {
            conv: pinned.clone(),
        };
        h.daemon.event("signal", removal).await;
    }
    assert!(
        h.daemon
            .store
            .conversation(&pinned)
            .await
            .unwrap()
            .is_some()
    );
    let first = h.daemon.store.message("signal:+1:1").await.unwrap();
    assert!(first.is_some(), "the messages stay");
    assert!(
        removed_chats(&mut h.pushes).is_empty(),
        "the clients keep it too"
    );
    assert_eq!(
        *h.daemon.kept_logged.lock().unwrap(),
        HashSet::from([pinned])
    );
}

#[tokio::test]
async fn reactions_and_receipts_for_unknown_messages_are_dropped() {
    let mut h = harness().await;
    let id: ConvId = "signal:+49".parse().unwrap();
    h.daemon
        .event(
            "signal",
            Event::Reaction {
                conv: id.clone(),
                message_id: "signal:+49:404".into(),
                reaction: Reaction {
                    emoji: "👍".into(),
                    sender: "Alice".into(),
                    sender_id: "alice-uuid".into(),
                    ts: 1,
                },
                removed: false,
            },
        )
        .await;
    h.daemon
        .event(
            "signal",
            Event::Receipt {
                conv: id,
                message_id: "signal:+49:404".into(),
                delivery: Delivery::Read,
            },
        )
        .await;
    h.daemon
        .event("signal", Event::ConversationsComplete { ids: Vec::new() })
        .await;
    assert!(h.pushes.try_recv().is_err(), "nothing to push");
}

#[tokio::test]
async fn touched_conversations_are_pushed_after_the_debounce() {
    let mut h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    tokio::spawn(Arc::clone(&h.daemon).flush_touched());
    h.daemon
        .event(
            "signal",
            Event::Message(incoming("signal:+49:1", "signal:+49", 10, "hi")),
        )
        .await;
    // The push skips a conversation that disappeared before it.
    h.daemon.touch("signal:+50".parse().unwrap()).await;
    let pushed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Pushed::Account(AccountPush {
                push: Push::Conversation(c),
                ..
            }) = h.pushes.recv().await.unwrap()
            {
                return c;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(pushed.id.remote, "+49");
    assert_eq!(pushed.unread, 1);
}

#[tokio::test]
async fn a_lagging_client_is_told_to_resync_and_reloads_every_conversation() {
    let h = harness().await;
    for id in ["signal:+49", "signal:+50", "signal:+51"] {
        h.daemon.put_conv(id).await;
    }
    let (sd_tx, sd_rx) = watch::channel(false);
    let server = serve_ipc(&h.daemon, sd_rx).unwrap();
    let mut client = connect(&h.daemon.paths).await;
    client.request(Request::Subscribe).await.unwrap();
    let mut pushes = client.take_pushes().unwrap();
    // The broadcast channel of the test daemon holds 256 pushes. Nobody forwards while this
    // task floods it on the current-thread runtime.
    for n in 0..2000 {
        h.daemon.broadcast("signal", Push::Log(format!("{n}")));
    }
    let mut saw_resync = false;
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(2), pushes.recv()).await {
        if matches!(ev, Pushed::Resync) {
            saw_resync = true;
            break;
        }
    }
    assert!(saw_resync, "a lagging subscriber is told to reload");
    let Response::Conversations(convs) = tokio::time::timeout(
        Duration::from_secs(2),
        client.request(Request::Conversations),
    )
    .await
    .unwrap()
    .unwrap() else {
        panic!("not a conversation list");
    };
    let mut ids: Vec<String> = convs.iter().map(|c| c.id.to_string()).collect();
    ids.sort();
    assert_eq!(ids, ["signal:+49", "signal:+50", "signal:+51"]);
    sd_tx.send(true).unwrap();
    server.await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn a_message_that_meets_a_busy_store_is_tried_again() {
    use sqlx::Executor as _;
    let dir = tempfile::tempdir().unwrap();
    let (daemon, mut writer) = impatient_daemon(dir.path(), Duration::from_millis(100)).await;
    daemon.put_conv("signal:+49").await;
    let dispatch = |id: &str, conv: &str| {
        let daemon = Arc::clone(&daemon);
        let event = Event::Message(incoming(id, conv, 10, "hi"));
        tokio::spawn(async move { daemon.dispatch_retrying(from("signal", event)).await })
    };
    // Another write holds the lock past the first attempt.
    writer.execute("BEGIN IMMEDIATE").await.unwrap();
    let started = Instant::now();
    let busy = dispatch("signal:+49:1", "signal:+49");
    tokio::time::sleep(Duration::from_millis(300)).await;
    writer.execute("COMMIT").await.unwrap();
    busy.await.unwrap();
    assert!(
        started.elapsed() >= Duration::from_millis(500),
        "after one pause"
    );
    assert_eq!(daemon.stored_msg("signal:+49:1").await.body, "hi");

    // No adapter and no stored chat: a retry cannot help, so there is none.
    let started = Instant::now();
    dispatch("signal:+50:1", "signal:+50").await.unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "one attempt"
    );
    assert!(
        daemon
            .store
            .message("signal:+50:1")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_read_that_meets_a_busy_store_is_tried_again() {
    use sqlx::Executor as _;
    let dir = tempfile::tempdir().unwrap();
    let (daemon, mut writer) = impatient_daemon(dir.path(), Duration::from_millis(100)).await;
    seed_thread_on(&daemon).await;
    let id: ConvId = "signal:+49".parse().unwrap();
    assert!(daemon.stored_row(&id).await.unread > 0);
    // Another write holds the lock past the first attempt.
    writer.execute("BEGIN IMMEDIATE").await.unwrap();
    let started = Instant::now();
    let read = Event::Read {
        conv: id.clone(),
        upto_ts: 30,
    };
    let busy = tokio::spawn({
        let daemon = Arc::clone(&daemon);
        async move { daemon.dispatch_retrying(from("signal", read)).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    writer.execute("COMMIT").await.unwrap();
    busy.await.unwrap();
    assert!(
        started.elapsed() >= Duration::from_millis(500),
        "after one pause"
    );
    assert_eq!(
        daemon.stored_row(&id).await.unread,
        0,
        "the read from the phone landed"
    );
}

#[tokio::test]
async fn a_mute_that_meets_a_busy_write_is_tried_again_and_pushed_once() {
    use sqlx::Executor as _;
    let dir = tempfile::tempdir().unwrap();
    let (daemon, mut writer) = impatient_daemon(dir.path(), Duration::from_millis(100)).await;
    daemon.put_conv("signal:+49").await;
    let id: ConvId = "signal:+49".parse().unwrap();
    let mut pushes = daemon.subscribe();
    // Another write holds the lock past the first attempt.
    writer.execute("BEGIN IMMEDIATE").await.unwrap();
    let mute = Event::Muted {
        conv: id.clone(),
        muted: true,
    };
    let busy = tokio::spawn({
        let daemon = Arc::clone(&daemon);
        async move { daemon.dispatch_retrying(from("signal", mute)).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    writer.execute("COMMIT").await.unwrap();
    busy.await.unwrap();
    assert!(daemon.stored_row(&id).await.muted);
    let pushed = drain_pushes(&mut pushes);
    assert!(
        matches!(&pushed[..], [Push::Conversation(c)] if c.id == id && c.muted),
        "{pushed:?}"
    );
}

#[tokio::test]
async fn a_store_busy_for_every_attempt_loses_the_message_and_the_chat_row() {
    use sqlx::Executor as _;
    let dir = tempfile::tempdir().unwrap();
    let (daemon, mut writer) = impatient_daemon(dir.path(), Duration::from_millis(10)).await;
    daemon.put_conv("signal:+49").await;
    writer.execute("BEGIN IMMEDIATE").await.unwrap();

    // Three attempts with a pause between them, then the dispatcher gives the message up.
    let started = Instant::now();
    let message = Event::Message(incoming("signal:+49:1", "signal:+49", 10, "hi"));
    daemon.dispatch_retrying(from("signal", message)).await;
    assert!(
        started.elapsed() >= Duration::from_millis(1000),
        "after two pauses"
    );

    // A chat row gets the same three attempts.
    let started = Instant::now();
    let row = Event::Conversation(conv("signal:+31"));
    daemon.dispatch_retrying(from("signal", row)).await;
    assert!(
        started.elapsed() >= Duration::from_millis(1000),
        "after two pauses"
    );

    writer.execute("COMMIT").await.unwrap();
    assert!(
        daemon
            .store
            .message("signal:+49:1")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        daemon
            .store
            .conversation(&"signal:+31".parse().unwrap())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn only_a_lock_counts_as_a_busy_store() {
    use sqlx::{ConnectOptions as _, Executor as _};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::open_impatient(&path, Duration::from_millis(10))
        .await
        .unwrap();
    let mut writer = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&path)
        .connect()
        .await
        .unwrap();
    writer.execute("BEGIN IMMEDIATE").await.unwrap();
    let busy = store
        .upsert_conversation(&conv("signal:+49"))
        .await
        .unwrap_err()
        .context("store the chat");
    assert!(crate::store::is_busy(&busy), "{busy:#}");
    writer.execute("COMMIT").await.unwrap();
    assert!(!crate::store::is_busy(&anyhow::anyhow!("unknown account")));
}

#[tokio::test]
async fn a_failed_conversation_push_waits_two_seconds_before_the_next() {
    let mut h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let raw = sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new().filename(h.dir.path().join("t.db")),
    )
    .await
    .unwrap();
    let kind: String = sqlx::query_scalar("SELECT kind FROM conversations WHERE id = 'signal:+49'")
        .fetch_one(&raw)
        .await
        .unwrap();
    let set_kind = |kind: String| {
        sqlx::query("UPDATE conversations SET kind = ? WHERE id = 'signal:+49'")
            .bind(kind)
            .execute(&raw)
    };
    // A row the store cannot read fails the push.
    set_kind("broken".into()).await.unwrap();
    tokio::spawn(Arc::clone(&h.daemon).flush_touched());
    let started = Instant::now();
    h.daemon.touch("signal:+49".parse().unwrap()).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    set_kind(kind).await.unwrap();
    wait_push(&mut h.pushes, |p| matches!(p, Push::Conversation(_))).await;
    assert!(
        started.elapsed() >= Duration::from_secs(2),
        "pushed again after {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_tombstone_of_a_message_that_the_store_does_not_hold_changes_nothing() {
    let networks = [
        ("imessage", Network::Imessage),
        ("slack.work", Network::Slack),
    ];
    let h = harness_with(ReadReceipts::OnOpen, &networks).await;
    let tomb = |id: &str, conv: &str| {
        let author = Author::of(false, "Alice", "+49");
        Event::Message(Message::tombstone(
            id.into(),
            conv.parse().unwrap(),
            10,
            author,
        ))
    };
    h.daemon
        .event("signal", tomb("signal:+49:1", "signal:+49"))
        .await;
    assert!(
        h.daemon
            .store
            .message("signal:+49:1")
            .await
            .unwrap()
            .is_none()
    );
    let id: ConvId = "signal:+49".parse().unwrap();
    assert!(
        h.daemon.store.conversation(&id).await.unwrap().is_none(),
        "no placeholder chat"
    );
    // A message that its sender unsent before the import has only the tombstone.
    h.daemon
        .event("imessage", tomb("imessage:+49:g1", "imessage:+49"))
        .await;
    let kept = h.daemon.stored_msg("imessage:+49:g1").await;
    assert_eq!(kept.kind, MsgKind::Deleted);
    // Slack history lists a deleted thread parent as a tombstone, the anchor of its replies.
    let parent = "slack.work:C1:1700000000.000100";
    h.daemon
        .event("slack.work", tomb(parent, "slack.work:C1"))
        .await;
    assert_eq!(h.daemon.stored_msg(parent).await.kind, MsgKind::Deleted);
}

#[tokio::test]
async fn a_delete_without_a_chat_reaches_the_one_message_that_it_can_mean() {
    fn in_chat(remote: &str) -> bool {
        !remote.starts_with("-100")
    }
    let h = harness_with(ReadReceipts::OnOpen, &[("telegram", Network::Telegram)]).await;
    for (id, conv) in [
        ("telegram:4711:5", "telegram:4711"),
        ("telegram:-1000000000456:5", "telegram:-1000000000456"),
        ("telegram:4711:6", "telegram:4711"),
        ("telegram:-4712:6", "telegram:-4712"),
    ] {
        h.daemon.put_conv(conv).await;
        h.daemon.put_msg(&incoming(id, conv, 10, "hi")).await;
    }
    let delete = |network_id: &str| Event::DeletedSomewhere {
        network_ids: vec![network_id.into()],
        in_chat,
    };
    h.daemon.event("telegram", delete("5")).await;
    let gone = h.daemon.stored_msg("telegram:4711:5").await;
    assert_eq!(gone.kind, MsgKind::Deleted);
    assert_eq!(
        (gone.ts, gone.sender_id.as_str()),
        (10, "alice-uuid"),
        "the author stays"
    );
    let channel = h.daemon.stored_msg("telegram:-1000000000456:5").await;
    assert_eq!(channel.kind, MsgKind::Text, "a channel counts its own ids");
    h.daemon.event("telegram", delete("6")).await;
    for id in ["telegram:4711:6", "telegram:-4712:6"] {
        let kept = h.daemon.stored_msg(id).await;
        assert_eq!(kept.kind, MsgKind::Text, "two candidates change nothing");
    }
    h.daemon.event("telegram", delete("7")).await;
    assert!(
        h.daemon
            .store
            .message("telegram:4711:7")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_batch_of_deletes_without_a_chat_finds_its_rows_in_one_query() {
    fn in_chat(remote: &str) -> bool {
        !remote.starts_with("-100")
    }
    let h = harness_with(ReadReceipts::OnOpen, &[("telegram", Network::Telegram)]).await;
    for conv in ["telegram:4711", "telegram:-4712", "telegram:-1000000000456"] {
        h.daemon.put_conv(conv).await;
    }
    for (conv, ids) in [
        ("telegram:4711", 1..=50),
        ("telegram:-4712", 51..=60),
        ("telegram:-1000000000456", 1..=60),
    ] {
        for id in ids {
            let id = format!("{conv}:{id}");
            h.daemon.put_msg(&incoming(&id, conv, 10, "hi")).await;
        }
    }
    let rows_of = async |ids: std::ops::RangeInclusive<i32>| {
        let network_ids: Vec<String> = ids.map(|id| id.to_string()).collect();
        h.daemon
            .rows_deleted_somewhere("telegram", &network_ids, in_chat)
            .await
            .unwrap()
    };
    let (rows, batches) = rows_of(900..=999).await;
    assert_eq!((rows.len(), batches), (0, 2), "no id hits");
    let (rows, batches) = rows_of(1..=50).await;
    assert_eq!(
        (rows.len(), batches),
        (50, 1),
        "one chat: the first id finds it, the rest are point reads"
    );
    let (rows, batches) = rows_of(1..=61).await;
    assert_eq!(
        (rows.len(), batches),
        (60, 2),
        "the hits of two chats, not of the channel"
    );
    let network_ids: Vec<String> = (1..=61).map(|id| id.to_string()).collect();
    h.daemon
        .event(
            "telegram",
            Event::DeletedSomewhere {
                network_ids,
                in_chat,
            },
        )
        .await;
    for id in ["telegram:4711:1", "telegram:4711:50", "telegram:-4712:60"] {
        assert_eq!(h.daemon.stored_msg(id).await.kind, MsgKind::Deleted);
    }
    let channel = h.daemon.stored_msg("telegram:-1000000000456:1").await;
    assert_eq!(channel.kind, MsgKind::Text, "a channel counts its own ids");
}

/// An unreadable row counts as a row: next to a readable one it stops the delete, and alone
/// it changes nothing but a log line.
#[tokio::test]
async fn an_unreadable_row_fails_no_batch_and_still_counts() {
    fn in_chat(remote: &str) -> bool {
        !remote.starts_with("-100")
    }
    let h = harness_with(ReadReceipts::OnOpen, &[("telegram", Network::Telegram)]).await;
    for conv in ["telegram:4711", "telegram:4712"] {
        h.daemon.put_conv(conv).await;
    }
    h.daemon
        .put_msg(&incoming("telegram:4711:7", "telegram:4711", 10, "hi"))
        .await;
    let store = &h.daemon.store;
    store
        .put_unreadable_message("telegram:4712:7", "telegram:4712")
        .await;
    store
        .put_unreadable_message("telegram:4712:8", "telegram:4712")
        .await;
    let (_guard, logs) = capture_logs();
    let delete = |network_id: &str| Event::DeletedSomewhere {
        network_ids: vec![network_id.into()],
        in_chat,
    };
    h.daemon.event("telegram", delete("7")).await;
    let kept = h.daemon.stored_msg("telegram:4711:7").await;
    assert_eq!(kept.kind, MsgKind::Text, "two rows change nothing");
    let warns = logs.lines("does not parse").len();
    h.daemon.event("telegram", delete("8")).await;
    assert!(store.holds_message("telegram:4712:8").await.unwrap());
    assert_eq!(
        logs.lines("does not parse").len(),
        warns + 1,
        "one warn for the only row"
    );
}
