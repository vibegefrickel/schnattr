//! Deleted chats.

use super::*;

#[tokio::test]
async fn a_chat_of_a_network_that_cannot_delete_chats_is_refused_and_kept() {
    let h = harness().await;
    let id: ConvId = "imessage:chat1".parse().unwrap();
    let row = Conversation::new(id.clone(), Network::Imessage, ConvKind::Dm, "Bea");
    h.daemon.put_row(&row).await;
    h.daemon
        .put_msg(&incoming("imessage:chat1:1", "imessage:chat1", 10, "hi"))
        .await;
    let r = h
        .daemon
        .handle(Request::DeleteConversation { conv: id.clone() })
        .await;
    assert!(
        matches!(&r, Response::Error(e) if e == crate::model::CANNOT_DELETE_CHATS),
        "{r:?}"
    );
    assert!(
        h.daemon.store.conversation(&id).await.unwrap().is_some(),
        "kept"
    );
}

#[tokio::test]
async fn delete_chat_forgets_the_chat_and_names_its_newest_messages_to_the_network() {
    let Harness {
        daemon,
        commands,
        mut pushes,
        dir: _dir,
        ..
    } = harness().await;
    seed_thread_on(&daemon).await;
    let id: ConvId = "signal:+49".parse().unwrap();
    let answerer = answer_delete_conversation(commands, Ok(true));

    let r = daemon
        .handle(Request::DeleteConversation { conv: id.clone() })
        .await;

    assert!(
        matches!(
            &r,
            Response::ConversationDeleted {
                network: NetworkDelete::Done
            }
        ),
        "{r:?}"
    );
    let (conv, newest) = answerer.await.unwrap();
    assert_eq!(conv, "signal:+49");
    assert_eq!(
        newest,
        [
            "signal:+49:3",
            "signal:+49:4",
            "signal:+49:2",
            "signal:+49:1"
        ],
        "newest first, without the queued send"
    );
    assert!(daemon.store.conversation(&id).await.unwrap().is_none());
    assert!(
        daemon
            .store
            .message("signal:+49:3")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        daemon
            .store
            .blocked_conversations()
            .await
            .unwrap()
            .is_empty(),
        "deleted, not blocked"
    );
    assert_eq!(
        daemon.store.deleted_conversations().await.unwrap(),
        [(id.clone(), 30)]
    );
    expect_push(
        &mut pushes,
        |e| matches!(e, Push::ConversationRemoved { conv } if *conv == id),
    );
}

#[tokio::test]
async fn a_deleted_chat_stays_gone_until_a_newer_message_brings_it_back() {
    let mut h = harness().await;
    let id = deleted_thread(&mut h).await;

    // The old history imported again, the chat listed again, a read on another device.
    let mut listed = conv("signal:+49");
    listed.title = "Alice Liddell".into();
    listed.last_activity = 30;
    for event in [
        Event::Message(incoming("signal:+49:1", "signal:+49", 10, "alice 1")),
        Event::Message(incoming("signal:+49:3", "signal:+49", 30, "alice 3")),
        Event::Conversation(listed),
        Event::Read {
            conv: id.clone(),
            upto_ts: 30,
        },
    ] {
        h.daemon.event("signal", event).await;
    }
    assert!(h.daemon.store.conversation(&id).await.unwrap().is_none());
    assert!(
        h.daemon
            .store
            .message("signal:+49:1")
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        h.pushes.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));

    // A newer message brings it back under the name it was listed with, and older ones stay
    // out even now.
    let fresh = incoming("signal:+49:5", "signal:+49", 40, "hello again");
    h.daemon.event("signal", Event::Message(fresh)).await;
    let old = incoming("signal:+49:2", "signal:+49", 20, "alice 2");
    h.daemon.event("signal", Event::Message(old)).await;
    let back = h.daemon.stored_row(&id).await;
    assert_eq!(back.title, "Alice Liddell");
    let history = messages(
        h.daemon
            .handle(Request::History {
                conv: id.clone(),
                before_ts: None,
                after_ts: None,
                limit: 50,
            })
            .await,
    );
    assert_eq!(
        history.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["signal:+49:5"]
    );
    expect_push(
        &mut h.pushes,
        |e| matches!(e, Push::Conversation(c) if c.id == id && c.title == "Alice Liddell"),
    );
}

