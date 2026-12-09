//! Sends, reactions, votes, edits, deletes and read receipts against a fake network, and media.

use super::*;

#[test]
fn read_receipts_group_by_sender_and_sync_only_acis() {
    let pni = format!("PNI:{BOB}");
    let by_sender = receipts_by_sender(&[
        receipt(UUID, 1_600),
        receipt(ME, 1_650),
        receipt(UUID, 1_700),
        receipt(&pni, 1_800),
    ]);
    assert_eq!(by_sender[UUID], [1_600, 1_700]);
    assert_eq!(by_sender[&pni], [1_800]);
    assert!(!by_sender.contains_key(ME), "own messages need no receipt");

    let reads = read_syncs(&by_sender);
    assert_eq!(reads.len(), 2, "the PNI sender is left out");
    assert!(reads.iter().all(|r| r.sender_aci.as_deref() == Some(UUID)));
    assert_eq!(
        reads[0].sender_aci_binary.as_deref(),
        Some(uuid(UUID).as_bytes().as_slice())
    );
    assert_eq!(
        reads.iter().map(|r| r.timestamp).collect::<Vec<_>>(),
        [Some(1_600), Some(1_700)]
    );
}

#[test]
fn a_read_receipt_names_the_sent_time_of_the_id_not_the_stored_time() {
    let clamped = crate::model::Receipt {
        ts: 1_000,
        ..receipt(UUID, 9_000_000_000_000)
    };
    let odd_id = crate::model::Receipt {
        message_id: "signal:x:not-a-time".into(),
        ..receipt(UUID, 1_700)
    };
    let by_sender = receipts_by_sender(&[clamped, odd_id]);
    assert_eq!(by_sender[UUID], [9_000_000_000_000, 1_700]);
}

#[test]
fn outgoing_texts_and_their_echo() {
    let quote = quote_of(Some(&format!("signal:{UUID}:1600")));
    let ap = AttachmentPointer {
        content_type: Some("image/png".into()),
        ..Default::default()
    };
    let dm = text_message("hi", &[], vec![ap.clone()], 1_700, quote.clone(), None);
    assert_eq!(dm.body.as_deref(), Some("hi"));
    assert_eq!(
        (dm.timestamp, dm.quote, dm.attachments.len()),
        (Some(1_700), quote, 1)
    );
    assert!(
        text_message("", &[], Vec::new(), 1_700, None, None)
            .body
            .is_none(),
        "an empty caption is no body"
    );

    let conv = ConvId::new("signal", UUID);
    let reply_to = Some(format!("signal:{UUID}:1600"));
    let echo = sent_echo("signal", &conv, 1_700, "hi".into(), reply_to.clone(), &[ap]);
    let m = message(&echo);
    assert_eq!(m.id, format!("signal:{UUID}:1700"));
    assert_eq!(
        (m.from_me, m.ts, m.reply_to.clone()),
        (true, 1_700, reply_to)
    );
    assert_eq!(m.attachments[0].id, format!("signal:{UUID}:1700:a0"));
    assert_eq!(m.attachments[0].mime, "image/png");
}

#[test]
fn own_edits_and_deletes_echo_as_incoming_ones_would() {
    let (ctx, _rx, _dir) = context();
    let conv = ConvId::new("signal", UUID);
    let edit = edit_of(1_600, "fixed", &[], 1_900, None);
    let events = edit_echo(&ctx, own(), &conv, 1_600, 1_900, &edit, "fixed".into());
    let m = message(&events[0]);
    assert_eq!(m.id, format!("signal:{UUID}:1600"));
    assert_eq!(
        (m.body.as_str(), m.edited_at, m.from_me),
        ("fixed", Some(1_900), true)
    );
    assert_eq!((m.sender.as_str(), m.sender_id.as_str()), (ME, ME));
    let empty = EditMessage::default();
    assert!(edit_echo(&ctx, own(), &conv, 1_600, 1_900, &empty, String::new()).is_empty());

    let id = format!("signal:{UUID}:1600");
    let tombstone = Event::own_tombstone(conv.clone(), id.clone(), 1_600);
    let m = message(&tombstone);
    assert_eq!(
        (m.id.as_str(), m.kind, m.ts),
        (id.as_str(), MsgKind::Deleted, 1_600)
    );
    assert_eq!((m.conv.clone(), m.from_me), (conv, true));
}

