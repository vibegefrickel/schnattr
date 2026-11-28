//! Live updates: messages, reads, mutes, reactions and the memory of seen messages.

use super::*;

#[test]
fn read_state_helpers() {
    let mut seen = BTreeMap::new();
    for (id, outgoing) in [(1, false), (2, true), (3, false), (4, true), (5, false)] {
        seen.insert(
            id,
            Seen {
                date_ms: i64::from(id) * 100,
                outgoing,
                read_by_them: false,
            },
        );
    }
    assert_eq!(
        read_upto(&seen, 4),
        Some(300),
        "newest incoming at or below max_id"
    );
    assert_eq!(read_upto(&seen, 0), None);
    assert_eq!(read_upto(&seen, 99), Some(500));
    assert_eq!(outbox_read(&mut seen, 3), vec![2]);
    assert_eq!(
        outbox_read(&mut seen, 9),
        vec![4],
        "already-read ids are not repeated"
    );
    assert!(outbox_read(&mut seen, 9).is_empty());
}

#[tokio::test]
async fn a_mute_changed_on_another_device_arrives_live() {
    let (st, mut rx, _dir) = state();
    let update = |peer, mute_until| {
        tl::enums::Update::NotifySettings(tl::types::UpdateNotifySettings {
            peer,
            notify_settings: notify(mute_until),
        })
    };
    let chat = |id| {
        tl::types::NotifyPeer {
            peer: user_peer(id),
        }
        .into()
    };
    for (until, muted) in [(Some(i32::MAX), true), (Some(0), false), (None, false)] {
        st.on_raw(update(chat(CHAT), until)).await;
        let events = drain_events(&mut rx);
        assert!(
            matches!(&events[..], [Event::Muted { conv, muted: m }] if conv.remote == "4711" && *m == muted),
            "{until:?}: {events:?}"
        );
    }
    // The defaults per chat kind and Saved Messages are no chat's mute.
    st.on_raw(update(tl::enums::NotifyPeer::NotifyUsers, Some(i32::MAX)))
        .await;
    st.on_raw(update(chat(ME), Some(i32::MAX))).await;
    assert!(drain_events(&mut rx).is_empty());
}

#[test]
fn remember_never_takes_a_read_flag_back() {
    let (st, _rx, _dir) = state();
    let m = msg(1, true);
    st.remember(&m, false);
    assert!(!st.seen.lock().unwrap()[&CHAT][&1].read_by_them);
    st.remember(&m, true);
    st.remember(&m, false);
    let seen = st.seen.lock().unwrap();
    let s = seen[&CHAT][&1];
    assert!(s.read_by_them);
    assert_eq!((s.date_ms, s.outgoing), (1_001, true));
}

#[tokio::test]
async fn reads_on_other_devices_move_the_marker() {
    let (st, mut rx, _dir) = state();
    for (id, outgoing) in [(1, false), (2, true), (3, false)] {
        st.remember(&msg(id, outgoing), false);
    }
    st.on_raw(tl::enums::Update::ReadHistoryInbox(
        tl::types::UpdateReadHistoryInbox {
            folder_id: None,
            peer: user_peer(CHAT),
            top_msg_id: None,
            max_id: 2,
            still_unread_count: 1,
            pts: 1,
            pts_count: 1,
        },
    ))
    .await;
    let events = drain_events(&mut rx);
    assert!(
        matches!(&events[..], [Event::Read { conv, upto_ts: 1_001 }] if conv.to_string() == "telegram:4711"),
        "the newest incoming message at or below max_id: {events:?}"
    );
    // A chat we have not seen: nothing to move.
    st.on_raw(tl::enums::Update::ReadHistoryInbox(
        tl::types::UpdateReadHistoryInbox {
            folder_id: None,
            peer: user_peer(1),
            top_msg_id: None,
            max_id: 2,
            still_unread_count: 0,
            pts: 1,
            pts_count: 1,
        },
    ))
    .await;
    assert!(drain_events(&mut rx).is_empty());

    let mut post = msg(7, false);
    post.chat = CHANNEL;
    st.remember(&post, false);
    st.on_raw(tl::enums::Update::ReadChannelInbox(
        tl::types::UpdateReadChannelInbox {
            folder_id: None,
            channel_id: 456,
            max_id: 7,
            still_unread_count: 0,
            pts: 1,
        },
    ))
    .await;
    let events = drain_events(&mut rx);
    assert!(
        matches!(&events[..], [Event::Read { conv, upto_ts: 1_007 }] if conv.remote == CHANNEL.to_string()),
        "{events:?}"
    );
}

