//! The receive loop with its reconnects, and the conversion of live content.

use super::*;

#[tokio::test(start_paused = true)]
async fn a_closed_stream_reconnects_after_the_backoff() {
    let (ctx, mut rx, _dir) = context();
    let opened = Cell::new(0);
    let session = || {
        opened.set(opened.get() + 1);
        let ctx = ctx.clone();
        async move {
            ctx.emit(Event::State(ConnState::Connected)).await;
            Err::<Infallible, _>(anyhow::anyhow!("message stream closed"))
        }
    };
    let start = tokio::time::Instant::now();
    let timed_out = tokio::time::timeout(Duration::from_secs(15), reconnect_forever(&ctx, session));
    assert!(timed_out.await.is_err(), "the loop never returns");
    assert_eq!(opened.get(), 2, "reopened once within 15 s");
    assert!(start.elapsed() >= Duration::from_secs(15));
    let states: Vec<ConnState> = drain_events(&mut rx)
        .into_iter()
        .map(|e| match e {
            Event::State(s) => s,
            other => panic!("{other:?}"),
        })
        .collect();
    let closed = ConnState::Error("message stream closed".into());
    assert_eq!(
        states,
        [
            ConnState::Connected,
            closed.clone(),
            ConnState::Connecting,
            ConnState::Connected,
            closed
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn quick_failures_back_off_and_a_stable_session_starts_over() {
    let (ctx, _rx, _dir) = context();
    let opened = RefCell::new(Vec::new());
    let session = || {
        opened.borrow_mut().push(tokio::time::Instant::now());
        // The third session holds for a minute, the others fail at once.
        let lived = if opened.borrow().len() == 3 {
            STABLE
        } else {
            Duration::ZERO
        };
        async move {
            tokio::time::sleep(lived).await;
            Err::<Infallible, _>(anyhow::anyhow!("message stream closed"))
        }
    };
    let ended = tokio::time::timeout(Duration::from_secs(200), reconnect_forever(&ctx, session));
    assert!(ended.await.is_err(), "the loop never returns");
    let gaps: Vec<u64> = opened
        .borrow()
        .windows(2)
        .map(|w| (w[1] - w[0]).as_secs())
        .collect();
    assert_eq!(gaps, [5, 15, 60 + 5, 15, 60], "5 s, 15 s, then 60 s");
}

#[test]
fn a_session_that_slept_through_the_night_starts_the_backoff_over() {
    let short = Duration::from_secs(30);
    assert_eq!(failures_after(2, short, short), 3, "a quick failure counts");
    assert_eq!(
        failures_after(2, STABLE, STABLE),
        1,
        "a long session starts over"
    );
    // 30 s awake, then 8 h of sleep: the tokio clock stops, the wall clock runs on.
    let night = Duration::from_hours(8);
    assert_eq!(
        failures_after(2, short, night),
        1,
        "the first wait after a wake is 5 s"
    );
}

#[tokio::test(start_paused = true)]
async fn a_panicking_stream_reconnects_instead_of_dying_silently() {
    let (ctx, mut rx, _dir) = context();
    let opened = Cell::new(0);
    let session = || {
        opened.set(opened.get() + 1);
        async { panic!("Group master key to have 32 bytes") }
    };
    let timed_out = tokio::time::timeout(Duration::from_secs(15), reconnect_forever(&ctx, session));
    assert!(timed_out.await.is_err(), "the loop never returns");
    assert_eq!(opened.get(), 2, "reopened after the panic");
    let first = drain_events(&mut rx).into_iter().next();
    assert!(
        matches!(
            &first,
            Some(Event::State(ConnState::Error(e))) if e == "panicked: Group master key to have 32 bytes"
        ),
        "{first:?}"
    );
}

#[tokio::test]
async fn the_stream_reports_connected_handles_every_item_and_fails_when_it_ends() {
    let (ctx, mut rx, dir) = context();
    let manager = manager(dir.path()).await;
    save_contact(&manager, &contact(UUID, "Alice", None, Vec::new())).await;
    let names = Names::default();
    let items = vec![
        Received::QueueEmpty,
        Received::DecryptionError(aci(BOB)),
        Received::Content(Box::new(data(UUID, 1_700, text("hi")))),
        Received::Contacts {
            complete: true,
            saved: None,
        },
    ];
    let err = handle_stream(&manager, &ctx, &names, own(), futures::stream::iter(items))
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "message stream closed");
    let events = drain_events(&mut rx);
    assert!(
        matches!(&events[0], Event::State(ConnState::Connected)),
        "{events:?}"
    );
    assert!(matches!(&events[1], Event::Log(l) if l.contains("receiving live")));
    assert!(
        matches!(&events[2], Event::Log(l) if l.contains(&format!("decryption error from {BOB}")))
    );
    assert_eq!(conversation(&events[3]).title, "Alice");
    assert_eq!(message(&events[4]).body, "hi");
    assert_eq!(
        conversation(&events[5]).title,
        "Alice",
        "a contacts sync describes every thread again"
    );
    assert!(matches!(&events[6], Event::Log(l) if l == "signal: contacts synced, 1 threads"));
    assert_eq!(events.len(), 7);
}

// --- convert ---

#[tokio::test]
async fn a_first_message_announces_its_thread_once() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    save_contact(&manager, &contact(UUID, "Alice", None, Vec::new())).await;
    let names = Names::default();
    let reply = DataMessage {
        quote: Some(data_message::Quote {
            id: Some(1_600),
            ..Default::default()
        }),
        ..text("hi")
    };
    let events = live(&manager, &ctx, &names, &data(UUID, 1_700, reply)).await;
    let [Event::Conversation(c), Event::Message(m)] = &events[..] else {
        panic!("{events:?}")
    };
    assert_eq!(
        (&c.id, c.kind, c.title.as_str()),
        (&ConvId::new("signal", UUID), ConvKind::Dm, "Alice")
    );
    assert!(c.avatar.is_none());
    assert_eq!(m.id, format!("signal:{UUID}:1700"));
    assert_eq!(
        (m.sender.as_str(), m.sender_id.as_str(), m.from_me, m.ts),
        ("Alice", UUID, false, 1_700)
    );
    assert_eq!(
        (m.kind, m.delivery.clone()),
        (MsgKind::Text, Delivery::Delivered)
    );
    assert_eq!(m.reply_to, Some(format!("signal:{UUID}:1600")));

    let events = live(&manager, &ctx, &names, &data(UUID, 1_800, text("again"))).await;
    assert!(matches!(&events[..], [Event::Message(_)]), "{events:?}");
}

#[tokio::test]
async fn a_sender_clock_ahead_names_the_message_by_its_sent_timestamp() {
    const DAY: u64 = 24 * 60 * 60 * 1000;
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let names = Names::default();
    let ahead = now_ts() + 3 * DAY;
    let events = live(&manager, &ctx, &names, &data(UUID, ahead, text("hi"))).await;
    let m = message(events.last().unwrap());
    // Reactions, quotes, receipts and deletes address the message by the raw sent timestamp.
    assert_eq!(m.id, format!("signal:{UUID}:{ahead}"));
    assert!(m.ts <= stored_ts(now_ts() + DAY), "clamped: {}", m.ts);
    let reaction = DataMessage {
        reaction: Some(data_message::Reaction {
            emoji: Some("👍".into()),
            target_sent_timestamp: Some(ahead),
            ..Default::default()
        }),
        ..Default::default()
    };
    let events = live(&manager, &ctx, &names, &data(UUID, ahead + 1, reaction)).await;
    let Some(Event::Reaction { message_id, .. }) = events.last() else {
        panic!("{events:?}")
    };
    assert_eq!(message_id, &m.id, "the reaction finds the message");
}

#[tokio::test]
async fn group_messages_land_in_the_group_with_its_title_and_members() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let names = Names::default();
    let events = live(
        &manager,
        &ctx,
        &names,
        &data(UUID, 1_700, group_dm("hi all")),
    )
    .await;
    let remote = format!("g:{}", hex::encode(GROUP_KEY));
    assert_eq!(
        conversation(&events[0]).title,
        "group 070707",
        "not synced yet"
    );
    assert_eq!(
        message(&events[1]).conv,
        ConvId::new("signal", remote.as_str())
    );

    manager
        .store()
        .save_group(GROUP_KEY, group(" Climbing ", "", &[UUID, OWN]))
        .await
        .unwrap();
    names.forget_thread(&remote);
    let events = live(&manager, &ctx, &names, &data(UUID, 1_800, group_dm("hi"))).await;
    let c = conversation(&events[0]);
    assert_eq!((c.kind, c.title.as_str()), (ConvKind::Group, "Climbing"));
    assert_eq!(
        crate::model::fixtures::names_of(&c.participants),
        [short_id(UUID)],
        "names without us"
    );
    assert_eq!(c.participants_count, Some(2));
    assert!(c.avatar.is_none(), "group without picture");
    assert_eq!(message(&events[1]).id, format!("signal:{remote}:1800"));
}