#[tokio::test]
async fn group_sends_carry_the_stored_revision() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path()).await;
    assert!(
        group_context(manager.store(), &Thread::Contact(aci(UUID)))
            .await
            .is_none()
    );
    let unknown = group_context(manager.store(), &Thread::Group(GROUP_KEY))
        .await
        .unwrap();
    assert_eq!(unknown.master_key.as_deref(), Some(GROUP_KEY.as_slice()));
    assert_eq!(unknown.revision, Some(0), "not synced yet");
    manager
        .store()
        .save_group(GROUP_KEY, group("Climbing", "", &[UUID]))
        .await
        .unwrap();
    let known = group_context(manager.store(), &Thread::Group(GROUP_KEY))
        .await
        .unwrap();
    assert_eq!(known.revision, Some(4));
}

/// A mention of `name` (an `id`) at the byte offset `at`.
fn mention(at: usize, id: &str, name: &str) -> Mention {
    Mention {
        at,
        member: crate::model::Member::new(id, name),
    }
}

/// The start and the binary ACI of each mention range. Each range covers one U+FFFC.
fn ranges_of(dm: &DataMessage) -> Vec<(u32, Vec<u8>)> {
    use presage::libsignal_service::proto::body_range::AssociatedValue;
    dm.body_ranges
        .iter()
        .map(|r| {
            assert_eq!(r.length, Some(1));
            let Some(AssociatedValue::MentionAciBinary(aci)) = &r.associated_value else {
                panic!("{r:?}")
            };
            (r.start.unwrap(), aci.clone())
        })
        .collect()
}

#[test]
fn mentions_become_object_characters_with_utf16_ranges() {
    let anna = uuid(UUID).as_bytes().to_vec();
    let bob = uuid(BOB).as_bytes().to_vec();
    // The emoji is two UTF-16 units and four bytes.
    let body = "😀 @Anna and @Bob, @Bea!";
    let mentions = [
        mention(5, UUID, "Anna"),
        mention(15, BOB, "Bob"),
        mention(21, "not-a-service-id", "Bea"),
    ];
    let dm = text_message(body, &mentions, Vec::new(), 1_700, None, None);
    assert_eq!(dm.body.as_deref(), Some("😀 \u{FFFC} and \u{FFFC}, @Bea!"));
    assert_eq!(ranges_of(&dm), [(3, anna), (9, bob)]);
    assert_eq!(dm.required_protocol_version, Some(6), "MENTIONS");

    let pni = format!("PNI:{BOB}");
    let stale = [mention(0, UUID, "Bob"), mention(5, &pni, "Bob")];
    let dm = text_message("@Ann @Bob", &stale, Vec::new(), 1_700, None, None);
    assert_eq!(
        dm.body.as_deref(),
        Some("@Ann @Bob"),
        "no name match, no ACI"
    );
    assert!(dm.body_ranges.is_empty() && dm.required_protocol_version.is_none());
}

#[tokio::test]
async fn a_mention_goes_out_as_a_range_and_echoes_as_text() {
    let (ctx, mut rx, dir) = context();
    let mut wire = Wire::new(dir.path()).await;
    let conv = ConvId::new("signal", UUID);
    let text = SendText {
        mentions: vec![mention(3, BOB, "Bob")],
        ..SendText::new(conv, "hi @Bob")
    };
    commands::send(&mut wire, &ctx, text, Vec::new())
        .await
        .unwrap();
    let (ContentBody::DataMessage(dm), _) = wire.single(UUID) else {
        panic!("{:?}", wire.sent)
    };
    assert_eq!(dm.body.as_deref(), Some("hi \u{FFFC}"));
    assert_eq!(ranges_of(dm), [(3, uuid(BOB).as_bytes().to_vec())]);
    let events = drain_events(&mut rx);
    assert_eq!(
        message(&events[0]).body,
        "hi @Bob",
        "the store keeps the name"
    );
}

