//! The outbox worker, file sends and send timeouts.

use super::*;

#[tokio::test]
async fn outbox_marks_permanent_failures_and_replaces_optimistic_copies() {
    let mut h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let id: ConvId = "signal:+49".parse().unwrap();
    h.daemon
        .enqueue(id.clone(), OutboxKind::Text, "first".into(), None, None)
        .await
        .unwrap();
    h.daemon
        .enqueue(id.clone(), OutboxKind::Text, "second".into(), None, None)
        .await
        .unwrap();
    let due = h.daemon.store.outbox_due("signal", i64::MAX).await.unwrap();
    assert_eq!(due.len(), 2);
    let pending = h.daemon.store.history(&id, None, 10).await.unwrap();
    assert_eq!(pending.len(), 2);
    assert!(pending.iter().all(|m| m.delivery == Delivery::Pending));

    // The fake adapter: the first send is refused for good, the second succeeds.
    let mut outcomes = vec![Ok(()), Err(permanent(anyhow::anyhow!("not linked")))];
    let answerer = tokio::spawn(async move {
        while let Some(cmd) = h.commands.recv().await {
            if let Command::SendText(_, reply) = cmd {
                let _ = reply.send(outcomes.pop().unwrap());
            }
            if outcomes.is_empty() {
                break;
            }
        }
    });
    for item in due {
        h.daemon.try_send(item).await;
    }
    answerer.await.unwrap();

    let after = h.daemon.store.history(&id, None, 10).await.unwrap();
    assert_eq!(
        after.len(),
        1,
        "the successful send's optimistic copy is gone"
    );
    assert!(matches!(&after[0].delivery, Delivery::Failed(e) if e.contains("not linked")));
    assert_eq!(after[0].body, "first");
    let items = h.daemon.store.outbox_due("signal", i64::MAX).await.unwrap();
    assert!(
        items.is_empty(),
        "failed permanently or done: nothing is due any more"
    );
    expect_push(&mut h.pushes, |e| matches!(e, Push::MessageRemoved { .. }));
}

/// Answer the next send command with `outcome`; returns which kind it was.
async fn answer_send(
    commands: &mut mpsc::Receiver<Command>,
    outcome: anyhow::Result<()>,
) -> (&'static str, Option<String>) {
    match commands.recv().await.unwrap() {
        Command::SendText(text, reply) => {
            assert!(text.key > 0, "the send key is the enqueue time");
            reply.send(outcome).unwrap();
            ("text", Some(text.body))
        }
        Command::SendFile(file, reply) => {
            assert!(file.key > 0, "the send key is the enqueue time");
            reply.send(outcome).unwrap();
            ("file", file.caption)
        }
        _ => panic!("not a send"),
    }
}

