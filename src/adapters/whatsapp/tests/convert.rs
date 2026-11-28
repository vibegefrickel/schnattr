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
    let path = save_media(&st.ctx, &r, message_id, index, b"jpeg")
        .await
        .unwrap();
    assert!(path.starts_with(&st.ctx.media_dir), "{}", path.display());
    assert_eq!(std::fs::read(&path).unwrap(), b"jpeg");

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