#[tokio::test]
async fn texts_go_to_the_contact_and_echo_under_the_sent_timestamp() {
    let (ctx, mut rx, dir) = context();
    let mut wire = Wire::new(dir.path()).await;
    let conv = ConvId::new("signal", UUID);
    let reply_to = Some(format!("signal:{UUID}:1600"));
    // The outbox's key is the sent timestamp, so a retry is the same message to Signal.
    let text = SendText {
        reply_to: reply_to.clone(),
        key: 1_700_000_000_123,
        ..SendText::new(conv.clone(), "hi")
    };
    commands::send(&mut wire, &ctx, text, Vec::new())
        .await
        .unwrap();
    let (ContentBody::DataMessage(dm), ts) = wire.single(UUID) else {
        panic!("{:?}", wire.sent)
    };
    assert_eq!(ts, 1_700_000_000_123, "the key names the message");
    assert!(send::sent_at(0) >= ts, "no key: now");
    assert_eq!((dm.body.as_deref(), dm.timestamp), (Some("hi"), Some(ts)));

    assert_eq!(dm.quote.as_ref().and_then(|q| q.id), Some(1_600));
    assert!(dm.group_v2.is_none());
    let events = drain_events(&mut rx);
    let m = message(&events[0]);
    assert_eq!(m.id, format!("signal:{UUID}:{ts}"));
    assert_eq!((m.from_me, m.reply_to.clone()), (true, reply_to));

    wire.fail = true;
    let again = SendText::new(conv.clone(), "again");
    let err = commands::send(&mut wire, &ctx, again, Vec::new()).await;
    assert!(
        err.is_err() && !is_permanent(&err.unwrap_err()),
        "retried by the outbox"
    );
    assert!(
        drain_events(&mut rx).is_empty(),
        "no echo for a failed send"
    );
}

#[tokio::test]
async fn sends_to_a_malformed_conversation_are_not_retried() {
    let (ctx, mut rx, dir) = context();
    let mut wire = Wire::new(dir.path()).await;
    let conv = ConvId::new("signal", "not a thread");
    let err = commands::send(
        &mut wire,
        &ctx,
        SendText::new(conv.clone(), "hi"),
        Vec::new(),
    )
    .await
    .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    // The file does not exist. An upload fails with a transient I/O error, so the chat check
    // comes first.
    let missing = dir.path().join("missing.jpg");
    let file = SendFile {
        path: missing,
        ..SendFile::new(conv, "")
    };
    let err = commands::send_file(&mut wire, &ctx, file)
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "checked before the upload: {err:#}");
    assert!(wire.sent.is_empty() && drain_events(&mut rx).is_empty());
}

#[tokio::test]
async fn group_texts_and_files_carry_the_group_context() {
    let (ctx, mut rx, dir) = context();
    let mut wire = Wire::new(dir.path()).await;
    wire.store
        .save_group(GROUP_KEY, group("Climbing", "", &[UUID]))
        .await
        .unwrap();
    let remote = format!("g:{}", hex::encode(GROUP_KEY));
    let conv = ConvId::new("signal", remote.as_str());
    let file = dir.path().join("cat.jpg");
    std::fs::write(&file, b"meow").unwrap();
    let file = SendFile {
        path: file,
        caption: Some("look".into()),
        ..SendFile::new(conv, "")
    };
    commands::send_file(&mut wire, &ctx, file).await.unwrap();
    let (ContentBody::DataMessage(dm), ts) = wire.single(&remote) else {
        panic!("{:?}", wire.sent)
    };
    let group_v2 = dm.group_v2.as_ref().unwrap();
    assert_eq!(
        (group_v2.master_key.as_deref(), group_v2.revision),
        (Some(GROUP_KEY.as_slice()), Some(4))
    );
    assert_eq!(dm.body.as_deref(), Some("look"));
    assert_eq!(dm.attachments[0].file_name.as_deref(), Some("cat.jpg"));
    let events = drain_events(&mut rx);
    let m = message(&events[0]);
    assert_eq!(m.id, format!("signal:{remote}:{ts}"));
    assert_eq!(m.attachments[0].mime, "image/jpeg");
}

