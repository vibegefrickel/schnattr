//! Peer ids, titles, names, member counts and pictures.

use super::*;

#[test]
fn peer_ids_round_trip_through_remote_keys() {
    let user = PeerId::user(123).unwrap();
    assert_eq!(remote_of(user), "123");
    assert_eq!(peer_of("123"), Some(user));
    let channel = PeerId::channel(456).unwrap();
    assert_eq!(
        remote_of(channel),
        "-1000000000456",
        "Bot API form: -100 followed by the zero-padded id"
    );
    assert_eq!(peer_of("-1000000000456"), Some(channel));
    assert_eq!(remote_of(PeerId::self_user()), "self");
    let chat = PeerId::chat(789).unwrap();
    assert_eq!(peer_of(&remote_of(chat)), Some(chat));
    assert_eq!(peer_of("not a number"), None);
}

#[tokio::test]
async fn a_peer_without_an_access_hash_is_looked_up_in_the_dialogs() {
    let (st, client, _rx, _dir) = harness();
    know_group_and_channel(&st).await;
    // A cached peer needs no request.
    st.known_peer(&client, "-1000000000456").await.unwrap();
    // An unknown one asks for the dialogs first. Offline, that request fails, so a retry can
    // help. The error names the chat, so a block or a send says which chat is unknown.
    let err = st.known_peer(&client, "6700000001").await.unwrap_err();
    assert!(
        err.to_string()
            .contains("cannot look up Telegram chat 6700000001"),
        "{err:#}"
    );
    assert!(!is_permanent(&err), "{err:#}");
    let err = st.known_peer(&client, "abc").await.unwrap_err();
    assert!(
        err.to_string().contains("not a Telegram chat id"),
        "{err:#}"
    );
    assert!(is_permanent(&err), "{err:#}");
    // Dialogs that arrive without the chat leave it unknown, and a retry cannot help.
    let err = st.after_refresh("6700000001", Ok(())).await.unwrap_err();
    assert!(
        err.to_string().contains("unknown Telegram chat 6700000001"),
        "{err:#}"
    );
    assert!(is_permanent(&err), "{err:#}");
    let blip = st.after_refresh("6700000001", Err(anyhow::anyhow!("FLOOD_WAIT")));
    assert!(!is_permanent(&blip.await.unwrap_err()));
    st.after_refresh("-1000000000456", Ok(())).await.unwrap();
}

#[tokio::test]
async fn peer_refs_need_a_known_chat() {
    let (st, _rx, _dir) = state();
    let err = st.peer_ref("abc").await.unwrap_err();
    assert!(
        err.to_string().contains("not a Telegram chat id"),
        "{err:#}"
    );
    let err = st.peer_ref("123").await.unwrap_err();
    assert!(err.to_string().contains("unknown Telegram chat"), "{err:#}");
}

#[test]
fn ids_map_self_to_our_user_id() {
    let (st, _rx, _dir) = state();
    assert_eq!(st.chat_of(PeerId::self_user()), ME);
    assert_eq!(st.chat_of(PeerId::user(CHAT).unwrap()), CHAT);
    assert_eq!(st.conv_id(CHAT).to_string(), "telegram:4711");
    assert_eq!(st.message_id(CHAT, 5), "telegram:4711:5");
}

#[test]
fn titles_fall_back_from_names_to_handles() {
    let (_st, client, _rx, _dir) = harness();
    assert_eq!(peer_title(&user(&client, named(1, "Bea"))), "Bea");
    let mut u = raw_user(1);
    u.username = Some("bea".into());
    u.phone = Some("4917012345".into());
    assert_eq!(peer_title(&user(&client, u.clone())), "@bea");
    u.username = None;
    assert_eq!(peer_title(&user(&client, u)), "+4917012345");
    assert_eq!(peer_title(&user(&client, raw_user(1))), "Telegram user");
    assert_eq!(
        peer_title(&chat_peer(&client, raw_chat(7, "Crew", 3))),
        "Crew"
    );
    assert_eq!(
        peer_title(&chat_peer(&client, raw_chat(7, " ", 3))),
        "(group)"
    );
    let mut news = raw_channel(8, "News");
    news.broadcast = true;
    assert_eq!(peer_title(&chat_peer(&client, news)), "News");
}