#[tokio::test]
async fn group_change_re_describes_the_thread() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    manager
        .store()
        .save_group(GROUP_KEY, group("Climbing", "", &[UUID, OWN]))
        .await
        .unwrap();
    let names = Names::default();

    // The first message announces the group once.
    let events = live(&manager, &ctx, &names, &data(UUID, 1_700, group_dm("hi"))).await;
    let [Event::Conversation(_), Event::Message(_)] = &events[..] else {
        panic!("{events:?}")
    };

    // Plain group messages do not fetch the group again.
    let events = live(
        &manager,
        &ctx,
        &names,
        &data(UUID, 1_800, group_dm("again")),
    )
    .await;
    assert!(matches!(&events[..], [Event::Message(_)]), "{events:?}");

    // A real group change has no body (silent). It describes the group again, alone.
    let events = live(&manager, &ctx, &names, &data(UUID, 1_900, group_change())).await;
    assert!(
        matches!(&events[..], [Event::Conversation(_)]),
        "{events:?}"
    );

    // After the re-description, plain messages stay quiet again.
    let events = live(&manager, &ctx, &names, &data(UUID, 2_000, group_dm("ok"))).await;
    assert!(matches!(&events[..], [Event::Message(_)]), "{events:?}");
}

#[tokio::test]
async fn group_change_from_phone_re_describes_the_thread() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    manager
        .store()
        .save_group(GROUP_KEY, group("Climbing", "", &[UUID, OWN]))
        .await
        .unwrap();
    let names = Names::default();

    // A plain group message announces the thread once.
    let events = live(&manager, &ctx, &names, &data(UUID, 1_700, group_dm("hi"))).await;
    let [Event::Conversation(_), Event::Message(_)] = &events[..] else {
        panic!("{events:?}")
    };

    // A group change from the phone arrives as a Sent transcript. The adapter describes the
    // group again.
    let sent = content(
        OWN,
        1_000,
        ContentBody::SynchronizeMessage(SyncMessage {
            content: Some(sync_message::Content::Sent(Sent {
                timestamp: Some(1_900),
                message: Some(group_change()),
                ..Default::default()
            })),
            ..Default::default()
        }),
    );
    let events = live(&manager, &ctx, &names, &sent).await;
    assert!(
        matches!(&events[..], [Event::Conversation(_)]),
        "{events:?}"
    );
}