#[tokio::test]
async fn reactions_edits_and_deletes_are_sent_and_echoed() {
    let (ctx, mut rx, dir) = context();
    let mut wire = Wire::new(dir.path()).await;
    let alice = Thread::Contact(aci(UUID));
    wire.store
        .save_message(&alice, data(UUID, 1_600, text("hi")))
        .await
        .unwrap();
    let conv = ConvId::new("signal", UUID);
    let id = format!("signal:{UUID}:1600");

    let reaction = React {
        conv: conv.clone(),
        message_id: id.clone(),
        sender_id: UUID.into(),
        emoji: "👍".into(),
        remove: false,
    };
    commands::react(&mut wire, &ctx, own(), reaction)
        .await
        .unwrap();
    let (ContentBody::DataMessage(dm), ts) = wire.single(UUID) else {
        panic!("{:?}", wire.sent)
    };
    let reaction = dm.reaction.as_ref().unwrap();
    assert_eq!(
        reaction.target_author_aci.as_deref(),
        Some(UUID),
        "Alice wrote it"
    );
    let events = drain_events(&mut rx);
    assert!(
        matches!(&events[..], [Event::Reaction { reaction, removed: false, .. }]
            if reaction.ts == stored_ts(ts) && reaction.sender == ME),
        "{events:?}"
    );

    wire.sent.clear();
    commands::edit(
        &mut wire,
        &ctx,
        own(),
        conv.clone(),
        id.clone(),
        "fixed @Bob".into(),
        &[mention(6, BOB, "Bob")],
    )
    .await
    .unwrap();
    let (ContentBody::EditMessage(edit), ts) = wire.single(UUID) else {
        panic!("{:?}", wire.sent)
    };
    assert_eq!(edit.target_sent_timestamp, Some(1_600));
    let edited = edit.data_message.as_ref().unwrap();
    assert_eq!(edited.body.as_deref(), Some("fixed \u{FFFC}"));
    assert_eq!(
        ranges_of(edited),
        [(6, uuid(BOB).as_bytes().to_vec())],
        "an edit keeps the mention"
    );
    let events = drain_events(&mut rx);
    let m = message(&events[0]);
    assert_eq!(
        (m.body.as_str(), m.edited_at),
        ("fixed @Bob", Some(stored_ts(ts)))
    );

    wire.sent.clear();
    commands::delete(&mut wire, &ctx, conv, id.clone())
        .await
        .unwrap();
    let (ContentBody::DataMessage(dm), _) = wire.single(UUID) else {
        panic!("{:?}", wire.sent)
    };
    assert_eq!(dm.delete.unwrap().target_sent_timestamp, Some(1_600));
    let events = drain_events(&mut rx);
    assert_eq!(
        (message(&events[0]).id.clone(), message(&events[0]).kind),
        (id, MsgKind::Deleted)
    );
}

#[tokio::test]
async fn reactions_on_messages_outside_the_presage_store_name_the_stored_author() {
    let (ctx, mut rx, dir) = context();
    let mut wire = Wire::new(dir.path()).await;
    let conv = ConvId::new("signal", UUID);
    let reaction = |sender_id: &str| React {
        conv: conv.clone(),
        message_id: format!("signal:{UUID}:1700"),
        sender_id: sender_id.into(),
        emoji: "👍".into(),
        remove: false,
    };

    // A message from before a new link: the daemon names the author, `ME` for ours.
    for (sender_id, author) in [(BOB, BOB), (ME, OWN)] {
        wire.sent.clear();
        commands::react(&mut wire, &ctx, own(), reaction(sender_id))
            .await
            .unwrap();
        let (ContentBody::DataMessage(dm), _) = wire.single(UUID) else {
            panic!("{:?}", wire.sent)
        };
        let sent = dm.reaction.as_ref().unwrap();
        assert_eq!(sent.target_author_aci.as_deref(), Some(author));
        assert_eq!(
            sent.target_author_aci_binary.as_deref(),
            Some(uuid(author).as_bytes().as_slice())
        );
        assert_eq!(sent.target_sent_timestamp, Some(1_700));
    }
    assert_eq!(drain_events(&mut rx).len(), 2, "both reactions echo");

    let err = commands::react(&mut wire, &ctx, own(), reaction("nobody"))
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
}

