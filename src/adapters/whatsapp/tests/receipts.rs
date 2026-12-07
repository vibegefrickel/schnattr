//! Delivery and read receipts in both directions.

use super::*;

#[test]
fn receipts_map_to_delivery_states() {
    for read in [ReceiptType::Read, ReceiptType::Played] {
        assert_eq!(receipt_delivery(&read), Some(Delivery::Read));
        assert!(!read_on_another_device(&read));
    }
    for ours in [ReceiptType::ReadSelf, ReceiptType::PlayedSelf] {
        assert_eq!(receipt_delivery(&ours), None, "not about our message");
        assert!(read_on_another_device(&ours), "we read theirs on the phone");
    }
    assert_eq!(
        receipt_delivery(&ReceiptType::Delivered),
        Some(Delivery::Delivered)
    );
    for ignored in [
        ReceiptType::Sent,
        ReceiptType::Sender,
        ReceiptType::Retry,
        ReceiptType::ServerError,
        ReceiptType::Inactive,
    ] {
        assert_eq!(receipt_delivery(&ignored), None);
    }
}

#[tokio::test]
async fn receipts_name_the_chat() {
    let (st, mut rx, d) = state();
    let client = offline_client(d.path()).await;
    st.learn_lid(&Jid::lid("111222"), &Jid::pn("4917000000"))
        .await;
    assert!(matches!(
        &drain_events(&mut rx)[..],
        [Event::MergeConversation { .. }]
    ));
    let source = MessageSource {
        chat: Jid::lid("111222"),
        sender: Jid::lid("111222"),
        ..Default::default()
    };
    let receipt = |kind| {
        WaEvent::Receipt(
            events::Receipt::builder()
                .source(source.clone())
                .message_ids(vec!["M1".into(), "M2".into()])
                .timestamp(DateTime::<Utc>::default())
                .r#type(kind)
                .offline(false)
                .build(),
        )
    };
    let evs = handled(
        &st,
        &client,
        &mut rx,
        vec![receipt(ReceiptType::Read), receipt(ReceiptType::Retry)],
    )
    .await;
    match &evs[..] {
        [
            Event::Receipt {
                conv,
                message_id: first,
                delivery: Delivery::Read,
            },
            Event::Receipt {
                message_id: second, ..
            },
        ] => {
            assert_eq!(conv.remote, CHAT);
            assert_eq!(first, MSG.replace("MSG1", "M1").as_str());
            assert_eq!(second, MSG.replace("MSG1", "M2").as_str());
        }
        other => panic!("{other:?}"),
    }

    let read_on_phone = WaEvent::Receipt(
        events::Receipt::builder()
            .source(source.clone())
            .message_ids(vec!["M1".into()])
            .timestamp(DateTime::<Utc>::from_timestamp(1_700, 0).unwrap())
            .r#type(ReceiptType::ReadSelf)
            .offline(true)
            .build(),
    );
    let evs = handled(&st, &client, &mut rx, vec![read_on_phone]).await;
    assert!(
        matches!(
            &evs[..],
            [Event::Read { conv, upto_ts: 1_700_000 }] if conv.remote == CHAT
        ),
        "our read on the phone moves the marker, it is no receipt for our message: {evs:?}"
    );
}

/// A receipt of `kind` for the stanza `id`, from `from` as a direct chat delivers it: the
/// library makes the stanza's `from` both chat and sender.
fn dm_receipt(from: &str, id: &str, kind: ReceiptType) -> WaEvent {
    let from: Jid = from.parse().unwrap();
    WaEvent::Receipt(
        events::Receipt::builder()
            .source(MessageSource {
                chat: from.clone(),
                sender: from,
                ..Default::default()
            })
            .message_ids(vec![id.into()])
            .timestamp(DateTime::<Utc>::default())
            .r#type(kind)
            .offline(false)
            .build(),
    )
}

