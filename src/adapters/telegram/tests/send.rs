//! Outgoing texts, files and reactions, and the answers of Telegram to them.

use super::*;

#[test]
fn rpc_errors_are_permanent_only_when_a_retry_cannot_help() {
    let err = rpc_error("edit", &rpc("MESSAGE_ID_INVALID"));
    assert!(is_permanent(&err));
    assert_eq!(err.to_string(), "the message no longer exists on Telegram");
    let err = rpc_error("reaction", &rpc("REACTION_INVALID"));
    assert!(is_permanent(&err));
    assert!(err.to_string().contains("not allowed"), "{err:#}");
    for name in ["MESSAGE_AUTHOR_REQUIRED", "MESSAGE_EDIT_TIME_EXPIRED"] {
        assert!(is_permanent(&rpc_error("edit", &rpc(name))), "{name}");
    }
    for name in [
        "MESSAGE_TOO_LONG",
        "MEDIA_CAPTION_TOO_LONG",
        "PHOTO_INVALID_DIMENSIONS",
        "PHOTO_SAVE_FILE_INVALID",
        "IMAGE_PROCESS_FAILED",
        "FILE_PARTS_INVALID",
        "ENTITY_MENTION_USER_INVALID",
        "ENTITY_BOUNDS_INVALID",
    ] {
        assert!(is_permanent(&rpc_error("send", &rpc(name))), "{name}");
    }

    let flood = rpc_error("edit", &rpc("FLOOD_WAIT"));
    assert!(!is_permanent(&flood));
    assert!(flood.to_string().starts_with("telegram edit:"), "{flood:#}");
    let io = rpc_error(
        "delete",
        &InvocationError::Io(std::io::Error::other("reset")),
    );
    assert!(!is_permanent(&io));
}

#[test]
fn a_forbidden_action_is_permanent_and_names_its_error() {
    let forbidden = |name: &str| {
        InvocationError::Rpc(grammers_client::sender::RpcError {
            code: 403,
            name: name.into(),
            value: None,
            caused_by: None,
        })
    };
    let err = rpc_error("send", &forbidden("CHAT_SEND_MEDIA_FORBIDDEN"));
    assert!(is_permanent(&err));
    assert_eq!(
        err.to_string(),
        "Telegram does not allow this in this chat (CHAT_SEND_MEDIA_FORBIDDEN)"
    );
    let err = rpc_error("send", &forbidden("CHAT_WRITE_FORBIDDEN"));
    assert_eq!(err.to_string(), "no permission to write in this chat");
    let err = rpc_error("send", &rpc("YOU_BLOCKED_USER"));
    assert!(is_permanent(&err));
    assert!(err.to_string().contains("unblock"), "{err:#}");
}

#[test]
fn upload_errors_are_permanent_only_when_telegram_refused_a_part() {
    let path = Path::new("/tmp/a.bin");
    let refused = upload_error(path, &std::io::Error::other(rpc("FILE_PARTS_INVALID")));
    assert!(is_permanent(&refused));
    assert_eq!(
        refused.to_string(),
        "the file is larger than Telegram allows"
    );
    let reset = upload_error(path, &std::io::Error::other("reset"));
    assert!(!is_permanent(&reset));
    assert!(
        reset.to_string().starts_with("upload /tmp/a.bin"),
        "{reset:#}"
    );
}

/// What an outgoing message looks like once Telegram echoes it.
fn echo(client: &Client, input: InputMessage) -> GrammersMessage {
    tg_message(client, 1, 0, input)
}

#[test]
fn outgoing_texts_carry_their_replies() {
    let (_st, client, _rx, _dir) = harness();
    let m = echo(&client, text_message("hi".into(), Some("telegram:4711:9")));
    assert_eq!((m.text(), m.reply_to_message_id()), ("hi", Some(9)));
    let m = echo(&client, text_message("hi".into(), Some("telegram:4711:x")));
    assert_eq!(m.reply_to_message_id(), None);
    assert_eq!(
        echo(&client, text_message("hi".into(), None)).reply_to_message_id(),
        None
    );
}

