//! Messages and media from the wire into the model.

use super::*;

#[tokio::test]
async fn a_caption_edit_keeps_the_caption() {
    let (st, _rx, _d) = state();
    let caption_edit = wa::Message {
        protocol_message: MessageField::some(wa::message::ProtocolMessage {
            key: key("MSG1", true),
            r#type: Some(PType::MessageEdit),
            edited_message: MessageField::some(wa::Message {
                image_message: MessageField::some(wa::message::ImageMessage {
                    caption: Some("a better caption".into()),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let evs = st
        .convert(
            None,
            incoming("P3", true, "me", 8_500, false),
            &caption_edit,
        )
        .await;
    match &evs[..] {
        [Event::Message(m)] => {
            assert_eq!(
                m.body, "a better caption",
                "the caption edit keeps the caption"
            );
            assert!(m.edited_at.is_some());
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn converts_text_reaction_revoke_edit_and_media() {
    let (st, _rx, _d) = state();
    let evs = st
        .convert(
            None,
            incoming("MSG1", false, "Bea", 5_000, false),
            &text("hello"),
        )
        .await;
    match &evs[..] {
        [Event::Message(m)] => {
            assert_eq!(m.id, "whatsapp:4917000000@s.whatsapp.net:MSG1");
            assert_eq!(m.body, "hello");
            assert!(!m.from_me);
            assert_eq!(m.sender, "Bea");
            assert_eq!(m.kind, MsgKind::Text);
            assert_eq!(m.delivery, Delivery::Delivered);
        }
        other => panic!("{other:?}"),
    }

    let reaction = wa::Message {
        reaction_message: MessageField::some(wa::message::ReactionMessage {
            key: key("MSG1", false),
            text: Some("👍".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let evs = st
        .convert(None, incoming("R1", false, "Bea", 6_000, false), &reaction)
        .await;
    match &evs[..] {
        [
            Event::Reaction {
                message_id,
                reaction,
                removed,
                ..
            },
        ] => {
            assert_eq!(message_id, "whatsapp:4917000000@s.whatsapp.net:MSG1");
            assert_eq!(reaction.emoji, "👍");
            assert!(!removed);
        }
        other => panic!("{other:?}"),
    }

    let revoke = wa::Message {
        protocol_message: MessageField::some(wa::message::ProtocolMessage {
            key: key("MSG1", true),
            r#type: Some(PType::Revoke),
            ..Default::default()
        }),
        ..Default::default()
    };
    let evs = st
        .convert(None, incoming("P1", true, "me", 7_000, false), &revoke)
        .await;
    match &evs[..] {
        [Event::Message(m)] => {
            assert_eq!(m.id, "whatsapp:4917000000@s.whatsapp.net:MSG1");
            assert_eq!(m.kind, MsgKind::Deleted);
        }
        other => panic!("{other:?}"),
    }

    let edit = wa::Message {
        protocol_message: MessageField::some(wa::message::ProtocolMessage {
            key: key("MSG1", true),
            r#type: Some(PType::MessageEdit),
            edited_message: MessageField::some(text("hello again")),
            ..Default::default()
        }),
        ..Default::default()
    };
    let evs = st
        .convert(None, incoming("P2", true, "me", 8_000, false), &edit)
        .await;
    match &evs[..] {
        [Event::Message(m)] => {
            assert_eq!(m.body, "hello again");
            assert!(m.edited_at.is_some());
            assert!(m.from_me);
        }
        other => panic!("{other:?}"),
    }

    let image = wa::Message {
        image_message: MessageField::some(wa::message::ImageMessage {
            mimetype: Some("image/jpeg".into()),
            caption: Some("look".into()),
            file_length: Some(123),
            width: Some(800),
            height: Some(600),
            ..Default::default()
        }),
        ..Default::default()
    };
    let evs = st
        .convert(None, incoming("I1", false, "Bea", 9_000, true), &image)
        .await;
    match &evs[..] {
        [Event::Message(m)] => {
            assert_eq!(m.body, "look");
            assert_eq!(m.attachments.len(), 1);
            assert_eq!(m.attachments[0].mime, "image/jpeg");
            assert_eq!(m.attachments[0].width, Some(800));
            assert!(
                m.attachments[0].local_path.is_none(),
                "no download without media keys"
            );
        }
        other => panic!("{other:?}"),
    }

    // An empty message has nothing to show, so it yields no events.
    assert!(
        st.convert(
            None,
            incoming("E1", false, "Bea", 9_500, false),
            &wa::Message::default()
        )
        .await
        .is_empty()
    );
}

#[test]
fn media_types_round_trip_by_name() {
    for name in ["image", "video", "audio", "sticker", "document"] {
        assert_eq!(media_type_name(media_type_from_name(name)), name);
    }
    assert_eq!(media_type_name(media_type_from_name("weird")), "document");
    assert_eq!(media_type_name(MediaType::Document), "document");
}

#[tokio::test]
async fn media_references_survive_the_json_round_trip() {
    let (st, _rx, _d) = state();
    let image = wa::Message {
        image_message: MessageField::some(wa::message::ImageMessage {
            mimetype: Some("image/jpeg".into()),
            file_length: Some(123),
            direct_path: Some("/v/t62.7118-24/abc".into()),
            media_key: Some(vec![1; 32]),
            file_sha256: Some(vec![2; 32]),
            file_enc_sha256: Some(vec![3; 32]),
            ..Default::default()
        }),
        ..Default::default()
    };
    let evs = st
        .convert(None, incoming("I2", false, "Bea", 9_000, true), &image)
        .await;
    let m = only_message(&evs);
    assert_eq!(m.kind, MsgKind::Media, "no caption: a media message");
    let att = &m.attachments[0];
    assert!(att.local_path.is_none(), "no client, no download");
    let r: MediaRef = serde_json::from_str(att.remote_ref.as_deref().unwrap()).unwrap();
    assert_eq!(r.direct_path, "/v/t62.7118-24/abc");
    assert_eq!(
        (r.media_key, r.file_sha256, r.file_enc_sha256),
        (vec![1; 32], vec![2; 32], vec![3; 32])
    );
    assert_eq!(
        (r.file_length, r.media_type.as_str(), r.mime.as_str()),
        (123, "image", "image/jpeg")
    );
    assert!(r.file_name.is_none());
    assert_eq!(
        media_type_name(media_type_from_name(&r.media_type)),
        "image"
    );
}

#[tokio::test]
async fn documents_stickers_audio_and_replies_convert() {
    let (st, _rx, _d) = state();
    let document = wa::Message {
        document_message: MessageField::some(wa::message::DocumentMessage {
            mimetype: Some("application/pdf".into()),
            file_name: Some("invoice.pdf".into()),
            caption: Some("see attached".into()),
            file_length: Some(999),
            context_info: MessageField::some(wa::ContextInfo {
                stanza_id: Some("Q1".into()),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let evs = st
        .convert(None, incoming("D1", false, "Bea", 1_000, false), &document)
        .await;
    let m = only_message(&evs);
    assert_eq!((m.kind, m.body.as_str()), (MsgKind::Text, "see attached"));
    assert_eq!(m.attachments[0].filename.as_deref(), Some("invoice.pdf"));
    assert_eq!(m.attachments[0].mime, "application/pdf");
    assert_eq!(m.attachments[0].size, Some(999));
    assert_eq!(
        m.reply_to.as_deref(),
        Some("whatsapp:4917000000@s.whatsapp.net:Q1")
    );

    let sticker = wa::Message {
        sticker_message: MessageField::some(wa::message::StickerMessage {
            mimetype: Some("image/webp".into()),
            width: Some(512),
            height: Some(512),
            ..Default::default()
        }),
        ..Default::default()
    };
    let evs = st
        .convert(None, incoming("S1", false, "Bea", 1_001, false), &sticker)
        .await;
    let m = only_message(&evs);
    assert_eq!(m.kind, MsgKind::Sticker);
    assert_eq!(m.attachments[0].mime, "image/webp");
    assert_eq!(m.attachments[0].width, Some(512));
    assert!(!m.attachments[0].animated);

    let audio = wa::Message {
        audio_message: MessageField::some(wa::message::AudioMessage {
            mimetype: Some("audio/ogg; codecs=opus".into()),
            file_length: Some(5),
            ..Default::default()
        }),
        ..Default::default()
    };
    let evs = st
        .convert(None, incoming("A1", true, "me", 1_002, false), &audio)
        .await;
    let m = only_message(&evs);
    assert_eq!(
        (m.kind, m.delivery.clone()),
        (MsgKind::Media, Delivery::Sent)
    );
    assert!(
        m.attachments[0].remote_ref.is_none(),
        "no keys, nothing to fetch later"
    );

    let reply = wa::Message {
        extended_text_message: MessageField::some(wa::message::ExtendedTextMessage {
            text: Some("re: hello".into()),
            context_info: MessageField::some(wa::ContextInfo {
                stanza_id: Some("MSG1".into()),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let evs = st
        .convert(None, incoming("R2", false, "Bea", 1_003, false), &reply)
        .await;
    let m = only_message(&evs);
    assert_eq!(m.body, "re: hello");
    assert_eq!(
        m.reply_to.as_deref(),
        Some("whatsapp:4917000000@s.whatsapp.net:MSG1")
    );
    let no_quote = wa::Message {
        extended_text_message: MessageField::some(wa::message::ExtendedTextMessage {
            text: Some("plain".into()),
            context_info: MessageField::some(wa::ContextInfo {
                stanza_id: Some(String::new()),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let evs = st
        .convert(None, incoming("R3", false, "Bea", 1_004, false), &no_quote)
        .await;
    assert!(
        only_message(&evs).reply_to.is_none(),
        "empty stanza ids are not replies"
    );
}

#[tokio::test]
async fn gif_playback_and_animated_stickers_mark_the_attachment_as_animated() {
    let (st, _rx, _d) = state();
    let gif = wa::Message {
        video_message: MessageField::some(wa::message::VideoMessage {
            mimetype: Some("video/mp4".into()),
            gif_playback: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    };
    let video = wa::Message {
        video_message: MessageField::some(wa::message::VideoMessage {
            mimetype: Some("video/mp4".into()),
            gif_playback: Some(false),
            ..Default::default()
        }),
        ..Default::default()
    };
    let sticker = wa::Message {
        sticker_message: MessageField::some(wa::message::StickerMessage {
            mimetype: Some("image/webp".into()),
            is_animated: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    };
    for (id, message, animated) in [
        ("G1", &gif, true),
        ("V1", &video, false),
        ("S1", &sticker, true),
    ] {
        let evs = st
            .convert(None, incoming(id, false, "Bea", 1_000, false), message)
            .await;
        assert_eq!(only_message(&evs).attachments[0].animated, animated, "{id}");
    }
}

#[tokio::test]
async fn reaction_removals_and_protocol_edge_cases() {
    let (st, _rx, _d) = state();
    let removal = wa::Message {
        reaction_message: MessageField::some(wa::message::ReactionMessage {
            key: key("MSG1", false),
            text: Some(String::new()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let evs = st
        .convert(None, incoming("R9", false, "Bea", 6_000, false), &removal)
        .await;
    assert!(
        matches!(&evs[..], [Event::Reaction { removed: true, .. }]),
        "{evs:?}"
    );

    let keyless = wa::Message {
        reaction_message: MessageField::some(wa::message::ReactionMessage {
            text: Some("👍".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(
        st.convert(None, incoming("R10", false, "Bea", 6_001, false), &keyless)
            .await
            .is_empty()
    );

    let keyless_revoke = wa::Message {
        protocol_message: MessageField::some(wa::message::ProtocolMessage {
            r#type: Some(PType::Revoke),
            ..Default::default()
        }),
        ..Default::default()
    };
    let evs = st
        .convert(
            None,
            incoming("P9", false, "Bea", 7_000, false),
            &keyless_revoke,
        )
        .await;
    let m = only_message(&evs);
    assert_eq!(
        m.id, "whatsapp:4917000000@s.whatsapp.net:P9",
        "falls back to its own id"
    );
    assert_eq!(
        (m.kind, m.sender.as_str(), m.sender_id.as_str()),
        (MsgKind::Deleted, "Bea", CHAT)
    );

    let edit_without_body = wa::Message {
        protocol_message: MessageField::some(wa::message::ProtocolMessage {
            key: key("MSG1", true),
            r#type: Some(PType::MessageEdit),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(
        st.convert(
            None,
            incoming("P10", true, "me", 7_001, false),
            &edit_without_body
        )
        .await
        .is_empty()
    );
    let other = wa::Message {
        protocol_message: MessageField::some(wa::message::ProtocolMessage {
            key: key("MSG1", true),
            r#type: Some(PType::EphemeralSetting),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(
        st.convert(None, incoming("P11", true, "me", 7_002, false), &other)
            .await
            .is_empty()
    );
}

#[test]
fn seconds_from_the_wire_become_milliseconds_or_zero() {
    assert_eq!(secs_to_ms(5), 5_000);
    assert_eq!(secs_to_ms(0), 0);
    assert_eq!(secs_to_ms(u64::MAX), 0, "nonsense does not overflow");
}

#[tokio::test]
async fn attachments_resolve_to_their_reference_and_cache_path() {
    let (st, _rx, _d) = state();
    let mut att = Attachment::new(format!("{MSG}:a2"), "image/jpeg");
    att.remote_ref = Some(serde_json::to_string(&media_ref()).unwrap());
    let (r, message_id, index) = media_target(&att).unwrap();
    assert_eq!(
        (r.direct_path.as_str(), message_id, index),
        ("/v/t62/x", MSG, 2)
    );
    let params = download_params(&r);
    assert_eq!(params.direct_path, "/v/t62/x");
    assert_eq!(params.media_key, Some(vec![1; 32]));
    assert_eq!(params.file_length, 4);
    let path = cache_path(&st.ctx, &r, message_id, index);
    assert!(path.starts_with(&st.ctx.media_dir), "{}", path.display());
    assert_eq!(path, cache_path(&st.ctx, &r, message_id, index));

    att.id = "no index".into();
    let Err(err) = media_target(&att) else {
        panic!("an id without index")
    };
    assert!(err.to_string().contains("bad attachment id"), "{err:#}");
    att.remote_ref = Some("{".into());
    assert!(media_target(&att).is_err(), "broken JSON");
}

#[tokio::test]
async fn incoming_voice_notes_carry_their_duration_and_mime() {
    let (st, _rx, _d) = state();
    let audio = |mimetype: Option<&str>, seconds, ptt| wa::Message {
        audio_message: MessageField::some(wa::message::AudioMessage {
            mimetype: mimetype.map(str::to_owned),
            seconds,
            ptt,
            file_length: Some(5),
            ..Default::default()
        }),
        ..Default::default()
    };
    let cases = [
        (
            audio(Some(VOICE_MIME), Some(7), Some(true)),
            VOICE_MIME,
            Some(7_000),
        ),
        (audio(None, Some(3), Some(true)), VOICE_MIME, Some(3_000)),
        (audio(Some("audio/mpeg"), Some(0), None), "audio/mpeg", None),
        (audio(None, None, None), "application/octet-stream", None),
    ];
    for (index, (message, mime, duration_ms)) in cases.into_iter().enumerate() {
        let id = format!("V{index}");
        let evs = st
            .convert(None, incoming(&id, false, "Bea", 1_000, false), &message)
            .await;
        let attachment = &only_message(&evs).attachments[0];
        assert_eq!(
            (attachment.mime.as_str(), attachment.duration_ms),
            (mime, duration_ms),
            "{id}"
        );
    }
}

/// A revoke from the DM partner, keyed to `id` with `from_me` from the partner's view.
fn revoke_of(id: &str, from_me: bool) -> wa::Message {
    wa::Message {
        protocol_message: MessageField::some(wa::message::ProtocolMessage {
            key: key(id, from_me),
            r#type: Some(PType::Revoke),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_dm_partner_cannot_revoke_our_message() {
    let (st, _rx, _d) = state();
    let ours = format!("whatsapp:{CHAT}:MINE");
    st.remember_origin(&ours, true, ME, None).await;
    for (id, from_me) in [("MINE", true), ("MINE", false), ("UNSEEN", false)] {
        let evs = st
            .convert(
                None,
                incoming("P1", false, "Bea", 7_000, false),
                &revoke_of(id, from_me),
            )
            .await;
        assert!(evs.is_empty(), "{id} {from_me}: {evs:?}");
    }
}

#[tokio::test]
async fn a_dm_partner_revokes_their_own_message() {
    let (st, _rx, _d) = state();
    st.convert(
        None,
        incoming("THEIRS", false, "Bea", 5_000, false),
        &text("hi"),
    )
    .await;
    for id in ["THEIRS", "UNSEEN"] {
        let evs = st
            .convert(
                None,
                incoming("P2", false, "Bea", 7_000, false),
                &revoke_of(id, true),
            )
            .await;
        let m = only_message(&evs);
        assert_eq!(
            (m.id.as_str(), m.kind),
            (&*format!("whatsapp:{CHAT}:{id}"), MsgKind::Deleted)
        );
    }
}

/// A plain member and an admin of `GROUP`.
const MEMBER: &str = "111@lid";
const ADMIN: &str = "333@lid";

/// A revoke in `GROUP` from `who`.
fn by_in_group(who: &'static str) -> Incoming<'static> {
    Incoming {
        chat: GROUP,
        participant: Some(who),
        sender_key: who,
        ..incoming("P3", false, "Bea", 7_000, false)
    }
}

/// A key in `GROUP` for the target `T`, with `from_me` from the view of the revoker.
fn group_key(from_me: bool, author: Option<&str>) -> wa::MessageKey {
    wa::MessageKey {
        remote_jid: Some(GROUP.into()),
        from_me: Some(from_me),
        id: Some("T".into()),
        participant: author.map(str::to_owned),
    }
}

#[test]
fn a_group_revoke_needs_the_author_or_an_admin() {
    const OTHER: &str = "222@lid";
    let by_member = by_in_group(MEMBER);
    let origin = |from_me: bool, author: &str| Origin {
        from_me,
        sender_key: author.into(),
        participant: Some(author.into()),
    };
    let own = group_key(true, None);
    let admin = group_key(false, Some(OTHER));
    let verdict = |key: &wa::MessageKey, origin: Option<&Origin>| {
        revoke_verdict(&by_member, Some(key), origin)
    };
    // Known targets: the author revokes, and an admin revokes the messages of the others.
    assert_eq!(verdict(&own, Some(&origin(false, MEMBER))), Revoke::Allow);
    assert_eq!(verdict(&own, Some(&origin(false, OTHER))), Revoke::IfAdmin);
    assert_eq!(verdict(&admin, Some(&origin(true, ME))), Revoke::IfAdmin);
    // Unknown targets: the revoker's own, or an admin revoke that names another author.
    assert_eq!(verdict(&own, None), Revoke::Allow);
    assert_eq!(verdict(&admin, None), Revoke::IfAdmin);
    assert_eq!(verdict(&group_key(false, Some(MEMBER)), None), Revoke::Deny);
    assert_eq!(verdict(&group_key(false, None), None), Revoke::Deny);
    // In a DM, someone else's message is never theirs to revoke.
    let dm = incoming("P4", false, "Bea", 7_000, false);
    assert_eq!(
        revoke_verdict(&dm, Some(&own), Some(&origin(true, ME))),
        Revoke::Deny
    );
}

#[tokio::test]
async fn only_a_group_admin_revokes_the_message_of_another_member() {
    let (st, _rx, _d) = state();
    let member = |jid: &str, participant_type| GroupParticipant {
        jid: jid.parse().unwrap(),
        phone_number: None,
        lid: None,
        username: None,
        participant_type,
        details: None,
    };
    let meta = GroupMetadata {
        participants: vec![
            member(MEMBER, ParticipantType::Member),
            member(ADMIN, ParticipantType::Admin),
        ],
        ..Default::default()
    };
    st.take_participating(None, HashMap::from([(GROUP.parse().unwrap(), meta)]), &[])
        .await;
    let theirs = format!("whatsapp:{GROUP}:T");
    st.remember_origin(&theirs, false, "444@lid", Some("444@lid"))
        .await;
    let revoke = wa::Message {
        protocol_message: MessageField::some(wa::message::ProtocolMessage {
            key: MessageField::some(group_key(false, Some("444@lid"))),
            r#type: Some(PType::Revoke),
            ..Default::default()
        }),
        ..Default::default()
    };
    let by_member = st.convert(None, by_in_group(MEMBER), &revoke).await;
    assert!(by_member.is_empty(), "{by_member:?}");
    let by_admin = st.convert(None, by_in_group(ADMIN), &revoke).await;
    let tombstone = only_message(&by_admin);
    assert_eq!(tombstone.kind, MsgKind::Deleted);
    assert_eq!(
        (tombstone.from_me, tombstone.sender_id.as_str()),
        (false, "444@lid"),
        "the tombstone names the author of the target, not the admin"
    );
    // A group whose admins this run never read drops the revoke.
    let elsewhere = Incoming {
        chat: "789-000@g.us",
        ..by_in_group(ADMIN)
    };
    assert!(st.convert(None, elsewhere, &revoke).await.is_empty());
}

#[test]
fn a_capped_download_fails_past_its_limit_and_counts_again_after_a_truncate() {
    use std::io::Write as _;
    use whatsapp_rust::download::DownloadWriter as _;
    let mut sink = Capped::new(std::io::Cursor::new(Vec::new()), Some(4));
    sink.write_all(b"abcd").unwrap();
    let err = sink.write_all(b"e").unwrap_err();
    assert!(err.to_string().contains("over 4 bytes"), "{err}");
    // A retry of the library empties the sink first, so the cap counts from zero again.
    sink.truncate(0).unwrap();
    std::io::Seek::rewind(&mut sink).unwrap();
    sink.write_all(b"wxyz").unwrap();
    let mut open = Capped::new(std::io::Cursor::new(Vec::new()), None);
    open.write_all(&[0; 64]).unwrap();
}

#[test]
fn an_admin_revoke_names_the_author_of_its_target() {
    let own = ["4917000009@s.whatsapp.net".to_owned(), "999@lid".to_owned()];
    let stored = Origin {
        from_me: false,
        sender_key: "4917000001@s.whatsapp.net".into(),
        participant: Some("111@lid".into()),
    };
    let key = group_key(false, Some("222@lid"));
    assert_eq!(
        admin_target(Some(&stored), Some(&key), &own),
        Some((false, "4917000001@s.whatsapp.net".to_owned())),
        "this run's origin wins over the key"
    );
    assert_eq!(
        admin_target(None, Some(&key), &own),
        Some((false, "222@lid".to_owned()))
    );
    let ours = group_key(false, Some("999:3@lid"));
    assert_eq!(
        admin_target(None, Some(&ours), &own),
        Some((true, "999@lid".to_owned())),
        "our own id, also with a device"
    );
    assert_eq!(
        admin_target(None, Some(&group_key(false, None)), &own),
        None
    );
}

/// A text with `mentioned_jid` in its context, as `WhatsApp` sends a mention.
fn mentioning(body: &str, jids: &[&str]) -> wa::Message {
    wa::Message {
        extended_text_message: MessageField::some(wa::message::ExtendedTextMessage {
            text: Some(body.into()),
            context_info: MessageField::some(wa::ContextInfo {
                mentioned_jid: jids.iter().map(|&jid| jid.to_owned()).collect(),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[tokio::test]
async fn mentions_show_the_names_of_listed_jids_only() {
    let (st, _rx, d) = state();
    let client = client_knowing_the_lid(d.path()).await;
    st.names.remember(CHAT, "Alice");
    st.names.remember("4917000001@s.whatsapp.net", "Bob");
    let anna = Member::new("4917000002@s.whatsapp.net", "Anna Push");
    let members = Members {
        members: vec![anna],
        count: None,
    };
    st.members.lock().await.insert(GROUP.into(), members);
    let msg = mentioning(
        "@111222 meet @4917000001 and @4917000002, not @4917000009 or @1112223",
        &[
            "111222@lid",
            "4917000001@s.whatsapp.net",
            "4917000002@s.whatsapp.net",
        ],
    );
    let in_group = Incoming {
        chat: GROUP,
        ..incoming("M1", false, "Bea", 1, true)
    };
    let evs = st.convert(Some(&client), in_group, &msg).await;
    assert_eq!(
        only_message(&evs).body,
        "@Alice meet @Bob and @Anna Push, not @4917000009 or @1112223",
        "the LID gets the name of its number, a member keeps the name of the member list, and \
         an unlisted @digits stays"
    );
}

#[tokio::test]
async fn an_edit_keeps_its_mentions_as_names() {
    let (st, _rx, _d) = state();
    st.names.remember("4917000001@s.whatsapp.net", "Bob");
    let edit = wa::Message {
        protocol_message: MessageField::some(wa::message::ProtocolMessage {
            key: key("MSG1", false),
            r#type: Some(PType::MessageEdit),
            edited_message: MessageField::some(mentioning(
                "fixed for @4917000001",
                &["4917000001@s.whatsapp.net"],
            )),
            ..Default::default()
        }),
        ..Default::default()
    };
    let evs = st
        .convert(None, incoming("E1", false, "Bea", 2, false), &edit)
        .await;
    let message = only_message(&evs);
    assert_eq!(message.body, "fixed for @Bob");
    assert!(message.edited_at.is_some());
}

#[tokio::test]
async fn a_caption_mention_shows_the_name() {
    let (st, _rx, _d) = state();
    st.names.remember("4917000001@s.whatsapp.net", "Bob");
    let msg = wa::Message {
        image_message: MessageField::some(wa::message::ImageMessage {
            caption: Some("for @4917000001".into()),
            context_info: MessageField::some(wa::ContextInfo {
                mentioned_jid: vec!["4917000001@s.whatsapp.net".into()],
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let evs = st
        .convert(None, incoming("M2", false, "Bea", 1, false), &msg)
        .await;
    assert_eq!(only_message(&evs).body, "for @Bob");
}
