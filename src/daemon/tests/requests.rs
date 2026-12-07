//! IPC requests, through the same `Handler` that the socket server calls.

use super::*;

#[tokio::test]
async fn hello_identifies_protocol_build_and_process() {
    let h = harness().await;
    let Response::Hello {
        protocol,
        version,
        build,
        pid,
    } = h.daemon.handle(Request::Hello).await
    else {
        panic!("not a hello");
    };
    assert_eq!(protocol, ipc::PROTOCOL_VERSION);
    assert_eq!(version, env!("CARGO_PKG_VERSION"));
    assert_eq!(build, ipc::build_id());
    assert_eq!(pid, std::process::id());
}

#[tokio::test]
async fn accounts_are_listed_with_their_state() {
    let h = harness_with(
        ReadReceipts::OnOpen,
        &[
            ("telegram", Network::Telegram),
            ("imessage", Network::Imessage),
        ],
    )
    .await;
    let Response::Accounts(accounts) = h.daemon.handle(Request::Accounts).await else {
        panic!("not an account list");
    };
    let ids: Vec<&str> = accounts.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, ["imessage", "signal", "telegram"]);
    assert!(accounts.iter().all(|a| a.state == ConnState::Connected));
    assert_eq!(accounts[2].network, Network::Telegram);
    assert_eq!(accounts[2].label, "telegram");
}

#[tokio::test]
async fn conversations_reflect_the_store_with_unread_counts() {
    let h = harness().await;
    seed_thread(&h).await;
    h.daemon.put_conv("signal:+1").await;
    let Response::Conversations(convs) = h.daemon.handle(Request::Conversations).await else {
        panic!("not a conversation list");
    };
    assert_eq!(convs.len(), 2);
    let alice = convs.iter().find(|c| c.id.remote == "+49").unwrap();
    assert_eq!(alice.unread, 3, "own message at 25 does not count");
    assert_eq!(alice.last_activity, 30);
    assert_eq!(
        convs.iter().find(|c| c.id.remote == "+1").unwrap().unread,
        0
    );
}

#[tokio::test]
async fn history_pages_backwards_and_clamps_the_limit() {
    let h = harness().await;
    let conv = seed_thread(&h).await;
    let newest = messages(
        h.daemon
            .handle(Request::History {
                conv: conv.clone(),
                before_ts: None,
                after_ts: None,
                limit: 10,
            })
            .await,
    );
    let ts: Vec<i64> = newest.iter().map(|m| m.ts).collect();
    assert_eq!(ts, [10, 20, 25, 30], "chronological");
    let page = messages(
        h.daemon
            .handle(Request::History {
                conv: conv.clone(),
                before_ts: Some(25),
                after_ts: None,
                limit: 1,
            })
            .await,
    );
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].ts, 20, "the newest one before 25");
    let clamped = messages(
        h.daemon
            .handle(Request::History {
                conv: conv.clone(),
                before_ts: None,
                after_ts: None,
                limit: 0,
            })
            .await,
    );
    assert_eq!(clamped.len(), 1, "limit 0 is clamped to 1");
    assert_eq!(clamped[0].ts, 30);
    let huge = messages(
        h.daemon
            .handle(Request::History {
                conv,
                before_ts: None,
                after_ts: None,
                limit: u32::MAX,
            })
            .await,
    );
    assert_eq!(huge.len(), 4);
}

#[tokio::test]
async fn chat_media_leaves_out_files_that_are_gone() {
    let h = harness().await;
    let conv = seed_thread(&h).await;
    let dir = tempfile::tempdir().unwrap();
    let kept = dir.path().join("kept.jpg");
    std::fs::write(&kept, b"jpg").unwrap();
    let mut m = incoming("signal:+49:9", "signal:+49", 40, "");
    for (i, name) in ["kept.jpg", "gone.jpg"].into_iter().enumerate() {
        m.attachments.push(Attachment {
            local_path: Some(dir.path().join(name)),
            ..Attachment::new(format!("signal:+49:9:{i}"), "image/jpeg")
        });
    }
    h.daemon.put_msg(&m).await;
    let Response::ChatMedia(items) = h.daemon.handle(Request::ChatMedia { conv }).await else {
        panic!("not a media answer");
    };
    assert_eq!(
        items,
        [crate::model::MediaItem {
            message_id: "signal:+49:9".into(),
            index: 0,
            path: kept,
        }]
    );
}

