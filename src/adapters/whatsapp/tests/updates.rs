//! Client events: connection states, live chats, names, mutes and LID pairs.

use super::*;

/// The conversation titles among `events`, which must hold nothing else.
fn titles(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .map(|e| match e {
            Event::Conversation(c) => c.title.clone(),
            other => panic!("{other:?}"),
        })
        .collect()
}

#[tokio::test]
async fn connection_events_become_states() {
    let (st, mut rx, d) = state();
    let client = offline_client(d.path()).await;
    let ban = events::TemporaryBan::builder()
        .code(TempBanReason::SentToTooManyPeople)
        .expire(TimeDelta::hours(25))
        .build();
    let logged_out = events::LoggedOut::builder()
        .on_connect(false)
        .reason(ConnectFailureReason::LoggedOut)
        .build();
    let evs = handled(
        &st,
        &client,
        &mut rx,
        vec![
            WaEvent::Connected(events::Connected::builder().build()),
            WaEvent::Disconnected(
                events::Disconnected::builder()
                    .reason(DisconnectReason::StreamEnded)
                    .build(),
            ),
            WaEvent::LoggedOut(logged_out),
            WaEvent::TemporaryBan(ban),
            WaEvent::OfflineSyncCompleted(events::OfflineSyncCompleted::builder().count(3).build()),
            WaEvent::StreamReplaced(events::StreamReplaced::builder().build()),
        ],
    )
    .await;
    match &evs[..] {
        [
            Event::State(ConnState::Connected),
            Event::State(ConnState::Connecting),
            Event::LoginRequired,
            Event::State(ConnState::LoggedOut),
            Event::State(ConnState::Error(ban)),
            Event::Log(log),
        ] => {
            assert!(ban.contains("25 h"), "{ban}");
            assert_eq!(log, "offline sync completed");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn live_messages_announce_their_chat_once() {
    let (st, mut rx, d) = state();
    let client = offline_client(d.path()).await;
    let lid = Jid::lid("111222");
    let mut first = info(lid.clone(), lid, "M1", false);
    first.source.sender_alt = Some(Jid::pn("4917000000"));
    let mine = info(Jid::pn("4917000000"), Jid::pn("4915500000"), "M2", true);
    let group = info(Jid::group("123-456"), Jid::pn("4917000000"), "G1", false);
    let evs = handled(&st, &client, &mut rx, vec![batch(vec![first, mine, group])]).await;
    match &evs[..] {
        [
            Event::MergeConversation { from, into },
            Event::Conversation(dm),
            Event::Message(m1),
            Event::Message(m2),
            Event::Conversation(g),
            Event::Message(g1),
        ] => {
            assert_eq!(
                (from.remote.as_str(), into.remote.as_str()),
                ("111222@lid", CHAT),
                "a chat stored under the LID joins the phone-number chat"
            );
            assert_eq!(dm.id.remote, CHAT, "the LID maps to the phone number");
            assert_eq!(dm.title, "Bea Push", "the push name names the DM");
            assert_eq!(
                (m1.sender.as_str(), m1.from_me, m1.ts),
                ("Bea Push", false, 5_000)
            );
            assert_eq!((m2.sender.as_str(), m2.from_me), ("me", true));
            assert_eq!(m2.conv.remote, CHAT, "known chats are announced once");
            assert_eq!(g.kind, ConvKind::Group);
            assert_eq!(g.title, "(group)", "offline there is no group metadata");
            assert_eq!(
                (g1.conv.remote.as_str(), g1.sender.as_str()),
                (GROUP, "Bea Push")
            );
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn names_and_pictures_from_a_mapped_lid_reach_the_phone_number_chat() {
    let (st, mut rx, mut queue, d) = state_with_queue();
    let client = client_knowing_the_lid(d.path()).await;
    st.known.lock().await.insert(CHAT.to_owned());
    let picture = WaEvent::PictureUpdate(
        events::PictureUpdate::builder()
            .jid("111222:4@lid".parse().unwrap())
            .timestamp(DateTime::<Utc>::default())
            .removed(false)
            .maybe_picture_id(Some("2".into()))
            .build(),
    );
    handled(&st, &client, &mut rx, vec![picture]).await;
    assert_eq!(queued(&mut queue), [CHAT]);

    let push = WaEvent::PushNameUpdate(
        events::PushNameUpdate::builder()
            .jid(Jid::lid("111222"))
            .message(Box::new(MessageInfo::default()))
            .old_push_name(String::new())
            .new_push_name("Bea Push".into())
            .build(),
    );
    let evs = handled(&st, &client, &mut rx, vec![push]).await;
    assert!(
        matches!(&evs[..], [Event::Conversation(c)] if c.id.remote == CHAT && c.title == "Bea Push"),
        "{evs:?}"
    );
}

#[tokio::test]
async fn name_updates_reannounce_the_chat() {
    let (st, mut rx, d) = state();
    let client = offline_client(d.path()).await;
    let push = |name: &str| {
        WaEvent::PushNameUpdate(
            events::PushNameUpdate::builder()
                .jid(Jid::pn("4917000000"))
                .message(Box::new(MessageInfo::default()))
                .old_push_name(String::new())
                .new_push_name(name.to_owned())
                .build(),
        )
    };
    let contact = |full: Option<&str>, first: Option<&str>| {
        let action = wa::sync_action_value::ContactAction {
            full_name: full.map(Into::into),
            first_name: first.map(Into::into),
            ..Default::default()
        };
        WaEvent::ContactUpdate(
            events::ContactUpdate::builder()
                .jid(Jid::pn("4917000000"))
                .timestamp(DateTime::<Utc>::default())
                .action(Box::new(action))
                .from_full_sync(false)
                .build(),
        )
    };
    let evs = handled(
        &st,
        &client,
        &mut rx,
        vec![
            push("Push"),
            push("Ignored"),
            contact(None, Some("Bea")),
            contact(Some("Bea Full"), Some("Bea")),
            contact(Some(" "), None),
            contact(None, None),
        ],
    )
    .await;
    assert_eq!(
        titles(&evs),
        ["Push", "Bea", "Bea Full"],
        "a push name only fills a gap; blank contact names are ignored"
    );

    st.names.remember(GROUP, "Old title");
    let group = events::GroupUpdate::builder()
        .group_jid(Jid::group("123-456"))
        .timestamp(DateTime::<Utc>::default())
        .is_lid_addressing_mode(false)
        .action(GroupNotificationAction::Unlocked)
        .build();
    let evs = handled(&st, &client, &mut rx, vec![WaEvent::GroupUpdate(group)]).await;
    assert_eq!(
        titles(&evs),
        ["Old title"],
        "a group update refreshes the title; a failed refresh keeps the cached one"
    );
}

#[test]
fn a_mute_holds_until_its_end() {
    let now = 1_800_000_000_000;
    for (muted, end, holds) in [
        (Some(true), Some(-1), true),
        (Some(true), None, true),
        (Some(true), Some(0), true),
        (Some(true), Some(now + 60_000), true),
        (Some(true), Some(now - 60_000), false),
        (Some(false), Some(0), false),
        (Some(false), Some(-1), false),
        (None, None, false),
    ] {
        assert_eq!(mute_holds(muted, end, now), holds, "{muted:?} {end:?}");
    }
    // The history sync's end can come in seconds.
    assert!(mute_ahead(now / 1000 + 60, now));
    assert!(!mute_ahead(now / 1000 - 60, now));
    assert!(synced_mute(u64::MAX), "-1 on an unsigned field: forever");
    assert!(!synced_mute(0));
}

#[tokio::test]
async fn a_mute_changed_on_the_phone_arrives_as_muted() {
    let (st, mut rx, d) = state();
    let client = offline_client(d.path()).await;
    let update = |muted, end| {
        WaEvent::MuteUpdate(
            events::MuteUpdate::builder()
                .jid(Jid::pn("4917000000"))
                .timestamp(DateTime::<Utc>::from_timestamp(500, 0).unwrap())
                .action(Box::new(wa::sync_action_value::MuteAction {
                    muted: Some(muted),
                    mute_end_timestamp: Some(end),
                    ..Default::default()
                }))
                .from_full_sync(false)
                .build(),
        )
    };
    let evs = handled(
        &st,
        &client,
        &mut rx,
        vec![update(true, -1), update(false, 0)],
    )
    .await;
    assert!(
        matches!(&evs[..], [
            Event::Muted { conv: a, muted: true },
            Event::Muted { conv: b, muted: false },
        ] if a.remote == CHAT && b.remote == CHAT),
        "{evs:?}"
    );
}

#[test]
fn our_identity_is_every_jid_we_know() {
    let ids = |pn, lid| match identity(pn, lid) {
        Event::Identity { ids } => ids,
        other => panic!("{other:?}"),
    };
    assert!(ids(None, None).is_empty());
    assert_eq!(
        ids(Some(Jid::pn("4917000000")), Some(Jid::lid("111222"))),
        ["4917000000@s.whatsapp.net", "111222@lid"]
    );
    assert_eq!(ids(None, Some(Jid::lid("111222"))), ["111222@lid"]);
}

#[tokio::test]
async fn only_lids_learn_a_phone_number() {
    let (st, mut rx, _d) = state();
    st.learn_lid(&Jid::pn("4915500000"), &Jid::pn("4917000000"))
        .await;
    st.learn_lid(&Jid::lid("111222"), &Jid::group("123-456"))
        .await;
    assert!(st.lid_to_pn.lock().await.is_empty());
    assert!(drain_events(&mut rx).is_empty(), "nothing to merge");
}

#[tokio::test]
async fn a_new_pair_merges_the_lid_chat_into_the_phone_number_chat() {
    let (st, mut rx, _d) = state();
    st.learn_lid(&Jid::lid_device("111222", 7), &Jid::pn("4917000000"))
        .await;
    st.learn_lid(&Jid::lid("111222"), &Jid::pn("4917000000"))
        .await;
    let [Event::MergeConversation { from, into }] = &drain_events(&mut rx)[..] else {
        panic!("one merge per pair and run")
    };
    assert_eq!(from, &st.conv("111222@lid"), "without the device part");
    assert_eq!(into, &st.conv(CHAT));
    st.learn_lid(&Jid::lid("111222"), &Jid::pn("4915500000"))
        .await;
    let [Event::MergeConversation { into, .. }] = &drain_events(&mut rx)[..] else {
        panic!("a changed number merges again")
    };
    assert_eq!(into.remote, "4915500000@s.whatsapp.net");
}

#[tokio::test]
async fn pairs_from_earlier_runs_merge_at_start() {
    let (st, mut rx, d) = state();
    let _client = client_knowing_the_lid(d.path()).await;
    let store = open_store(&d.path().join("whatsapp.db")).await.unwrap();
    learn_stored_lids(&st, &store).await;
    let [Event::MergeConversation { from, into }] = &drain_events(&mut rx)[..] else {
        panic!("one merge for the stored pair")
    };
    assert_eq!((from, into), (&st.conv("111222@lid"), &st.conv(CHAT)));
    assert_eq!(
        st.canon(&Jid::lid("111222")).await,
        CHAT,
        "and the run knows the pair"
    );
}
