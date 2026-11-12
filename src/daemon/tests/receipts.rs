//! Read markers and the read receipts that the daemon owes.

use super::*;
use crate::daemon::receipts;

#[tokio::test]
async fn mark_read_receipts_only_what_the_marker_passed() {
    let mut h = harness().await;
    let conv = seed_thread(&h).await;
    let r = h
        .daemon
        .handle(Request::MarkRead {
            conv: conv.clone(),
            upto_ts: 10,
        })
        .await;
    assert!(matches!(r, Response::Ok));
    let Some(Command::MarkRead(
        MarkRead {
            conv: c,
            receipts,
            notify_senders,
        },
        reply,
    )) = h.commands.recv().await
    else {
        panic!("adapter got no MarkRead");
    };
    assert_eq!(c, conv);
    assert!(notify_senders);
    assert_eq!(
        receipts,
        [Receipt {
            message_id: "signal:+49:1".into(),
            sender_id: "alice-uuid".into(),
            ts: 10,
        }]
    );
    reply.send(Ok(())).unwrap();
    let pushed = expect_push(&mut h.pushes, |e| matches!(e, Push::Conversation(_)));
    let Push::Conversation(c) = pushed else {
        unreachable!()
    };
    assert_eq!(c.unread, 2);
    receipted(&h.daemon, &conv, 10).await;

    h.daemon
        .handle(Request::MarkRead {
            conv: conv.clone(),
            upto_ts: 30,
        })
        .await;
    let (ids, _, reply) = next_mark_read(&mut h.commands).await;
    assert_eq!(
        ids,
        ["signal:+49:2", "signal:+49:3"],
        "only incoming messages in (10, 30]"
    );
    reply.send(Ok(())).unwrap();
    let Push::Conversation(c) = expect_push(&mut h.pushes, |e| matches!(e, Push::Conversation(_)))
    else {
        unreachable!()
    };
    assert_eq!(c.unread, 0);
    assert_eq!(h.daemon.store.read_marker(&conv).await.unwrap(), 30);
    receipted(&h.daemon, &conv, 30).await;

    // Moving backwards, or opening the read chat again, changes nothing and asks nothing.
    for upto_ts in [20, 30] {
        let r = h
            .daemon
            .handle(Request::MarkRead {
                conv: conv.clone(),
                upto_ts,
            })
            .await;
        assert!(matches!(r, Response::Ok));
    }
    no_command(&mut h.commands);
    assert_eq!(h.daemon.store.read_marker(&conv).await.unwrap(), 30);
}

#[tokio::test]
async fn a_read_past_our_own_messages_only_settles_without_asking_the_adapter() {
    let mut h = harness().await;
    let conv = seed_thread(&h).await;
    h.daemon
        .handle(Request::MarkRead {
            conv: conv.clone(),
            upto_ts: 20,
        })
        .await;
    let (_, _, reply) = next_mark_read(&mut h.commands).await;
    reply.send(Ok(())).unwrap();
    receipted(&h.daemon, &conv, 20).await;

    // (20, 25] holds only our own message: nothing to tell anyone.
    h.daemon
        .handle(Request::MarkRead {
            conv: conv.clone(),
            upto_ts: 25,
        })
        .await;
    no_command(&mut h.commands);
    assert_eq!(h.daemon.store.receipted_marker(&conv).await.unwrap(), 25);
}

#[tokio::test]
async fn the_first_open_of_a_chat_sends_only_the_newest_receipts() {
    let mut h = harness().await;
    let conv = seed_thread(&h).await;
    let extra = receipts::PASS_RECEIPTS + 5;
    for n in 0..extra {
        let ts = 100 + i64::try_from(n).unwrap();
        let m = incoming(&format!("signal:+49:x{n}"), "signal:+49", ts, "flood");
        h.daemon.put_msg(&m).await;
    }
    h.daemon
        .handle(Request::MarkRead {
            conv: conv.clone(),
            upto_ts: 1_000,
        })
        .await;
    let (ids, _, reply) = next_mark_read(&mut h.commands).await;
    assert_eq!(ids.len(), receipts::PASS_RECEIPTS);
    assert_eq!(ids.last().unwrap(), &format!("signal:+49:x{}", extra - 1));
    reply.send(Ok(())).unwrap();
    receipted(&h.daemon, &conv, 1_000).await;
}