#[test]
fn nameless_users_are_named_from_the_contacts() {
    let (st, client, _rx, _dir) = harness();
    st.ctx.contacts.insert("+4917012345", "Anna");
    let mut u = raw_user(1);
    u.phone = Some("4917012345".into());
    assert_eq!(st.user_name(&user(&client, u)), "Anna");
    let mut u = named(1, "Bea");
    u.phone = Some("4917012345".into());
    assert_eq!(st.user_name(&user(&client, u)), "Bea", "Telegram names win");
}

#[test]
fn conversations_carry_kind_rights_counts_and_avatars() {
    let (st, client, _rx, _dir) = harness();
    let dm = st.conversation(&user(&client, named(CHAT, "Bea")), Some(true));
    assert_eq!(
        (dm.kind, dm.network_muted, dm.can_send),
        (ConvKind::Dm, Some(true), true)
    );
    assert_eq!((dm.participants_count, dm.avatar), (None, None));
    assert_eq!(
        st.title_of(CHAT),
        "Bea",
        "the title is cached for senders grammers cannot resolve"
    );
    assert_eq!(st.title_of(1), "", "unknown chats have no title yet");

    let group = st.conversation(&chat_peer(&client, raw_chat(7, "Crew", 3)), None);
    assert_eq!(
        (group.kind, group.participants_count),
        (ConvKind::Group, Some(3))
    );
    assert_eq!(group.id.remote, "-7");
    let gone = chat_peer(&client, tl::types::ChatEmpty { id: 8 });
    assert_eq!(st.conversation(&gone, None).participants_count, None);

    let mut news = raw_channel(456, "News");
    news.broadcast = true;
    news.participants_count = Some(-1);
    let conv = st.conversation(&chat_peer(&client, news.clone()), None);
    assert!(
        !conv.can_send,
        "broadcast channels take posts from admins only"
    );
    assert_eq!(conv.participants_count, Some(0));
    news.creator = true;
    assert!(st.conversation(&chat_peer(&client, news), None).can_send);

    let mut mega = raw_channel(456, "Big");
    mega.megagroup = true;
    mega.photo = chat_photo(99);
    let counted = Members {
        members: Vec::new(),
        count: Some(1200),
    };
    st.members.lock().unwrap().insert(CHANNEL, counted);
    let peer = chat_peer(&client, mega);
    let path = st.avatar_path(&peer).unwrap();
    assert_eq!(
        path,
        st.ctx.media_dir.join(format!("avatars/{CHANNEL}-99.jpg"))
    );
    let conv = st.conversation(&peer, None);
    assert_eq!(
        conv.participants_count,
        Some(1200),
        "fetched counts fill the gap"
    );
    assert_eq!(conv.avatar, None, "not downloaded yet");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"jpg").unwrap();
    assert_eq!(st.conversation(&peer, None).avatar, Some(path));
}

#[tokio::test]
async fn avatars_and_counts_degrade_quietly_without_telegram() {
    let (st, client, _rx, _dir) = harness();
    let peer_ref = PeerRef {
        id: PeerId::user(CHAT).unwrap(),
        auth: PeerAuth::from_hash(1),
    };
    let bea = user(&client, named(CHAT, "Bea"));
    assert_eq!(
        st.fetch_avatar(&client, &bea, &peer_ref).await,
        None,
        "no picture"
    );
    assert_eq!(
        st.fetch_members(&client, &bea, &peer_ref).await,
        None,
        "users have no members"
    );

    let mut u = named(CHAT, "Bea");
    u.photo = Some(
        tl::types::UserProfilePhoto {
            has_video: false,
            personal: false,
            photo_id: 3,
            stripped_thumb: None,
            dc_id: 2,
        }
        .into(),
    );
    let bea = user(&client, u);
    assert_eq!(
        st.fetch_avatar(&client, &bea, &peer_ref).await,
        None,
        "download failed"
    );
    let path = st.avatar_path(&bea).unwrap();
    assert!(!path.exists(), "no half-written picture stays behind");
    let left = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
    assert_eq!(left, 0, "no temporary file stays behind");
    std::fs::write(&path, b"jpg").unwrap();
    assert_eq!(
        st.fetch_avatar(&client, &bea, &peer_ref).await,
        Some(path),
        "cached"
    );

    let mut mega = raw_channel(456, "Big");
    mega.megagroup = true;
    let mega = chat_peer(&client, mega);
    assert_eq!(st.fetch_members(&client, &mega, &peer_ref).await, None);
    let mut news = raw_channel(456, "News");
    news.broadcast = true;
    let news = chat_peer(&client, news);
    assert_eq!(st.fetch_members(&client, &news, &peer_ref).await, None);
    let crew = chat_peer(&client, raw_chat(7, "Crew", 3));
    assert_eq!(st.fetch_members(&client, &crew, &peer_ref).await, None);
    assert!(st.members.lock().unwrap().is_empty());
}