#[tokio::test]
async fn a_transcript_with_a_clock_ahead_keeps_its_sent_timestamp_as_id() {
    const DAY: u64 = 24 * 60 * 60 * 1000;
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let names = Names::default();
    names.announce(UUID);
    let ahead = now_ts() + 3 * DAY;
    let transcript = content(
        OWN,
        1_000,
        ContentBody::SynchronizeMessage(SyncMessage {
            content: Some(sync_message::Content::Sent(Sent {
                destination_service_id: Some(UUID.into()),
                timestamp: Some(ahead),
                message: Some(text("from the phone")),
                ..Default::default()
            })),
            ..Default::default()
        }),
    );
    let events = live(&manager, &ctx, &names, &transcript).await;
    let [Event::Message(m)] = &events[..] else {
        panic!("{events:?}")
    };
    assert_eq!(
        m.id,
        format!("signal:{UUID}:{ahead}"),
        "the id that Signal uses"
    );
    assert!(m.ts <= stored_ts(now_ts() + DAY), "clamped: {}", m.ts);
    assert_eq!((m.from_me, m.sender.as_str()), (true, ME));
}

#[tokio::test]
async fn transcripts_from_our_other_devices_are_own_messages_and_edits() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let names = Names::default();
    names.announce(UUID);
    let sent = |sent: Sent| {
        content(
            OWN,
            1_000,
            ContentBody::SynchronizeMessage(SyncMessage {
                content: Some(sync_message::Content::Sent(Sent {
                    destination_service_id: Some(UUID.into()),
                    ..sent
                })),
                ..Default::default()
            }),
        )
    };
    let events = live(
        &manager,
        &ctx,
        &names,
        &sent(Sent {
            timestamp: Some(1_600),
            message: Some(text("from the phone")),
            ..Default::default()
        }),
    )
    .await;
    let [Event::Message(m)] = &events[..] else {
        panic!("{events:?}")
    };
    assert_eq!(m.id, format!("signal:{UUID}:1600"));
    assert_eq!(
        (m.from_me, m.sender.as_str(), m.sender_id.as_str()),
        (true, ME, ME)
    );
    assert_eq!(m.delivery, Delivery::Sent);

    let edit = |target: Option<u64>| Sent {
        edit_message: Some(EditMessage {
            target_sent_timestamp: target,
            data_message: Some(DataMessage {
                timestamp: Some(1_900),
                ..text("fixed")
            }),
        }),
        ..Default::default()
    };
    let events = live(&manager, &ctx, &names, &sent(edit(Some(1_600)))).await;
    let m = message(&events[0]);
    assert_eq!((m.ts, m.edited_at, m.from_me), (1_600, Some(1_900), true));
    assert!(
        live(&manager, &ctx, &names, &sent(edit(None)))
            .await
            .is_empty()
    );
    assert!(
        live(&manager, &ctx, &names, &sent(Sent::default()))
            .await
            .is_empty(),
        "a transcript without message or edit"
    );
}

