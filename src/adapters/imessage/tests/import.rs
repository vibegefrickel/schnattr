//! The start-up load and import, and the attachments of imported rows.

use super::*;

#[tokio::test]
async fn the_import_reads_chat_db_in_pages_by_rowid() {
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.seed(now).await;
    f.message(1, Row::incoming(3, "M3", "three", now)).await;
    let state = f.imported().await;
    let rowids = |page: Option<Vec<sqlx::sqlite::SqliteRow>>| {
        page.map(|rows| {
            rows.iter()
                .map(|r| sqlx::Row::get::<i64, _>(r, "rowid"))
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(
        rowids(state.page_after(0, 2).await.unwrap()),
        Some(vec![1, 2])
    );
    assert_eq!(rowids(state.page_after(2, 2).await.unwrap()), Some(vec![3]));
    assert_eq!(rowids(state.page_after(3, 2).await.unwrap()), None);
}

#[tokio::test]
async fn load_lists_chats_with_messages_except_the_self_chat() {
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.seed(now).await;
    f.message(2, Row::incoming(3, "G1", "group hello", now - 2 * HOUR))
        .await;
    f.ctx.contacts.insert(ALICE, "Alice");

    let pool = open(&f.path).await.unwrap();
    let state = State::load(f.ctx.clone(), pool, SharedPhotos::default())
        .await
        .unwrap();
    let mut ids: Vec<_> = state.chats.iter().map(|c| c.identifier.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        vec![ALICE, "chat123"],
        "self chat and empty chat are dropped"
    );
    assert_eq!(state.last_rowid, 3);
    assert_eq!(state.chat_by_rowid[&2], 1);

    let events = f.drain();
    let convs = conversations(&events);
    assert_eq!(convs.len(), 2);
    let dm = convs.iter().find(|c| c.id.remote == ALICE).unwrap();
    assert_eq!((dm.kind, dm.title.as_str()), (ConvKind::Dm, "Alice"));
    assert!(dm.can_send);
    assert_eq!(dm.last_activity, now - 3 * HOUR);
    let group = convs.iter().find(|c| c.id.remote == "chat123").unwrap();
    assert_eq!(
        (group.kind, group.title.as_str()),
        (ConvKind::Group, "Team")
    );
    assert!(group.can_send, "iMessage groups send by chat id");
    assert_eq!(
        crate::model::fixtures::names_of(&group.participants),
        vec!["Alice", BOB]
    );
    assert_eq!(group.participants_count, Some(3), "the count includes us");
    assert_eq!(dm.participants_count, None, "a direct chat has no count");
}

#[tokio::test]
async fn unnamed_groups_are_titled_after_their_members() {
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.chat(2, "chat123", None, 43).await;
    f.handle(1, ALICE, &[2]).await;
    f.handle(2, BOB, &[2]).await;
    f.message(2, Row::incoming(1, "G1", "x", now - HOUR)).await;
    let pool = open(&f.path).await.unwrap();
    let _state = State::load(f.ctx.clone(), pool, SharedPhotos::default())
        .await
        .unwrap();
    let events = f.drain();
    assert_eq!(conversations(&events)[0].title, format!("{ALICE}, {BOB}"));
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one fixture, many row shapes")]
async fn import_emits_messages_reactions_tombstones_read_markers_and_completion() {
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.seed(now).await;
    // A reply from us, delivered.
    f.message(
        1,
        Row {
            reply_to: Some("M1"),
            date_delivered_ms: now - 2 * HOUR + 1000,
            ..Row::outgoing(10, "M2", "hello back", now - 2 * HOUR)
        },
    )
    .await;
    // Alice loves M2 (tapback), then takes it back.
    f.message(
        1,
        Row {
            assoc_type: 2000,
            assoc_guid: Some("p:0/M2"),
            text: None,
            ..Row::incoming(11, "T1", "", now - 2 * HOUR + 2000)
        },
    )
    .await;
    f.message(
        1,
        Row {
            assoc_type: 3000,
            assoc_guid: Some("p:0/M2"),
            text: None,
            ..Row::incoming(12, "T2", "", now - 2 * HOUR + 3000)
        },
    )
    .await;
    // A group rename and a picture in the group.
    f.message(
        2,
        Row {
            item_type: 2,
            group_title: Some("Team"),
            text: None,
            ..Row::incoming(13, "S1", "", now - HOUR)
        },
    )
    .await;
    f.message(
        2,
        Row {
            has_attachments: true,
            text: Some("\u{fffc}"),
            ..Row::incoming(14, "P1", "", now - HOUR + 1000)
        },
    )
    .await;
    f.attachment(
        14,
        1,
        Some("~/Library/Messages/Attachments/ab/photo.heic"),
        None,
    )
    .await;
    // Unsent by Alice, and a row with nothing to show.
    f.message(
        1,
        Row {
            date_retracted_ms: now - HOUR + 2000,
            ..Row::incoming(15, "U1", "oops", now - HOUR + 1500)
        },
    )
    .await;
    f.message(
        1,
        Row {
            text: None,
            ..Row::incoming(16, "E1", "", now - HOUR + 2500)
        },
    )
    .await;
    // Ten years old: the import takes the whole history, and there is no window.
    f.message(
        1,
        Row::incoming(17, "OLD", "ancient", now - 3650 * 24 * HOUR),
    )
    .await;
    // We read M1 of Alice on the phone.
    f.update(
        "UPDATE message SET is_read = 1, date_read = date + 1 WHERE ROWID = ?",
        1,
    )
    .await;

    let pool = open(&f.path).await.unwrap();
    let mut state = State::load(f.ctx.clone(), pool, SharedPhotos::default())
        .await
        .unwrap();
    state.import().await.unwrap();
    let events = f.drain();

    let msgs = messages(&events);
    let ids: Vec<_> = msgs.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "imessage:+4917000000001:M1",
            "imessage:+4917000000001:M2",
            "imessage:chat123:S1",
            "imessage:chat123:P1",
            "imessage:+4917000000001:U1",
            "imessage:+4917000000001:OLD",
        ],
        "every row by rowid, however old; the self chat and empty rows yield nothing"
    );
    let m1 = msgs[0];
    assert_eq!((m1.sender.as_str(), m1.sender_id.as_str()), (ALICE, ALICE));
    assert_eq!(m1.delivery, Delivery::Delivered);
    let m2 = msgs[1];
    assert!(m2.from_me);
    assert_eq!(m2.sender, "me");
    assert_eq!(m2.reply_to.as_deref(), Some("imessage:+4917000000001:M1"));
    assert_eq!(m2.delivery, Delivery::Delivered);
    assert_eq!(
        (msgs[2].kind, msgs[2].body.as_str()),
        (MsgKind::System, "renamed the group to Team")
    );
    let picture = msgs[3];
    assert_eq!(picture.kind, MsgKind::Media);
    assert_eq!(picture.attachments.len(), 1);
    assert_eq!(picture.attachments[0].id, "imessage:chat123:P1:a0");
    assert_eq!(
        picture.attachments[0].mime, "image/heic",
        "guessed from the transfer name"
    );
    assert_eq!(picture.attachments[0].size, Some(2048));
    assert!(
        picture.attachments[0].local_path.is_none(),
        "the file does not exist"
    );
    assert_eq!(msgs[4].kind, MsgKind::Deleted);
    assert!(msgs[4].body.is_empty() && msgs[4].attachments.is_empty());
    assert_eq!(msgs[5].body, "ancient");

    let reactions: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Reaction {
                message_id,
                reaction,
                removed,
                ..
            } => Some((
                message_id.as_str(),
                reaction.emoji.as_str(),
                reaction.sender_id.as_str(),
                *removed,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        reactions,
        vec![
            ("imessage:+4917000000001:M2", "❤️", ALICE, false),
            ("imessage:+4917000000001:M2", "❤️", ALICE, true),
        ]
    );

    assert_eq!(
        read_markers(&events),
        vec![(ALICE.to_owned(), now - 3 * HOUR)],
        "one marker per chat, at the newest read incoming row"
    );
    assert!(
        matches!(events.iter().rev().nth(1), Some(Event::Log(l)) if l.contains("imported 8 items from 2 chats")),
        "{events:?}"
    );
    let Some(Event::ConversationsComplete { ids }) = events.last() else {
        panic!("{events:?}");
    };
    let mut remotes: Vec<_> = ids.iter().map(|c| c.remote.as_str()).collect();
    remotes.sort_unstable();
    assert_eq!(
        remotes,
        vec![ALICE, BOB, "chat123"],
        "the empty chat row of Bob too"
    );
}

#[tokio::test]
async fn attachments_are_only_offered_from_the_messages_library() {
    let f = Fixture::new().await;
    let outside = f.dir.path().join("outside.jpg");
    std::fs::write(&outside, b"jpg").unwrap();
    f.message(
        1,
        Row {
            has_attachments: true,
            ..Row::incoming(1, "A1", "", 1_000)
        },
    )
    .await;
    f.attachment(1, 1, Some(outside.to_str().unwrap()), Some("image/jpeg"))
        .await;
    f.attachment(
        1,
        2,
        Some("~/Library/Messages/Attachments/zz/missing.heic"),
        None,
    )
    .await;
    f.attachment(1, 3, None, None).await;
    let atts = load_attachments(&f.writer, &f.ctx.media_dir, "imessage:x:A1", 1)
        .await
        .unwrap();
    assert_eq!(atts.len(), 3);
    assert_eq!(atts[0].id, "imessage:x:A1:a0");
    assert_eq!(atts[0].mime, "image/jpeg");
    assert!(
        atts[0].local_path.is_none(),
        "exists, but outside ~/Library/Messages"
    );
    assert!(atts[0].remote_ref.is_none());
    assert!(atts[1].local_path.is_none(), "inside, but missing");
    assert!(atts[1].remote_ref.is_none());
    assert_eq!(atts[1].mime, "image/heic");
    assert_eq!(atts[1].filename.as_deref(), Some("photo.heic"));
    assert_eq!(atts[2].id, "imessage:x:A1:a2");
    assert!(atts[2].local_path.is_none());
    assert!(
        load_attachments(&f.writer, &f.ctx.media_dir, "imessage:x:A1", 99)
            .await
            .unwrap()
            .is_empty()
    );
}

#[test]
fn messages_app_paths_are_the_only_trusted_attachment_locations() {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let library = base.join("Messages");
    std::fs::create_dir_all(&library).unwrap();
    let inside = library.join("x.jpg");
    let outside = base.join("x.jpg");
    std::fs::write(&inside, b"x").unwrap();
    std::fs::write(&outside, b"x").unwrap();
    assert!(is_inside(&inside, &library));
    assert!(!is_inside(&outside, &library));
    assert!(
        !is_inside(&library.join("../x.jpg"), &library),
        "resolved first"
    );
    assert!(!is_inside(&library.join("missing.jpg"), &library));
}
