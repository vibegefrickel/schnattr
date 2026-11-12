//! Mute, pins, pictures, drafts and the open-chat request.

use super::*;

/// A fake Signal adapter that answers one `Command::SetMuted` per entry of `answers`. Returns
/// the flags that the daemon asked it for.
fn answer_mutes(
    h: &mut Harness,
    answers: Vec<anyhow::Result<()>>,
) -> tokio::task::JoinHandle<Vec<bool>> {
    let mut commands = std::mem::replace(&mut h.commands, mpsc::channel(1).1);
    tokio::spawn(async move {
        let mut asked = Vec::new();
        for answer in answers {
            let Some(Command::SetMuted { muted, reply, .. }) = commands.recv().await else {
                panic!("expected a mute");
            };
            asked.push(muted);
            reply.send(answer).unwrap();
        }
        asked
    })
}

async fn stored_muted(h: &Harness, id: &ConvId) -> bool {
    h.daemon.stored_row(id).await.muted
}

#[tokio::test]
async fn set_muted_mutes_on_the_network_first_and_the_row_follows() {
    let mut h = harness().await;
    let id = seed_thread(&h).await;
    let adapter = answer_mutes(&mut h, vec![Ok(()), Ok(())]);
    for muted in [true, false] {
        let r = h
            .daemon
            .handle(Request::SetMuted {
                conv: id.clone(),
                muted,
            })
            .await;
        assert!(matches!(r, Response::Ok), "{r:?}");
        assert_eq!(stored_muted(&h, &id).await, muted);
        let pushed = expect_push(&mut h.pushes, |e| matches!(e, Push::Conversation(_)));
        assert!(matches!(pushed, Push::Conversation(c) if c.muted == muted && c.id == id));
    }
    assert_eq!(adapter.await.unwrap(), [true, false]);
    let e = error(
        h.daemon
            .handle(Request::SetMuted {
                conv: "signal:nobody".parse().unwrap(),
                muted: true,
            })
            .await,
    );
    assert!(e.contains("unknown chat"), "{e}");
}

#[tokio::test]
async fn a_network_without_mute_refuses_and_nothing_is_stored() {
    let mut h = harness().await;
    let id = seed_thread(&h).await;
    let refusal = permanent(anyhow::anyhow!(crate::adapters::common::CANNOT_MUTE));
    let adapter = answer_mutes(&mut h, vec![Err(refusal)]);
    let e = error(
        h.daemon
            .handle(Request::SetMuted {
                conv: id.clone(),
                muted: true,
            })
            .await,
    );
    assert!(e.contains("no mute") && e.contains(":delete"), "{e}");
    adapter.await.unwrap();
    assert!(!stored_muted(&h, &id).await);
    assert!(
        !std::iter::from_fn(|| h.pushes.try_recv().ok())
            .any(|p| matches!(p, Pushed::Account(a) if matches!(a.push, Push::Conversation(_)))),
        "nothing changed, nothing pushed"
    );
}

#[tokio::test]
async fn a_mute_changed_on_the_network_is_stored_and_pushed() {
    let mut h = harness().await;
    let id = seed_thread(&h).await;
    for muted in [true, false] {
        h.daemon
            .event(
                "signal",
                Event::Muted {
                    conv: id.clone(),
                    muted,
                },
            )
            .await;
        assert_eq!(stored_muted(&h, &id).await, muted);
        let pushed = expect_push(&mut h.pushes, |e| matches!(e, Push::Conversation(_)));
        assert!(matches!(pushed, Push::Conversation(c) if c.muted == muted && c.id == id));
    }
    // A full sync, or the echo of our own `:mute`, repeats what is stored: nothing to push.
    h.daemon
        .event(
            "signal",
            Event::Muted {
                conv: id.clone(),
                muted: false,
            },
        )
        .await;
    assert!(
        !std::iter::from_fn(|| h.pushes.try_recv().ok())
            .any(|p| matches!(p, Pushed::Account(a) if matches!(a.push, Push::Conversation(_)))),
        "an unchanged mute is not pushed"
    );
    let nobody: ConvId = "signal:nobody".parse().unwrap();
    h.daemon
        .event(
            "signal",
            Event::Muted {
                conv: nobody.clone(),
                muted: true,
            },
        )
        .await;
    assert!(
        h.daemon
            .store
            .conversation(&nobody)
            .await
            .unwrap()
            .is_none(),
        "an unknown chat is not created by its mute"
    );
}