fn uploaded() -> Uploaded {
    Uploaded::from_raw(
        tl::types::InputFile {
            id: 1,
            parts: 1,
            name: "f".into(),
            md5_checksum: String::new(),
        }
        .into(),
    )
}

#[test]
fn files_go_out_as_photos_or_named_documents() {
    let photo = file_media(uploaded(), Path::new("/tmp/a.jpg"), PHOTO_LIMIT);
    assert!(
        matches!(photo, tl::enums::InputMedia::UploadedPhoto(_)),
        "{photo:?}"
    );
    let tl::enums::InputMedia::UploadedDocument(large) =
        file_media(uploaded(), Path::new("/tmp/a.png"), PHOTO_LIMIT + 1)
    else {
        panic!("a large picture is not a document");
    };
    assert_eq!(large.mime_type, "image/png");
    let tl::enums::InputMedia::UploadedDocument(document) =
        file_media(uploaded(), Path::new("/tmp/a.pdf"), 1)
    else {
        panic!("not a document");
    };
    assert_eq!(document.mime_type, "application/pdf");
    assert!(
        matches!(&document.attributes[..], [tl::enums::DocumentAttribute::Filename(f)] if f.file_name == "a.pdf"),
        "{:?}",
        document.attributes
    );

    let peer = PeerRef {
        id: PeerId::user(CHAT).unwrap(),
        auth: PeerAuth::from_hash(1),
    };
    let request = send_media_request(peer, photo, "look".into(), Some(9), 42);
    assert!(
        matches!(&request.reply_to, Some(tl::enums::InputReplyTo::Message(r)) if r.reply_to_msg_id == 9),
        "{:?}",
        request.reply_to
    );
    assert_eq!((request.message.as_str(), request.random_id), ("look", 42));
    let request = send_media_request(
        peer,
        file_media(uploaded(), Path::new("a.pdf"), 1),
        String::new(),
        None,
        42,
    );
    assert!(request.reply_to.is_none());
}

#[test]
fn voice_sends_are_voice_documents_with_duration_and_waveform() {
    let info = common::VoiceInfo {
        duration_ms: 7_250,
        samples: (0..8_000)
            .map(|i| i16::try_from(i % 2_000).unwrap())
            .collect(),
    };
    let tl::enums::InputMedia::UploadedDocument(document) = voice_media(uploaded(), &info) else {
        panic!("not a document");
    };
    assert_eq!(document.mime_type, VOICE_MIME);
    let [tl::enums::DocumentAttribute::Audio(audio)] = &document.attributes[..] else {
        panic!("{:?}", document.attributes);
    };
    assert!(audio.voice);
    assert_eq!(audio.duration, 7);
    assert_eq!(
        (audio.title.as_deref(), audio.performer.as_deref()),
        (None, None)
    );
    assert_eq!(
        audio.waveform.as_deref(),
        Some(common::waveform_telegram(&info.samples).as_slice())
    );
    assert_eq!(audio.waveform.as_ref().map(Vec::len), Some(63));

    // Without ffprobe and ffmpeg, the voice document goes out without both.
    let tl::enums::InputMedia::UploadedDocument(document) =
        voice_media(uploaded(), &common::VoiceInfo::default())
    else {
        panic!("not a document");
    };
    let [tl::enums::DocumentAttribute::Audio(audio)] = &document.attributes[..] else {
        panic!("{:?}", document.attributes);
    };
    assert_eq!(
        (audio.voice, audio.duration, audio.waveform.as_ref()),
        (true, 0, None)
    );
}

#[test]
fn random_ids_are_stable_per_send_and_fresh_without_a_key() {
    let conv = ConvId::new("telegram", "4711");
    let other = ConvId::new("telegram", "4712");
    let key = 1_700_000_000_000;
    assert_eq!(
        random_id_of(&conv, key, "hi"),
        random_id_of(&conv, key, "hi")
    );
    assert_ne!(
        random_id_of(&conv, key, "hi"),
        random_id_of(&conv, key + 1, "hi")
    );
    assert_ne!(
        random_id_of(&conv, key, "hi"),
        random_id_of(&other, key, "hi")
    );
    assert_ne!(
        random_id_of(&conv, key, "hi"),
        random_id_of(&conv, key, "ho")
    );
    assert_ne!(random_id_of(&conv, 0, "hi"), random_id_of(&conv, 0, "hi"));
}