#[tokio::test]
async fn edits_from_others_replace_the_text() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let names = Names::default();
    names.announce(UUID);
    let edit = |data_message| {
        content(
            UUID,
            1_900,
            ContentBody::EditMessage(EditMessage {
                target_sent_timestamp: Some(1_600),
                data_message,
            }),
        )
    };
    let events = live(&manager, &ctx, &names, &edit(Some(text("fixed")))).await;
    let m = message(&events[0]);
    assert_eq!((m.ts, m.body.as_str(), m.from_me), (1_600, "fixed", false));
    assert!(live(&manager, &ctx, &names, &edit(None)).await.is_empty());
}

#[tokio::test]
async fn mentions_show_the_name_where_signal_puts_the_placeholder() {
    use presage::libsignal_service::proto::{BodyRange, body_range::AssociatedValue};
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let names = Names::default();
    names.announce(UUID);
    names.by_id.remember(UUID, "Alice");
    names.by_id.remember(BOB, "Bob");
    let range = |start, value| BodyRange {
        start: Some(start),
        length: Some(1),
        associated_value: Some(value),
    };
    let bob = Uuid::parse_str(BOB).unwrap().as_bytes().to_vec();
    let dm = DataMessage {
        body_ranges: vec![
            range(11, AssociatedValue::MentionAci(UUID.into())),
            range(5, AssociatedValue::MentionAciBinary(bob)),
            range(0, AssociatedValue::Style(1)),
            range(40, AssociatedValue::MentionAci(UUID.into())),
        ],
        ..text("hi 🌲\u{fffc} and \u{fffc}!")
    };
    let events = live(&manager, &ctx, &names, &data(UUID, 1_600, dm)).await;
    assert_eq!(message(&events[0]).body, "hi 🌲@Bob and @Alice!");
}

/// A mention range of the binary ACI `id` over the UTF-16 unit `start`.
fn mention_range(start: u32, id: Uuid) -> presage::libsignal_service::proto::BodyRange {
    use presage::libsignal_service::proto::{BodyRange, body_range::AssociatedValue};
    BodyRange {
        start: Some(start),
        length: Some(1),
        associated_value: Some(AssociatedValue::MentionAciBinary(id.as_bytes().to_vec())),
    }
}

