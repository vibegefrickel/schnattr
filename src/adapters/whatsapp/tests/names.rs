//! Names, group metadata and the picture queue.

use super::*;

#[tokio::test]
async fn jids_names_and_lid_mapping() {
    let (st, _rx, _d) = state();
    assert!(is_group(&Jid::group("123-456")));
    assert!(!is_group(&Jid::pn("4917000000")));
    assert_eq!(st.canon(&Jid::pn("4917000000")).await, CHAT);
    st.learn_lid(&Jid::lid("111222"), &Jid::pn("4917000000"))
        .await;
    assert_eq!(
        st.canon(&Jid::lid("111222")).await,
        CHAT,
        "LID chats map to the phone-number JID once known"
    );
    assert_eq!(st.name_for(CHAT, None), "+4917000000");
    assert_eq!(st.name_for(CHAT, Some("Push")), "Push");
    st.names.remember(CHAT, "Bea");
    assert_eq!(st.name_for(CHAT, Some("Push")), "Bea");
    assert_eq!(
        st.name_for("123@g.us", None),
        "123",
        "non-phone chats fall back to the user part"
    );
}

#[tokio::test]
async fn contacts_app_names_beat_push_names() {
    let (st, _rx, _d) = state();
    assert!(st.contact_name(CHAT).is_none());
    st.ctx.contacts.insert("+49 170 00 000", "Bea Contact");
    assert_eq!(st.contact_name(CHAT).as_deref(), Some("Bea Contact"));
    assert_eq!(st.name_for(CHAT, Some("Push")), "Bea Contact");
    assert!(
        st.contact_name("123@g.us").is_none(),
        "groups have no number"
    );
    assert!(
        st.contact_name("111222@lid").is_none(),
        "LIDs have no number"
    );
    assert!(
        !State::is_self_chat(None, CHAT),
        "without a client nothing is the self chat"
    );
}

#[tokio::test]
async fn group_metadata_gives_title_and_member_names_without_us() {
    let (st, _rx, _d) = state();
    let member = |jid, phone_number, username: Option<&str>| GroupParticipant {
        jid,
        phone_number,
        lid: None,
        username: username.map(Into::into),
        participant_type: ParticipantType::Member,
        details: None,
    };
    st.ctx.contacts.insert("+49 170 00 000", "Bea Contact");
    st.ctx.contacts.insert("+49 170 00 001", "Carl Contact");
    st.ctx.contacts.insert("+49 170 00 002", "Dora Contact");
    let mut meta = GroupMetadata {
        subject: "Climbing".into(),
        participants: vec![
            member(Jid::pn("4917000000"), None, None),
            member(Jid::lid("111222"), Some(Jid::pn("4917000001")), None),
            member(Jid::lid("333444"), None, None),
            member(Jid::lid("555666"), None, Some("Eve Push")),
            member(Jid::lid("100000000777888"), None, None),
            member(Jid::pn("4917000009"), None, None),
            member(Jid::lid("999000"), None, None),
        ],
        ..Default::default()
    };
    let numbers = HashMap::from([("333444".to_owned(), "4917000002".to_owned())]);
    let own = [
        "4917000009@s.whatsapp.net".to_owned(),
        "999000@lid".to_owned(),
    ];
    let (title, members) = st.describe_group(&meta, &numbers, &own);
    assert_eq!(title, "Climbing");
    assert_eq!(
        members,
        Members {
            members: vec![
                crate::model::Member::new("4917000000@s.whatsapp.net", "Bea Contact"),
                crate::model::Member::new("4917000001@s.whatsapp.net", "Carl Contact"),
                crate::model::Member::new("4917000002@s.whatsapp.net", "Dora Contact"),
                crate::model::Member::new("555666@lid", "Eve Push"),
                crate::model::Member::new("100000000777888@lid", "10000000…"),
            ],
            count: Some(7),
        },
        "a number from the metadata or a known LID pair names the member, never a raw JID, and \
         a LID without a name is a short id, not digits that look like a phone number"
    );
    meta.subject = "  ".into();
    assert_eq!(st.describe_group(&meta, &numbers, &own).0, "(group)");
}