#[test]
fn the_files_of_one_batch_get_their_own_random_ids() {
    let conv = ConvId::new("telegram", "4711");
    let file = |path: &str| {
        let mut send = SendFile::new(conv.clone(), path);
        send.key = 1_700_000_000_000;
        random_id_of(&conv, send.key, &file_payload(&send))
    };
    assert_ne!(
        file("/tmp/a.jpg"),
        file("/tmp/b.jpg"),
        "two files of one picker batch share the key"
    );
    assert_eq!(
        file("/tmp/a.jpg"),
        file("/tmp/a.jpg"),
        "a retry keeps the id"
    );
    let mut captioned = SendFile::new(conv.clone(), "/tmp/a.jpg");
    captioned.key = 1_700_000_000_000;
    captioned.caption = Some("look".into());
    assert_ne!(
        random_id_of(&conv, captioned.key, &file_payload(&captioned)),
        file("/tmp/a.jpg")
    );
}

/// What Telegram answers to a send in a group or a channel.
fn answer(updates: Vec<tl::enums::Update>) -> tl::enums::Updates {
    tl::types::Updates {
        updates,
        users: Vec::new(),
        chats: Vec::new(),
        date: 0,
        seq: 0,
    }
    .into()
}

fn new_message(client: &Client, id: i32, body: &str) -> tl::enums::Update {
    let mut m = text(client, id, 1_000, body);
    raw_mut(&mut m).out = true;
    tl::types::UpdateNewMessage {
        message: m.raw,
        pts: 1,
        pts_count: 1,
    }
    .into()
}

fn message_id_update(random_id: i64, id: i32) -> tl::enums::Update {
    tl::types::UpdateMessageId { id, random_id }.into()
}

fn sent_id(sent: &Sent) -> Option<i32> {
    match sent {
        Sent::Full(raw) => match raw.as_ref() {
            tl::enums::Message::Message(m) => Some(m.id),
            _ => None,
        },
        _ => None,
    }
}

#[test]
fn a_short_answer_is_our_message_rebuilt_from_what_we_sent() {
    let (_st, client, _rx, _dir) = harness();
    let short = tl::types::UpdateShortSentMessage {
        out: true,
        id: 8,
        pts: 1,
        pts_count: 1,
        date: 1_000,
        media: None,
        entities: None,
        ttl_period: None,
    };
    let Sent::Short(short) = sent_message(short.into(), 42) else {
        panic!("not a short answer");
    };
    let peer = PeerRef {
        id: PeerId::user(CHAT).unwrap(),
        auth: PeerAuth::from_hash(1),
    };
    let input = text_message("hi".into(), Some("telegram:4711:7"));
    let m = GrammersMessage::from_raw_short_updates(&client, *short, input, peer);
    assert_eq!(
        (m.id(), m.text(), m.reply_to_message_id(), m.outgoing()),
        (8, "hi", Some(7), true)
    );
}

#[test]
fn the_answer_names_our_message_by_its_random_id() {
    let (_st, client, _rx, _dir) = harness();
    let updates = answer(vec![
        new_message(&client, 5, "other"),
        message_id_update(41, 5),
        message_id_update(42, 6),
        new_message(&client, 6, "ours"),
    ]);
    assert_eq!(sent_id(&sent_message(updates, 42)), Some(6));
    let mut channel = text(&client, 9, 1_000, "ours");
    raw_mut(&mut channel).out = true;
    let updates = answer(vec![
        message_id_update(42, 9),
        tl::types::UpdateNewChannelMessage {
            message: channel.raw,
            pts: 1,
            pts_count: 1,
        }
        .into(),
    ]);
    assert_eq!(sent_id(&sent_message(updates, 42)), Some(9));
    let lone = answer(vec![new_message(&client, 5, "ours")]);
    assert_eq!(
        sent_id(&sent_message(lone, 42)),
        Some(5),
        "a lone new message is ours, as grammers takes it"
    );
}