#[tokio::test]
async fn votes_carry_the_poll_protocol_and_echo_under_me() {
    let (ctx, mut rx, dir) = context();
    let mut wire = Wire::new(dir.path()).await;
    let alice = Thread::Contact(aci(UUID));
    wire.store
        .save_message(&alice, data(UUID, 1_600, poll("Lunch?")))
        .await
        .unwrap();
    let conv = ConvId::new("signal", UUID);
    let vote = |target: u64, sender_id: &str| Vote {
        conv: conv.clone(),
        message_id: format!("signal:{UUID}:{target}"),
        sender_id: sender_id.into(),
        options: vec![0, 1],
        count: 3,
    };

    commands::vote(&mut wire, &ctx, own(), vote(1_600, ME))
        .await
        .unwrap();
    let (ContentBody::DataMessage(dm), ts) = wire.single(UUID) else {
        panic!("{:?}", wire.sent)
    };
    let sent = dm.poll_vote.as_ref().unwrap();
    assert_eq!(
        sent.parse_target_author_aci(),
        Some(Aci::from(uuid(UUID))),
        "the store names Alice"
    );
    assert_eq!(
        (sent.target_sent_timestamp, &sent.option_indexes[..]),
        (Some(1_600), &[0, 1][..])
    );
    assert_eq!(sent.vote_count, Some(3));
    assert_eq!(dm.required_protocol_version, Some(8), "POLLS");
    let events = drain_events(&mut rx);
    let [
        Event::PollVote {
            message_id,
            vote: echo,
            ..
        },
    ] = &events[..]
    else {
        panic!("{events:?}")
    };
    assert_eq!(message_id, &format!("signal:{UUID}:1600"));
    assert_eq!(
        (
            echo.sender_id.as_str(),
            &echo.options[..],
            echo.count,
            echo.ts
        ),
        (ME, &[0, 1][..], 3, stored_ts(ts))
    );

    // A poll that is not in the presage store (sent before a new link): the daemon names the author.
    for (sender_id, author) in [(BOB, BOB), (ME, OWN)] {
        wire.sent.clear();
        commands::vote(&mut wire, &ctx, own(), vote(1_700, sender_id))
            .await
            .unwrap();
        let (ContentBody::DataMessage(dm), _) = wire.single(UUID) else {
            panic!("{:?}", wire.sent)
        };
        let sent = dm.poll_vote.as_ref().unwrap();
        assert_eq!(
            sent.parse_target_author_aci(),
            Some(Aci::from(uuid(author)))
        );
    }
    let err = commands::vote(&mut wire, &ctx, own(), vote(1_700, "nobody"))
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
}

#[tokio::test]
async fn read_receipts_go_to_each_sender_and_a_read_sync_to_our_devices() {
    let dir = tempfile::tempdir().unwrap();
    let mut wire = Wire::new(dir.path()).await;
    let pni = format!("PNI:{BOB}");
    let receipts = vec![
        receipt(UUID, 1_600),
        receipt(UUID, 1_700),
        receipt(&pni, 1_800),
        receipt(ME, 1_900),
    ];
    send::send_read_receipts(&mut wire, own(), receipts.clone(), true)
        .await
        .unwrap();
    let recipients: Vec<&str> = wire.sent.iter().map(|(to, _, _)| to.as_str()).collect();
    assert_eq!(recipients, [pni.as_str(), UUID, OWN]);
    let ContentBody::ReceiptMessage(sent) = &wire.sent[1].1 else {
        panic!("{:?}", wire.sent)
    };
    assert_eq!(sent.timestamp, [1_600, 1_700]);
    assert_eq!(sent.r#type, Some(receipt_message::Type::Read as i32));
    let ContentBody::SynchronizeMessage(sync) = &wire.sent[2].1 else {
        panic!("{:?}", wire.sent)
    };
    assert_eq!(sync.read.len(), 2, "PNI senders are not synced");

    wire.sent.clear();
    let only_own = vec![receipt(ME, 1_900)];
    send::send_read_receipts(&mut wire, own(), only_own, true)
        .await
        .unwrap();
    assert!(wire.sent.is_empty(), "nothing to tell anyone");

    wire.fail = true;
    assert!(
        send::send_read_receipts(&mut wire, own(), receipts, true)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn our_devices_get_the_read_sync_even_without_receipts_or_after_a_failed_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut wire = Wire::new(dir.path()).await;
    let receipts = vec![receipt(BOB, 1_500), receipt(UUID, 1_600)];
    send::send_read_receipts(&mut wire, own(), receipts.clone(), false)
        .await
        .unwrap();
    let ContentBody::SynchronizeMessage(sync) = wire.single(OWN).0 else {
        panic!("{:?}", wire.sent)
    };
    assert_eq!(
        sync.read.len(),
        2,
        "no receipts, but the sync still goes out"
    );

    wire.sent.clear();
    wire.fail_to = Some(BOB.to_owned());
    let err = send::send_read_receipts(&mut wire, own(), receipts, true)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("1 read receipt"), "{err:#}");
    let recipients: Vec<&str> = wire.sent.iter().map(|(to, _, _)| to.as_str()).collect();
    assert_eq!(
        recipients,
        [UUID, OWN],
        "the other sender and the sync still go out"
    );
}

#[tokio::test]
async fn an_unregistered_sender_is_named_for_good_once_the_rest_went_out() {
    let dir = tempfile::tempdir().unwrap();
    let mut wire = Wire::new(dir.path()).await;
    let receipts = vec![receipt(BOB, 1_500), receipt(UUID, 1_600)];
    wire.refuse_to = Some(BOB.to_owned());
    let err = send::send_read_receipts(&mut wire, own(), receipts.clone(), true)
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "retrying cannot reach {BOB}: {err:#}");
    assert_eq!(
        err.to_string(),
        "read receipts refused by the recipient",
        "no uuid in the user-facing text"
    );
    let recipients: Vec<&str> = wire.sent.iter().map(|(to, _, _)| to.as_str()).collect();
    assert_eq!(
        recipients,
        [UUID, OWN],
        "the other sender and the sync went out"
    );

    // A transient failure next to the refusal keeps the whole range owed.
    wire.sent.clear();
    wire.fail_to = Some(UUID.to_owned());
    let err = send::send_read_receipts(&mut wire, own(), receipts, true)
        .await
        .unwrap_err();
    assert!(!is_permanent(&err), "{err:#}");
}