#[tokio::test]
async fn mark_read_syncs_our_devices_but_tells_senders_only_on_open() {
    let mut h = harness_with(ReadReceipts::Never, &[]).await;
    let conv = seed_thread(&h).await;
    h.daemon
        .handle(Request::MarkRead {
            conv: conv.clone(),
            upto_ts: 30,
        })
        .await;
    let Some(Command::MarkRead(read, _)) = h.commands.recv().await else {
        panic!("adapter got no MarkRead");
    };
    assert_eq!(read.receipts.len(), 3, "the read sync still needs them");
    assert!(!read.notify_senders);
    assert_eq!(
        h.daemon.store.read_marker(&conv).await.unwrap(),
        30,
        "the local marker still moves"
    );
    let Push::Conversation(c) = expect_push(&mut h.pushes, |e| matches!(e, Push::Conversation(_)))
    else {
        unreachable!()
    };
    assert_eq!(c.unread, 0);
}

#[tokio::test]
async fn mark_read_of_an_unknown_account_only_moves_the_marker() {
    let mut h = harness().await;
    let conv: ConvId = "telegram:42".parse().unwrap();
    let r = h
        .daemon
        .handle(Request::MarkRead {
            conv: conv.clone(),
            upto_ts: 5,
        })
        .await;
    assert!(matches!(r, Response::Ok));
    assert_eq!(h.daemon.store.read_marker(&conv).await.unwrap(), 5);
    no_command(&mut h.commands);
    assert!(
        h.pushes.try_recv().is_err(),
        "no stored conversation, nothing to push"
    );
}