#[tokio::test]
async fn direct_chat_receipts_find_our_sent_message_in_every_addressing_shape() {
    let (st, mut rx, d) = state();
    let client = client_knowing_the_lid(d.path()).await;
    st.echo_sent(&st.conv(CHAT), "SENT1", "hi".into(), None, Vec::new())
        .await;
    let [Event::Message(echo)] = &drain_events(&mut rx)[..] else {
        panic!("one echo")
    };
    let shapes = [
        ("111222:7@lid", ReceiptType::Delivered, Delivery::Delivered),
        ("111222@lid", ReceiptType::Read, Delivery::Read),
        (
            "4917000000:3@s.whatsapp.net",
            ReceiptType::Read,
            Delivery::Read,
        ),
        (CHAT, ReceiptType::Played, Delivery::Read),
    ];
    let mut merges = Vec::new();
    for (from, kind, expected) in shapes {
        let evs = handled(&st, &client, &mut rx, vec![dm_receipt(from, "SENT1", kind)]).await;
        let (merged, evs): (Vec<Event>, Vec<Event>) = evs
            .into_iter()
            .partition(|e| matches!(e, Event::MergeConversation { .. }));
        merges.extend(merged);
        match &evs[..] {
            [
                Event::Receipt {
                    conv,
                    message_id,
                    delivery,
                },
            ] => {
                assert_eq!(conv, &echo.conv, "{from}");
                assert_eq!(
                    message_id, &echo.id,
                    "{from}: the id our send echo was stored under"
                );
                assert_eq!(delivery, &expected, "{from}");
            }
            other => panic!("{from}: {other:?}"),
        }
    }
    let [Event::MergeConversation { from, into }] = &merges[..] else {
        panic!("{merges:?}")
    };
    assert_eq!(
        (from.remote.as_str(), into),
        ("111222@lid", &echo.conv),
        "the pair the client store taught merges the LID chat once"
    );

    let evs = handled(
        &st,
        &client,
        &mut rx,
        vec![dm_receipt("999888:2@lid", "X", ReceiptType::Read)],
    )
    .await;
    assert!(
        matches!(&evs[..], [Event::Receipt { conv, .. }] if conv.remote == "999888@lid"),
        "a LID nobody mapped stays the LID chat it was stored under: {evs:?}"
    );

    client
        .persistence_manager()
        .process_command(whatsapp_rust::store::commands::DeviceCommand::SetId(Some(
            Jid::pn("4915500000"),
        )))
        .await;
    let own = [
        dm_receipt("4915500000:2@s.whatsapp.net", "M1", ReceiptType::ReadSelf),
        dm_receipt(
            "4915500000:2@s.whatsapp.net",
            "SENT1",
            ReceiptType::Delivered,
        ),
    ];
    let evs = handled(&st, &client, &mut rx, own.into()).await;
    assert!(
        evs.is_empty(),
        "our devices' direct chat receipts do not say which chat: {evs:?}"
    );
}

#[tokio::test]
async fn direct_chats_on_a_lid_stay_one_chat_with_their_receipts() {
    let (st, mut rx, d) = state();
    let client = client_knowing_the_lid(d.path()).await;
    // Sent on the phone into the LID chat: no `sender_alt` names the contact's number.
    let mine = info(Jid::lid("111222"), Jid::pn("4915500000"), "PHONE1", true);
    let evs = handled(&st, &client, &mut rx, vec![batch(vec![mine])]).await;
    let Some(Event::Message(m)) = evs.last() else {
        panic!("{evs:?}")
    };
    assert_eq!(
        m.conv.remote, CHAT,
        "the client's mapping files it under the phone number"
    );
    let evs = handled(
        &st,
        &client,
        &mut rx,
        vec![dm_receipt("111222:3@lid", "PHONE1", ReceiptType::Read)],
    )
    .await;
    assert!(
        matches!(&evs[..], [Event::Receipt { message_id, .. }] if message_id == &m.id),
        "{evs:?}"
    );

    let read_on_phone = WaEvent::MarkChatAsReadUpdate(
        events::MarkChatAsReadUpdate::builder()
            .jid(Jid::lid("111222"))
            .timestamp(DateTime::<Utc>::from_timestamp(1_700, 0).unwrap())
            .action(Box::new(wa::sync_action_value::MarkChatAsReadAction {
                read: Some(true),
                ..Default::default()
            }))
            .from_full_sync(false)
            .build(),
    );
    let evs = handled(&st, &client, &mut rx, vec![read_on_phone]).await;
    assert!(
        matches!(&evs[..], [Event::Read { conv, .. }] if conv.remote == CHAT),
        "{evs:?}"
    );
}

#[tokio::test]
async fn direct_chat_read_receipts_go_to_the_chat_in_the_accounts_namespace() {
    let d = tempfile::tempdir().unwrap();
    let client = client_knowing_the_lid(d.path()).await;
    let (chat, lid, group): (Jid, Jid, Jid) = (
        CHAT.parse().unwrap(),
        Jid::lid("111222"),
        GROUP.parse().unwrap(),
    );
    let unknown = Jid::pn("4915511111");
    assert_eq!(
        wire_chat(&client, &chat).await,
        chat,
        "not migrated: phone JIDs"
    );
    assert_eq!(
        wire_chat(&client, &lid).await,
        chat,
        "a mapped LID chat too"
    );
    assert_eq!(wire_chat(&client, &group).await, group);

    client
        .persistence_manager()
        .process_command(whatsapp_rust::store::commands::DeviceCommand::SetLidMigrated(true))
        .await;
    assert_eq!(
        wire_chat(&client, &chat).await,
        lid,
        "migrated: the contact's LID"
    );
    assert_eq!(wire_chat(&client, &lid).await, lid);
    assert_eq!(
        wire_chat(&client, &unknown).await,
        unknown,
        "no mapping, the phone JID"
    );
    assert_eq!(
        wire_chat(&client, &group).await,
        group,
        "groups as they are"
    );
}