#[tokio::test]
async fn a_sender_that_is_no_service_id_gets_no_receipt_but_the_sync_goes_out() {
    let dir = tempfile::tempdir().unwrap();
    let mut wire = Wire::new(dir.path()).await;
    let receipts = vec![receipt("not a service id", 1_500), receipt(UUID, 1_600)];
    send::send_read_receipts(&mut wire, own(), receipts, true)
        .await
        .expect("an unparsable sender is skipped");
    let recipients: Vec<&str> = wire.sent.iter().map(|(to, _, _)| to.as_str()).collect();
    assert_eq!(recipients, [UUID, OWN], "one receipt, then the read sync");
}

// --- media ---

#[tokio::test]
async fn attachments_are_kept_as_pointers_and_saved_under_their_media_path() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let big = AttachmentPointer {
        content_type: Some("video/mp4".into()),
        file_name: Some("clip.mp4".into()),
        size: Some(50 * 1024 * 1024),
        ..Default::default()
    };
    let id = format!("signal:{UUID}:1700");
    let att = attachment(&manager, &ctx, &id, 0, &big, false).await;
    assert!(att.local_path.is_none(), "the import fetches nothing");
    assert_eq!(att.id, format!("{id}:a0"));
    let small = AttachmentPointer {
        size: Some(10),
        ..Default::default()
    };
    let failed = attachment(&manager, &ctx, &id, 1, &small, true).await;
    assert!(
        failed.local_path.is_none(),
        "a pointer without digest fails before any download and stays fetchable later"
    );

    let path = save(&ctx, &big, &id, 0, b"movie").await.unwrap();
    assert!(path.starts_with(&ctx.media_dir));
    assert_eq!(path.extension().unwrap(), "mp4");
    assert_eq!(std::fs::read(&path).unwrap(), b"movie");
    let again = attachment(&manager, &ctx, &id, 0, &big, false).await;
    assert_eq!(
        again.local_path.as_deref(),
        Some(path.as_path()),
        "the next import takes the cached file and fetches nothing"
    );

    let (ap, message, index) = pointer_of(&att).unwrap();
    assert_eq!((ap, message, index), (big, id.as_str(), 0));
}