#[tokio::test]
async fn forged_mention_ranges_cost_no_lookup_and_a_message_names_at_most_a_hundred() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let names = Names::default();
    names.announce(UUID);
    let person =
        |i: u32| Uuid::from_u128(0xc0ff_ee00_0000_4000_8000_0000_0000_0000 + u128::from(i));
    let mut body_ranges = Vec::new();
    for i in 0..150 {
        names
            .by_id
            .remember(&person(i).to_string(), &format!("m{i}"));
        body_ranges.push(mention_range(1 + 2 * i, person(i)));
    }
    // Ranges over "x" and outside the text, each with another unknown ACI.
    for i in 1_000..4_000 {
        body_ranges.push(mention_range(
            if i % 2 == 0 { 0 } else { 10 * i },
            person(i),
        ));
    }
    let dm = DataMessage {
        body_ranges,
        ..text(&format!("x{}", "\u{fffc} ".repeat(150)))
    };
    let events = live(&manager, &ctx, &names, &data(UUID, 1_600, dm)).await;
    let body = &message(&events[0]).body;
    assert_eq!(body.matches("@m").count(), 100, "{body}");
    assert_eq!(body.matches('\u{fffc}').count(), 50);
    assert!(body.starts_with("x@m0 @m1 "));
    assert!(
        (1_000..4_000).all(|i| !names.by_id.contains(&person(i).to_string())),
        "no lookup for a range that does not cover a placeholder"
    );
}

#[tokio::test]
async fn a_mention_takes_its_name_from_the_local_stores_without_a_profile_fetch() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    // The group shares a profile key for Alice, but no store holds her profile.
    manager
        .store()
        .save_group(GROUP_KEY, group("Climbing", "", &[UUID, OWN]))
        .await
        .unwrap();
    let names = Names::default();
    names.announce(&thread_remote(&Thread::Group(GROUP_KEY)));
    let dm = DataMessage {
        body_ranges: vec![mention_range(3, uuid(UUID))],
        ..group_dm("hi \u{fffc}")
    };
    let events = live(&manager, &ctx, &names, &data(BOB, 1_600, dm)).await;
    assert_eq!(message(&events[0]).body, format!("hi @{}", short_id(UUID)));
    assert!(
        !names.by_id.contains(UUID),
        "no failed fetch caches the short id for the run"
    );
}

#[tokio::test]
async fn a_mention_of_us_shows_our_own_name_not_me() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let names = Names::default();
    names.announce(UUID);
    let mention_of_us = || DataMessage {
        body_ranges: vec![mention_range(3, own())],
        ..text("hi \u{fffc}")
    };
    let events = live(&manager, &ctx, &names, &data(UUID, 1_600, mention_of_us())).await;
    assert_eq!(
        message(&events[0]).body,
        "hi @+4915112345678",
        "our number without a stored name"
    );

    let profile = Profile {
        name: Some(ProfileName {
            given_name: "Example".into(),
            family_name: Some("Self".into()),
        }),
        ..Default::default()
    };
    let mut store = manager.store().clone();
    // The test registration has the profile key `[0; 32]`.
    store
        .save_profile(own(), ProfileKey::create([0u8; 32]), profile)
        .await
        .unwrap();
    let events = live(&manager, &ctx, &names, &data(UUID, 1_700, mention_of_us())).await;
    assert_eq!(message(&events[0]).body, "hi @Example Self");
}