#[test]
fn an_answer_without_our_message_names_what_to_fetch() {
    let (_st, client, _rx, _dir) = harness();
    let named = answer(vec![message_id_update(42, 7)]);
    assert!(matches!(sent_message(named, 42), Sent::Missing(Some(7))));
    let two = answer(vec![
        new_message(&client, 5, "a"),
        new_message(&client, 6, "b"),
    ]);
    assert!(matches!(sent_message(two, 42), Sent::Missing(None)));
    let other = answer(vec![message_id_update(41, 5)]);
    assert!(
        matches!(sent_message(other, 42), Sent::Missing(None)),
        "the id of another send is not ours"
    );
    assert!(matches!(
        sent_message(tl::enums::Updates::TooLong, 42),
        Sent::Missing(None)
    ));
}

#[tokio::test]
async fn the_message_of_an_answer_is_emitted_as_ours() {
    let (st, client, mut rx, _dir) = harness();
    let updates = answer(vec![
        message_id_update(42, 6),
        new_message(&client, 6, "ours"),
    ]);
    let Sent::Full(raw) = sent_message(updates, 42) else {
        panic!("no message");
    };
    let peer = PeerRef {
        id: PeerId::user(CHAT).unwrap(),
        auth: PeerAuth::from_hash(1),
    };
    let m = message_of(&client, *raw, peer);
    assert_eq!((m.id(), m.text(), m.outgoing()), (6, "ours", true));
    st.emit_sent(
        &client,
        peer,
        Sent::Full(Box::new(m.raw)),
        InputMessage::new(),
    )
    .await;
    let events = drain_events(&mut rx);
    assert!(
        matches!(&events[..], [Event::Message(m)] if m.id == "telegram:4711:6" && m.body == "ours" && m.sender == "me"),
        "{events:?}"
    );
    st.emit_sent(&client, peer, Sent::Missing(None), InputMessage::new())
        .await;
    st.emit_sent(&client, peer, Sent::Missing(Some(6)), InputMessage::new())
        .await;
    assert!(
        drain_events(&mut rx).is_empty(),
        "nothing to emit when the message cannot be fetched (offline)"
    );
}

#[test]
fn a_send_that_landed_before_is_done() {
    assert!(
        send_result(Err(rpc("RANDOM_ID_DUPLICATE")))
            .unwrap()
            .is_none()
    );
    let flood = send_result(Err(flood(5))).unwrap_err();
    assert!(!is_permanent(&flood), "{flood:#}");
    let forbidden = send_result(Err(rpc("CHAT_WRITE_FORBIDDEN"))).unwrap_err();
    assert!(is_permanent(&forbidden), "{forbidden:#}");
    let answer = send_result(Ok(tl::enums::Updates::TooLong)).unwrap();
    assert!(answer.is_some());
}

#[tokio::test]
async fn sends_need_a_known_chat_and_fail_transiently_offline() {
    let (st, client, _rx, dir) = harness();
    let conv = ConvId::new("telegram", "4711");
    let err = st
        .send_text(&client, SendText::new(conv.clone(), "hi"))
        .await
        .unwrap_err();
    // Offline, the look-up of the chat fails, and the outbox tries again later.
    assert!(err.to_string().contains("Telegram chat 4711"), "{err:#}");
    assert!(!is_permanent(&err), "{err:#}");
    know(&st, CHAT).await;
    let err = st
        .send_text(&client, SendText::new(conv.clone(), "hi"))
        .await
        .unwrap_err();
    assert!(!is_permanent(&err), "{err:#}");
    let file = dir.path().join("a.txt");
    std::fs::write(&file, b"hello").unwrap();
    let mut send = SendFile::new(conv.clone(), file.to_str().unwrap());
    send.key = 1;
    let err = st.send_file(&client, send).await.unwrap_err();
    assert!(format!("{err:#}").contains("upload"), "{err:#}");
    // Offline, the mark fails and stays owed. A chat that we cannot resolve has nothing to mark.
    let read = [read_receipt("telegram:4711:9")];
    assert!(st.mark_read(&client, &conv, &read).await.is_err());
    let unknown = ConvId::new("telegram", "nope");
    st.mark_read(&client, &unknown, &[read_receipt("telegram:nope:9")])
        .await
        .unwrap();
    // A chat without an access hash is no success: the read stays owed until Telegram has it.
    let stranger = ConvId::new("telegram", "6700000001");
    let err = st
        .mark_read(&client, &stranger, &[read_receipt("telegram:6700000001:9")])
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("Telegram chat 6700000001"),
        "{err:#}"
    );
    assert!(!is_permanent(&err), "offline, the read stays owed: {err:#}");
}