#[tokio::test]
async fn a_file_above_the_signal_limit_is_refused_for_good_before_the_read() {
    let (_ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let path = dir.path().join("huge.mov");
    std::fs::File::create(&path)
        .unwrap()
        .set_len(media::MAX_UPLOAD + 1)
        .unwrap();
    let err = media::upload(&manager, &path, false).await.unwrap_err();
    assert!(
        is_permanent(&err) && err.to_string().contains("larger than Signal's limit"),
        "{err:#}"
    );
}

#[tokio::test]
async fn a_cached_long_text_needs_no_fetch() {
    let (ctx, _rx, dir) = context();
    let manager = manager(dir.path()).await;
    let pointer = AttachmentPointer {
        content_type: Some("text/x-signal-plain".into()),
        size: Some(10),
        ..Default::default()
    };
    let id = format!("signal:{UUID}:1700");
    assert_eq!(
        long_text(&manager, &ctx, &id, 1, &pointer, true).await,
        None,
        "a pointer without digest fails before any download"
    );
    save(&ctx, &pointer, &id, 1, b"the full text")
        .await
        .unwrap();
    assert_eq!(
        long_text(&manager, &ctx, &id, 1, &pointer, false)
            .await
            .as_deref(),
        Some("the full text")
    );
}

#[test]
fn attachments_without_a_usable_pointer_cannot_be_downloaded() {
    let mut att = Attachment::new("signal:x:1:a2".into(), "image/png");
    let err = pointer_of(&att).unwrap_err();
    assert!(err.to_string().contains("no remote reference"), "{err:#}");
    att.remote_ref = Some("not base64!".into());
    pointer_of(&att).unwrap_err();
    att.remote_ref = Some(BASE64_STANDARD.encode([0xffu8, 0xff]));
    assert!(pointer_of(&att).is_err(), "not a pointer");
    att.remote_ref = Some(BASE64_STANDARD.encode(AttachmentPointer::default().encode_to_vec()));
    assert_eq!(pointer_of(&att).unwrap().2, 2);
    att.id = "no index".into();
    let err = pointer_of(&att).unwrap_err();
    assert!(err.to_string().contains("bad attachment id"), "{err:#}");
}

#[test]
fn uploads_describe_the_file() {
    let spec = spec_for(Path::new("/tmp/cat.jpg"), 1_234, false);
    assert_eq!(spec.content_type, "image/jpeg");
    assert_eq!(spec.length, 1_234);
    assert_eq!(spec.file_name.as_deref(), Some("cat.jpg"));
    assert_eq!(spec.voice_note, None);
}

#[test]
fn voice_notes_carry_the_flag_and_the_aac_type() {
    let spec = spec_for(Path::new("/tmp/voice.m4a"), 99, true);
    assert_eq!(spec.voice_note, Some(true));
    assert_eq!(spec.content_type, VOICE_MIME);
    assert_eq!(spec.file_name, None, "no name next to the player");
}

/// The first box of an M4A file, and an Ogg Opus page: what the two recorders write first.
const M4A_HEAD: &[u8] = b"\x00\x00\x00\x20ftypM4A \x00\x00\x00\x00";
const OGG_HEAD: &[u8] = b"OggS\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x13OpusHead";

#[tokio::test]
async fn voice_sends_flag_only_an_m4a_recording() {
    let (ctx, mut rx, dir) = context();
    let mut wire = Wire::new(dir.path()).await;
    let conv = ConvId::new("signal", UUID);
    for (name, head, flag) in [
        (
            "voice.m4a",
            M4A_HEAD,
            Some(attachment_pointer::Flags::VoiceMessage as u32),
        ),
        ("voice.ogg", OGG_HEAD, None),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, head).unwrap();
        let file = SendFile {
            path,
            voice: true,
            ..SendFile::new(conv.clone(), "")
        };
        commands::send_file(&mut wire, &ctx, file).await.unwrap();
        let (_, body, _) = wire.sent.pop().unwrap();
        let ContentBody::DataMessage(dm) = body else {
            panic!("{body:?}")
        };
        assert_eq!(dm.attachments[0].flags, flag, "{name}");
        let events = drain_events(&mut rx);
        let audio = flag.map_or("audio/ogg", |_| VOICE_MIME);
        assert_eq!(message(&events[0]).attachments[0].mime, audio, "{name}");
    }
}

#[test]
fn the_voice_echo_carries_the_duration() {
    let conv = ConvId::new("signal", UUID);
    let ap = AttachmentPointer {
        content_type: Some(VOICE_MIME.into()),
        ..Default::default()
    };
    let echo = || {
        sent_echo(
            "signal",
            &conv,
            1_700,
            String::new(),
            None,
            std::slice::from_ref(&ap),
        )
    };
    let voice = VoiceInfo {
        duration_ms: 7_250,
        samples: Vec::new(),
    };
    let durations = |event: &Event| message(event).attachments[0].duration_ms;
    assert_eq!(durations(&with_duration(echo(), Some(&voice))), Some(7_250));
    assert_eq!(durations(&with_duration(echo(), None)), None);
    let unknown = VoiceInfo::default();
    assert_eq!(durations(&with_duration(echo(), Some(&unknown))), None);
}