#[tokio::test]
async fn an_announce_with_a_cached_title_keeps_the_members_of_this_run() {
    let (st, _rx, _d) = state();
    let group = Jid::group("123-456").to_non_ad_string();
    st.names.remember(&group, "Climbing");
    let conv = st.conversation(None, &group, None, false).await;
    assert_eq!(
        (conv.participants.len(), conv.participants_count),
        (0, None)
    );
    let members = Members {
        members: fixtures::members(&["Bea Contact"]),
        count: Some(2),
    };
    st.members.lock().await.insert(group.clone(), members);
    for fresh in [false, true] {
        let conv = st.conversation(None, &group, None, fresh).await;
        assert_eq!(
            (conv.title.as_str(), conv.participants_count),
            ("Climbing", Some(2)),
            "fresh: {fresh}"
        );
        assert_eq!(
            fixtures::names_of(&conv.participants),
            ["Bea Contact"],
            "fresh: {fresh}"
        );
    }
}

#[tokio::test]
async fn the_participating_groups_give_their_members_to_the_synced_groups() {
    let (st, mut rx, _d) = state();
    st.ctx.contacts.insert("+49 170 00 001", "Carl Contact");
    let member = |jid, phone_number| GroupParticipant {
        jid,
        phone_number,
        lid: None,
        username: None,
        participant_type: ParticipantType::Member,
        details: None,
    };
    let group = |subject: &str| GroupMetadata {
        subject: subject.into(),
        participants: vec![
            member(Jid::lid("111222"), Some(Jid::pn("4917000001"))),
            member(Jid::lid("999000"), None),
        ],
        ..Default::default()
    };
    let (synced, later) = (Jid::group("123-456"), Jid::group("789-000"));
    let (synced_key, later_key) = (synced.to_non_ad_string(), later.to_non_ad_string());
    st.names.remember(&synced_key, "Synced");
    st.known.lock().await.insert(synced_key.clone());
    let answer = HashMap::from([(synced, group("Climbing")), (later, group("Choir"))]);
    st.take_participating(None, answer, &["999000@lid".to_owned()])
        .await;
    let rows: Vec<_> = drain_events(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            Event::Conversation(c) => Some((
                c.id.to_string(),
                c.title,
                fixtures::names_of(&c.participants)
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<Vec<_>>(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        rows,
        [(
            format!("whatsapp:{synced_key}"),
            "Climbing".to_owned(),
            vec!["Carl Contact".to_owned()]
        )],
        "only the announced group comes again, with its members without us"
    );
    st.announce(None, &later_key, None, false).await;
    let later_row = drain_events(&mut rx).into_iter().find_map(|e| match e {
        Event::Conversation(c) => Some((c.title, c.participants_count)),
        _ => None,
    });
    assert_eq!(
        later_row,
        Some(("Choir".to_owned(), Some(2))),
        "a group of a later chunk takes the remembered members"
    );
}

const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1000;

#[test]
fn pictures_are_due_until_checked_and_again_after_a_week() {
    let checked = |id: Option<&str>| Picture {
        id: id.map(Into::into),
        checked_ms: 1000,
    };
    assert!(is_due(None, 1000), "never asked");
    assert!(!is_due(Some(&checked(Some("1"))), 1000 + WEEK_MS - 1));
    assert!(
        !is_due(Some(&checked(None)), 1000 + WEEK_MS - 1),
        "no picture is an answer too"
    );
    assert!(is_due(Some(&checked(Some("1"))), 1000 + WEEK_MS));
    assert!(!is_due(Some(&checked(None)), 0), "a clock going back");

    for (jid, has) in [
        (Jid::pn("4917000000"), true),
        (LID.parse().unwrap(), true),
        (GROUP.parse().unwrap(), true),
        ("status@broadcast".parse().unwrap(), false),
        ("123@newsletter".parse().unwrap(), false),
    ] {
        assert_eq!(has_picture(&jid), has, "{jid}");
    }
    let media = Path::new("/media");
    assert_eq!(
        picture_path(media, GROUP, "42"),
        media.join("avatars/123-456_g.us-42.jpg"),
        "one file per picture id"
    );
}

#[test]
fn the_picture_index_queues_each_chat_once_and_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("pictures.json");
    let (pictures, mut queue) = Pictures::open(file.clone());
    assert!(pictures.want(CHAT, false, 0));
    assert!(!pictures.want(CHAT, true, 0), "queued already");
    assert_eq!(queued(&mut queue), [CHAT]);
    pictures.taken(CHAT);
    assert!(pictures.want(CHAT, false, 0), "not answered yet");
    pictures.taken(CHAT);

    assert_eq!(pictures.record(CHAT, Some("1".into()), 0), None);
    assert!(!pictures.want(CHAT, false, WEEK_MS - 1), "fresh");
    assert!(pictures.want(CHAT, true, WEEK_MS - 1), "forced");
    pictures.taken(CHAT);
    assert_eq!(
        pictures.record(CHAT, Some("2".into()), WEEK_MS),
        Some("1".into())
    );
    assert_eq!(pictures.record(GROUP, None, 0), None);
    assert!(pictures.knows(GROUP) && !pictures.knows(LID));
    queued(&mut queue);

    let (reopened, mut queue) = Pictures::open(file.clone());
    assert_eq!(reopened.id_of(CHAT).as_deref(), Some("2"));
    assert_eq!((reopened.knows(GROUP), reopened.id_of(GROUP)), (true, None));
    reopened.want_due(WEEK_MS);
    assert_eq!(queued(&mut queue), [GROUP], "only the stale one");

    std::fs::write(&file, b"{not json").unwrap();
    let (broken, _queue) = Pictures::open(file);
    assert!(!broken.knows(CHAT), "an unreadable index starts empty");
}

#[tokio::test]
async fn conversations_carry_cached_pictures_and_queue_missing_ones() {
    let (st, _rx, mut queue, _dir) = state_with_queue();
    let avatar = |st: &State| st.avatar(CHAT);
    assert_eq!(st.conversation(None, CHAT, None, false).await.avatar, None);
    assert_eq!(queued(&mut queue), [CHAT], "asked for lazily");
    st.pictures.taken(CHAT);

    st.pictures.record(CHAT, Some("7".into()), now_ms());
    let path = picture_path(&st.ctx.media_dir, CHAT, "7");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"jpeg").unwrap();
    assert_eq!(
        st.conversation(None, CHAT, None, false).await.avatar,
        Some(path.clone())
    );
    assert!(queued(&mut queue).is_empty(), "cached and fresh");

    std::fs::remove_file(&path).unwrap();
    assert_eq!(avatar(&st), None);
    assert_eq!(
        queued(&mut queue),
        [CHAT],
        "gone from the cache: asked again"
    );

    assert_eq!(st.avatar("status@broadcast"), None);
    assert!(queued(&mut queue).is_empty(), "broadcasts have no picture");
}

#[tokio::test]
async fn stored_chats_without_a_picture_entry_are_asked_for_at_start() {
    let (st, _rx, mut queue, _dir) = state_with_queue();
    // Checked a moment ago, without a picture: not due again.
    st.pictures.record(CHAT, None, now_ms());
    let stored = [
        CHAT.to_owned(),
        GROUP.to_owned(),
        "status@broadcast".to_owned(),
    ];
    st.want_pictures_of(&stored);
    assert_eq!(
        queued(&mut queue),
        [GROUP],
        "only the chat that pictures.json does not know"
    );
}

#[tokio::test]
async fn a_picture_going_away_is_announced_once_as_removed() {
    let (st, mut rx, _queue, _dir) = state_with_queue();
    let path = picture_path(&st.ctx.media_dir, CHAT, "7");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"jpeg").unwrap();

    st.settle_picture(None, CHAT, Some("7".into())).await;
    let evs = drain_events(&mut rx);
    let [c] = &conversations(&evs)[..] else {
        panic!("{evs:?}")
    };
    assert_eq!((c.avatar.as_ref(), c.avatar_removed), (Some(&path), false));

    st.settle_picture(None, CHAT, None).await;
    let evs = drain_events(&mut rx);
    let [c] = &conversations(&evs)[..] else {
        panic!("{evs:?}")
    };
    assert_eq!((c.avatar.as_ref(), c.avatar_removed), (None, true));
    assert!(!path.exists(), "the old file is deleted");

    st.settle_picture(None, CHAT, None).await;
    assert!(drain_events(&mut rx).is_empty(), "announced once");
}