#[test]
fn reactions_go_out_in_telegram_spelling() {
    assert_eq!(telegram_emoticon("❤️"), "❤");
    assert_eq!(telegram_emoticon("❤️‍🔥"), "❤‍🔥");
    assert_eq!(telegram_emoticon("👍"), "👍");
}

#[tokio::test]
async fn sends_to_a_bad_chat_id_are_permanent() {
    let (st, client, _rx, _dir) = harness();
    let conv = ConvId::new("telegram", "nope");
    let err = st
        .send_text(&client, SendText::new(conv.clone(), "hi"))
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    let err = st
        .send_file(&client, SendFile::new(conv.clone(), "/nonexistent"))
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
}

#[tokio::test]
async fn mentions_link_known_members_in_utf16_units() {
    let (st, _rx, _dir) = state();
    know(&st, 101).await;
    know(&st, 102).await;
    let body = "😀 @Alice and @Bob, @Anna";
    let mentions: Vec<Mention> = [("101", "Alice"), ("102", "Bob"), ("103", "Anna")]
        .into_iter()
        .map(|(id, name)| Mention {
            at: body.find(&format!("@{name}")).unwrap(),
            member: Member::new(id, name),
        })
        .collect();
    let entities = st.mention_entities(body, &mentions).await;
    // The emoji counts two UTF-16 units. Anna has no access hash, so her name stays text.
    assert_eq!(spans(&entities), [(3, 6, 101), (14, 4, 102)]);

    let peer = PeerRef {
        id: PeerId::user(CHAT).unwrap(),
        auth: PeerAuth::from_hash(1),
    };
    let request = send_message_request(peer, body.into(), entities, None, 7);
    assert_eq!(request.entities.map(|e| e.len()), Some(2));
    let plain = send_message_request(peer, "hi".into(), Vec::new(), None, 7);
    assert!(plain.entities.is_none());
}

/// The offset, the length and the user of each mention entity.
fn spans(entities: &[tl::enums::MessageEntity]) -> Vec<(i32, i32, i64)> {
    entities
        .iter()
        .map(|e| match e {
            tl::enums::MessageEntity::InputMessageEntityMentionName(m) => match &m.user_id {
                tl::enums::InputUser::User(u) => (m.offset, m.length, u.user_id),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        })
        .collect()
}

/// The mentions of `body` for the members `(id, name)`, as the daemon finds them.
fn mentions_of(body: &str, members: &[(&str, &str)]) -> Vec<Mention> {
    let members: Vec<Member> = members
        .iter()
        .map(|(id, name)| Member::new(*id, *name))
        .collect();
    crate::model::mentions_in(body, &members)
}

#[tokio::test]
async fn a_mention_inside_the_one_before_links_nothing() {
    let (st, _rx, _dir) = state();
    know(&st, 101).await;
    know(&st, 102).await;
    let body = "@Al @Bo hi";
    let mentions = mentions_of(body, &[("101", "Al @Bo"), ("102", "Bo")]);
    assert_eq!(mentions.len(), 2, "the daemon finds both");
    let entities = st.mention_entities(body, &mentions).await;
    assert_eq!(spans(&entities), [(0, 7, 101)]);
}

#[tokio::test]
async fn an_edit_keeps_its_mentions() {
    let (st, _rx, _dir) = state();
    know(&st, 101).await;
    let body = "again @Alice";
    let mentions = mentions_of(body, &[("101", "Alice")]);
    let peer = PeerRef {
        id: PeerId::user(CHAT).unwrap(),
        auth: PeerAuth::from_hash(1),
    };
    let request = st.edit_request(peer, 5, body.into(), &mentions).await;
    assert_eq!(request.message.as_deref(), Some(body));
    assert_eq!(spans(&request.entities.unwrap()), [(6, 6, 101)]);
}