#[tokio::test]
async fn chats_read_on_the_phone_move_the_marker_forward_only() {
    let (st, mut rx, d) = state();
    let client = offline_client(d.path()).await;
    let update = |read: bool, last_secs: Option<i64>| {
        let action = wa::sync_action_value::MarkChatAsReadAction {
            read: Some(read),
            message_range: last_secs.map_or_else(MessageField::none, |secs| {
                MessageField::some(wa::sync_action_value::SyncActionMessageRange {
                    last_message_timestamp: Some(secs),
                    ..Default::default()
                })
            }),
        };
        WaEvent::MarkChatAsReadUpdate(
            events::MarkChatAsReadUpdate::builder()
                .jid(Jid::pn("4917000000"))
                .timestamp(DateTime::<Utc>::from_timestamp(500, 0).unwrap())
                .action(Box::new(action))
                .from_full_sync(true)
                .build(),
        )
    };
    let evs = handled(
        &st,
        &client,
        &mut rx,
        vec![
            update(true, Some(100)),
            update(true, None),
            update(false, Some(200)),
        ],
    )
    .await;
    let reads: Vec<_> = evs
        .iter()
        .map(|e| match e {
            Event::Read { conv, upto_ts } => (conv.remote.as_str(), *upto_ts),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        reads,
        [(CHAT, 100_000), (CHAT, 500_000)],
        "the last read message, else the time of reading; marking unread is not mirrored"
    );
}

#[test]
fn the_read_sync_covers_the_newest_read_message_only() {
    let group: Jid = GROUP.parse().unwrap();
    let lid: Jid = LID.parse().unwrap();
    let newest = Receipt {
        message_id: format!("whatsapp:{GROUP}:NEWEST"),
        sender_id: LID.into(),
        ts: 1_700_000_000_900,
    };
    let range = range_upto(&group, &newest.message_id, newest.ts, false, Some(&lid)).unwrap();
    assert_eq!(range.last_message_timestamp, Some(1_700_000_000));
    let [message] = &range.messages[..] else {
        panic!("{range:?}")
    };
    assert_eq!(message.timestamp, Some(1_700_000_000));
    let key = message.key.as_option().unwrap();
    assert_eq!(key.id.as_deref(), Some("NEWEST"));
    assert_eq!(key.remote_jid.as_deref(), Some(GROUP));
    assert_eq!(key.from_me, Some(false));
    assert_eq!(key.participant.as_deref(), Some(LID));
    assert!(range_upto(&group, &format!("whatsapp:{GROUP}:"), 1, false, None).is_none());
}

#[test]
fn read_receipts_go_out_in_one_batch_per_participant() {
    let chat: Jid = CHAT.parse().unwrap();
    let lid: Jid = LID.parse().unwrap();
    let dm = receipt_batches(vec![(None, "A".into()), (None, "B".into())]);
    assert_eq!(dm, [(None, vec!["A".to_owned(), "B".to_owned()])]);
    let batches = receipt_batches(vec![
        (Some(chat.clone()), "G1".into()),
        (Some(lid.clone()), "G2".into()),
        (Some(chat.clone()), "G3".into()),
    ]);
    assert_eq!(
        batches,
        [
            (Some(chat), vec!["G1".to_owned(), "G3".to_owned()]),
            (Some(lid), vec!["G2".to_owned()]),
        ]
    );
    assert!(receipt_batches(Vec::new()).is_empty());
}

#[tokio::test]
async fn read_receipts_name_the_group_participant_as_the_message_arrived() {
    let (st, _rx, d) = state();
    let client = offline_client(d.path()).await;
    let chat: Jid = CHAT.parse().unwrap();
    let dm = st
        .receipt_targets(
            &client,
            &chat,
            &[
                wa_receipt(CHAT, "A", CHAT),
                wa_receipt(CHAT, "MINE", ME),
                wa_receipt(CHAT, "", CHAT),
                wa_receipt(CHAT, "B", "not a jid"),
            ],
        )
        .await;
    assert_eq!(
        dm,
        [(None, "A".to_owned()), (None, "B".to_owned())],
        "no participant in a direct chat; own and id-less messages are skipped"
    );

    let group: Jid = GROUP.parse().unwrap();
    st.remember_origin(&format!("whatsapp:{GROUP}:G1"), false, CHAT, Some(LID))
        .await;
    let targets = st
        .receipt_targets(
            &client,
            &group,
            &[
                wa_receipt(GROUP, "G1", CHAT),
                wa_receipt(GROUP, "G2", CHAT),
                wa_receipt(GROUP, "G3", "not a jid"),
                wa_receipt(GROUP, "G4", GROUP),
            ],
        )
        .await;
    assert_eq!(
        targets,
        [
            (Some(LID.parse().unwrap()), "G1".to_owned()),
            (Some(chat), "G2".to_owned()),
        ],
        "the wire participant when seen this run, else the stored sender (no mapping offline)"
    );
}