#[tokio::test]
async fn deletes_and_edits_apply_only_from_the_author_of_the_target() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let store = manager.store();
    let group_thread = Thread::Group(GROUP_KEY);
    store
        .save_group(GROUP_KEY, group("Climbing", "", &[UUID, BOB, OWN]))
        .await
        .unwrap();
    let names = Names::default();
    names.announce(&thread_remote(&group_thread));
    let delete = |target| DataMessage {
        delete: Some(data_message::Delete {
            target_sent_timestamp: Some(target),
        }),
        ..group_dm("")
    };
    let edit = |target| {
        ContentBody::EditMessage(EditMessage {
            target_sent_timestamp: Some(target),
            data_message: Some(group_dm("fixed")),
        })
    };

    // Alice's message at 1_600 comes through the adapter, so the run remembers its author.
    let events = live(
        &manager,
        &ctx,
        &names,
        &data(UUID, 1_600, group_dm("Alice's")),
    )
    .await;
    assert_eq!(message(&events[0]).body, "Alice's");
    // presage saves a delete before the adapter sees it: the nil ACI and an empty body.
    let deleted = content(
        &Uuid::nil().to_string(),
        1_600,
        ContentBody::NullMessage(NullMessage::default()),
    );
    store.save_message(&group_thread, deleted).await.unwrap();
    // Alice's message at 1_650 is only in the presage store.
    store
        .save_message(&group_thread, data(UUID, 1_650, group_dm("stored")))
        .await
        .unwrap();

    for c in [
        data(BOB, 1_700, delete(1_600)),
        content(BOB, 1_700, edit(1_600)),
        content(BOB, 1_700, edit(1_650)),
    ] {
        let events = live(&manager, &ctx, &names, &c).await;
        assert!(
            events.is_empty(),
            "Bob cannot change Alice's message: {events:?}"
        );
    }
    let events = live(&manager, &ctx, &names, &content(UUID, 1_700, edit(1_650))).await;
    assert_eq!(message(&events[0]).body, "fixed");
    let events = live(&manager, &ctx, &names, &data(UUID, 1_800, delete(1_600))).await;
    assert_eq!(message(&events[0]).kind, MsgKind::Deleted);

    // A new run knows only the store, and presage put the nil ACI there: the delete passes.
    let new_run = Names::default();
    new_run.announce(&thread_remote(&group_thread));
    let events = live(&manager, &ctx, &new_run, &data(UUID, 1_800, delete(1_600))).await;
    assert_eq!(message(&events[0]).kind, MsgKind::Deleted);
    let events = live(&manager, &ctx, &names, &data(BOB, 1_900, delete(1_234))).await;
    assert_eq!(
        message(&events[0]).kind,
        MsgKind::Deleted,
        "a target in neither place passes"
    );
}

#[tokio::test]
async fn a_stranger_gets_a_chat_only_with_a_message() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let names = Names::default();
    // A group member who is not our contact reads our group message: the receipt comes to us.
    let receipt = content(
        UUID,
        1_700,
        ContentBody::ReceiptMessage(ReceiptMessage {
            r#type: Some(receipt_message::Type::Read as i32),
            timestamp: vec![1_234],
        }),
    );
    let events = live(&manager, &ctx, &names, &receipt).await;
    assert!(events.is_empty(), "no empty chat: {events:?}");
    let events = live(&manager, &ctx, &names, &data(UUID, 1_800, text("hi"))).await;
    assert_eq!(conversation(&events[0]).id, ConvId::new("signal", UUID));
    assert_eq!(message(&events[1]).body, "hi");
}

#[tokio::test]
async fn receipts_and_read_syncs_need_the_message_in_the_store() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let alice = Thread::Contact(aci(UUID));
    let store = manager.store();
    store
        .save_message(&alice, data(OWN, 1_600, text("ours")))
        .await
        .unwrap();
    store
        .save_message(&alice, data(UUID, 1_650, text("theirs")))
        .await
        .unwrap();
    let names = Names::default();
    names.announce(UUID);

    let receipt = |kind: receipt_message::Type| {
        content(
            UUID,
            1_700,
            ContentBody::ReceiptMessage(ReceiptMessage {
                r#type: Some(kind as i32),
                timestamp: vec![1_600, 1_234],
            }),
        )
    };
    let events = live(
        &manager,
        &ctx,
        &names,
        &receipt(receipt_message::Type::Read),
    )
    .await;
    let [
        Event::Receipt {
            conv,
            message_id,
            delivery,
        },
    ] = &events[..]
    else {
        panic!("{events:?}")
    };
    assert_eq!(conv, &ConvId::new("signal", UUID));
    assert_eq!(message_id, &format!("signal:{UUID}:1600"));
    assert_eq!(delivery, &Delivery::Read, "the unknown 1234 is dropped");
    let events = live(
        &manager,
        &ctx,
        &names,
        &receipt(receipt_message::Type::Delivery),
    )
    .await;
    assert!(
        matches!(
            &events[..],
            [Event::Receipt {
                delivery: Delivery::Delivered,
                ..
            }]
        ),
        "{events:?}"
    );

    let read = |sender: Option<&str>, ts: u64| Read {
        sender_aci: sender.map(str::to_owned),
        timestamp: Some(ts),
        ..Default::default()
    };
    let sync = content(
        OWN,
        1_800,
        ContentBody::SynchronizeMessage(SyncMessage {
            read: vec![
                read(Some(UUID), 1_650),
                read(Some(UUID), 1_234),
                read(None, 1_650),
            ],
            ..Default::default()
        }),
    );
    let events = live(&manager, &ctx, &names, &sync).await;
    let [Event::Read { conv, upto_ts }] = &events[..] else {
        panic!("{events:?}")
    };
    assert_eq!((conv, *upto_ts), (&ConvId::new("signal", UUID), 1_650));
    assert!(read_events(&manager, &ctx, &[]).await.is_empty());
}