/// Wait until the adapter's answer, settled on a background task, moved the receipted position.
async fn receipted(daemon: &Daemon, conv: &ConvId, upto: i64) {
    for _ in 0..400 {
        if daemon.store.receipted_marker(conv).await.unwrap() == upto {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("receipts of {conv} never settled at {upto}");
}

/// The adapter's next command, a `MarkRead`: the receipted ids, the sender flag and the reply.
async fn next_mark_read(
    commands: &mut mpsc::Receiver<Command>,
) -> (Vec<String>, bool, oneshot::Sender<anyhow::Result<()>>) {
    let Some(Command::MarkRead(read, reply)) = commands.recv().await else {
        panic!("adapter got no MarkRead");
    };
    let ids = read.receipts.into_iter().map(|r| r.message_id).collect();
    (ids, read.notify_senders, reply)
}

/// The account drops and comes back, as an adapter reports it.
async fn reconnect(h: &Harness) {
    for state in [ConnState::Disconnected, ConnState::Connected] {
        h.daemon.event("signal", Event::State(state)).await;
    }
}

/// Read `conv` up to `upto_ts` while the network cannot take the receipts.
async fn read_offline(h: &mut Harness, conv: &ConvId, upto_ts: i64) {
    let r = h
        .daemon
        .handle(Request::MarkRead {
            conv: conv.clone(),
            upto_ts,
        })
        .await;
    assert!(matches!(r, Response::Ok));
    let (_, _, reply) = next_mark_read(&mut h.commands).await;
    reply.send(Err(anyhow::anyhow!("not connected"))).unwrap();
}

#[tokio::test]
async fn receipts_count_as_delivered_only_once_the_adapter_confirms() {
    let mut h = harness().await;
    let conv = seed_thread(&h).await;
    h.daemon
        .handle(Request::MarkRead {
            conv: conv.clone(),
            upto_ts: 10,
        })
        .await;
    let (_, _, reply) = next_mark_read(&mut h.commands).await;
    reply.send(Ok(())).unwrap();
    receipted(&h.daemon, &conv, 10).await;

    read_offline(&mut h, &conv, 30).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(h.daemon.store.read_marker(&conv).await.unwrap(), 30);
    assert_eq!(
        h.daemon.store.receipted_marker(&conv).await.unwrap(),
        10,
        "a transient failure keeps (10, 30] owed"
    );

    // A later read that gets through takes the owed range along.
    let late = incoming("signal:+49:5", "signal:+49", 40, "alice 5");
    h.daemon.put_msg(&late).await;
    h.daemon
        .handle(Request::MarkRead {
            conv: conv.clone(),
            upto_ts: 40,
        })
        .await;
    let (ids, _, reply) = next_mark_read(&mut h.commands).await;
    assert_eq!(ids, ["signal:+49:2", "signal:+49:3", "signal:+49:5"]);
    reply.send(Ok(())).unwrap();
    receipted(&h.daemon, &conv, 40).await;
    assert!(
        h.daemon
            .store
            .owed_receipts("signal", 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_reconnect_sends_owed_receipts_again_until_they_are_through() {
    let mut h = harness().await;
    let conv = seed_thread(&h).await;
    read_offline(&mut h, &conv, 30).await;
    tokio::spawn(Arc::clone(&h.daemon).outbox_worker("signal".into()));

    reconnect(&h).await;
    let (ids, notify_senders, reply) = next_mark_read(&mut h.commands).await;
    assert_eq!(ids, ["signal:+49:1", "signal:+49:2", "signal:+49:3"]);
    assert!(notify_senders);
    reply.send(Err(anyhow::anyhow!("not connected"))).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    no_command(&mut h.commands);
    assert_eq!(h.daemon.store.receipted_marker(&conv).await.unwrap(), 0);

    reconnect(&h).await;
    let (ids, _, reply) = next_mark_read(&mut h.commands).await;
    assert_eq!(ids.len(), 3, "the next reconnect tries again");
    reply.send(Ok(())).unwrap();
    receipted(&h.daemon, &conv, 30).await;

    reconnect(&h).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    no_command(&mut h.commands);
}

#[tokio::test]
async fn a_reconnect_pass_is_bounded_follows_the_policy_and_gives_up_refusals() {
    let mut h = harness_with(ReadReceipts::Never, &[]).await;
    let conv = seed_thread(&h).await;
    let extra = receipts::PASS_RECEIPTS + 5;
    for n in 0..extra {
        let ts = 100 + i64::try_from(n).unwrap();
        let m = incoming(&format!("signal:+49:x{n}"), "signal:+49", ts, "flood");
        h.daemon.put_msg(&m).await;
    }
    read_offline(&mut h, &conv, 1_000).await;
    tokio::spawn(Arc::clone(&h.daemon).outbox_worker("signal".into()));

    reconnect(&h).await;
    let (ids, notify_senders, reply) = next_mark_read(&mut h.commands).await;
    assert_eq!(ids.len(), receipts::PASS_RECEIPTS, "the newest only");
    assert_eq!(ids.last().unwrap(), &format!("signal:+49:x{}", extra - 1));
    assert!(!notify_senders, "read_receipts = never: our devices only");
    reply
        .send(Err(permanent(anyhow::anyhow!("bad chat id"))))
        .unwrap();
    receipted(&h.daemon, &conv, 1_000).await;

    reconnect(&h).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    no_command(&mut h.commands);
}

/// A second Signal chat with one incoming message at `ts`.
async fn seed_other_chat(h: &Harness, ts: i64) -> ConvId {
    let id: ConvId = "signal:+43".parse().unwrap();
    h.daemon.put_conv("signal:+43").await;
    let m = incoming("signal:+43:1", "signal:+43", ts, "bob");
    h.daemon.put_msg(&m).await;
    id
}

#[tokio::test]
async fn a_chat_the_network_refuses_does_not_hold_up_the_others() {
    let mut h = harness().await;
    let first = seed_other_chat(&h, 50).await;
    let second = seed_thread(&h).await;
    read_offline(&mut h, &second, 30).await;
    read_offline(&mut h, &first, 50).await;
    tokio::spawn(Arc::clone(&h.daemon).outbox_worker("signal".into()));

    reconnect(&h).await;
    let (ids, _, reply) = next_mark_read(&mut h.commands).await;
    assert_eq!(ids, ["signal:+43:1"], "most recently read first");
    reply.send(Err(anyhow::anyhow!("rate limited"))).unwrap();
    let (ids, _, reply) = next_mark_read(&mut h.commands).await;
    assert_eq!(ids.len(), 3, "the pass goes on with the next chat");
    reply.send(Ok(())).unwrap();
    receipted(&h.daemon, &second, 30).await;
    assert_eq!(h.daemon.store.receipted_marker(&first).await.unwrap(), 0);
}

#[tokio::test]
async fn an_adapter_that_drops_the_request_ends_the_pass() {
    let mut h = harness().await;
    let first = seed_other_chat(&h, 50).await;
    let second = seed_thread(&h).await;
    read_offline(&mut h, &second, 30).await;
    read_offline(&mut h, &first, 50).await;
    tokio::spawn(Arc::clone(&h.daemon).outbox_worker("signal".into()));

    reconnect(&h).await;
    let (_, _, reply) = next_mark_read(&mut h.commands).await;
    drop(reply);
    tokio::time::sleep(Duration::from_millis(50)).await;
    no_command(&mut h.commands);
    assert_eq!(
        h.daemon
            .store
            .owed_receipts("signal", 10)
            .await
            .unwrap()
            .len(),
        2,
        "both wait for the next reconnect"
    );
}

#[tokio::test]
async fn a_chat_failing_every_pass_is_given_up_after_a_few() {
    let mut h = harness().await;
    let conv = seed_thread(&h).await;
    read_offline(&mut h, &conv, 30).await;
    tokio::spawn(Arc::clone(&h.daemon).outbox_worker("signal".into()));

    for _ in 0..receipts::MAX_PASSES {
        reconnect(&h).await;
        let (ids, _, reply) = next_mark_read(&mut h.commands).await;
        assert_eq!(ids.len(), 3);
        reply.send(Err(anyhow::anyhow!("rate limited"))).unwrap();
    }
    receipted(&h.daemon, &conv, 30).await;
    reconnect(&h).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    no_command(&mut h.commands);
}

#[tokio::test]
async fn reads_elsewhere_and_mark_all_read_never_widen_what_is_owed() {
    let mut h = harness().await;
    let conv = seed_thread(&h).await;
    read_offline(&mut h, &conv, 10).await;
    let r = h
        .daemon
        .handle(Request::MarkAllRead {
            account: Some("signal".into()),
        })
        .await;
    assert!(matches!(r, Response::Count(1)), "{r:?}");
    assert_eq!(h.daemon.store.read_marker(&conv).await.unwrap(), 30);
    tokio::spawn(Arc::clone(&h.daemon).outbox_worker("signal".into()));

    reconnect(&h).await;
    let (ids, _, reply) = next_mark_read(&mut h.commands).await;
    assert_eq!(ids, ["signal:+49:1"], "only what was opened here");
    reply.send(Ok(())).unwrap();
    receipted(&h.daemon, &conv, 10).await;
    reconnect(&h).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    no_command(&mut h.commands);

    // Owed again, then read on another device past it: the network has it, and the daemon
    // resends nothing.
    let late = incoming("signal:+49:5", "signal:+49", 40, "alice 5");
    h.daemon.put_msg(&late).await;
    read_offline(&mut h, &conv, 40).await;
    let read = Event::Read {
        conv: conv.clone(),
        upto_ts: 40,
    };
    h.daemon.event("signal", read).await;
    reconnect(&h).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    no_command(&mut h.commands);
    assert_eq!(h.daemon.store.receipted_marker(&conv).await.unwrap(), 40);
}

#[tokio::test]
async fn mark_all_read_counts_markers_and_pushes_the_conversations_it_read() {
    let mut h = harness_with(ReadReceipts::OnOpen, &[("telegram", Network::Telegram)]).await;
    seed_thread(&h).await;
    let mut other = conv("telegram:42");
    other.network = Network::Telegram;
    h.daemon.put_row(&other).await;
    let mut m = incoming("telegram:42:1", "telegram:42", 50, "hallo");
    m.sender_id = "42".into();
    h.daemon.put_msg(&m).await;
    h.daemon
        .store
        .touch_conversation(&other.id, 50)
        .await
        .unwrap();

    let r = h
        .daemon
        .handle(Request::MarkAllRead {
            account: Some("signal".into()),
        })
        .await;
    assert!(matches!(r, Response::Count(1)), "{r:?}");
    let Push::Conversation(c) = expect_push(&mut h.pushes, |e| matches!(e, Push::Conversation(_)))
    else {
        unreachable!()
    };
    assert_eq!(c.id.account, "signal");
    assert_eq!(c.unread, 0);
    assert!(h.pushes.try_recv().is_err(), "telegram was not pushed");
    assert_eq!(h.daemon.stored_row(&other.id).await.unread, 1);

    let r = h
        .daemon
        .handle(Request::MarkAllRead { account: None })
        .await;
    assert!(matches!(r, Response::Count(2)), "{r:?}");
    let mut pushed = Vec::new();
    while let Ok(ev) = h.pushes.try_recv() {
        if let Pushed::Account(AccountPush {
            push: Push::Conversation(c),
            ..
        }) = ev
        {
            assert_eq!(c.unread, 0);
            pushed.push(c.id.account);
        }
    }
    assert_eq!(pushed, ["telegram"], "signal had nothing unread left");
    no_command(&mut h.commands);
}

#[tokio::test]
async fn a_read_on_an_account_whose_adapter_is_gone_stays_owed() {
    let h = harness_with(ReadReceipts::OnOpen, &[("whatsapp", Network::Whatsapp)]).await;
    let conv: ConvId = "whatsapp:chat".parse().unwrap();
    h.daemon
        .put_row(&Conversation::new(
            conv.clone(),
            Network::Whatsapp,
            ConvKind::Dm,
            "Bea",
        ))
        .await;
    h.daemon
        .put_msg(&incoming("whatsapp:chat:1", "whatsapp:chat", 10, "hi"))
        .await;
    let r = h
        .daemon
        .handle(Request::MarkRead {
            conv: conv.clone(),
            upto_ts: 10,
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(h.daemon.store.receipted_marker(&conv).await.unwrap(), 0);
    assert_eq!(
        h.daemon
            .store
            .owed_receipts("whatsapp", 10)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn a_pass_skips_blocked_chats_and_settles_ranges_without_incoming_messages() {
    let mut h = harness().await;
    let conv = seed_thread(&h).await;
    read_offline(&mut h, &conv, 30).await;

    h.daemon.blocked.write().await.insert(conv.clone());
    h.daemon.resend_receipts("signal").await;
    no_command(&mut h.commands);
    assert_eq!(h.daemon.store.receipted_marker(&conv).await.unwrap(), 0);
    h.daemon.blocked.write().await.remove(&conv);

    // The incoming messages are ours by now (a refile): nothing is left to tell the network.
    for n in 1..=3 {
        let mine = fixtures::message(
            &format!("signal:+49:{n}"),
            "signal:+49",
            n * 10,
            true,
            "now ours",
        );
        h.daemon.put_msg(&mine).await;
    }
    h.daemon.resend_receipts("signal").await;
    no_command(&mut h.commands);
    assert_eq!(h.daemon.store.receipted_marker(&conv).await.unwrap(), 30);
}

#[tokio::test]
async fn a_pass_ends_when_the_account_drops_while_it_runs() {
    let mut h = harness().await;
    let first = seed_other_chat(&h, 50).await;
    let second = seed_thread(&h).await;
    read_offline(&mut h, &second, 30).await;
    read_offline(&mut h, &first, 50).await;

    let pass = {
        let daemon = Arc::clone(&h.daemon);
        tokio::spawn(async move { daemon.resend_receipts("signal").await })
    };
    let (_, _, reply) = next_mark_read(&mut h.commands).await;
    h.daemon
        .event("signal", Event::State(ConnState::Disconnected))
        .await;
    reply.send(Ok(())).unwrap();
    pass.await.unwrap();
    no_command(&mut h.commands);
    assert_eq!(h.daemon.store.receipted_marker(&first).await.unwrap(), 50);
    assert_eq!(h.daemon.store.receipted_marker(&second).await.unwrap(), 0);
}

#[tokio::test]
async fn a_scan_stops_when_the_account_drops_during_a_send() {
    let mut h = harness().await;
    let first = seed_thread(&h).await;
    let second = seed_other_chat(&h, 50).await;
    for conv in [&first, &second] {
        h.daemon
            .enqueue(conv.clone(), OutboxKind::Text, "hi".into(), None, None)
            .await
            .unwrap();
    }
    tokio::spawn(Arc::clone(&h.daemon).outbox_worker("signal".into()));
    let Some(Command::SendText(_, reply)) = h.commands.recv().await else {
        panic!("not a send");
    };
    h.daemon
        .event("signal", Event::State(ConnState::Disconnected))
        .await;
    reply.send(Ok(())).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    no_command(&mut h.commands);
    let waiting = h.daemon.store.outbox_due("signal", i64::MAX).await.unwrap();
    assert_eq!(waiting.len(), 1, "the second send waits for the connection");
}

#[tokio::test]
async fn a_read_receipt_the_adapter_never_answers_stays_owed() {
    let mut h = harness().await;
    let conv = seed_thread(&h).await;
    h.daemon
        .handle(Request::MarkRead {
            conv: conv.clone(),
            upto_ts: 30,
        })
        .await;
    let (_, _, reply) = next_mark_read(&mut h.commands).await;
    // Let the background task start waiting before the clock jumps.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!reply.is_closed());
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !reply.is_closed() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the task gave up waiting");
    assert_eq!(
        h.daemon.store.receipted_marker(&conv).await.unwrap(),
        0,
        "still owed"
    );
}