#[tokio::test]
async fn a_message_dated_ahead_does_not_hide_the_next_messages_of_a_deleted_chat() {
    let mut h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let ahead = crate::model::now_ms() + 3_600_000;
    h.daemon
        .put_msg(&incoming(
            "signal:+49:1",
            "signal:+49",
            ahead,
            "from the future",
        ))
        .await;
    let id: ConvId = "signal:+49".parse().unwrap();
    let commands = std::mem::replace(&mut h.commands, mpsc::channel(1).1);
    let answerer = answer_delete_conversation(commands, Ok(true));
    let r = h
        .daemon
        .handle(Request::DeleteConversation { conv: id.clone() })
        .await;
    assert!(matches!(r, Response::ConversationDeleted { .. }), "{r:?}");
    answerer.await.unwrap();

    let fresh = incoming(
        "signal:+49:2",
        "signal:+49",
        crate::model::now_ms() + 1_000,
        "hi",
    );
    h.daemon.event("signal", Event::Message(fresh)).await;
    assert!(
        h.daemon
            .store
            .message("signal:+49:2")
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn a_deleted_chat_listed_with_newer_activity_comes_back() {
    let mut h = harness().await;
    let id = deleted_thread(&mut h).await;
    let mut listed = conv("signal:+49");
    listed.last_activity = 31;
    h.daemon.event("signal", Event::Conversation(listed)).await;
    assert!(h.daemon.store.conversation(&id).await.unwrap().is_some());
}

#[tokio::test]
async fn a_chat_delete_says_what_the_network_did_and_is_local_in_any_case() {
    let id: ConvId = "signal:+49".parse().unwrap();
    for (answer, expected) in [
        (Ok(false), NetworkDelete::Unsupported),
        (
            Err(anyhow::anyhow!("websocket closed")),
            NetworkDelete::Failed("websocket closed".into()),
        ),
    ] {
        let Harness {
            daemon,
            commands,
            dir: _dir,
            ..
        } = harness().await;
        seed_thread_on(&daemon).await;
        let answerer = answer_delete_conversation(commands, answer);
        let r = daemon
            .handle(Request::DeleteConversation { conv: id.clone() })
            .await;
        assert!(
            matches!(&r, Response::ConversationDeleted { network } if *network == expected),
            "{r:?}"
        );
        answerer.await.unwrap();
        assert!(daemon.store.conversation(&id).await.unwrap().is_none());
        assert!(daemon.deleted.read().await.contains_key(&id));
    }

    let mut h = harness().await;
    let e = error(
        h.daemon
            .handle(Request::DeleteConversation {
                conv: "signal:nobody".parse().unwrap(),
            })
            .await,
    );
    assert!(e.contains("unknown chat"), "{e}");
    no_command(&mut h.commands);
}

#[tokio::test]
async fn a_chat_delete_slower_than_the_timeout_is_finished_in_the_background() {
    let Harness {
        daemon,
        mut commands,
        mut pushes,
        dir: _dir,
        ..
    } = harness().await;
    seed_thread_on(&daemon).await;
    let id: ConvId = "signal:+49".parse().unwrap();
    let request = {
        let (daemon, conv) = (Arc::clone(&daemon), id.clone());
        tokio::spawn(async move { daemon.handle(Request::DeleteConversation { conv }).await })
    };
    let Some(Command::DeleteConversation { reply, .. }) = commands.recv().await else {
        panic!("expected a chat delete");
    };
    tokio::time::pause();
    let r = request.await.unwrap();
    tokio::time::resume();
    assert!(
        matches!(
            &r,
            Response::ConversationDeleted {
                network: NetworkDelete::Pending
            }
        ),
        "{r:?}"
    );
    assert!(daemon.store.conversation(&id).await.unwrap().is_none());

    reply.send(Err(anyhow::anyhow!("rate limited"))).unwrap();
    wait_push(
        &mut pushes,
        |p| matches!(p, Push::Log(line) if line.contains("rate limited")),
    )
    .await;
}

#[tokio::test]
async fn tombstones_and_edits_of_messages_gone_with_a_deleted_chat_do_not_bring_it_back() {
    let mut h = harness().await;
    let id = deleted_thread(&mut h).await;
    let alice = || Author::of(false, "Alice", "+49");

    // A delete for everyone and an edit stamped at the time of the edit (WhatsApp), both of
    // messages that went with the chat.
    let tombstone = Message::tombstone("signal:+49:1".into(), id.clone(), 50, alice());
    let mut edit = incoming("signal:+49:2", "signal:+49", 60, "alice 2, edited");
    edit.edited_at = Some(60);
    for m in [tombstone, edit] {
        h.daemon.event("signal", Event::Message(m)).await;
    }
    assert!(h.daemon.store.conversation(&id).await.unwrap().is_none());
    assert!(
        h.daemon
            .store
            .message("signal:+49:2")
            .await
            .unwrap()
            .is_none()
    );

    // If the message is newer than the delete, an edit that keeps the time of its message
    // (Signal, Slack, Telegram) is new content. The chat comes back with it, under the name it
    // had.
    let mut later = incoming("signal:+49:6", "signal:+49", 45, "written later, edited");
    later.edited_at = Some(70);
    h.daemon.event("signal", Event::Message(later)).await;
    let back = h.daemon.stored_row(&id).await;
    assert_eq!(back.title, "Alice");

    // A tombstone of a message the chat holds again gets through.
    let gone = Message::tombstone("signal:+49:6".into(), id.clone(), 80, alice());
    h.daemon.event("signal", Event::Message(gone)).await;
    let m = h.daemon.stored_msg("signal:+49:6").await;
    assert_eq!(m.kind, MsgKind::Deleted);
}

#[tokio::test]
async fn a_chat_delete_on_an_account_whose_adapter_is_gone_is_reported_as_failed() {
    let h = harness_with(ReadReceipts::OnOpen, &[("whatsapp", Network::Whatsapp)]).await;
    let id: ConvId = "whatsapp:chat".parse().unwrap();
    h.daemon
        .put_row(&Conversation::new(
            id.clone(),
            Network::Whatsapp,
            ConvKind::Dm,
            "Bea",
        ))
        .await;
    let r = h
        .daemon
        .handle(Request::DeleteConversation { conv: id.clone() })
        .await;
    assert!(
        matches!(
            &r,
            Response::ConversationDeleted {
                network: NetworkDelete::Failed(_)
            }
        ),
        "{r:?}"
    );
    assert!(
        h.daemon.store.conversation(&id).await.unwrap().is_none(),
        "the delete is local first"
    );
}

#[tokio::test]
async fn a_newer_message_revives_a_deleted_chat_without_or_with_a_row_already_there() {
    let mut h = harness().await;
    let id = deleted_thread(&mut h).await;

    // Nothing parked (a restart): the placeholder names the chat.
    h.daemon.parked.lock().await.clear();
    let first = incoming("signal:+49:10", "signal:+49", 100, "back");
    h.daemon.event("signal", Event::Message(first)).await;
    assert_eq!(h.daemon.stored_row(&id).await.title, "Alice");

    // A parked row and a stored row: the stored one stays, the parked one goes.
    let mut parked = Conversation::new(id.clone(), Network::Signal, ConvKind::Dm, "Old name");
    parked.last_activity = 5;
    h.daemon.parked.lock().await.insert(id.clone(), parked);
    let second = incoming("signal:+49:11", "signal:+49", 110, "again");
    h.daemon.event("signal", Event::Message(second)).await;
    assert_eq!(h.daemon.stored_row(&id).await.title, "Alice");
    assert!(h.daemon.parked.lock().await.is_empty());
}

#[tokio::test]
async fn a_chat_brought_back_while_the_store_is_busy_keeps_its_announced_name() {
    use sqlx::Executor as _;
    let dir = tempfile::tempdir().unwrap();
    let (daemon, mut writer) = impatient_daemon(dir.path(), Duration::from_millis(100)).await;
    let id: ConvId = "signal:+49".parse().unwrap();
    daemon.deleted.write().await.insert(id.clone(), 20);
    let mut announced = conv("signal:+49");
    announced.title = "Alice Liddell".into();
    announced.last_activity = 10;
    daemon
        .dispatch(from("signal", Event::Conversation(announced)))
        .await
        .unwrap();
    assert!(daemon.parked.lock().await.contains_key(&id), "parked");
    // Another write holds the lock past the first attempt, which meets it on the stored row.
    writer.execute("BEGIN IMMEDIATE").await.unwrap();
    let back = Event::Message(incoming("signal:+49:1", "signal:+49", 30, "back"));
    let busy = tokio::spawn({
        let daemon = Arc::clone(&daemon);
        async move { daemon.dispatch_retrying(from("signal", back)).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    writer.execute("COMMIT").await.unwrap();
    busy.await.unwrap();
    assert_eq!(daemon.stored_row(&id).await.title, "Alice Liddell");
    assert_eq!(daemon.stored_msg("signal:+49:1").await.body, "back");
    assert!(
        daemon.parked.lock().await.is_empty(),
        "the parked row is spent"
    );
}