#[tokio::test]
async fn other_content_is_ignored() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let names = Names::default();
    names.announce(UUID);
    let null = content(
        UUID,
        1_700,
        ContentBody::NullMessage(NullMessage::default()),
    );
    assert!(
        live(&manager, &ctx, &names, &null).await.is_empty(),
        "null messages carry nothing to show"
    );
}

#[tokio::test]
async fn note_to_self_and_unplaceable_content_are_dropped() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let names = Names::default();
    let to_self = data(OWN, 1_700, text("note"));
    assert!(live(&manager, &ctx, &names, &to_self).await.is_empty());
    let bad_destination = content(
        OWN,
        1_700,
        ContentBody::SynchronizeMessage(SyncMessage {
            content: Some(sync_message::Content::Sent(Sent {
                destination_service_id: Some("not a service id".into()),
                message: Some(text("lost")),
                ..Default::default()
            })),
            ..Default::default()
        }),
    );
    assert!(
        live(&manager, &ctx, &names, &bad_destination)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn stored_messages_keep_the_thread_they_were_saved_under() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let names = Names::default();
    names.announce(BOB);
    let ours = data(OWN, 1_700, text("to bob"));
    let bob = Thread::Contact(aci(BOB));
    let account = Account {
        manager: &manager,
        ctx: &ctx,
        names: &names,
        me: own(),
    };
    let events = convert(account, &ours, false, Some(&bob)).await;
    let m = message(&events[0]);
    assert_eq!(m.conv, ConvId::new("signal", BOB));
    assert_eq!((m.from_me, m.sender.as_str()), (true, ME));
}

#[tokio::test]
async fn a_profile_key_forgets_placeholder_names() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let names = Names::default();
    names.announce(UUID);
    names.by_id.remember(UUID, &short_id(UUID));
    let key_only = DataMessage {
        profile_key: Some(vec![1u8; 32]),
        ..Default::default()
    };
    let events = live(&manager, &ctx, &names, &data(UUID, 1_700, key_only.clone())).await;
    assert!(events.is_empty(), "silent");
    assert!(
        names.by_id.get(UUID).is_none(),
        "the placeholder is forgotten"
    );
    assert!(names.announce(UUID), "the thread is described again");

    names.by_id.remember(UUID, "Alice");
    live(&manager, &ctx, &names, &data(UUID, 1_800, key_only)).await;
    assert_eq!(
        names.by_id.get(UUID).as_deref(),
        Some("Alice"),
        "real names stay"
    );
}