#[tokio::test]
async fn a_chat_that_never_had_a_picture_announces_nothing() {
    let (st, mut rx, _queue, _dir) = state_with_queue();
    st.settle_picture(None, CHAT, None).await;
    st.settle_picture(None, CHAT, None).await;
    assert!(drain_events(&mut rx).is_empty());
}

#[tokio::test]
async fn picture_updates_requeue_the_chats_we_have() {
    let (st, mut rx, mut queue, d) = state_with_queue();
    let client = offline_client(d.path()).await;
    let update = |jid: &str, id: Option<&str>| {
        WaEvent::PictureUpdate(
            events::PictureUpdate::builder()
                .jid(jid.parse().unwrap())
                .timestamp(DateTime::<Utc>::default())
                .removed(id.is_none())
                .maybe_picture_id(id.map(Into::into))
                .build(),
        )
    };
    let evs = handled(&st, &client, &mut rx, vec![update(CHAT, Some("1"))]).await;
    assert!(
        evs.is_empty() && queued(&mut queue).is_empty(),
        "no such chat"
    );

    st.pictures.record(CHAT, Some("1".into()), now_ms());
    st.known.lock().await.insert(GROUP.to_owned());
    handled(&st, &client, &mut rx, vec![update(CHAT, Some("1"))]).await;
    assert!(queued(&mut queue).is_empty(), "the picture we have");
    handled(&st, &client, &mut rx, vec![update(CHAT, Some("2"))]).await;
    handled(&st, &client, &mut rx, vec![update(GROUP, None)]).await;
    assert_eq!(queued(&mut queue), [CHAT, GROUP], "changed and removed");
}

