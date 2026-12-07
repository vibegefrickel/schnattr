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

    // The fake adapter refuses the first send for good and accepts the second.
    let mut outcomes = vec![Ok(()), Err(permanent(anyhow::anyhow!("not linked")))];
    let answerer = tokio::spawn(async move {
        while let Some(cmd) = h.commands.recv().await {
            if let Command::SendText(_, reply) = cmd {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the outbox can stop waiting for the answer, and the test checks the stored state"
                )]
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

/// Answer the next send command with `outcome`. Returns which kind it was and its text.
async fn answer_send(
    commands: &mut mpsc::Receiver<Command>,
    outcome: anyhow::Result<()>,
) -> (&'static str, Option<String>) {
    answer_keyed_send(commands, outcome).await.0
}

/// [`answer_send`], and the send key of the command.
async fn answer_keyed_send(
    commands: &mut mpsc::Receiver<Command>,
    outcome: anyhow::Result<()>,
) -> ((&'static str, Option<String>), i64) {
    let (sent, key) = match commands.recv().await.unwrap() {
        Command::SendText(text, reply) => {
            reply.send(outcome).unwrap();
            (("text", Some(text.body)), text.key)
        }
        Command::SendFile(file, reply) => {
            reply.send(outcome).unwrap();
            (("file", file.caption), file.key)
        }
        _ => panic!("not a send"),
    };
    assert!(key > 0, "the send key is the enqueue time");
    (sent, key)
}

/// The outbox row of `local_id`, once the worker recorded `attempts` attempts. After 5 s, the
/// test fails.
async fn after_attempts(h: &Harness, local_id: &str, attempts: i64) -> crate::store::OutboxItem {
    let poll = async {
        loop {
            let item = h
                .daemon
                .store
                .outbox_by_local_id(local_id)
                .await
                .unwrap()
                .unwrap();
            if item.attempts == attempts {
                return item;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), poll)
        .await
        .unwrap_or_else(|_| panic!("{local_id} never reached {attempts} attempts"))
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
    let item = after_attempts(&h, "signal:local:1", 1).await;
    assert_eq!(item.state, "pending", "a transient failure is retried");
    assert_eq!(item.last_error.as_deref(), Some("timeout"));
    let m = h.daemon.stored_msg("signal:local:1").await;
    assert_eq!(m.delivery, Delivery::Pending);
}

#[tokio::test]
async fn the_outbox_holds_the_sends_of_a_blocked_chat() {
    let mut h = harness().await;
    let [blocked, open]: [ConvId; 2] = ["signal:+49", "signal:+50"].map(|id| id.parse().unwrap());
    for (conv, body) in [(&blocked, "held"), (&open, "goes")] {
        h.daemon.put_conv(&conv.to_string()).await;
        h.daemon
            .enqueue(conv.clone(), OutboxKind::Text, body.into(), None, None)
            .await
            .unwrap();
    }
    h.daemon.blocked.write().await.insert(blocked);
    tokio::spawn(Arc::clone(&h.daemon).outbox_worker("signal".into()));
    let sent = answer_send(&mut h.commands, Ok(())).await;
    assert_eq!(sent, ("text", Some("goes".into())));
    tokio::time::sleep(Duration::from_millis(50)).await;
    no_command(&mut h.commands);
    let held = h.daemon.store.outbox_by_local_id("signal:local:1").await;
    assert!(held.unwrap().is_some(), "the item stays queued");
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
    // The test keeps `reply`, because a dropped reply fails the send at once. The clock
    // is paused only for the jump: the store's worker threads need real time.
    let started = Instant::now();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(181)).await;
    tokio::time::resume();
    let item = after_attempts(&h, "signal:local:1", 1).await;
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
    let first = after_attempts(&h, "signal:local:1", 1).await;
    // The next pass, at the 15 s tick: the first still waits for its backoff, and so does the
    // second. The clock is paused only for the jump: the store's worker threads need real time.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(16)).await;
    tokio::time::resume();
    tokio::time::sleep(Duration::from_millis(200)).await;
    no_command(&mut h.commands);
    // When the first is due, both go out in order.
    h.daemon
        .store
        .outbox_fail(first.id, "due now", false, 0)
        .await
        .unwrap();
    h.daemon.wake_outbox("signal");
    for body in ["first", "second"] {
        let sent = answer_send(&mut h.commands, Ok(())).await;
        assert_eq!(sent, ("text", Some(body.into())));
    }
}

#[tokio::test]
async fn a_retried_send_carries_the_key_of_its_first_attempt() {
    let mut h = harness().await;
    let conv_id = seed_thread(&h).await;
    h.daemon
        .enqueue(conv_id, OutboxKind::Text, "hello".into(), None, None)
        .await
        .unwrap();
    // A daemon that stopped during the send finds the row in `sending` at its next start.
    let due = h.daemon.store.outbox_due("signal", i64::MAX).await.unwrap();
    assert!(h.daemon.store.outbox_claim(due[0].id).await.unwrap());
    assert_eq!(h.daemon.store.outbox_recover().await.unwrap(), 1);
    tokio::spawn(Arc::clone(&h.daemon).outbox_worker("signal".into()));
    let (_, first) = answer_keyed_send(&mut h.commands, Err(anyhow::anyhow!("timeout"))).await;
    let item = after_attempts(&h, "signal:local:1", 1).await;
    h.daemon
        .store
        .outbox_fail(item.id, "due now", false, 0)
        .await
        .unwrap();
    h.daemon.wake_outbox("signal");
    let (_, second) = answer_keyed_send(&mut h.commands, Ok(())).await;
    // The network names the message by the key, so it can drop the second copy.
    assert_eq!((first, second), (item.created, item.created));
}

#[tokio::test]
async fn the_files_of_one_batch_answer_one_reply_target_in_their_order() {
    let mut h = harness().await;
    let conv_id = seed_thread(&h).await;
    let mut paths = Vec::new();
    for name in ["one.jpg", "two.jpg"] {
        let path = h.dir.path().join(name);
        std::fs::write(&path, b"jpg").unwrap();
        let r = h
            .daemon
            .handle(Request::SendFile {
                conv: conv_id.clone(),
                path: path.clone(),
                caption: None,
                reply_to: Some("signal:+49:3".into()),
                voice: false,
            })
            .await;
        assert!(matches!(r, Response::Ok), "{r:?}");
        paths.push(path);
    }
    tokio::spawn(Arc::clone(&h.daemon).outbox_worker("signal".into()));
    let mut keys = Vec::new();
    for path in &paths {
        let Some(Command::SendFile(file, reply)) = h.commands.recv().await else {
            panic!("not a file send");
        };
        assert_eq!(
            (&file.path, file.reply_to.as_deref()),
            (path, Some("signal:+49:3"))
        );
        keys.push(file.key);
        reply.send(Ok(())).unwrap();
    }
    assert!(keys[0] < keys[1], "each file has its own key: {keys:?}");
}

/// The answer of the daemon to a delete of `message_id`.
async fn delete(h: &Harness, message_id: &str) -> Response {
    h.daemon
        .handle(Request::Delete {
            message_id: message_id.into(),
        })
        .await
}

#[tokio::test]
async fn a_deleted_send_never_reaches_the_network_and_the_next_one_goes() {
    let mut h = harness().await;
    let conv_id = seed_thread(&h).await;
    let file = h.dir.path().join("kirby.png");
    std::fs::write(&file, b"png").unwrap();
    h.daemon
        .enqueue(
            conv_id.clone(),
            OutboxKind::File,
            String::new(),
            Some(file.clone()),
            None,
        )
        .await
        .unwrap();
    h.daemon
        .enqueue(conv_id, OutboxKind::Text, "look".into(), None, None)
        .await
        .unwrap();
    let r = delete(&h, "signal:local:1").await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    expect_push(
        &mut h.pushes,
        |p| matches!(p, Push::MessageRemoved { message_id, .. } if message_id == "signal:local:1"),
    );
    let store = &h.daemon.store;
    assert!(
        store
            .outbox_by_local_id("signal:local:1")
            .await
            .unwrap()
            .is_none()
    );
    assert!(store.message("signal:local:1").await.unwrap().is_none());
    assert!(file.exists(), "the file of the user stays");

    tokio::spawn(Arc::clone(&h.daemon).outbox_worker("signal".into()));
    let sent = answer_send(&mut h.commands, Ok(())).await;
    assert_eq!(sent, ("text", Some("look".into())));
    tokio::time::sleep(Duration::from_millis(50)).await;
    no_command(&mut h.commands);
}

#[tokio::test]
async fn a_send_deleted_after_the_due_scan_stays_off_the_network() {
    let mut h = harness().await;
    let conv_id = seed_thread(&h).await;
    h.daemon
        .enqueue(conv_id, OutboxKind::Text, "oops".into(), None, None)
        .await
        .unwrap();
    let due = h.daemon.store.outbox_due("signal", i64::MAX).await.unwrap();
    let r = delete(&h, &due[0].local_id).await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    assert!(
        h.daemon.try_send(due[0].clone()).await,
        "a deleted send holds back nothing"
    );
    no_command(&mut h.commands);
}

#[tokio::test]
async fn a_send_that_runs_refuses_the_delete_until_it_ends() {
    let mut h = harness().await;
    let conv_id = seed_thread(&h).await;
    h.daemon
        .enqueue(conv_id, OutboxKind::Text, "hello".into(), None, None)
        .await
        .unwrap();
    tokio::spawn(Arc::clone(&h.daemon).outbox_worker("signal".into()));
    let Some(Command::SendText(_, reply)) = h.commands.recv().await else {
        panic!("not a send");
    };
    let e = error(delete(&h, "signal:local:1").await);
    assert!(e.contains("the send runs now"), "{e}");
    assert!(
        h.daemon
            .store
            .message("signal:local:1")
            .await
            .unwrap()
            .is_some()
    );
    reply.send(Ok(())).unwrap();
    wait_push(&mut h.pushes, |p| matches!(p, Push::MessageRemoved { .. })).await;
    let e = error(delete(&h, "signal:local:1").await);
    assert!(e.contains("went out before the delete"), "{e}");
    no_command(&mut h.commands);
}

#[tokio::test]
async fn a_send_that_meets_a_busy_store_afterwards_still_leaves_the_queue() {
    use sqlx::Executor as _;
    let dir = tempfile::tempdir().unwrap();
    let (tx, mut commands) = mpsc::channel(8);
    let adapters = BTreeMap::from([(
        "signal".to_owned(),
        AdapterHandle {
            network: Network::Signal,
            cmds: tx,
            control: mpsc::channel(1).0,
        },
    )]);
    let (daemon, mut writer) =
        impatient_daemon_with(dir.path(), Duration::from_millis(100), adapters).await;
    let conv_id: ConvId = "signal:+49".parse().unwrap();
    daemon.put_conv("signal:+49").await;
    daemon
        .enqueue(conv_id, OutboxKind::Text, "hi".into(), None, None)
        .await
        .unwrap();
    let item = daemon.store.outbox_due("signal", i64::MAX).await.unwrap()[0].clone();
    let send = tokio::spawn({
        let daemon = Arc::clone(&daemon);
        async move { daemon.try_send(item).await }
    });
    // The network takes the send, then another write holds the lock past the first finish.
    let Command::SendText(_, reply) = commands.recv().await.unwrap() else {
        panic!("not a text send");
    };
    writer.execute("BEGIN IMMEDIATE").await.unwrap();
    reply.send(Ok(())).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    writer.execute("COMMIT").await.unwrap();
    assert!(send.await.unwrap());
    assert!(
        daemon
            .store
            .outbox_by_local_id("signal:local:1")
            .await
            .unwrap()
            .is_none(),
        "no row stays in `sending` for a second send at the next start"
    );
}
