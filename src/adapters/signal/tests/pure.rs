//! The pure parts: ids, profile names, and the conversion of single messages.

use super::*;

#[test]
fn our_identity_is_the_aci_and_a_known_pni() {
    use presage::libsignal_service::push_service::ServiceIds;
    let aci = Uuid::parse_str(UUID).unwrap();
    let pni = Uuid::parse_str(BOB).unwrap();
    let ids = |pni| match identity(&ServiceIds { aci, pni }) {
        Event::Identity { ids } => ids,
        other => panic!("{other:?}"),
    };
    assert_eq!(ids(Uuid::nil()), [UUID.to_owned()], "no PNI yet");
    assert_eq!(ids(pni), [UUID.to_owned(), format!("PNI:{BOB}")]);
}

#[test]
fn read_sender_prefers_binary_and_falls_back_to_string() {
    let uuid = Uuid::parse_str(UUID).unwrap();
    let binary = Read {
        sender_aci_binary: Some(uuid.as_bytes().to_vec()),
        timestamp: Some(5),
        ..Default::default()
    };
    assert_eq!(
        read_sender(&binary).map(ServiceId::raw_uuid),
        Some(uuid),
        "binary-only entries (current apps)"
    );
    let string = Read {
        sender_aci: Some(uuid.to_string()),
        timestamp: Some(5),
        ..Default::default()
    };
    assert_eq!(
        read_sender(&string).map(ServiceId::raw_uuid),
        Some(uuid),
        "string-only entries (older apps)"
    );
    let neither = Read {
        timestamp: Some(5),
        ..Default::default()
    };
    assert!(read_sender(&neither).is_none());
    let garbage = Read {
        sender_aci_binary: Some(vec![1, 2, 3]),
        sender_aci: Some(uuid.to_string()),
        ..Default::default()
    };
    assert_eq!(
        read_sender(&garbage).map(ServiceId::raw_uuid),
        Some(uuid),
        "bad binary falls back to string"
    );
}

#[test]
fn thread_remote_round_trips_contacts_and_groups() {
    let contact = Thread::Contact(ServiceId::Aci(Uuid::parse_str(UUID).unwrap().into()));
    let remote = thread_remote(&contact);
    assert_eq!(remote, UUID, "contacts use the plain ACI");
    assert_eq!(parse_remote(&remote).unwrap(), contact);

    let key = [7u8; 32];
    let group = Thread::Group(key);
    let remote = thread_remote(&group);
    assert_eq!(remote, format!("g:{}", "07".repeat(32)));
    assert_eq!(parse_remote(&remote).unwrap(), group);

    assert!(parse_remote("g:abc").is_err(), "short group key");
    parse_remote("not an id").unwrap_err();
}

#[test]
fn message_ids_are_account_remote_timestamp() {
    assert_eq!(
        message_id("signal", UUID, 1_791_213_486_954_u64),
        format!("signal:{UUID}:1791213486954")
    );
}

#[test]
fn group_message_ids_keep_their_timestamp_behind_the_extra_colon() {
    let remote = thread_remote(&Thread::Group([7u8; 32]));
    let id = message_id("signal", &remote, 1_791_213_486_954_u64);
    assert_eq!(id.matches(':').count(), 3, "account, g, key, timestamp");
    assert_eq!(common::network_id(&id), Some("1791213486954"));
    let attachment = common::attachment_id(&id, 1);
    assert_eq!(attachment.matches(':').count(), 4);
    assert_eq!(
        attachment.rsplit_once(":a").map(|(m, _)| m),
        Some(id.as_str())
    );
}

#[test]
fn placeholder_titles_are_recognised() {
    assert!(is_placeholder("(group)"));
    assert!(is_placeholder("group 8d1d50"));
    assert!(is_placeholder(&short_id(UUID)), "truncated ids");
    assert!(!is_placeholder("Alice Example"));
    assert!(
        !is_placeholder("Long Example Group Name…"),
        "long titles ending in … are real"
    );
    assert_eq!(short_id(UUID), "a8184d6c…");
    assert_eq!(short_id("ab"), "ab…");
}

