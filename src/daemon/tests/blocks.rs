//! Blocks and unblocks.

use super::*;

/// Answer the next unblock command with `result`. Returns the conversation that it named.
fn answer_unblock(
    mut commands: mpsc::Receiver<Command>,
    result: anyhow::Result<bool>,
) -> tokio::task::JoinHandle<String> {
    tokio::spawn(async move {
        let Some(Command::Unblock { conv, reply }) = commands.recv().await else {
            panic!("expected an unblock");
        };
        reply.send(result).unwrap();
        conv.to_string()
    })
}

/// iMessage cannot block on the network, so its unblock lifts the stored block without the
/// adapter, also while the adapter does not run.
#[tokio::test]
async fn an_imessage_unblock_needs_no_adapter() {
    let h = harness_with(ReadReceipts::OnOpen, &[("imessage", Network::Imessage)]).await;
    let id: ConvId = "imessage:alice@example.com".parse().unwrap();
    h.daemon.store.block_conversation(&id).await.unwrap();
    h.daemon.blocked.write().await.insert(id.clone());
    let r = h.daemon.handle(Request::Unblock { conv: id.clone() }).await;
    assert!(
        matches!(r, Response::Unblocked { on_network: false }),
        "{r:?}"
    );
    assert!(!h.daemon.blocked.read().await.contains(&id));
    assert!(
        h.daemon
            .store
            .blocked_conversations()
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn unblock_lifts_a_stored_block_only_when_the_network_agrees() {
    let Harness {
        daemon,
        commands,
        dir: _dir,
        ..
    } = harness().await;
    let id: ConvId = "signal:+49".parse().unwrap();
    let r = daemon.handle(Request::Unblock { conv: id.clone() }).await;
    assert!(
        matches!(&r, Response::Error(e) if e.contains("not blocked")),
        "{r:?}"
    );

    daemon.store.block_conversation(&id).await.unwrap();
    daemon.blocked.write().await.insert(id.clone());
    let answerer = answer_unblock(commands, Err(anyhow::anyhow!("offline")));
    let r = daemon.handle(Request::Unblock { conv: id.clone() }).await;
    assert!(
        matches!(&r, Response::Error(e) if e.contains("offline")),
        "{r:?}"
    );
    assert_eq!(answerer.await.unwrap(), "signal:+49");
    assert!(
        daemon.blocked.read().await.contains(&id),
        "a failed network unblock keeps the block"
    );
    let listed = daemon.handle(Request::BlockedConversations).await;
    assert!(
        matches!(&listed, Response::ConversationIds(ids) if ids.as_slice() == std::slice::from_ref(&id))
    );

    let Harness {
        daemon,
        commands,
        dir: _dir,
        ..
    } = harness().await;
    daemon.store.block_conversation(&id).await.unwrap();
    daemon.blocked.write().await.insert(id.clone());
    let answerer = answer_unblock(commands, Ok(true));
    let r = daemon.handle(Request::Unblock { conv: id.clone() }).await;
    assert!(
        matches!(r, Response::Unblocked { on_network: true }),
        "{r:?}"
    );
    answerer.await.unwrap();
    assert!(!daemon.blocked.read().await.contains(&id));
    assert!(
        daemon
            .store
            .blocked_conversations()
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn block_reports_the_newest_incoming_message_and_keeps_the_chat_out() {
    let Harness {
        daemon,
        commands,
        mut pushes,
        dir: _dir,
        ..
    } = harness().await;
    seed_thread_on(&daemon).await;
    let id: ConvId = "signal:+49".parse().unwrap();
    let answerer = answer_block(commands, Ok(true));

    let r = daemon.handle(Request::Block { conv: id.clone() }).await;

    assert!(matches!(r, Response::Blocked { on_network: true }), "{r:?}");
    assert_eq!(
        answerer.await.unwrap(),
        (
            "signal:+49".to_owned(),
            Some("signal:+49:3".to_owned()),
            Some("signal:+49:3".to_owned())
        )
    );
    assert!(daemon.store.conversation(&id).await.unwrap().is_none());
    assert!(
        daemon
            .store
            .message("signal:+49:1")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        daemon.store.blocked_conversations().await.unwrap(),
        std::slice::from_ref(&id)
    );
    expect_push(
        &mut pushes,
        |e| matches!(e, Push::ConversationRemoved { conv } if *conv == id),
    );

    // The daemon drops whatever the network still says about the chat.
    let spam = incoming("signal:+49:9", "signal:+49", 90, "spam again");
    for event in [
        Event::Conversation(conv("signal:+49")),
        Event::Message(spam),
        Event::Read {
            conv: id.clone(),
            upto_ts: 90,
        },
    ] {
        daemon.event("signal", event).await;
    }
    assert!(daemon.store.conversation(&id).await.unwrap().is_none());
    assert!(
        daemon
            .store
            .message("signal:+49:9")
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        pushes.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
    // Other chats of the account stay as they are.
    let other = incoming("signal:+31:1", "signal:+31", 95, "hello");
    daemon.event("signal", Event::Message(other)).await;
    assert!(
        daemon
            .store
            .message("signal:+31:1")
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn a_network_that_cannot_block_still_hides_the_chat() {
    let Harness {
        daemon,
        commands,
        mut pushes,
        dir: _dir,
        ..
    } = harness().await;
    seed_thread_on(&daemon).await;
    let id: ConvId = "signal:+49".parse().unwrap();
    let answerer = answer_block(commands, Ok(false));

    let r = daemon.handle(Request::Block { conv: id.clone() }).await;

    assert!(
        matches!(r, Response::Blocked { on_network: false }),
        "{r:?}"
    );
    answerer.await.unwrap();
    assert!(daemon.store.conversation(&id).await.unwrap().is_none());
    expect_push(
        &mut pushes,
        |e| matches!(e, Push::ConversationRemoved { conv } if *conv == id),
    );
}

#[tokio::test]
async fn a_failed_block_keeps_the_chat_for_another_try() {
    let Harness {
        daemon,
        commands,
        mut pushes,
        dir: _dir,
        ..
    } = harness().await;
    seed_thread_on(&daemon).await;
    let id: ConvId = "signal:+49".parse().unwrap();
    let answerer = answer_block(commands, Err(permanent(anyhow::anyhow!("not linked"))));

    let e = error(daemon.handle(Request::Block { conv: id.clone() }).await);

    assert!(e.contains("not linked"), "{e}");
    answerer.await.unwrap();
    assert!(daemon.store.conversation(&id).await.unwrap().is_some());
    assert!(
        daemon
            .store
            .blocked_conversations()
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        pushes.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
    let m = incoming("signal:+49:9", "signal:+49", 90, "still here");
    daemon.event("signal", Event::Message(m)).await;
    assert!(
        daemon
            .store
            .message("signal:+49:9")
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn blocking_an_unknown_conversation_never_reaches_the_adapter() {
    let mut h = harness().await;
    let e = error(
        h.daemon
            .handle(Request::Block {
                conv: "signal:nobody".parse().unwrap(),
            })
            .await,
    );
    assert!(e.contains("unknown chat"), "{e}");
    no_command(&mut h.commands);
}

/// Ask the daemon to block `conv` on its own task, so the test can play the adapter.
fn block_request(daemon: &Arc<Daemon>, conv: &ConvId) -> tokio::task::JoinHandle<Response> {
    let (daemon, conv) = (Arc::clone(daemon), conv.clone());
    tokio::spawn(async move { daemon.handle(Request::Block { conv }).await })
}

#[tokio::test]
async fn a_block_waits_for_an_event_in_flight_and_drops_what_arrives_meanwhile() {
    let Harness {
        daemon,
        mut commands,
        dir: _dir,
        ..
    } = harness().await;
    seed_thread_on(&daemon).await;
    let id: ConvId = "signal:+49".parse().unwrap();
    let fresh = incoming("signal:+49:5", "signal:+49", 50, "hello?");
    daemon.event("signal", Event::Message(fresh)).await;
    assert!(daemon.touched.lock().await.contains(&id));

    // An event that the daemon stores holds the guard. The block starts only after that event.
    let in_flight = daemon.blocked.read().await;
    let request = block_request(&daemon, &id);
    tokio::time::sleep(Duration::from_millis(50)).await;
    no_command(&mut commands);
    drop(in_flight);
    let Some(Command::Block { reply, .. }) = commands.recv().await else {
        panic!("expected a block");
    };
    let spam = incoming("signal:+49:9", "signal:+49", 90, "more spam");
    daemon.event("signal", Event::Message(spam)).await;
    assert!(
        daemon
            .store
            .message("signal:+49:9")
            .await
            .unwrap()
            .is_none(),
        "the chat counts as blocked while the network answers"
    );
    reply.send(Ok(true)).unwrap();

    let r = request.await.unwrap();
    assert!(matches!(r, Response::Blocked { on_network: true }), "{r:?}");
    assert!(
        !daemon.touched.lock().await.contains(&id),
        "the debounced push cannot bring the row back"
    );
    let e = error(
        daemon
            .handle(Request::SendText {
                conv: id.clone(),
                body: "sorry".into(),
                reply_to: None,
            })
            .await,
    );
    assert!(e.contains("blocked"), "{e}");
    assert!(
        daemon
            .store
            .outbox_due("signal", i64::MAX)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_block_that_cannot_be_stored_is_taken_back() {
    let Harness {
        daemon,
        mut commands,
        dir: _dir,
        ..
    } = harness().await;
    seed_thread_on(&daemon).await;
    let id: ConvId = "signal:+49".parse().unwrap();
    let request = block_request(&daemon, &id);
    let Some(Command::Block { reply, .. }) = commands.recv().await else {
        panic!("expected a block");
    };
    assert!(daemon.blocked.read().await.contains(&id));
    daemon.store.close().await;
    reply.send(Ok(true)).unwrap();

    error(request.await.unwrap());
    assert!(
        !daemon.blocked.read().await.contains(&id),
        "not persisted, so not blocked: the user can try again"
    );
}

/// A Block that the fake adapter received and did not answer before the action timeout ran
/// out. Returns its reply channel once the daemon answered the client.
async fn slow_block(
    daemon: &Arc<Daemon>,
    commands: &mut mpsc::Receiver<Command>,
    id: &ConvId,
) -> oneshot::Sender<anyhow::Result<bool>> {
    let request = block_request(daemon, id);
    let Some(Command::Block { reply, .. }) = commands.recv().await else {
        panic!("expected a block");
    };
    tokio::time::pause();
    let r = request.await.unwrap();
    tokio::time::resume();
    assert!(matches!(r, Response::Blocking), "{r:?}");
    reply
}

#[tokio::test]
async fn a_block_slower_than_the_timeout_stays_hidden_and_is_finished_later() {
    let Harness {
        daemon,
        mut commands,
        mut pushes,
        dir: _dir,
        ..
    } = harness().await;
    seed_thread_on(&daemon).await;
    let id: ConvId = "signal:+49".parse().unwrap();
    let reply = slow_block(&daemon, &mut commands, &id).await;

    expect_push(
        &mut pushes,
        |e| matches!(e, Push::ConversationRemoved { conv } if *conv == id),
    );
    let Response::Conversations(listed) = daemon.handle(Request::Conversations).await else {
        panic!("expected conversations");
    };
    assert!(listed.iter().all(|c| c.id != id), "hidden meanwhile");
    let spam = incoming("signal:+49:9", "signal:+49", 90, "more spam");
    daemon.event("signal", Event::Message(spam)).await;
    assert!(
        daemon
            .store
            .message("signal:+49:9")
            .await
            .unwrap()
            .is_none()
    );

    reply.send(Ok(true)).unwrap();
    for _ in 0..400 {
        if daemon.store.conversation(&id).await.unwrap().is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(daemon.store.conversation(&id).await.unwrap().is_none());
    assert_eq!(
        daemon.store.blocked_conversations().await.unwrap(),
        std::slice::from_ref(&id)
    );
    assert!(daemon.blocked.read().await.contains(&id));
}

#[tokio::test]
async fn a_late_block_failure_brings_the_chat_back() {
    let Harness {
        daemon,
        mut commands,
        mut pushes,
        dir: _dir,
        ..
    } = harness().await;
    seed_thread_on(&daemon).await;
    let id: ConvId = "signal:+49".parse().unwrap();
    let reply = slow_block(&daemon, &mut commands, &id).await;

    reply.send(Err(anyhow::anyhow!("block: refused"))).unwrap();
    let mut back = false;
    let line = loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), pushes.recv())
            .await
            .unwrap()
            .unwrap();
        match ev {
            Pushed::Account(AccountPush {
                push: Push::Conversation(c),
                ..
            }) if c.id == id => back = true,
            Pushed::Account(AccountPush {
                push: Push::Log(line),
                ..
            }) => break line,
            _ => {}
        }
    };
    assert!(back, "every client shows the chat again");
    assert!(
        line.contains("blocking signal:+49 failed: block: refused"),
        "{line}"
    );
    assert!(!daemon.blocked.read().await.contains(&id));
    assert!(daemon.store.conversation(&id).await.unwrap().is_some());
    assert!(
        daemon
            .store
            .blocked_conversations()
            .await
            .unwrap()
            .is_empty()
    );
    let Response::Conversations(listed) = daemon.handle(Request::Conversations).await else {
        panic!("expected conversations");
    };
    assert!(listed.iter().any(|c| c.id == id));
}

#[tokio::test]
async fn a_block_deletes_up_to_our_own_later_reply_but_reports_the_incoming_message() {
    let Harness {
        daemon,
        commands,
        dir: _dir,
        ..
    } = harness().await;
    seed_thread_on(&daemon).await;
    let reply = fixtures::message("signal:+49:8", "signal:+49", 40, true, "stop");
    daemon.put_msg(&reply).await;
    let queued = fixtures::message("signal:local:9", "signal:+49", 50, true, "queued");
    daemon.put_msg(&queued).await;
    let id: ConvId = "signal:+49".parse().unwrap();
    let answerer = answer_block(commands, Ok(true));

    let r = daemon.handle(Request::Block { conv: id }).await;

    assert!(matches!(r, Response::Blocked { on_network: true }), "{r:?}");
    assert_eq!(
        answerer.await.unwrap(),
        (
            "signal:+49".to_owned(),
            Some("signal:+49:3".to_owned()),
            Some("signal:+49:8".to_owned())
        ),
        "the queued send has no network id and is not the newest"
    );
}

#[tokio::test]
async fn a_second_block_of_a_chat_in_progress_is_refused_and_keeps_the_first() {
    let Harness {
        daemon,
        mut commands,
        dir: _dir,
        ..
    } = harness().await;
    seed_thread_on(&daemon).await;
    let id: ConvId = "signal:+49".parse().unwrap();
    let reply = slow_block(&daemon, &mut commands, &id).await;

    let r = daemon.handle(Request::Block { conv: id.clone() }).await;
    assert!(error(r).contains("already blocking signal:+49"));
    no_command(&mut commands);
    assert!(
        daemon.blocked.read().await.contains(&id),
        "the first block still holds the chat"
    );

    reply.send(Ok(true)).unwrap();
    for _ in 0..400 {
        if daemon.store.conversation(&id).await.unwrap().is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(daemon.store.conversation(&id).await.unwrap().is_none());
    assert!(daemon.blocked.read().await.contains(&id));
}

#[tokio::test]
async fn a_late_failure_never_unblocks_a_chat_the_store_holds_as_blocked() {
    let Harness {
        daemon,
        mut commands,
        mut pushes,
        dir: _dir,
        ..
    } = harness().await;
    seed_thread_on(&daemon).await;
    let id: ConvId = "signal:+49".parse().unwrap();
    let reply = slow_block(&daemon, &mut commands, &id).await;
    // Blocked for real meanwhile (an earlier block finishing), then this one fails.
    daemon.store.block_conversation(&id).await.unwrap();
    reply.send(Err(anyhow::anyhow!("block: refused"))).unwrap();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), pushes.recv())
            .await
            .unwrap()
            .unwrap();
        if matches!(
            ev,
            Pushed::Account(AccountPush {
                push: Push::Log(_),
                ..
            })
        ) {
            break;
        }
    }
    assert!(daemon.blocked.read().await.contains(&id), "stays out");
}

#[tokio::test]
async fn a_block_on_an_account_whose_adapter_is_gone_fails_and_takes_nothing_hidden() {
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
    let r = h.daemon.handle(Request::Block { conv: id.clone() }).await;
    assert!(matches!(r, Response::Error(_)), "{r:?}");
    assert!(!h.daemon.blocked.read().await.contains(&id));
    assert!(h.daemon.store.conversation(&id).await.unwrap().is_some());
}

#[tokio::test]
async fn an_unblock_the_network_never_answers_times_out_and_keeps_the_block() {
    let Harness {
        daemon,
        mut commands,
        dir: _dir,
        ..
    } = harness().await;
    let id: ConvId = "signal:+49".parse().unwrap();
    daemon.store.block_conversation(&id).await.unwrap();
    daemon.blocked.write().await.insert(id.clone());
    let request = {
        let (daemon, conv) = (Arc::clone(&daemon), id.clone());
        tokio::spawn(async move { daemon.handle(Request::Unblock { conv }).await })
    };
    let Some(Command::Unblock { reply, .. }) = commands.recv().await else {
        panic!("expected an unblock");
    };
    tokio::time::pause();
    let r = request.await.unwrap();
    tokio::time::resume();
    drop(reply);
    assert!(
        matches!(&r, Response::Error(e) if e.contains("did not answer in time")),
        "{r:?}"
    );
    assert!(daemon.blocked.read().await.contains(&id));
}