#[tokio::test]
async fn search_finds_stored_bodies() {
    let h = harness().await;
    let conv = seed_thread(&h).await;
    let m = incoming("signal:+49:9", "signal:+49", 40, "the pelican landed");
    h.daemon.put_msg(&m).await;
    let hits = messages(
        h.daemon
            .handle(Request::Search {
                query: "pelican".into(),
                limit: 0,
                scope: SearchScope::All,
            })
            .await,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "signal:+49:9");
    assert_eq!(hits[0].conv, conv);
    let all = messages(
        h.daemon
            .handle(Request::Search {
                query: "alice".into(),
                limit: 2,
                scope: SearchScope::All,
            })
            .await,
    );
    assert_eq!(all.len(), 2, "limit applies");
    assert!(all[0].ts > all[1].ts, "newest first");
    assert!(
        messages(
            h.daemon
                .handle(Request::Search {
                    query: "zebra".into(),
                    limit: 5,
                    scope: SearchScope::All,
                })
                .await
        )
        .is_empty()
    );
}

#[tokio::test]
async fn search_keeps_to_its_scope() {
    let h = harness().await;
    let alice = seed_thread(&h).await;
    let bob = Conversation::new(
        "telegram:bob".parse().unwrap(),
        Network::Telegram,
        ConvKind::Dm,
        "Bob",
    );
    h.daemon.put_row(&bob).await;
    let m = incoming("telegram:bob:1", "telegram:bob", 50, "alice says hi");
    h.daemon.put_msg(&m).await;
    let search = |scope| Request::Search {
        query: "alice".into(),
        limit: 10,
        scope,
    };
    let ids = |r: Response| -> Vec<String> { messages(r).into_iter().map(|m| m.id).collect() };
    assert_eq!(
        ids(h.daemon.handle(search(SearchScope::All)).await).len(),
        4
    );
    assert_eq!(
        ids(h
            .daemon
            .handle(search(SearchScope::Network(Network::Telegram)))
            .await),
        ["telegram:bob:1"]
    );
    assert_eq!(
        ids(h
            .daemon
            .handle(search(SearchScope::Conversation(alice)))
            .await),
        ["signal:+49:3", "signal:+49:2", "signal:+49:1"]
    );
}

#[tokio::test]
async fn history_pages_forward_after_a_timestamp() {
    let h = harness().await;
    let conv = seed_thread(&h).await;
    let page = |after_ts, limit| Request::History {
        conv: conv.clone(),
        before_ts: Some(15),
        after_ts,
        limit,
    };
    let ts = |r: Response| -> Vec<i64> { messages(r).into_iter().map(|m| m.ts).collect() };
    assert_eq!(ts(h.daemon.handle(page(Some(10), 2)).await), [20, 25]);
    assert_eq!(ts(h.daemon.handle(page(Some(25), 10)).await), [30]);
    assert_eq!(ts(h.daemon.handle(page(None, 10)).await), [10]);
}

#[tokio::test]
async fn send_text_enqueues_an_optimistic_pending_message() {
    let mut h = harness().await;
    let conv = seed_thread(&h).await;
    let r = h
        .daemon
        .handle(Request::SendText {
            conv: conv.clone(),
            body: "on my way".into(),
            reply_to: Some("signal:+49:3".into()),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    let history = messages(
        h.daemon
            .handle(Request::History {
                conv: conv.clone(),
                before_ts: None,
                after_ts: None,
                limit: 10,
            })
            .await,
    );
    let pending = history.last().unwrap();
    assert_eq!(pending.body, "on my way");
    assert_eq!(pending.delivery, Delivery::Pending);
    assert!(pending.from_me);
    assert_eq!(pending.kind, MsgKind::Text);
    assert_eq!(pending.reply_to.as_deref(), Some("signal:+49:3"));
    assert!(pending.id.starts_with("signal:local:"));
    let due = h.daemon.store.outbox_due("signal", i64::MAX).await.unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].body, "on my way");
    assert_eq!(due[0].kind, OutboxKind::Text);
    assert_eq!(due[0].local_id, pending.id);
    expect_push(
        &mut h.pushes,
        |e| matches!(e, Push::Message(m) if m.delivery == Delivery::Pending),
    );
    no_command(&mut h.commands);
}