#[test]
fn profile_names_join_given_and_family() {
    let profile = |given: &str, family: Option<&str>| Profile {
        name: Some(ProfileName {
            given_name: given.to_owned(),
            family_name: family.map(str::to_owned),
        }),
        ..Default::default()
    };
    assert_eq!(
        profile_name(&profile("Ada", Some("Lovelace"))).as_deref(),
        Some("Ada Lovelace")
    );
    assert_eq!(
        profile_name(&profile("Ada", Some("  "))).as_deref(),
        Some("Ada"),
        "blank family name is dropped"
    );
    assert_eq!(
        profile_name(&profile("  ", None)),
        None,
        "blank names count as none"
    );
    assert_eq!(profile_name(&Profile::default()), None);
}

#[test]
fn group_remotes_must_be_32_byte_hex() {
    assert!(parse_remote("g:zz").is_err(), "not hex");
    let err = parse_remote(&format!("g:{}", "ab".repeat(16))).unwrap_err();
    assert!(err.to_string().contains("got 16"), "{err:#}");
    parse_remote("").unwrap_err();
}

#[test]
fn pointers_become_attachments_and_round_trip_through_remote_ref() {
    let ap = AttachmentPointer {
        content_type: Some("image/jpeg".into()),
        file_name: Some("cat.jpg".into()),
        size: Some(1234),
        width: Some(640),
        height: Some(480),
        ..Default::default()
    };
    let att = from_pointer("signal:x:1:a0".into(), &ap);
    assert_eq!(att.id, "signal:x:1:a0");
    assert_eq!(att.mime, "image/jpeg");
    assert_eq!(att.filename.as_deref(), Some("cat.jpg"));
    assert_eq!(
        (att.size, att.width, att.height),
        (Some(1234), Some(640), Some(480))
    );
    assert!(att.local_path.is_none());
    let bytes = BASE64_STANDARD
        .decode(att.remote_ref.as_deref().unwrap())
        .unwrap();
    assert_eq!(AttachmentPointer::decode(bytes.as_slice()).unwrap(), ap);

    let bare = from_pointer("signal:x:1:a1".into(), &AttachmentPointer::default());
    assert_eq!(bare.mime, "application/octet-stream");
    assert!(bare.filename.is_none() && bare.size.is_none());
}

#[test]
fn the_gif_flag_of_a_pointer_marks_the_attachment_as_animated() {
    let gif = AttachmentPointer {
        content_type: Some("video/mp4".into()),
        flags: Some(
            attachment_pointer::Flags::Gif as u32 | attachment_pointer::Flags::Borderless as u32,
        ),
        ..Default::default()
    };
    assert!(from_pointer("signal:x:1:a0".into(), &gif).animated);
    let voice = AttachmentPointer {
        content_type: Some("audio/aac".into()),
        flags: Some(attachment_pointer::Flags::VoiceMessage as u32),
        ..Default::default()
    };
    assert!(!from_pointer("signal:x:1:a1".into(), &voice).animated);
}

