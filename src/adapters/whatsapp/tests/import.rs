//! The history sync: chats, messages, read state, mutes and reactions.

use super::*;

fn history_msg(id: &str, secs: u64, body: &str, from_me: bool) -> wa::HistorySyncMsg {
    wa::HistorySyncMsg {
        message: MessageField::some(wa::WebMessageInfo {
            key: key(id, from_me),
            message: MessageField::some(text(body)),
            message_timestamp: Some(secs),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[tokio::test]
async fn history_sync_announces_and_imports_everything_however_old() {
    let (st, mut rx, _d) = state();
    let hs = wa::HistorySync {
        conversations: vec![wa::Conversation {
            id: CHAT.into(),
            name: Some("Bea".into()),
            last_msg_timestamp: Some(11),
            messages: vec![
                history_msg("OLD", 1, "old", false),
                history_msg("NEW", 10, "new", false),
                history_msg("MINE", 11, "mine", true),
            ],
            ..Default::default()
        }],
        pushnames: vec![wa::Pushname {
            id: Some(CHAT.into()),
            pushname: Some("Bea Push".into()),
        }],
        ..Default::default()
    };
    st.history(None, &hs).await;
    let evs = drain_events(&mut rx);
    let convs: Vec<_> = evs
        .iter()
        .filter_map(|e| {
            if let Event::Conversation(c) = e {
                Some(c)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].title, "Bea", "conversation name beats push name");
    assert_eq!(convs[0].kind, ConvKind::Dm);
    assert_eq!(convs[0].last_activity, 11_000);
    let msgs: Vec<_> = evs
        .iter()
        .filter_map(|e| {
            if let Event::Message(m) = e {
                Some(m)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        msgs.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(),
        vec!["old", "new", "mine"],
        "there is no history window"
    );
    assert_eq!(msgs[0].ts, 1_000);
    assert_eq!(msgs[1].sender, "Bea");
    assert!(msgs[2].from_me);
    assert_eq!(msgs[2].sender, "me");
    assert!(st.known.lock().await.contains(CHAT));
}

/// `bytes` as a zlib stream of one stored (uncompressed) block, the shape history arrives in.
fn zlib_stored(bytes: &[u8]) -> Vec<u8> {
    let len = u16::try_from(bytes.len()).unwrap();
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in bytes {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    let mut out = vec![0x78, 0x01, 0x01];
    out.extend(len.to_le_bytes());
    out.extend((!len).to_le_bytes());
    out.extend(bytes);
    out.extend(((b << 16) | a).to_be_bytes());
    out
}

#[tokio::test]
async fn history_sync_events_import_their_payload() {
    let (st, mut rx, d) = state();
    let client = offline_client(d.path()).await;
    let hs = wa::HistorySync {
        conversations: vec![wa::Conversation {
            id: CHAT.into(),
            messages: vec![history_msg("NEW", 10, "new", false)],
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut raw = Vec::new();
    waproto::codec::history_sync_encode_into(&hs, &mut raw);
    let lazy = |compressed: Vec<u8>| {
        let lazy = LazyHistorySync::new(Bytes::from(compressed), raw.len(), 0, None, None);
        WaEvent::HistorySync(Box::new(lazy))
    };
    let evs = handled(
        &st,
        &client,
        &mut rx,
        vec![lazy(zlib_stored(&raw)), lazy(vec![1, 2, 3])],
    )
    .await;
    match &evs[..] {
        [
            Event::Conversation(c),
            Event::Message(m),
            Event::Read { upto_ts, .. },
            Event::Log(log),
        ] => {
            assert_eq!(c.id.remote, CHAT);
            assert_eq!(m.body, "new");
            assert_eq!(*upto_ts, m.ts, "nothing unread on the phone");
            assert_eq!(log, "history sync: 1 chats, 1 messages imported");
        }
        other => panic!("a broken payload is skipped: {other:?}"),
    }
}

#[tokio::test]
async fn history_sync_reports_the_mute_only_where_it_has_one() {
    let (st, mut rx, _d) = state();
    let chat = |id: &str, mute_end_time| wa::Conversation {
        id: id.into(),
        mute_end_time,
        ..Default::default()
    };
    let hs = wa::HistorySync {
        conversations: vec![
            chat(CHAT, Some(u64::MAX)),
            chat("4917000001@s.whatsapp.net", Some(0)),
            chat("4917000002@s.whatsapp.net", None),
        ],
        ..Default::default()
    };
    st.history(None, &hs).await;
    let evs = drain_events(&mut rx);
    let muted: Vec<_> = conversations(&evs)
        .iter()
        .map(|c| c.network_muted)
        .collect();
    assert_eq!(muted, [Some(true), Some(false), None]);
}

#[test]
fn read_markers_leave_the_phones_unread_count() {
    // (ts, from_me): incoming at 10, 20, 30, 40, our own reply at 35.
    let msgs = [
        (10, false),
        (20, false),
        (30, false),
        (35, true),
        (40, false),
    ];
    assert_eq!(
        read_marker(&msgs, 0, 0),
        Some(40),
        "nothing unread: the newest message"
    );
    assert_eq!(read_marker(&msgs, 0, 50), Some(50), "or newer activity");
    assert_eq!(read_marker(&msgs, 1, 0), Some(39));
    assert_eq!(
        read_marker(&msgs, 2, 0),
        Some(29),
        "our own reply does not count"
    );
    assert_eq!(read_marker(&msgs, 4, 0), Some(9));
    assert_eq!(
        read_marker(&msgs, 5, 0),
        None,
        "older unread messages are not synced"
    );
    assert_eq!(read_marker(&[], 0, 0), None);
    let unread = |marker: i64| msgs.iter().filter(|m| !m.1 && m.0 > marker).count();
    for n in 1..=4 {
        assert_eq!(unread(read_marker(&msgs, n, 0).unwrap()), n);
    }
}

#[tokio::test]
async fn synced_chats_carry_the_phones_unread_state() {
    let (st, mut rx, _d) = state();
    let chat = |unread: Option<u32>, marked: Option<bool>| wa::Conversation {
        id: CHAT.into(),
        unread_count: unread,
        marked_as_unread: marked,
        messages: vec![
            history_msg("A", 10, "a", false),
            history_msg("B", 11, "b", false),
            history_msg("C", 12, "c", false),
        ],
        ..Default::default()
    };
    let markers = |evs: Vec<Event>| -> Vec<i64> {
        evs.into_iter()
            .filter_map(|e| match e {
                Event::Read { upto_ts, .. } => Some(upto_ts),
                _ => None,
            })
            .collect()
    };
    for (conv, expected) in [
        (chat(Some(2), None), 10_999),
        (chat(None, Some(true)), 11_999),
        (chat(Some(0), Some(false)), 12_000),
    ] {
        let hs = wa::HistorySync {
            conversations: vec![conv],
            ..Default::default()
        };
        st.history(None, &hs).await;
        assert_eq!(markers(drain_events(&mut rx)), [expected]);
    }
}

/// A synced reaction in `chat` by `participant` (or by us / the chat itself without one). Its
/// key is the reaction message's own, never the reacted-to message's.
fn synced_reaction(
    chat: &str,
    participant: Option<&str>,
    from_me: bool,
    emoji: &str,
) -> wa::Reaction {
    wa::Reaction {
        key: MessageField::some(wa::MessageKey {
            remote_jid: Some(chat.into()),
            id: Some(format!("reaction-{emoji}")),
            from_me: Some(from_me),
            participant: participant.map(Into::into),
        }),
        text: Some(emoji.into()),
        sender_timestamp_ms: Some(12_000),
        ..Default::default()
    }
}

#[test]
fn synced_own_messages_keep_the_state_that_the_phone_knew() {
    use wa::web_message_info::Status;
    let with = |status: Option<Status>, receipt: Option<wa::UserReceipt>| wa::WebMessageInfo {
        status,
        user_receipt: receipt.into_iter().collect(),
        ..Default::default()
    };
    let receipt = |delivered: bool, read: bool| wa::UserReceipt {
        user_jid: CHAT.into(),
        receipt_timestamp: delivered.then_some(10),
        read_timestamp: read.then_some(11),
        ..Default::default()
    };
    assert_eq!(
        synced_delivery(&with(Some(Status::READ), None), true),
        Some(Delivery::Read)
    );
    assert_eq!(
        synced_delivery(&with(Some(Status::PLAYED), None), false),
        Some(Delivery::Read)
    );
    assert_eq!(
        synced_delivery(&with(Some(Status::DELIVERY_ACK), None), true),
        Some(Delivery::Delivered)
    );
    assert_eq!(
        synced_delivery(&with(Some(Status::SERVER_ACK), None), true),
        None
    );
    assert_eq!(synced_delivery(&with(None, None), true), None);
    assert_eq!(
        synced_delivery(&with(None, Some(receipt(true, true))), true),
        Some(Delivery::Read),
        "the partner's receipt counts in a direct chat"
    );
    assert_eq!(
        synced_delivery(
            &with(Some(Status::SERVER_ACK), Some(receipt(true, false))),
            true
        ),
        Some(Delivery::Delivered)
    );
    assert_eq!(
        synced_delivery(
            &with(Some(Status::DELIVERY_ACK), Some(receipt(true, true))),
            false
        ),
        Some(Delivery::Delivered),
        "in a group, one member's read is not read for all"
    );
}

#[tokio::test]
async fn a_synced_own_message_arrives_with_its_read_state() {
    let (st, mut rx, _d) = state();
    let msg = |id: &str, from_me: bool| wa::HistorySyncMsg {
        message: MessageField::some(wa::WebMessageInfo {
            key: key(id, from_me),
            message: MessageField::some(text(id)),
            message_timestamp: Some(10),
            status: Some(wa::web_message_info::Status::READ),
            ..Default::default()
        }),
        ..Default::default()
    };
    let hs = wa::HistorySync {
        conversations: vec![wa::Conversation {
            id: CHAT.into(),
            messages: vec![msg("MINE", true), msg("THEIRS", false)],
            ..Default::default()
        }],
        ..Default::default()
    };
    st.history(None, &hs).await;
    let events = drain_events(&mut rx);
    let states: Vec<(String, Delivery)> = messages(&events)
        .into_iter()
        .map(|m| (m.body.clone(), m.delivery.clone()))
        .collect();
    assert_eq!(
        states,
        [
            ("MINE".to_owned(), Delivery::Read),
            ("THEIRS".to_owned(), Delivery::Delivered)
        ],
        "only our own message takes the synced state"
    );
}

#[tokio::test]
async fn status_posts_are_no_chat() {
    assert!(is_status(&"status@broadcast".parse().unwrap()));
    assert!(!is_status(&CHAT.parse().unwrap()));
    let (st, mut rx, _d) = state();
    let post = wa::HistorySyncMsg {
        message: MessageField::some(wa::WebMessageInfo {
            key: key("POST", false),
            message: MessageField::some(text("my story")),
            message_timestamp: Some(10),
            ..Default::default()
        }),
        ..Default::default()
    };
    let hs = wa::HistorySync {
        conversations: vec![wa::Conversation {
            id: "status@broadcast".into(),
            messages: vec![post],
            ..Default::default()
        }],
        ..Default::default()
    };
    st.history(None, &hs).await;
    let events = drain_events(&mut rx);
    assert!(messages(&events).is_empty(), "{events:?}");
    assert!(conversations(&events).is_empty(), "{events:?}");
}

#[tokio::test]
async fn synced_reactions_in_a_direct_chat_name_who_reacted() {
    let (st, mut rx, _d) = state();
    let mine = wa::HistorySyncMsg {
        message: MessageField::some(wa::WebMessageInfo {
            key: key("MINE", true),
            message: MessageField::some(text("mine")),
            message_timestamp: Some(10),
            reactions: vec![
                synced_reaction(CHAT, None, false, "❤️"),
                synced_reaction(CHAT, None, true, "👍"),
            ],
            ..Default::default()
        }),
        ..Default::default()
    };
    let hs = wa::HistorySync {
        conversations: vec![wa::Conversation {
            id: CHAT.into(),
            name: Some("Bea".into()),
            messages: vec![mine],
            ..Default::default()
        }],
        ..Default::default()
    };
    st.history(None, &hs).await;
    let reactions: Vec<_> = drain_events(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            Event::Reaction {
                message_id,
                reaction,
                ..
            } => Some((message_id, reaction.sender_id, reaction.emoji)),
            _ => None,
        })
        .collect();
    let target = format!("whatsapp:{CHAT}:MINE");
    assert_eq!(
        reactions,
        [
            (target.clone(), CHAT.to_owned(), "❤️".to_owned()),
            (target, ME.to_owned(), "👍".to_owned()),
        ],
        "the partner's reaction on our message is theirs, not ours"
    );
}

#[tokio::test]
async fn synced_group_messages_fall_back_to_the_participant_on_the_message() {
    let (st, mut rx, _d) = state();
    let wmi = wa::WebMessageInfo {
        key: MessageField::some(wa::MessageKey {
            remote_jid: Some(GROUP.into()),
            from_me: Some(false),
            id: Some("G1".into()),
            participant: Some(String::new()),
        }),
        participant: Some(LID.into()),
        message: MessageField::some(text("hi all")),
        message_timestamp: Some(10),
        ..Default::default()
    };
    assert_eq!(synced_participant(&wmi), Some(LID));
    let keyed = wa::WebMessageInfo {
        key: MessageField::some(wa::MessageKey {
            participant: Some(CHAT.into()),
            ..Default::default()
        }),
        ..wmi.clone()
    };
    assert_eq!(synced_participant(&keyed), Some(CHAT), "the key wins");
    assert_eq!(synced_participant(&wa::WebMessageInfo::default()), None);

    let hs = wa::HistorySync {
        conversations: vec![wa::Conversation {
            id: GROUP.into(),
            messages: vec![wa::HistorySyncMsg {
                message: MessageField::some(wmi),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    st.history(None, &hs).await;
    let m = drain_events(&mut rx)
        .into_iter()
        .find_map(|e| match e {
            Event::Message(m) => Some(m),
            _ => None,
        })
        .unwrap();
    assert_eq!(m.sender_id, LID, "not the group");
    let origin = st.origins.lock().await.get(&m.id).cloned().unwrap();
    assert_eq!(
        origin.participant.as_deref(),
        Some(LID),
        "the wire participant"
    );
}

#[tokio::test]
async fn history_sync_learns_names_lids_and_reactions() {
    let (st, mut rx, _d) = state();
    let group_msg = wa::HistorySyncMsg {
        message: MessageField::some(wa::WebMessageInfo {
            key: MessageField::some(wa::MessageKey {
                remote_jid: Some(GROUP.into()),
                from_me: Some(false),
                id: Some("G1".into()),
                participant: Some(CHAT.into()),
            }),
            message: MessageField::some(text("hi all")),
            message_timestamp: Some(10),
            push_name: Some("Bea Push".into()),
            reactions: vec![
                synced_reaction(GROUP, Some(CHAT), false, "👍"),
                synced_reaction(GROUP, Some("not a jid"), false, "🎉"),
                synced_reaction(GROUP, None, true, ""),
                synced_reaction(GROUP, None, false, "❤️"),
            ],
            ..Default::default()
        }),
        ..Default::default()
    };
    let without_id = wa::HistorySyncMsg {
        message: MessageField::some(wa::WebMessageInfo {
            message_timestamp: Some(10),
            ..Default::default()
        }),
        ..Default::default()
    };
    let hs = wa::HistorySync {
        conversations: vec![
            wa::Conversation {
                id: "not a jid".into(),
                ..Default::default()
            },
            wa::Conversation {
                id: "111222@lid".into(),
                pn_jid: Some(CHAT.into()),
                display_name: Some("Bea".into()),
                ..Default::default()
            },
            wa::Conversation {
                id: GROUP.into(),
                messages: vec![
                    group_msg,
                    without_id,
                    wa::HistorySyncMsg::default(),
                    history_msg("G2", 11, "anonymous", false),
                ],
                ..Default::default()
            },
        ],
        pushnames: vec![
            wa::Pushname {
                id: Some("not a jid".into()),
                pushname: Some("Nobody".into()),
            },
            wa::Pushname {
                id: Some(CHAT.into()),
                pushname: None,
            },
            wa::Pushname {
                id: Some("4915500000@s.whatsapp.net".into()),
                pushname: Some("Carl".into()),
            },
        ],
        ..Default::default()
    };
    st.history(None, &hs).await;
    let evs = drain_events(&mut rx);
    let [
        Event::MergeConversation { from, into },
        Event::Conversation(dm),
        Event::Conversation(group),
        Event::Message(g1),
        reactions @ ..,
        Event::Message(g2),
        Event::Read { upto_ts, .. },
        Event::Log(log),
    ] = &evs[..]
    else {
        panic!("{evs:?}")
    };
    assert_eq!(
        (from.remote.as_str(), into),
        ("111222@lid", &dm.id),
        "the synced pair merges a stored LID chat"
    );
    assert_eq!(
        (dm.id.remote.as_str(), dm.title.as_str()),
        (CHAT, "Bea"),
        "the LID chat maps to its phone number"
    );
    assert_eq!(
        (group.kind, group.title.as_str()),
        (ConvKind::Group, "(group)")
    );
    assert_eq!(
        (g1.sender_id.as_str(), g1.sender.as_str()),
        (CHAT, "Bea"),
        "the participant sent it"
    );
    assert_eq!(
        g2.sender_id, GROUP,
        "without a participant only the chat is known"
    );
    assert_eq!(log, "history sync: 3 chats, 2 messages imported");
    assert_eq!(*upto_ts, g2.ts, "the group's newest message");
    let senders: Vec<_> = reactions
        .iter()
        .map(|e| match e {
            Event::Reaction {
                message_id,
                reaction,
                removed,
                ..
            } => {
                assert_eq!(message_id, &g1.id, "the listing message is the target");
                assert_eq!(reaction.ts, 12_000);
                (reaction.sender.as_str(), reaction.emoji.as_str(), *removed)
            }
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        senders,
        [
            ("Bea", "👍", false),
            ("not a jid", "🎉", false),
            ("me", "", true),
            ("123-456", "❤️", false),
        ]
    );
    assert_eq!(st.name_for("4915500000@s.whatsapp.net", None), "Carl");

    st.names.remember(GROUP, "Climbing");
    let cached = st.conversation(None, GROUP, None, false).await;
    assert_eq!(
        cached.title, "Climbing",
        "a known group title needs no lookup"
    );
}

#[tokio::test]
async fn a_synced_group_row_and_a_live_member_name_their_senders_in_one_form() {
    let (st, mut rx, d) = state();
    let client = client_knowing_the_lid(d.path()).await;
    let group = Jid::group("123-456");
    let synced = wa::HistorySyncMsg {
        message: MessageField::some(wa::WebMessageInfo {
            key: MessageField::some(wa::MessageKey {
                remote_jid: Some(group.to_string()),
                participant: Some("111222@lid".into()),
                id: Some("A1".into()),
                ..Default::default()
            }),
            message: MessageField::some(text("from alice")),
            message_timestamp: Some(5),
            ..Default::default()
        }),
        ..Default::default()
    };
    let hs = wa::HistorySync {
        conversations: vec![wa::Conversation {
            id: group.to_string(),
            messages: vec![synced],
            ..Default::default()
        }],
        ..Default::default()
    };
    st.history(Some(&client), &hs).await;
    let mut live = info(group, Jid::lid("333444"), "A1", false);
    live.source.sender_alt = Some(Jid::pn("4917000001"));
    let mut events = drain_events(&mut rx);
    events.extend(handled(&st, &client, &mut rx, vec![batch(vec![live])]).await);
    let senders: Vec<&str> = messages(&events)
        .iter()
        .map(|m| m.sender_id.as_str())
        .collect();
    assert_eq!(
        senders,
        [CHAT, "4917000001@s.whatsapp.net"],
        "both senders take the phone form, so the daemon refuses the re-emit of the other member \
         (`merge::is_forged_re_emit`)"
    );
}