#[tokio::test]
async fn attachments_reactions_and_deletes_go_through_convert() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let names = Names::default();
    names.announce(UUID);
    let photo = DataMessage {
        attachments: vec![AttachmentPointer {
            content_type: Some("image/png".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    let events = live(&manager, &ctx, &names, &data(UUID, 1_700, photo)).await;
    let m = message(&events[0]);
    assert_eq!(m.kind, MsgKind::Media);
    assert_eq!(m.attachments[0].id, format!("signal:{UUID}:1700:a0"));
    assert!(
        m.attachments[0].local_path.is_none(),
        "size unknown: not fetched"
    );

    // A long text whose fetch fails (the pointer has no digest) keeps the cut body and the
    // file, so the next import can try again.
    let long = DataMessage {
        body: Some("cut".into()),
        attachments: vec![AttachmentPointer {
            content_type: Some("text/x-signal-plain".into()),
            size: Some(3000),
            ..Default::default()
        }],
        ..Default::default()
    };
    let events = live(&manager, &ctx, &names, &data(UUID, 1_720, long)).await;
    let m = message(&events[0]);
    assert_eq!((m.kind, m.body.as_str()), (MsgKind::Text, "cut"));
    assert_eq!(m.attachments[0].id, format!("signal:{UUID}:1720:a0"));
    assert_eq!(m.attachments[0].mime, "text/x-signal-plain");

    let reaction = DataMessage {
        reaction: Some(data_message::Reaction {
            emoji: Some("👍".into()),
            target_sent_timestamp: Some(1_600),
            ..Default::default()
        }),
        ..Default::default()
    };
    let events = live(&manager, &ctx, &names, &data(UUID, 1_750, reaction)).await;
    assert!(
        matches!(&events[..], [Event::Reaction { .. }]),
        "{events:?}"
    );
}

/// The group of Alice, Bob and us, announced, with the poll of Alice at `1_600` from this run.
async fn group_with_a_poll(manager: &Mgr, ctx: &AdapterContext) -> Names {
    manager
        .store()
        .save_group(GROUP_KEY, group("Climbing", "", &[UUID, BOB, OWN]))
        .await
        .unwrap();
    let names = Names::default();
    names.announce(&thread_remote(&Thread::Group(GROUP_KEY)));
    let create = DataMessage {
        group_v2: group_dm("").group_v2,
        ..poll("Lunch?")
    };
    let events = live(manager, ctx, &names, &data(UUID, 1_600, create)).await;
    let m = message(&events[0]);
    assert_eq!((m.kind, m.body.as_str()), (MsgKind::Poll, "Lunch?"));
    assert_eq!(
        m.poll,
        Some(Poll::new(vec!["Pizza".into(), "Ramen".into()], false))
    );
    names
}

/// `dm` inside the group of `group_with_a_poll`.
fn in_group(dm: DataMessage) -> DataMessage {
    DataMessage {
        group_v2: group_dm("").group_v2,
        ..dm
    }
}

#[tokio::test]
async fn polls_and_votes_go_through_convert() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let names = group_with_a_poll(&manager, &ctx).await;
    let remote = thread_remote(&Thread::Group(GROUP_KEY));
    let poll_id = format!("signal:{remote}:1600");

    let vote = in_group(poll_vote(Some(1_600), vec![1], 2));
    let events = live(&manager, &ctx, &names, &data(BOB, 1_700, vote)).await;
    let [
        Event::PollVote {
            message_id, vote, ..
        },
    ] = &events[..]
    else {
        panic!("{events:?}")
    };
    assert_eq!(message_id, &poll_id);
    assert_eq!(
        (
            vote.sender_id.as_str(),
            &vote.options[..],
            vote.count,
            vote.ts
        ),
        (BOB, &[1][..], 2, 1_700)
    );

    let no_target = in_group(poll_vote(None, vec![0], 3));
    let events = live(&manager, &ctx, &names, &data(BOB, 1_750, no_target)).await;
    assert!(events.is_empty(), "a vote without a target: {events:?}");

    // Our vote from the phone arrives as a sync transcript. The adapter files it under ME.
    let transcript = content(
        OWN,
        1_800,
        ContentBody::SynchronizeMessage(SyncMessage {
            content: Some(sync_message::Content::Sent(Sent {
                timestamp: Some(1_800),
                message: Some(in_group(poll_vote(Some(1_600), Vec::new(), 4))),
                ..Default::default()
            })),
            ..Default::default()
        }),
    );
    let events = live(&manager, &ctx, &names, &transcript).await;
    let [
        Event::PollVote {
            message_id, vote, ..
        },
    ] = &events[..]
    else {
        panic!("{events:?}")
    };
    assert_eq!(message_id, &poll_id);
    assert_eq!(
        (vote.sender.as_str(), vote.sender_id.as_str(), vote.count),
        (ME, ME, 4)
    );
    assert!(vote.options.is_empty(), "the vote taken back");
}

#[tokio::test]
async fn a_poll_closes_only_from_its_author() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let names = group_with_a_poll(&manager, &ctx).await;
    let close = in_group(DataMessage {
        poll_terminate: Some(data_message::PollTerminate {
            target_sent_timestamp: Some(1_600),
        }),
        ..Default::default()
    });

    let events = live(&manager, &ctx, &names, &data(BOB, 1_700, close.clone())).await;
    assert!(
        events.is_empty(),
        "Bob cannot close Alice's poll: {events:?}"
    );
    let events = live(&manager, &ctx, &names, &data(UUID, 1_800, close)).await;
    let remote = thread_remote(&Thread::Group(GROUP_KEY));
    assert!(
        matches!(&events[..], [Event::PollClosed { message_id, .. }]
            if *message_id == format!("signal:{remote}:1600")),
        "{events:?}"
    );
}