#[tokio::test]
async fn the_outbox_worker_sends_when_woken_and_retries_transient_failures() {
    let mut h = harness().await;
    let conv_id = seed_thread(&h).await;
    tokio::spawn(Arc::clone(&h.daemon).outbox_worker("signal".into()));
    h.daemon
        .enqueue(
            conv_id.clone(),
            OutboxKind::Text,
            "hello".into(),
            None,
            None,
        )
        .await
        .unwrap();
    let sent = answer_send(&mut h.commands, Err(anyhow::anyhow!("timeout"))).await;
    assert_eq!(sent, ("text", Some("hello".into())));
    // Wait for the worker to record the failure.
    let item = loop {
        let item = h
            .daemon
            .store
            .outbox_by_local_id("signal:local:1")
            .await
            .unwrap()
            .unwrap();
        if item.attempts == 1 {
            break item;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert_eq!(item.state, "pending", "a transient failure is retried");
    assert_eq!(item.last_error.as_deref(), Some("timeout"));
    let m = h.daemon.stored_msg("signal:local:1").await;
    assert_eq!(m.delivery, Delivery::Pending);
}

#[tokio::test]
async fn the_outbox_waits_while_the_account_is_offline() {
    let mut h = harness().await;
    let conv_id = seed_thread(&h).await;
    h.daemon
        .event("signal", Event::State(ConnState::Disconnected))
        .await;
    tokio::spawn(Arc::clone(&h.daemon).outbox_worker("signal".into()));
    h.daemon
        .enqueue(conv_id, OutboxKind::Text, "later".into(), None, None)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    no_command(&mut h.commands);
    h.daemon
        .event("signal", Event::State(ConnState::Connected))
        .await;
    let sent = answer_send(&mut h.commands, Ok(())).await;
    assert_eq!(sent.0, "text");
    // Accounts without an outbox have no worker to run.
    Arc::clone(&h.daemon).outbox_worker("nobody".into()).await;
}

#[tokio::test]
async fn file_sends_carry_the_caption_and_a_vanished_file_fails_for_good() {
    let mut h = harness().await;
    let conv_id = seed_thread(&h).await;
    let file = h.dir.path().join("note.txt");
    std::fs::write(&file, b"x").unwrap();
    for caption in ["look", ""] {
        h.daemon
            .enqueue(
                conv_id.clone(),
                OutboxKind::File,
                caption.into(),
                Some(file.clone()),
                None,
            )
            .await
            .unwrap();
    }
    let due = h.daemon.store.outbox_due("signal", i64::MAX).await.unwrap();
    let daemon = Arc::clone(&h.daemon);
    let sends = tokio::spawn(async move {
        for item in due {
            daemon.try_send(item).await;
        }
    });
    assert_eq!(
        answer_send(&mut h.commands, Ok(())).await,
        ("file", Some("look".into()))
    );
    assert_eq!(answer_send(&mut h.commands, Ok(())).await, ("file", None));
    sends.await.unwrap();

    std::fs::remove_file(&file).unwrap();
    h.daemon
        .enqueue(conv_id, OutboxKind::File, String::new(), Some(file), None)
        .await
        .unwrap();
    let due = h.daemon.store.outbox_due("signal", i64::MAX).await.unwrap();
    let local_id = due[0].local_id.clone();
    h.daemon.try_send(due[0].clone()).await;
    no_command(&mut h.commands);
    let m = h.daemon.stored_msg(&local_id).await;
    assert!(matches!(&m.delivery, Delivery::Failed(e) if e.contains("no such file")));
}

#[tokio::test]
async fn a_send_the_adapter_never_answers_times_out_and_is_queued_again() {
    let mut h = harness().await;
    let conv_id = seed_thread(&h).await;
    tokio::spawn(Arc::clone(&h.daemon).outbox_worker("signal".into()));
    h.daemon
        .enqueue(conv_id, OutboxKind::Text, "hello".into(), None, None)
        .await
        .unwrap();
    let Some(Command::SendText(_, reply)) = h.commands.recv().await else {
        panic!("not a send");
    };
    // `reply` is kept, not dropped: a dropped reply fails the send at once. The clock
    // is paused only for the jump: the store's worker threads need real time.
    let started = Instant::now();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(181)).await;
    tokio::time::resume();
    let item = loop {
        let item = h
            .daemon
            .store
            .outbox_by_local_id("signal:local:1")
            .await
            .unwrap()
            .unwrap();
        if item.attempts == 1 {
            break item;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(
        started.elapsed() >= Duration::from_secs(180),
        "gave up after {:?}",
        started.elapsed()
    );
    assert_eq!(item.state, "pending", "queued again");
    let due = h
        .daemon
        .store
        .outbox_due("signal", crate::model::now_ms())
        .await
        .unwrap();
    assert!(due.is_empty(), "not before its backoff");
    assert!(
        item.last_error
            .as_deref()
            .is_some_and(|e| e.contains("did not answer within")),
        "{:?}",
        item.last_error
    );
    let m = h.daemon.stored_msg("signal:local:1").await;
    assert_eq!(m.delivery, Delivery::Pending);
    drop(reply);
}

#[tokio::test]
async fn after_a_failed_send_the_later_sends_of_the_same_chat_wait() {
    let mut h = harness().await;
    let conv_id = seed_thread(&h).await;
    for body in ["first", "second"] {
        h.daemon
            .enqueue(conv_id.clone(), OutboxKind::Text, body.into(), None, None)
            .await
            .unwrap();
    }
    tokio::spawn(Arc::clone(&h.daemon).outbox_worker("signal".into()));
    let sent = answer_send(&mut h.commands, Err(anyhow::anyhow!("timeout"))).await;
    assert_eq!(sent, ("text", Some("first".into())));
    tokio::time::sleep(Duration::from_millis(100)).await;
    no_command(&mut h.commands);
    let second = h
        .daemon
        .store
        .outbox_by_local_id("signal:local:2")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.attempts, 0, "the second send was not tried");
}

#[tokio::test]
async fn a_failed_send_holds_back_the_later_sends_of_its_chat_across_passes() {
    let mut h = harness().await;
    let conv_id = seed_thread(&h).await;
    for body in ["first", "second"] {
        h.daemon
            .enqueue(conv_id.clone(), OutboxKind::Text, body.into(), None, None)
            .await
            .unwrap();
    }
    tokio::spawn(Arc::clone(&h.daemon).outbox_worker("signal".into()));
    let sent = answer_send(&mut h.commands, Err(anyhow::anyhow!("timeout"))).await;
    assert_eq!(sent, ("text", Some("first".into())));
    let first = loop {
        let item = h
            .daemon
            .store
            .outbox_by_local_id("signal:local:1")
            .await
            .unwrap()
            .unwrap();
        if item.attempts == 1 {
            break item;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    // The next pass, at the 15 s tick: the first still waits for its backoff, and so does the
    // second. The clock is paused only for the jump: the store's worker threads need real time.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(16)).await;
    tokio::time::resume();
    tokio::time::sleep(Duration::from_millis(200)).await;
    no_command(&mut h.commands);
    // Once the first is due, both go out in order.
    h.daemon.store.outbox_retry(first.id).await.unwrap();
    h.daemon.wake_outbox("signal");
    for body in ["first", "second"] {
        let sent = answer_send(&mut h.commands, Ok(())).await;
        assert_eq!(sent, ("text", Some(body.into())));
    }
}