#[tokio::test]
async fn open_chat_is_passed_on_to_the_clients_and_stores_nothing() {
    let mut h = harness().await;
    let conv: ConvId = "signal:+49".parse().unwrap();
    let r = h
        .daemon
        .handle(Request::OpenChat { conv: conv.clone() })
        .await;
    assert!(matches!(r, Response::Ok));
    let pushed = expect_push(&mut h.pushes, |e| matches!(e, Push::OpenChat { .. }));
    assert!(matches!(pushed, Push::OpenChat { conv: c } if c == conv));
    assert!(
        h.daemon
            .store
            .conversation_ids("signal")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn set_pinned_stores_the_flag_pushes_the_conversation_and_survives_the_adapter() {
    let mut h = harness().await;
    let id = seed_thread(&h).await;
    let r = h
        .daemon
        .handle(Request::SetPinned {
            conv: id.clone(),
            pinned: true,
        })
        .await;
    assert!(matches!(r, Response::Ok));
    let pushed = expect_push(&mut h.pushes, |e| matches!(e, Push::Conversation(_)));
    assert!(matches!(pushed, Push::Conversation(c) if c.pinned && c.id == id));

    // The adapter re-announces the chat unpinned. The pin stays and goes out with the row.
    h.daemon
        .event("signal", Event::Conversation(conv("signal:+49")))
        .await;
    let pushed = expect_push(&mut h.pushes, |e| matches!(e, Push::Conversation(_)));
    assert!(matches!(pushed, Push::Conversation(c) if c.pinned));
    let stored = h.daemon.stored_row(&id).await;
    assert!(stored.pinned);

    let r = h
        .daemon
        .handle(Request::SetPinned {
            conv: id.clone(),
            pinned: false,
        })
        .await;
    assert!(matches!(r, Response::Ok));
    let pushed = expect_push(&mut h.pushes, |e| matches!(e, Push::Conversation(_)));
    assert!(matches!(pushed, Push::Conversation(c) if !c.pinned));
    let e = error(
        h.daemon
            .handle(Request::SetPinned {
                conv: "signal:nobody".parse().unwrap(),
                pinned: true,
            })
            .await,
    );
    assert!(e.contains("unknown chat"), "{e}");
    no_command(&mut h.commands);
}

/// Announce `conv` from the Telegram account with the mute of the network (`None`:
/// unreported). Returns the stored mute that the daemon pushes back.
async fn announce_muted(h: &mut Harness, conv: &ConvId, network_muted: Option<bool>) -> bool {
    let mut c = Conversation::new(conv.clone(), Network::Telegram, ConvKind::Dm, "Bea");
    c.network_muted = network_muted;
    h.daemon.event("telegram", Event::Conversation(c)).await;
    let pushed = expect_push(&mut h.pushes, |e| matches!(e, Push::Conversation(_)));
    let Push::Conversation(c) = pushed else {
        unreachable!()
    };
    let stored = h.daemon.stored_row(conv).await;
    assert_eq!(c.muted, stored.muted, "the push is the stored row");
    c.muted
}

#[tokio::test]
async fn a_network_that_reports_mute_overrides_the_stored_one_on_every_announce() {
    let mut h = harness_with(ReadReceipts::OnOpen, &[("telegram", Network::Telegram)]).await;
    let id: ConvId = "telegram:7".parse().unwrap();
    assert!(
        announce_muted(&mut h, &id, Some(true)).await,
        "muted on the phone"
    );
    assert!(
        !announce_muted(&mut h, &id, Some(false)).await,
        "unmuted on the phone"
    );
    h.daemon.store.set_muted(&id, true).await.unwrap();
    assert!(
        announce_muted(&mut h, &id, None).await,
        "a live update without notify settings keeps the stored mute"
    );
    assert!(
        !announce_muted(&mut h, &id, Some(false)).await,
        "and the next report wins"
    );
}

/// Announce `c` from the `WhatsApp` account. Returns the picture of the row that the daemon
/// pushes back.
async fn announce_avatar(h: &mut Harness, c: Conversation) -> Option<PathBuf> {
    let id = c.id.clone();
    h.daemon.event("whatsapp", Event::Conversation(c)).await;
    let pushed = expect_push(&mut h.pushes, |e| matches!(e, Push::Conversation(_)));
    let Push::Conversation(c) = pushed else {
        unreachable!()
    };
    let stored = h.daemon.stored_row(&id).await;
    assert_eq!(c.avatar, stored.avatar, "the push is the stored row");
    c.avatar
}

#[tokio::test]
async fn a_picture_removed_on_the_network_is_cleared_and_pushed() {
    let mut h = harness_with(ReadReceipts::OnOpen, &[("whatsapp", Network::Whatsapp)]).await;
    let plain = Conversation::new(
        "whatsapp:g1".parse().unwrap(),
        Network::Whatsapp,
        ConvKind::Group,
        "Band",
    );
    let picture = PathBuf::from("/m/avatars/g1-1.jpg");
    let with_picture = Conversation {
        avatar: Some(picture.clone()),
        ..plain.clone()
    };
    assert_eq!(
        announce_avatar(&mut h, with_picture).await,
        Some(picture.clone())
    );
    assert_eq!(
        announce_avatar(&mut h, plain.clone()).await,
        Some(picture),
        "an announce without a picture keeps it"
    );
    let removed = Conversation {
        avatar_removed: true,
        ..plain
    };
    assert_eq!(announce_avatar(&mut h, removed).await, None);
}

#[tokio::test]
async fn set_draft_stores_pushes_and_reaches_a_reconnecting_client() {
    let mut h = harness().await;
    let id = seed_thread(&h).await;
    let r = h
        .daemon
        .handle(set_draft(&id, "see you", Some("signal:+49:3")))
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    let pushed = expect_push(&mut h.pushes, |e| matches!(e, Push::Conversation(_)));
    assert!(
        matches!(&pushed, Push::Conversation(c) if c.id == id && c.draft == Some(crate::model::Draft::of("see you", Some("signal:+49:3")))),
        "{pushed:?}"
    );
    // A client connecting later (or again) gets it with the list.
    let Response::Conversations(convs) = h.daemon.handle(Request::Conversations).await else {
        panic!("expected conversations");
    };
    assert_eq!(
        convs[0].draft,
        Some(crate::model::Draft::of("see you", Some("signal:+49:3")))
    );
    // The adapter re-announcing the chat keeps it.
    h.daemon
        .event("signal", Event::Conversation(conv("signal:+49")))
        .await;
    let pushed = expect_push(&mut h.pushes, |e| matches!(e, Push::Conversation(_)));
    assert!(matches!(&pushed, Push::Conversation(c) if c.draft.is_some()));

    // The last write wins. An empty one drops it, and the daemon pushes that too.
    assert!(matches!(
        h.daemon.handle(set_draft(&id, "", None)).await,
        Response::Ok
    ));
    let pushed = expect_push(&mut h.pushes, |e| matches!(e, Push::Conversation(_)));
    assert!(matches!(&pushed, Push::Conversation(c) if c.draft.is_none()));
    let e = error(
        h.daemon
            .handle(set_draft(&"signal:nobody".parse().unwrap(), "hi", None))
            .await,
    );
    assert!(e.contains("unknown chat"), "{e}");
    no_command(&mut h.commands);
}

#[tokio::test]
async fn sending_text_drops_the_draft() {
    let h = harness().await;
    let id = seed_thread(&h).await;
    h.daemon.handle(set_draft(&id, "on my", None)).await;
    let r = h
        .daemon
        .handle(Request::SendText {
            conv: id.clone(),
            body: "on my way".into(),
            reply_to: None,
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    let stored = h.daemon.stored_row(&id).await;
    assert_eq!(stored.draft, None);
}

#[tokio::test]
async fn a_blocked_chat_drops_its_draft_and_a_removed_one_keeps_it() {
    let Harness {
        daemon,
        commands,
        mut pushes,
        dir: _dir,
        ..
    } = harness().await;
    seed_thread_on(&daemon).await;
    let id: ConvId = "signal:+49".parse().unwrap();
    daemon.handle(set_draft(&id, "unsent", None)).await;
    let answerer = answer_block(commands, Ok(true));
    let r = daemon.handle(Request::Block { conv: id.clone() }).await;
    assert!(matches!(r, Response::Blocked { .. }), "{r:?}");
    answerer.await.unwrap();
    let e = error(daemon.handle(set_draft(&id, "again", None)).await);
    assert!(e.contains("blocked"), "{e}");
    while pushes.try_recv().is_ok() {}

    // The network removed it. The draft is the user's, so the chat stays with it.
    let gone: ConvId = "signal:+31".parse().unwrap();
    daemon.put_conv("signal:+31").await;
    daemon.handle(set_draft(&gone, "unsent", None)).await;
    daemon
        .event("signal", Event::ConversationRemoved { conv: gone.clone() })
        .await;
    let stored = daemon.stored_row(&gone).await;
    assert_eq!(stored.draft, Some(crate::model::Draft::of("unsent", None)));
}