fn chat_full(
    full_chat: tl::enums::ChatFull,
    users: Vec<tl::enums::User>,
) -> tl::enums::messages::ChatFull {
    tl::types::messages::ChatFull {
        full_chat,
        chats: Vec::new(),
        users,
    }
    .into()
}

#[test]
fn small_groups_give_member_names_and_channels_the_count_only() {
    let (st, client, _rx, _dir) = harness();
    let mut channel: tl::types::ChannelFull = decode(|b| {
        0u32.put(b);
        0u32.put(b);
        456i64.put(b);
        String::new().put(b);
        for read_marker_or_unread in [0i32, 0, 0] {
            read_marker_or_unread.put(b);
        }
        tl::enums::Photo::Empty(tl::types::PhotoEmpty { id: 0 }).put(b);
        notify(None).put(b);
        Vec::<tl::enums::BotInfo>::new().put(b);
        0i32.put(b);
    });
    let full = |full_chat, users| st.full_members(&client, chat_full(full_chat, users));
    assert_eq!(full(channel.clone().into(), Vec::new()), None);
    channel.participants_count = Some(42);
    let users = vec![named(1, "Anna").into()];
    assert_eq!(
        full(channel.into(), users),
        Some(Members {
            members: Vec::new(),
            count: Some(42)
        }),
        "a channel or megagroup lists nobody"
    );

    let small = |participants: tl::enums::ChatParticipants| -> tl::types::ChatFull {
        decode(|b| {
            0u32.put(b);
            7i64.put(b);
            String::new().put(b);
            participants.put(b);
            notify(None).put(b);
        })
    };
    let members = [1, 2, 3, ME]
        .into_iter()
        .map(|user_id| {
            tl::types::ChatParticipantCreator {
                user_id,
                rank: None,
            }
            .into()
        })
        .collect();
    let listed = small(
        tl::types::ChatParticipants {
            chat_id: 7,
            participants: members,
            version: 1,
        }
        .into(),
    );
    // The third member has no user object in the answer.
    let users = vec![
        named(1, "Anna").into(),
        named(ME, "Myself").into(),
        named(2, "Bea").into(),
    ];
    assert_eq!(
        full(listed.into(), users),
        Some(Members {
            members: vec![
                crate::model::Member::new("1", "Anna"),
                crate::model::Member::new("2", "Bea")
            ],
            count: Some(4)
        }),
        "user ids and names without us, the count with us"
    );
    let hidden = small(
        tl::types::ChatParticipantsForbidden {
            chat_id: 7,
            self_participant: None,
        }
        .into(),
    );
    assert_eq!(full(hidden.into(), Vec::new()), None);
}

#[test]
fn small_groups_are_asked_for_their_members_once_per_run() {
    let (st, client, _rx, _dir) = harness();
    let crew = chat_peer(&client, raw_chat(7, "Crew", 3));
    let conv = st.conversation(&crew, None);
    assert!(st.members_due(&crew, &conv), "the dialog has no names");
    let members = Members {
        members: crate::model::fixtures::members(&["Anna", "Bea"]),
        count: Some(3),
    };
    st.members.lock().unwrap().insert(-7, members);
    let conv = st.conversation(&crew, None);
    assert!(!st.members_due(&crew, &conv), "fetched once");
    assert_eq!(
        (
            crate::model::fixtures::names_of(&conv.participants),
            conv.participants_count
        ),
        (vec!["Anna", "Bea"], Some(3))
    );

    let mut news = raw_channel(456, "News");
    news.broadcast = true;
    news.participants_count = Some(10);
    let counted = chat_peer(&client, news.clone());
    let conv = st.conversation(&counted, None);
    assert!(
        !st.members_due(&counted, &conv),
        "the dialog carries the count"
    );
    news.participants_count = None;
    let uncounted = chat_peer(&client, news);
    let conv = st.conversation(&uncounted, None);
    assert!(
        st.members_due(&uncounted, &conv),
        "a channel without a count"
    );
    let dm = user(&client, named(CHAT, "Bea"));
    assert!(!st.members_due(&dm, &st.conversation(&dm, None)));
}