#[test]
fn rate_limits_wait_and_failures_name_no_jid() {
    let server = |code: u16, backoff: Option<u32>| {
        ContactError::Iq(IqError::ServerError {
            code,
            text: "rate-overlimit".into(),
            error_type: None,
            backoff,
        })
    };
    assert_eq!(
        rate_limited(&server(429, Some(30))),
        Some(std::time::Duration::from_secs(30))
    );
    assert_eq!(
        rate_limited(&server(429, None)),
        Some(std::time::Duration::from_secs(300))
    );
    assert_eq!(rate_limited(&server(500, Some(30))), None);
    assert_eq!(rate_limited(&ContactError::Iq(IqError::Timeout)), None);

    assert_eq!(describe_failure(&server(429, None)), "429 rate-overlimit");
    let stanza = NodeBuilder::new("stream:error").attr("from", CHAT).build();
    let disconnected = ContactError::Iq(IqError::Disconnected(Box::new(stanza)));
    assert_eq!(describe_failure(&disconnected), "disconnected");
    let invalid = ContactError::InvalidJid(CHAT.into());
    assert_eq!(describe_failure(&invalid), "not a contact");
}

#[tokio::test]
async fn an_offline_picture_request_records_nothing() {
    let (st, mut rx, d) = state();
    let client = offline_client(d.path()).await;
    let asked = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        st.refresh_picture(&client, CHAT),
    )
    .await
    .expect("an offline request fails fast");
    assert_eq!(asked, None, "not a rate limit");
    assert!(!st.pictures.knows(CHAT), "asked again next time");
    assert!(drain_events(&mut rx).is_empty());
}

#[tokio::test]
async fn a_picture_of_a_bad_chat_id_is_not_asked_for() {
    let (st, mut rx, d) = state();
    let client = offline_client(d.path()).await;
    assert_eq!(st.refresh_picture(&client, "not a jid").await, None);
    assert!(!st.pictures.knows("not a jid"));
    assert!(drain_events(&mut rx).is_empty());
}

#[test]
fn an_unsaved_picture_index_still_reports_the_id_it_replaces() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"a file, not a directory").unwrap();
    let file = blocker.join("pictures.json");
    let (pictures, _queue) = Pictures::open(file.clone());
    assert_eq!(pictures.record(CHAT, Some("1".into()), 10), None);
    assert_eq!(
        pictures.record(CHAT, Some("2".into()), 20).as_deref(),
        Some("1")
    );
    assert_eq!(pictures.id_of(CHAT).as_deref(), Some("2"));
    assert!(!file.exists(), "the save failed and was only logged");
}