#[tokio::test]
async fn send_is_refused_for_read_only_and_unknown_accounts() {
    let h = harness().await;
    let mut group = conv("signal:g:abc");
    group.kind = ConvKind::Group;
    group.can_send = false;
    h.daemon.put_row(&group).await;
    let e = error(
        h.daemon
            .handle(Request::SendText {
                conv: group.id.clone(),
                body: "hi".into(),
                reply_to: None,
            })
            .await,
    );
    assert!(e.contains("read-only"), "{e}");
    let e = error(
        h.daemon
            .handle(Request::SendText {
                conv: "telegram:42".parse().unwrap(),
                body: "hi".into(),
                reply_to: None,
            })
            .await,
    );
    assert!(e.contains("no adapter for account telegram"), "{e}");
    let e = error(
        h.daemon
            .handle(Request::SendFile {
                conv: group.id,
                path: "/tmp/x.png".into(),
                caption: None,
                reply_to: None,
                voice: false,
            })
            .await,
    );
    assert!(e.contains("read-only"), "{e}");
    assert!(
        h.daemon
            .store
            .outbox_due("signal", i64::MAX)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn send_file_queues_a_media_message_with_the_local_attachment() {
    let h = harness().await;
    let conv = seed_thread(&h).await;
    let file = h.dir.path().join("holiday.png");
    std::fs::write(&file, b"not really a png").unwrap();
    let r = h
        .daemon
        .handle(Request::SendFile {
            conv: conv.clone(),
            path: file.clone(),
            caption: Some("look".into()),
            reply_to: None,
            voice: false,
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    let history = messages(
        h.daemon
            .handle(Request::History {
                conv: conv.clone(),
                before_ts: None,
                after_ts: None,
                limit: 10,
            })
            .await,
    );
    let m = history.last().unwrap();
    assert_eq!(m.kind, MsgKind::Media);
    assert_eq!(m.body, "look");
    assert_eq!(m.attachments.len(), 1);
    let a = &m.attachments[0];
    assert_eq!(a.local_path.as_deref(), Some(file.as_path()));
    assert_eq!(a.filename.as_deref(), Some("holiday.png"));
    assert_eq!(a.size, Some(16));
    assert!(a.is_image());
    let due = h.daemon.store.outbox_due("signal", i64::MAX).await.unwrap();
    assert_eq!(due[0].kind, OutboxKind::File);
    assert_eq!(due[0].path.as_deref(), Some(file.to_str().unwrap()));

    let r = h
        .daemon
        .handle(Request::SendFile {
            conv,
            path: file,
            caption: None,
            reply_to: None,
            voice: false,
        })
        .await;

    assert!(matches!(r, Response::Ok));
    let due = h.daemon.store.outbox_due("signal", i64::MAX).await.unwrap();
    assert_eq!(due[1].body, "", "no caption means an empty body");
}

#[tokio::test]
async fn retry_requeues_a_failed_send_as_pending() {
    let mut h = harness().await;
    let conv = seed_thread(&h).await;
    h.daemon
        .enqueue(conv.clone(), OutboxKind::Text, "lost".into(), None, None)
        .await
        .unwrap();
    let item = h
        .daemon
        .store
        .outbox_due("signal", i64::MAX)
        .await
        .unwrap()
        .remove(0);
    h.daemon
        .store
        .outbox_fail(item.id, "not linked", true, 0)
        .await
        .unwrap();
    let mut m = h.daemon.stored_msg(&item.local_id).await;
    m.delivery = Delivery::Failed("not linked".into());
    h.daemon.put_msg(&m).await;
    assert!(
        h.daemon
            .store
            .outbox_due("signal", i64::MAX)
            .await
            .unwrap()
            .is_empty()
    );
    while h.pushes.try_recv().is_ok() {}

    let r = h
        .daemon
        .handle(Request::Retry {
            message_id: item.local_id.clone(),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    let again = h.daemon.stored_msg(&item.local_id).await;
    assert_eq!(again.delivery, Delivery::Pending);
    let due = h.daemon.store.outbox_due("signal", i64::MAX).await.unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].attempts, 0);
    assert!(due[0].last_error.is_none());
    expect_push(
        &mut h.pushes,
        |e| matches!(e, Push::Message(m) if m.delivery == Delivery::Pending),
    );

    // A second retry (a second TUI) while the worker sends must not free the item for a delete.
    assert!(h.daemon.store.outbox_claim(item.id).await.unwrap());
    let e = error(
        h.daemon
            .handle(Request::Retry {
                message_id: item.local_id.clone(),
            })
            .await,
    );
    assert!(e.contains("nothing queued"), "{e}");
    assert!(h.pushes.try_recv().is_err(), "no pending push");
    assert_eq!(
        h.daemon.store.outbox_cancel(&item.local_id).await.unwrap(),
        crate::store::Cancel::Sending
    );

    let e = error(
        h.daemon
            .handle(Request::Retry {
                message_id: "signal:local:999".into(),
            })
            .await,
    );
    assert!(e.contains("nothing queued"), "{e}");
}

fn with_pointer_attachment(local_path: Option<&str>) -> Message {
    let mut m = incoming("signal:+49:7", "signal:+49", 70, "picture");
    m.kind = MsgKind::Media;
    m.attachments.push(Attachment {
        remote_ref: Some("cdn:abc".into()),
        local_path: local_path.map(Into::into),
        ..Attachment::new("signal:+49:7:a0".into(), "image/jpeg")
    });
    m
}

#[tokio::test]
async fn download_returns_a_cached_path_without_asking_the_adapter() {
    let mut h = harness().await;
    seed_thread(&h).await;
    let cached = h.dir.path().join("cached.jpg");
    std::fs::write(&cached, b"jpeg").unwrap();
    h.daemon
        .put_msg(&with_pointer_attachment(cached.to_str()))
        .await;
    let r = h
        .daemon
        .handle(Request::Download {
            message_id: "signal:+49:7".into(),
            attachment_id: "signal:+49:7:a0".into(),
        })
        .await;
    assert!(matches!(r, Response::Path(p) if p == cached));
    no_command(&mut h.commands);
}

#[tokio::test]
async fn download_asks_the_adapter_again_when_the_cached_file_is_gone() {
    let Harness {
        daemon,
        mut commands,
        dir,
        ..
    } = harness().await;
    daemon.put_conv("signal:+49").await;
    let gone = dir.path().join("gone.jpg");
    daemon
        .put_msg(&with_pointer_attachment(gone.to_str()))
        .await;
    let fetched = dir.path().join("fetched.jpg");
    let answer = fetched.clone();
    let answerer = tokio::spawn(async move {
        let Some(Command::Download { reply, .. }) = commands.recv().await else {
            panic!("adapter got no Download");
        };
        reply.send(Ok(answer)).unwrap();
    });
    let r = daemon
        .handle(Request::Download {
            message_id: "signal:+49:7".into(),
            attachment_id: "signal:+49:7:a0".into(),
        })
        .await;
    assert!(matches!(r, Response::Path(p) if p == fetched));
    answerer.await.unwrap();
}

#[tokio::test]
async fn download_asks_the_adapter_once_and_remembers_the_path() {
    let Harness {
        daemon,
        mut commands,
        mut pushes,
        dir,
        ..
    } = harness().await;
    daemon.put_conv("signal:+49").await;
    daemon.put_msg(&with_pointer_attachment(None)).await;
    let fetched = dir.path().join("fetched.jpg");
    std::fs::write(&fetched, b"jpeg").unwrap();
    let answer = fetched.clone();
    let answerer = tokio::spawn(async move {
        let Some(Command::Download { attachment, reply }) = commands.recv().await else {
            panic!("adapter got no Download");
        };
        assert_eq!(attachment.id, "signal:+49:7:a0");
        assert_eq!(attachment.remote_ref.as_deref(), Some("cdn:abc"));
        reply.send(Ok(answer)).unwrap();
        commands
    });
    let r = daemon
        .handle(Request::Download {
            message_id: "signal:+49:7".into(),
            attachment_id: "signal:+49:7:a0".into(),
        })
        .await;
    assert!(matches!(r, Response::Path(p) if p == fetched));
    let mut commands = answerer.await.unwrap();
    let stored = daemon.stored_msg("signal:+49:7").await;
    assert_eq!(
        stored.attachments[0].local_path.as_deref(),
        Some(fetched.as_path())
    );
    expect_push(
        &mut pushes,
        |e| matches!(e, Push::Message(m) if m.attachments[0].local_path.is_some()),
    );

    // The second time, the store serves it.
    let r = daemon
        .handle(Request::Download {
            message_id: "signal:+49:7".into(),
            attachment_id: "signal:+49:7:a0".into(),
        })
        .await;
    assert!(matches!(r, Response::Path(_)));
    no_command(&mut commands);
}

#[tokio::test]
async fn download_reports_unknown_messages_attachments_and_adapter_failures() {
    let Harness {
        daemon,
        mut commands,
        dir: _dir,
        ..
    } = harness().await;
    daemon.put_conv("signal:+49").await;
    daemon.put_msg(&with_pointer_attachment(None)).await;
    let e = error(
        daemon
            .handle(Request::Download {
                message_id: "signal:+49:404".into(),
                attachment_id: "x".into(),
            })
            .await,
    );
    assert!(e.contains("unknown message"), "{e}");
    let e = error(
        daemon
            .handle(Request::Download {
                message_id: "signal:+49:7".into(),
                attachment_id: "signal:+49:7:a9".into(),
            })
            .await,
    );
    assert!(e.contains("unknown attachment"), "{e}");
    let answerer = tokio::spawn(async move {
        if let Some(Command::Download { reply, .. }) = commands.recv().await {
            reply.send(Err(anyhow::anyhow!("cdn says no"))).unwrap();
        }
    });
    let e = error(
        daemon
            .handle(Request::Download {
                message_id: "signal:+49:7".into(),
                attachment_id: "signal:+49:7:a0".into(),
            })
            .await,
    );
    assert!(e.contains("cdn says no"), "{e}");
    answerer.await.unwrap();
    let stored = daemon.stored_msg("signal:+49:7").await;
    assert!(
        stored.attachments[0].local_path.is_none(),
        "a failure stores nothing"
    );
}

#[tokio::test]
async fn subscribe_is_not_a_daemon_level_request() {
    let h = harness().await;
    let e = error(h.daemon.handle(Request::Subscribe).await);
    assert!(e.contains("connection-level"), "{e}");
}

#[tokio::test]
async fn shutdown_wakes_the_daemon_loop() {
    let h = harness().await;
    assert!(
        tokio::time::timeout(Duration::from_millis(10), h.daemon.shutdown.notified())
            .await
            .is_err(),
        "nothing requested yet"
    );
    let r = h.daemon.handle(Request::Shutdown).await;
    assert!(matches!(r, Response::Ok));
    tokio::time::timeout(Duration::from_millis(100), h.daemon.shutdown.notified())
        .await
        .expect("shutdown was requested");
}

#[tokio::test]
async fn store_errors_become_error_responses() {
    let h = harness().await;
    h.daemon.store.close().await;
    let e = error(h.daemon.handle(Request::Conversations).await);
    assert!(!e.is_empty());
}

/// Three messages with bodies of about one kibibyte each.
fn big_messages() -> Vec<Message> {
    (1..=3)
        .map(|n| {
            fixtures::message(
                &format!("slack.acme:C1:{n}"),
                "slack.acme:C1",
                n,
                false,
                &"x".repeat(1024),
            )
        })
        .collect()
}

#[test]
fn pages_are_cut_at_the_kept_end_to_fit_a_frame() {
    let ids = |page: &[Message]| page.iter().map(|m| m.ts).collect::<Vec<_>>();
    let two = 2 * 1100;
    assert_eq!(
        ids(&fit_page(big_messages(), two, Keep::Back)),
        [2, 3],
        "a backward page keeps its newest"
    );
    assert_eq!(
        ids(&fit_page(big_messages(), two, Keep::Front)),
        [1, 2],
        "a forward page and search hits keep their first"
    );
    let none: [i64; 0] = [];
    assert_eq!(ids(&fit_page(big_messages(), 100, Keep::Back)), none);
    assert_eq!(
        ids(&fit_page(big_messages(), usize::MAX, Keep::Back)),
        [1, 2, 3]
    );
    assert_eq!(
        ids(&fit_page(Vec::new(), 0, Keep::Front)),
        none,
        "an empty page is fine"
    );
}

#[test]
fn a_page_says_whether_rows_lie_beyond_it() {
    let ts = |r| {
        let (p, more) = page(r);
        (p.iter().map(|m| m.ts).collect::<Vec<_>>(), more)
    };
    assert_eq!(
        ts(page_response(big_messages(), 3, usize::MAX, Keep::Back)),
        (vec![1, 2, 3], true),
        "a full page: the store can hold more"
    );
    assert_eq!(
        ts(page_response(big_messages(), 10, usize::MAX, Keep::Back)),
        (vec![1, 2, 3], false),
        "shorter than the limit: the history ended"
    );
    assert_eq!(
        ts(page_response(big_messages(), 10, 2 * 1100, Keep::Back)),
        (vec![2, 3], true),
        "a cut page has more, whatever the store returned"
    );
    assert_eq!(
        ts(page_response(big_messages(), 2, usize::MAX, Keep::Front)),
        (vec![1, 2, 3], true),
        "longer than the limit (tie completion) is a full page"
    );
    assert_eq!(
        ts(page_response(Vec::new(), 1, usize::MAX, Keep::Front)),
        (vec![], false)
    );
}

/// Messages at ts 1, 2, 2, 2, 3 (an album at 2). A page of two completes the run of equal
/// timestamps and still says that more rows follow. The page after the run is the end.
#[tokio::test]
async fn a_tie_completed_page_pages_on_to_the_end() {
    let h = harness().await;
    let conv_id: ConvId = "signal:+49".parse().unwrap();
    h.daemon.put_conv("signal:+49").await;
    for (n, ts) in [(1, 1), (2, 2), (3, 2), (4, 2), (5, 3)] {
        let m = incoming(&format!("signal:+49:{n}"), "signal:+49", ts, "x");
        h.daemon.put_msg(&m).await;
    }
    let daemon = &h.daemon;
    let fetch = |before_ts, after_ts, limit| {
        let conv = conv_id.clone();
        async move {
            let (p, more) = page(
                daemon
                    .handle(Request::History {
                        conv,
                        before_ts,
                        after_ts,
                        limit,
                    })
                    .await,
            );
            (p.iter().map(|m| m.ts).collect::<Vec<_>>(), more)
        }
    };
    assert_eq!(fetch(None, None, 2).await, (vec![2, 2, 2, 3], true));
    assert_eq!(fetch(Some(2), None, 2).await, (vec![1], false));
    assert_eq!(fetch(None, Some(0), 2).await, (vec![1, 2, 2, 2], true));
    assert_eq!(fetch(None, Some(2), 2).await, (vec![3], false));
    assert_eq!(
        fetch(None, None, 5).await,
        (vec![1, 2, 2, 2, 3], true),
        "exactly the limit: the next page says no more"
    );
    assert_eq!(fetch(Some(1), None, 5).await, (vec![], false));
}

#[tokio::test]
async fn a_full_page_of_the_longest_slack_messages_fits_the_socket() {
    let h = harness_with(ReadReceipts::OnOpen, &[("slack.acme", Network::Slack)]).await;
    let store = &h.daemon.store;
    let conv_id: ConvId = "slack.acme:C1".parse().unwrap();
    let mut row = conv("slack.acme:C1");
    row.network = Network::Slack;
    store.upsert_conversation(&row).await.unwrap();
    // Slack caps a message at 40 000 characters. A page holds 500 at most.
    let body = "x".repeat(40_000);
    for n in 1..=500 {
        store
            .upsert_message(&fixtures::message(
                &format!("slack.acme:C1:{n}"),
                "slack.acme:C1",
                n,
                false,
                &body,
            ))
            .await
            .unwrap();
    }
    let page = h
        .daemon
        .handle(Request::History {
            conv: conv_id,
            before_ts: None,
            after_ts: None,
            limit: 500,
        })
        .await;
    let frame = ipc::encode_frame(&ipc::Frame {
        id: 1,
        payload: page,
    })
    .unwrap();
    assert!(
        frame.len() > 16 * 1024 * 1024 && frame.len() <= ipc::MAX_FRAME as usize,
        "{} bytes: past the old cap, inside the new one",
        frame.len()
    );
}

#[tokio::test]
async fn a_download_for_an_attachment_that_vanished_meanwhile_still_returns_the_path() {
    let Harness {
        daemon,
        mut commands,
        dir: _dir,
        ..
    } = harness().await;
    daemon.put_conv("signal:+49").await;
    daemon.put_msg(&with_pointer_attachment(None)).await;
    let store = daemon.store.clone();
    let answerer = tokio::spawn(async move {
        let Some(Command::Download { reply, .. }) = commands.recv().await else {
            panic!("adapter got no Download");
        };
        store
            .update_message("signal:+49:7", |m| {
                m.attachments.clear();
                true
            })
            .await
            .unwrap();
        reply.send(Ok("/tmp/late.jpg".into())).unwrap();
    });
    let r = daemon
        .handle(Request::Download {
            message_id: "signal:+49:7".into(),
            attachment_id: "signal:+49:7:a0".into(),
        })
        .await;
    answerer.await.unwrap();
    assert!(matches!(r, Response::Path(p) if p == std::path::Path::new("/tmp/late.jpg")));
    assert!(
        daemon
            .stored_msg("signal:+49:7")
            .await
            .attachments
            .is_empty()
    );
}

#[tokio::test]
async fn every_request_reaches_the_group_that_answers_it() {
    let h = harness().await;
    let conv: ConvId = "nobody:+49".parse().unwrap();
    let message_id = || "nobody:+49:1".to_owned();
    let account = || "nobody".to_owned();
    let requests = [
        Request::Hello,
        Request::Accounts,
        Request::Conversations,
        Request::History {
            conv: conv.clone(),
            before_ts: None,
            after_ts: None,
            limit: 10,
        },
        Request::SendText {
            conv: conv.clone(),
            body: "hi".into(),
            reply_to: None,
        },
        Request::SendFile {
            conv: conv.clone(),
            path: "/nonexistent".into(),
            caption: None,
            reply_to: None,
            voice: false,
        },
        Request::Download {
            message_id: message_id(),
            attachment_id: "nobody:+49:1:0".into(),
        },
        Request::MarkRead {
            conv: conv.clone(),
            upto_ts: 1,
        },
        Request::SetMuted {
            conv: conv.clone(),
            muted: true,
        },
        Request::SetPinned {
            conv: conv.clone(),
            pinned: true,
        },
        Request::SetDraft {
            conv: conv.clone(),
            body: String::new(),
            reply_to: None,
        },
        Request::React {
            message_id: message_id(),
            emoji: "👍".into(),
            remove: false,
        },
        Request::Vote {
            message_id: message_id(),
            options: vec![1],
        },
        Request::Edit {
            message_id: message_id(),
            body: "hi".into(),
        },
        Request::Delete {
            message_id: message_id(),
        },
        Request::Block { conv: conv.clone() },
        Request::Unblock { conv: conv.clone() },
        Request::BlockedConversations,
        Request::DeleteConversation { conv: conv.clone() },
        Request::Search {
            query: "hi".into(),
            limit: 10,
            scope: SearchScope::All,
        },
        Request::Retry {
            message_id: message_id(),
        },
        Request::MarkAllRead { account: None },
        Request::Subscribe,
        Request::Shutdown,
        Request::PauseAccount { account: account() },
        Request::ResumeAccount { account: account() },
        Request::Login { account: account() },
        Request::AccountCounts { account: account() },
        Request::Logout { account: account() },
        Request::OpenChat { conv: conv.clone() },
        Request::ChatMedia { conv },
    ];
    for request in requests {
        let what = format!("{request:?}");
        let response = tokio::time::timeout(Duration::from_secs(5), h.daemon.handle(request))
            .await
            .unwrap_or_else(|_| panic!("{what} got no answer"));
        if let Response::Error(text) = response {
            assert!(!text.starts_with("not a"), "{what} went to the wrong group");
        }
    }
}