#[tokio::test(start_paused = true)]
async fn small_groups_wait_for_the_paced_member_pass() {
    let (st, client, mut rx, _dir) = harness();
    let peer_ref = PeerRef {
        id: PeerId::chat(7).unwrap(),
        auth: PeerAuth::from_hash(0),
    };
    let crew = chat_peer(&client, raw_chat(7, "Crew", 3));
    let conv = st.conversation(&crew, None);
    st.members_for(&crew, &peer_ref, &conv);
    assert_eq!(st.members_queue.lock().unwrap().len(), 1, "queued");
    let band = chat_peer(&client, raw_chat(8, "Band", 4));
    let band_ref = PeerRef {
        id: PeerId::chat(8).unwrap(),
        auth: PeerAuth::from_hash(0),
    };
    st.members_for(&band, &band_ref, &st.conversation(&band, None));
    assert_eq!(st.members_queue.lock().unwrap().len(), 2, "both queued");
    let mut news = raw_channel(456, "News");
    news.broadcast = true;
    let news = chat_peer(&client, news);
    st.members_for(&news, &peer_ref, &st.conversation(&news, None));
    assert_eq!(
        st.members_queue.lock().unwrap().len(),
        3,
        "a channel without a count waits for the pass too"
    );

    let started = tokio::time::Instant::now();
    st.fetch_queued_members(&client).await;
    assert!(
        started.elapsed() >= MEMBERS_PACE * 3,
        "paced, and a failed group does not end the pass"
    );
    assert!(st.members_queue.lock().unwrap().is_empty());
    assert!(
        drain_events(&mut rx).is_empty(),
        "a failed fetch announces nothing, so the stored names stay"
    );
}

#[test]
fn the_member_pass_waits_out_a_long_flood_wait_and_skips_other_errors() {
    assert_eq!(
        members_wait(&flood(300)),
        Some(Duration::from_secs(301)),
        "over the 60 s that grammers sleeps itself"
    );
    assert_eq!(members_wait(&rpc("CHAT_ID_INVALID")), None);
}

#[tokio::test(start_paused = true)]
async fn the_member_request_is_asked_again_after_the_flood_wait() {
    let mut answers = vec![Ok(7), Err(flood(300))];
    let started = tokio::time::Instant::now();
    let answer = through_floods(-7, || {
        let next = answers.pop();
        async move { next }
    })
    .await;
    assert_eq!(answer, Some(7), "the answer after the wait");
    assert!(started.elapsed() >= Duration::from_secs(301), "waited out");
    assert!(answers.is_empty(), "asked twice");

    let mut answers = vec![Ok(7), Err(rpc("CHAT_ID_INVALID"))];
    let started = tokio::time::Instant::now();
    let answer = through_floods(-7, || {
        let next = answers.pop();
        async move { next }
    })
    .await;
    assert_eq!(answer, None, "another error skips the group");
    assert_eq!(started.elapsed(), Duration::ZERO);
    assert_eq!(answers.len(), 1, "asked once");

    let mut asked = 0;
    let started = tokio::time::Instant::now();
    let answer: Option<i32> = through_floods(-7, || {
        asked += 1;
        async { Some(Err(flood(300))) }
    })
    .await;
    assert_eq!(answer, None, "the group is skipped after the last wait");
    assert_eq!(asked, MAX_FLOOD_WAITS + 1);
    assert_eq!(
        started.elapsed(),
        Duration::from_secs(301) * MAX_FLOOD_WAITS,
        "no wait after the last answer"
    );
}

#[tokio::test]
async fn saved_messages_and_known_peers_resolve() {
    let (st, client, _rx, _dir) = harness();
    let mut me = raw_user(ME);
    me.is_self = true;
    assert!(is_saved_messages(&user(&client, me)));
    assert!(!is_saved_messages(&user(&client, named(CHAT, "Bea"))));
    know(&st, CHAT).await;
    let peer = st.peer_ref("4711").await.unwrap();
    assert_eq!(peer.id, PeerId::user(CHAT).unwrap());
}