#[tokio::test]
async fn reads_by_the_other_side_become_receipts_once() {
    let (st, mut rx, _dir) = state();
    for (id, outgoing) in [(1, true), (2, false), (3, true), (4, true)] {
        st.remember(&msg(id, outgoing), false);
    }
    let outbox = |max_id| {
        tl::enums::Update::ReadHistoryOutbox(tl::types::UpdateReadHistoryOutbox {
            peer: user_peer(CHAT),
            max_id,
            pts: 1,
            pts_count: 1,
        })
    };
    st.on_raw(outbox(3)).await;
    let ids: Vec<_> = drain_events(&mut rx)
        .into_iter()
        .map(|e| match e {
            Event::Receipt {
                message_id,
                delivery: Delivery::Read,
                conv,
            } => {
                assert_eq!(conv.to_string(), "telegram:4711");
                message_id
            }
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(ids, vec!["telegram:4711:1", "telegram:4711:3"]);
    st.on_raw(outbox(3)).await;
    assert!(drain_events(&mut rx).is_empty(), "already reported");
    st.on_raw(outbox(9)).await;
    assert_eq!(drain_events(&mut rx).len(), 1, "only the newer own message");

    let mut post = msg(8, true);
    post.chat = CHANNEL;
    st.remember(&post, false);
    st.on_raw(tl::enums::Update::ReadChannelOutbox(
        tl::types::UpdateReadChannelOutbox {
            channel_id: 456,
            max_id: 8,
        },
    ))
    .await;
    let events = drain_events(&mut rx);
    assert!(
        matches!(&events[..], [Event::Receipt { message_id, .. }] if message_id == &format!("telegram:{CHANNEL}:8")),
        "{events:?}"
    );
}

#[test]
fn own_reactions_and_edits_are_built_from_what_we_remember() {
    let Event::Reaction { reaction: r, .. } = Event::own_reaction(
        ConvId::new("telegram", "4711"),
        "telegram:4711:1".into(),
        "👍",
        false,
        now_ms(),
    ) else {
        panic!("a reaction")
    };
    assert_eq!(
        (r.emoji.as_str(), r.sender.as_str(), r.sender_id.as_str()),
        ("👍", "me", "me")
    );
    assert!(r.ts > 0);

    let seen = Seen {
        date_ms: 1_000,
        outgoing: true,
        read_by_them: false,
    };
    let m = edited_message("telegram", 4711, 9, Some(seen), "new text".into()).unwrap();
    assert_eq!(m.id, "telegram:4711:9");
    assert_eq!(m.conv.to_string(), "telegram:4711");
    assert_eq!(
        (m.ts, m.from_me, m.body.as_str()),
        (1_000, true, "new text")
    );
    assert_eq!(m.sender, "me");
    assert!(m.edited_at.is_some_and(|e| e >= 1_000));

    let fresh = edited_message("telegram", 4711, 9, None, "x".into()).unwrap();
    assert!(fresh.ts > 1_000, "no memory of the message: dated now");
    assert!(edited_message("telegram", 4711, 9, None, String::new()).is_none());
}

#[test]
fn seen_lookup_finds_remembered_messages_per_chat() {
    let (st, _rx, _dir) = state();
    st.remember(&msg(5, true), false);
    assert_eq!(st.seen_of(4711, 5).map(|s| s.date_ms), Some(1_005));
    assert!(st.seen_of(4711, 6).is_none());
    assert!(st.seen_of(4712, 5).is_none());
}

fn service(client: &Client, id: i32, action: tl::enums::MessageAction) -> GrammersMessage {
    let mut m = text(client, id, now_s(), "");
    m.raw = tl::types::MessageService {
        out: false,
        mentioned: false,
        media_unread: false,
        reactions_are_possible: false,
        silent: false,
        post: false,
        legacy: false,
        id,
        from_id: None,
        peer_id: user_peer(CHAT),
        saved_peer_id: None,
        reply_to: None,
        date: now_s(),
        action,
        reactions: None,
        ttl_period: None,
    }
    .into();
    m
}

#[test]
fn grammers_messages_are_extracted() {
    let (st, client, _rx, _dir) = harness();
    st.titles.lock().unwrap().insert(CHAT, "Bea".into());
    let reply = InputMessage::new().text("hi").reply_to(Some(3));
    let mut m = tg_message(&client, 5, 1_700_000_000, reply);
    raw_mut(&mut m).from_id = Some(user_peer(CHAT));
    raw_mut(&mut m).edit_date = Some(1_700_000_100);
    let t = st.extract(&m);
    assert_eq!(
        (t.chat, t.id, t.date_ms, t.outgoing),
        (CHAT, 5, 1_700_000_000_000, false)
    );
    assert_eq!(
        (
            t.sender_name.as_str(),
            t.sender_id.as_str(),
            t.text.as_str()
        ),
        ("Bea", "4711", "hi"),
        "senders missing from the message's peers are named after the chat"
    );
    assert_eq!(
        (t.reply_to, t.edited_ms),
        (Some(3), Some(1_700_000_100_000))
    );
    assert!(t.media.is_none() && t.action.is_none());

    let pin = service(&client, 6, tl::enums::MessageAction::PinMessage);
    assert_eq!(st.extract(&pin).action.as_deref(), Some("pinned a message"));
}

#[test]
fn group_senders_missing_from_the_update_are_never_named_after_the_group() {
    let (st, client, _rx, _dir) = harness();
    st.titles.lock().unwrap().insert(-365, "Yoga DO".into());
    let from = |user: i64| {
        let mut m = text(&client, 1, 1_700_000_000, "hi");
        raw_mut(&mut m).peer_id = tl::types::PeerChat { chat_id: 365 }.into();
        raw_mut(&mut m).from_id = Some(user_peer(user));
        st.extract(&m)
    };

    st.names.remember("12", "Sebastian");
    let t = from(12);
    assert_eq!(
        (t.chat, t.sender_name.as_str(), t.sender_id.as_str()),
        (-365, "Sebastian", "12")
    );
    assert_eq!(from(13).sender_name, "Telegram user");
    assert_eq!(st.names.get("13"), None, "a placeholder is not remembered");

    let mut post = text(&client, 2, 1_700_000_000, "news");
    raw_mut(&mut post).peer_id = tl::types::PeerChat { chat_id: 365 }.into();
    let t = st.extract(&post);
    assert_eq!(
        (t.sender_name.as_str(), t.sender_id.as_str()),
        ("Yoga DO", ""),
        "only a message without a sender takes the chat title"
    );
}

fn update_meta() -> UpdateMeta {
    UpdateMeta {
        date: 0,
        seq: 0,
        message_box: None,
    }
}

fn deletion(raw: impl Into<tl::enums::Update>) -> Update {
    Update::MessageDeleted(MessageDeletion {
        raw: raw.into(),
        state: update_meta(),
    })
}

#[tokio::test]
async fn message_updates_emit_messages_and_tombstones() {
    let (st, client, mut rx, _dir) = harness();
    st.emit_message(&client, &text(&client, 5, 1_000, "hi"), true, false)
        .await;
    let events = drain_events(&mut rx);
    assert!(
        matches!(&events[..], [Event::Message(m)] if m.id == "telegram:4711:5" && m.body == "hi"),
        "{events:?}"
    );
    st.emit_message(&client, &text(&client, 6, 1_000, ""), false, false)
        .await;
    assert!(
        drain_events(&mut rx).is_empty(),
        "empty messages are not shown"
    );

    let mut own = msg(7, true);
    own.chat = CHANNEL;
    st.remember(&own, false);
    let small = tl::types::UpdateDeleteMessages {
        messages: vec![99, 5, 98],
        pts: 1,
        pts_count: 1,
    };
    st.on_update(&client, deletion(small)).await;
    let channel = tl::types::UpdateDeleteChannelMessages {
        channel_id: 456,
        messages: vec![7, 5],
        pts: 1,
        pts_count: 1,
    };
    st.on_update(&client, deletion(channel)).await;
    let deletes: Vec<_> = drain_events(&mut rx)
        .into_iter()
        .map(|e| match e {
            // A date of this century is the time of the event, not of the message.
            Event::Message(m) => (m.id, m.sender, (m.ts < 1_000_000_000).then_some(m.ts)),
            Event::DeletedSomewhere { network_ids, .. } => {
                (network_ids.join(","), String::new(), None)
            }
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        deletes,
        [
            ("telegram:4711:5".into(), String::new(), Some(1_000_000)),
            ("99,98".into(), String::new(), None),
            (format!("telegram:{CHANNEL}:7"), "me".into(), Some(1_007)),
            (format!("telegram:{CHANNEL}:5"), String::new(), None),
        ],
        "the unknown ids of one batch go to the daemon together"
    );

    let read = tl::types::UpdateReadHistoryInbox {
        folder_id: None,
        peer: user_peer(CHAT),
        top_msg_id: None,
        max_id: 5,
        still_unread_count: 0,
        pts: 1,
        pts_count: 1,
    };
    let raw = Update::Raw(Raw {
        raw: read.into(),
        state: update_meta(),
    });
    st.on_update(&client, raw).await;
    assert!(matches!(&drain_events(&mut rx)[..], [Event::Read { .. }]));
    st.on_raw(tl::enums::Update::Config).await;
    let bad_inbox = tl::types::UpdateReadChannelInbox {
        folder_id: None,
        channel_id: 0,
        max_id: 1,
        still_unread_count: 0,
        pts: 1,
    };
    st.on_raw(bad_inbox.into()).await;
    let bad_outbox = tl::types::UpdateReadChannelOutbox {
        channel_id: 0,
        max_id: 1,
    };
    st.on_raw(bad_outbox.into()).await;
    assert!(drain_events(&mut rx).is_empty());
}

#[tokio::test]
async fn new_chats_are_announced_once() {
    let (st, client, mut rx, _dir) = harness();
    let bea = user(&client, named(CHAT, "Bea"));
    st.announce(&bea).await;
    st.announce(&bea).await;
    let events = drain_events(&mut rx);
    assert!(
        matches!(&events[..], [Event::Conversation(c)] if c.title == "Bea" && c.network_muted.is_none()),
        "a live update knows no notify settings, the stored mute stays: {events:?}"
    );
}

#[tokio::test]
async fn reaction_updates_replace_a_messages_reactions() {
    let (st, mut rx, _dir) = state();
    st.titles.lock().unwrap().insert(CHAT, "Bea".into());
    st.remember(&msg(9, true), false);
    let update = |peer: i64, raw: tl::types::MessageReactions| {
        tl::enums::Update::MessageReactions(tl::types::UpdateMessageReactions {
            peer: user_peer(peer),
            msg_id: 9,
            top_msg_id: None,
            saved_peer_id: None,
            reactions: raw.into(),
        })
    };
    let one = |e: &str| reactions(vec![counted(e, 1, false)], Some(vec![reacted(CHAT, e)]));
    st.on_raw(update(CHAT, one("👍"))).await;
    st.on_raw(update(CHAT, one("😂"))).await;
    st.on_raw(update(CHAT, reactions(Vec::new(), Some(Vec::new()))))
        .await;
    let lists: Vec<Vec<String>> = drain_events(&mut rx)
        .iter()
        .map(|e| match e {
            Event::Reactions {
                conv,
                message_id,
                reactions,
                keep_own: false,
            } if conv.remote == "4711" && message_id == "telegram:4711:9" => shown(reactions),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        lists,
        [vec!["👍 Bea 4711"], vec!["😂 Bea 4711"], Vec::<&str>::new()],
        "added, changed, taken back"
    );

    // A `min` update cannot tell ours, so the daemon keeps it. Counts carry the date of the
    // message.
    let mut min = reactions(vec![counted("👍", 2, false)], None);
    min.min = true;
    st.on_raw(update(CHAT, min)).await;
    let events = drain_events(&mut rx);
    assert!(
        matches!(&events[..], [Event::Reactions { reactions, keep_own: true, .. }]
            if shown(reactions) == ["👍 +2 more ?👍"] && reactions[0].ts == 1_009),
        "{events:?}"
    );

    st.on_raw(update(ME, one("👍"))).await;
    assert!(
        drain_events(&mut rx).is_empty(),
        "Saved Messages are out of scope"
    );
}

#[test]
fn a_deleted_message_without_a_channel_needs_a_remembered_id() {
    let (st, _rx, _dir) = state();
    st.remember(&msg(5, true), false);
    let seen = common::lock(&st.seen);
    let (chat, known) = deleted_in(&seen, Some(4711), 5).unwrap();
    let known = known.unwrap();
    assert_eq!((chat, known.date_ms, known.outgoing), (4711, 1_005, true));
    let (chat, known) = deleted_in(&seen, Some(-100_999), 5).unwrap();
    assert!(
        chat == -100_999 && known.is_none(),
        "a channel names its chat"
    );
    assert!(deleted_in(&seen, None, 5).is_some());
    assert!(deleted_in(&seen, None, 6).is_none(), "no chat to name");
}

#[test]
fn a_delete_that_we_do_not_remember_still_reaches_the_daemon() {
    let (st, _rx, _dir) = state();
    let Some(Event::Message(m)) = st.deleted(Some(-1_000_000_000_456), 7) else {
        panic!("a channel delete is a tombstone");
    };
    assert_eq!(m.id, "telegram:-1000000000456:7");
    assert!(m.kind == MsgKind::Deleted && !m.from_me);
    assert!(
        st.deleted(None, 48_211).is_none(),
        "the daemon finds the chat"
    );
    let in_chat = shares_message_ids;
    assert!(
        in_chat("4711") && in_chat("-4711"),
        "private chats and basic groups"
    );
    assert!(!in_chat("-1000000000456"), "a channel counts its own ids");
    assert!(!in_chat("self"));
}

#[test]
fn a_delete_without_a_channel_never_hits_a_channel_message() {
    let one = |date_ms| {
        BTreeMap::from([(
            48_211,
            Seen {
                date_ms,
                outgoing: false,
                read_by_them: false,
            },
        )])
    };
    let mut seen = HashMap::from([(-1_000_000_000_456, one(1))]);
    assert!(
        deleted_in(&seen, None, 48_211).is_none(),
        "a channel counts its own ids"
    );
    assert!(deleted_in(&seen, Some(-1_000_000_000_456), 48_211).is_some_and(|(_, s)| s.is_some()));
    seen.insert(4711, one(2));
    let (chat, known) = deleted_in(&seen, None, 48_211).unwrap();
    assert_eq!((chat, known.unwrap().date_ms), (4711, 2));
    assert!(!is_channel(-4711), "a basic group shares the id space");
}

#[test]
fn the_memory_of_a_chat_keeps_only_the_newest_messages() {
    let (st, _rx, _dir) = state();
    for id in 1..=2_005 {
        st.remember(&msg(id, false), false);
    }
    assert!(st.seen_of(4711, 5).is_none());
    assert!(st.seen_of(4711, 2_005).is_some());
    assert_eq!(common::lock(&st.seen)[&4711].len(), 2_000);
}