#[test]
fn a_sticker_brings_its_picture_and_moves_when_its_type_always_moves() {
    let sticker = |content_type: Option<&str>| DataMessage {
        sticker: Some(data_message::Sticker {
            data: Some(AttachmentPointer {
                content_type: content_type.map(Into::into),
                size: Some(20),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let (ap, animated) = sticker_pointer(&sticker(None)).unwrap();
    assert_eq!(ap.content_type.as_deref(), Some("image/webp"));
    assert_eq!(ap.size, Some(20));
    assert!(!animated, "an animated WebP has the type of a still");
    for moving in ["image/apng", "image/gif"] {
        let (ap, animated) = sticker_pointer(&sticker(Some(moving))).unwrap();
        assert_eq!(ap.content_type.as_deref(), Some(moving));
        assert!(animated, "{moving}");
    }
    let without_data = DataMessage {
        sticker: Some(data_message::Sticker::default()),
        ..Default::default()
    };
    assert!(sticker_pointer(&without_data).is_none());
    assert!(sticker_pointer(&DataMessage::default()).is_none());
}

#[test]
fn the_long_text_attachment_is_found_by_its_type() {
    let long = |mime: &str| AttachmentPointer {
        content_type: Some(mime.into()),
        size: Some(3000),
        ..Default::default()
    };
    let photo = AttachmentPointer {
        content_type: Some("image/png".into()),
        ..Default::default()
    };
    let dm = DataMessage {
        body: Some("cut".into()),
        attachments: vec![photo.clone(), long("Text/X-Signal-Plain; charset=utf-8")],
        ..Default::default()
    };
    let (index, ap) = long_text_pointer(&dm).unwrap();
    assert_eq!(index, 1);
    assert_eq!(ap.size, Some(3000));
    let plain = DataMessage {
        attachments: vec![photo, long("text/plain")],
        ..Default::default()
    };
    assert!(
        long_text_pointer(&plain).is_none(),
        "a plain text file is a file"
    );
    assert!(long_text_pointer(&text("short")).is_none());
}

/// A message from Alice in her DM.
fn incoming<'a>(conv: &'a ConvId, sid: &'a ServiceId, from_me: bool) -> Incoming<'a> {
    Incoming {
        conv,
        remote: UUID,
        sent: 1_700,
        ts: 1_700,
        from_me,
        sender: if from_me { "me" } else { "Alice" },
        sender_sid: sid,
        live: false,
    }
}

#[test]
fn reactions_and_deletes_short_circuit_the_data_message() {
    let (ctx, _rx, _dir) = context();
    let conv = ConvId::new("signal", UUID);
    let sid = ServiceId::Aci(Uuid::parse_str(UUID).unwrap().into());
    let alice = incoming(&conv, &sid, false);

    let reaction = DataMessage {
        reaction: Some(data_message::Reaction {
            emoji: Some("🔥".into()),
            remove: Some(true),
            target_sent_timestamp: Some(1_600),
            ..Default::default()
        }),
        ..Default::default()
    };
    let events = reaction_or_tombstone(&ctx, alice, &reaction).unwrap();
    match &events[..] {
        [
            Event::Reaction {
                conv: c,
                message_id,
                reaction,
                removed,
            },
        ] => {
            assert_eq!(c, &conv);
            assert_eq!(message_id, &format!("signal:{UUID}:1600"));
            assert_eq!(
                (
                    reaction.emoji.as_str(),
                    reaction.sender.as_str(),
                    reaction.sender_id.as_str(),
                    reaction.ts
                ),
                ("🔥", "Alice", UUID, 1_700)
            );
            assert!(removed);
        }
        other => panic!("{other:?}"),
    }
    let mine = incoming(&conv, &sid, true);
    let events = reaction_or_tombstone(&ctx, mine, &reaction).unwrap();
    let [Event::Reaction { reaction, .. }] = &events[..] else {
        panic!("{events:?}")
    };
    assert_eq!(
        (reaction.sender.as_str(), reaction.sender_id.as_str()),
        (ME, ME),
        "our own reaction (a sync or a stored copy) agrees with the send echo"
    );
    let no_target = DataMessage {
        reaction: Some(data_message::Reaction::default()),
        ..Default::default()
    };
    assert!(
        reaction_or_tombstone(&ctx, alice, &no_target)
            .unwrap()
            .is_empty()
    );

    let delete = DataMessage {
        delete: Some(data_message::Delete {
            target_sent_timestamp: Some(1_500),
        }),
        ..Default::default()
    };
    let events = reaction_or_tombstone(&ctx, incoming(&conv, &sid, true), &delete).unwrap();
    match &events[..] {
        [Event::Message(m)] => {
            assert_eq!(m.id, format!("signal:{UUID}:1500"));
            assert_eq!((m.kind, m.ts, m.from_me), (MsgKind::Deleted, 1_500, true));
            assert_eq!(m.sender_id, "me", "own deletes carry ME");
            assert_eq!(m.delivery, Delivery::Sent);
        }
        other => panic!("{other:?}"),
    }
    let events = reaction_or_tombstone(&ctx, alice, &delete).unwrap();
    let Event::Message(m) = &events[0] else {
        panic!()
    };
    assert_eq!(
        (m.sender_id.as_str(), m.delivery.clone()),
        (UUID, Delivery::Delivered)
    );
    let no_target = DataMessage {
        delete: Some(data_message::Delete::default()),
        ..Default::default()
    };
    assert!(
        reaction_or_tombstone(&ctx, alice, &no_target)
            .unwrap()
            .is_empty(),
        "delete without target"
    );
    let text = DataMessage {
        body: Some("hi".into()),
        ..Default::default()
    };
    assert!(reaction_or_tombstone(&ctx, alice, &text).is_none());
}

#[test]
fn data_messages_are_classified_by_body_attachments_and_stickers() {
    let (ctx, _rx, _dir) = context();
    let text = DataMessage {
        body: Some("hi".into()),
        quote: Some(data_message::Quote {
            id: Some(1_234),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(!is_silent(&text));
    assert_eq!(kind_of(&text), MsgKind::Text);
    assert_eq!(
        quote_id(&ctx, UUID, &text).as_deref(),
        Some(format!("signal:{UUID}:1234").as_str())
    );

    let media = DataMessage {
        attachments: vec![AttachmentPointer::default()],
        ..Default::default()
    };
    assert!(!is_silent(&media));
    assert_eq!(kind_of(&media), MsgKind::Media);
    assert_eq!(quote_id(&ctx, UUID, &media), None);

    let sticker = DataMessage {
        sticker: Some(data_message::Sticker::default()),
        ..Default::default()
    };
    assert!(!is_silent(&sticker));
    assert_eq!(kind_of(&sticker), MsgKind::Sticker);
    let untitled_poll = poll("");
    assert!(
        !is_silent(&untitled_poll),
        "a poll shows without a question"
    );
    assert_eq!(kind_of(&untitled_poll), MsgKind::Poll);

    assert!(is_silent(&DataMessage::default()));
    let profile_key_only = DataMessage {
        body: Some(String::new()),
        profile_key: Some(vec![1, 2, 3]),
        ..Default::default()
    };
    assert!(is_silent(&profile_key_only));
}

#[test]
fn edits_address_the_original_and_carry_the_edit_time() {
    let (ctx, _rx, _dir) = context();
    let conv = ConvId::new("signal", UUID);
    let sid = ServiceId::Aci(Uuid::parse_str(UUID).unwrap().into());
    let dm = DataMessage {
        body: Some("corrected".into()),
        timestamp: Some(1_800),
        ..Default::default()
    };
    let body = dm.body.clone().unwrap();
    let events = edit_message(&ctx, incoming(&conv, &sid, false), 1_600, &dm, body);
    let [Event::Message(m)] = &events[..] else {
        panic!("{events:?}")
    };
    assert_eq!(m.id, format!("signal:{UUID}:1600"));
    assert_eq!(
        (m.ts, m.body.as_str(), m.edited_at),
        (1_600, "corrected", Some(1_800))
    );
    assert_eq!((m.sender.as_str(), m.sender_id.as_str()), ("Alice", UUID));
    assert_eq!(m.delivery, Delivery::Delivered);
    assert_eq!(m.kind, MsgKind::Text);
}

#[test]
fn an_edit_of_an_unknown_message_from_the_future_gets_a_clamped_time() {
    const DAY: u64 = 24 * 60 * 60 * 1000;
    let (ctx, _rx, _dir) = context();
    let conv = ConvId::new("signal", UUID);
    let sid = ServiceId::Aci(Uuid::parse_str(UUID).unwrap().into());
    let ahead = now_ts() + 365 * DAY;
    let dm = DataMessage {
        body: Some("corrected".into()),
        timestamp: Some(ahead),
        ..Default::default()
    };
    let body = dm.body.clone().unwrap();
    let events = edit_message(&ctx, incoming(&conv, &sid, false), ahead, &dm, body);
    let [Event::Message(m)] = &events[..] else {
        panic!("{events:?}")
    };
    // The id keeps the raw target, so a stored target still merges.
    assert_eq!(m.id, format!("signal:{UUID}:{ahead}"));
    assert!(m.ts <= stored_ts(now_ts() + DAY), "clamped: {}", m.ts);
    let edited_at = m.edited_at.unwrap();
    assert!(
        edited_at <= stored_ts(now_ts() + DAY),
        "clamped: {edited_at}"
    );
}

#[test]
fn quotes_use_the_network_id_of_the_replied_message() {
    assert_eq!(
        quote_of(Some(&format!("signal:{UUID}:1700"))).unwrap().id,
        Some(1_700)
    );
    let group = format!("signal:g:{}:1701", "07".repeat(32));
    assert_eq!(quote_of(Some(&group)).unwrap().id, Some(1_701));
    assert!(quote_of(None).is_none());
    assert!(quote_of(Some("signal:x:not-a-timestamp")).is_none());
}

#[test]
fn targets_are_the_network_id_of_our_message_id() {
    assert_eq!(
        target_timestamp(&format!("signal:{UUID}:1700")).unwrap(),
        1_700
    );
    let group = format!("signal:g:{}:1701", "07".repeat(32));
    assert_eq!(target_timestamp(&group).unwrap(), 1_701);
    for bad in ["signal:x:not-a-timestamp", "", "signal:x:-5"] {
        let err = target_timestamp(bad).unwrap_err();
        assert!(is_permanent(&err), "{bad:?} must not be retried");
        assert!(
            err.to_string().contains("not a Signal message id"),
            "{err:#}"
        );
    }
}

#[test]
fn reactions_name_the_target_author_in_both_forms() {
    let uuid = Uuid::parse_str(UUID).unwrap();
    let alice = ServiceId::Aci(uuid.into());
    let group = GroupContextV2 {
        master_key: Some(vec![7u8; 32]),
        revision: Some(3),
        ..Default::default()
    };
    let dm = reaction_of(1_600, &alice, "🔥", false, Some(group.clone()));
    let reaction = dm.reaction.as_ref().unwrap();
    assert_eq!(reaction.emoji.as_deref(), Some("🔥"));
    assert_eq!(reaction.remove, Some(false));
    assert_eq!(reaction.target_sent_timestamp, Some(1_600));
    assert_eq!(reaction.target_author_aci.as_deref(), Some(UUID));
    assert_eq!(
        reaction.target_author_aci_binary.as_deref(),
        Some(uuid.as_bytes().as_slice())
    );
    assert_eq!(dm.group_v2, Some(group), "group context travels with it");
    assert!(dm.body.is_none() && dm.delete.is_none());

    let removal = reaction_of(1_600, &alice, "🔥", true, None);
    assert_eq!(removal.reaction.unwrap().remove, Some(true));
    assert!(removal.group_v2.is_none());
}

#[test]
fn deletes_and_edits_address_the_sent_timestamp() {
    let dm = deletion_of(1_500, None);
    assert_eq!(
        dm.delete.unwrap().target_sent_timestamp,
        Some(1_500),
        "delete for everyone"
    );
    assert!(dm.reaction.is_none() && dm.body.is_none());

    let edit = edit_of(1_600, "corrected", &[], 1_800, None);
    assert_eq!(edit.target_sent_timestamp, Some(1_600));
    let inner = edit.data_message.unwrap();
    assert_eq!(inner.body.as_deref(), Some("corrected"));
    assert_eq!(
        inner.timestamp,
        Some(1_800),
        "the edit time, not the original"
    );
}

#[test]
fn own_reactions_are_announced_as_me() {
    let conv = ConvId::new("signal", UUID);
    let id = format!("signal:{UUID}:1600");
    let event = Event::own_reaction(conv.clone(), id.clone(), "👍", true, 1_900);
    let Event::Reaction {
        conv: c,
        message_id,
        reaction,
        removed,
    } = event
    else {
        panic!("{event:?}")
    };
    assert_eq!((c, message_id, removed), (conv, id, true));
    assert_eq!(
        (
            reaction.emoji.as_str(),
            reaction.sender.as_str(),
            reaction.sender_id.as_str(),
            reaction.ts
        ),
        ("👍", ME, ME, 1_900)
    );
}

#[tokio::test]
async fn reacting_to_a_message_the_store_never_saw_is_permanent() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir.path().join("signal.db")).await.unwrap();
    let thread = Thread::Contact(ServiceId::Aci(Uuid::parse_str(UUID).unwrap().into()));
    let err = stored_author(&store, &thread, 1_600, None, own())
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    assert!(
        err.to_string().contains("not in the Signal store"),
        "{err:#}"
    );
}

#[test]
fn names_announce_each_thread_once() {
    let names = Names::default();
    assert!(names.announce(UUID));
    assert!(!names.announce(UUID));
    names.forget_thread(UUID);
    assert!(names.announce(UUID));
    names.by_id.remember(UUID, "Alice");
    assert_eq!(names.by_id.get(UUID).as_deref(), Some("Alice"));
}

#[test]
fn panic_messages_read_literals_and_formatted_texts() {
    let literal: Box<dyn std::any::Any + Send> = Box::new("bad key");
    assert_eq!(panic_message(literal.as_ref()), "bad key");
    let formatted: Box<dyn std::any::Any + Send> = Box::new(format!("got {}", 16));
    assert_eq!(panic_message(formatted.as_ref()), "got 16");
    let other: Box<dyn std::any::Any + Send> = Box::new(7u8);
    assert_eq!(panic_message(other.as_ref()), "unknown panic");
}
