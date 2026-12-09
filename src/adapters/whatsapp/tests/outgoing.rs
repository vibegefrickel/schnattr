//! Outgoing texts, files, reactions, edits and deletes, and the memory of authors.

use super::*;

#[test]
fn text_messages_quote_only_in_direct_chats() {
    let dm = text_message(
        &Jid::pn("4917000000"),
        "hi",
        Some("whatsapp:4917000000@s.whatsapp.net:Q1"),
        &[],
    );
    let extended = dm.extended_text_message.as_option().unwrap();
    assert_eq!(extended.text.as_deref(), Some("hi"));
    assert_eq!(
        extended
            .context_info
            .as_option()
            .unwrap()
            .stanza_id
            .as_deref(),
        Some("Q1")
    );
    let group = text_message(
        &Jid::group("123-456"),
        "hi",
        Some("whatsapp:123-456@g.us:Q1"),
        &[],
    );
    assert_eq!(group.conversation.as_deref(), Some("hi"));
    assert!(
        group.extended_text_message.as_option().is_none(),
        "group quotes need the participant JID"
    );
    let plain = text_message(&Jid::pn("4917000000"), "hi", None, &[]);
    assert_eq!(plain.conversation.as_deref(), Some("hi"));
    assert_eq!(plain.text_content(), Some("hi"));
}

/// A mention of `name` at byte `at`, with the member id that the adapter stored.
fn mention(at: usize, id: &str, name: &str) -> Mention {
    Mention {
        at,
        member: Member::new(id, name),
    }
}

#[test]
fn a_text_mentions_one_member_by_the_user_part_of_its_jid() {
    let alice = Jid::lid("100000000000001");
    let mentioned = [(alice, mention(3, "4917000001@s.whatsapp.net", "Alice"))];
    let message = text_message(&Jid::group("123-456"), "hi @Alice!", None, &mentioned);
    let extended = message.extended_text_message.as_option().unwrap();
    assert_eq!(extended.text.as_deref(), Some("hi @100000000000001!"));
    let ctx = extended.context_info.as_option().unwrap();
    assert_eq!(ctx.mentioned_jid, ["100000000000001@lid"]);
    assert!(ctx.stanza_id.is_none(), "a mention quotes nothing");
}

#[test]
fn a_text_mentions_two_members_in_text_order_next_to_a_quote() {
    let body = "@Anna and @Bea Two";
    let mentioned = [
        (
            Jid::pn("4917000002"),
            mention(0, "4917000002@s.whatsapp.net", "Anna"),
        ),
        (
            Jid::lid("100000000000003"),
            mention(10, "100000000000003@lid", "Bea Two"),
        ),
    ];
    let message = text_message(
        &Jid::pn("4917000000"),
        body,
        Some("whatsapp:4917000000@s.whatsapp.net:Q1"),
        &mentioned,
    );
    let extended = message.extended_text_message.as_option().unwrap();
    assert_eq!(
        extended.text.as_deref(),
        Some("@4917000002 and @100000000000003")
    );
    let ctx = extended.context_info.as_option().unwrap();
    assert_eq!(
        ctx.mentioned_jid,
        ["4917000002@s.whatsapp.net", "100000000000003@lid"]
    );
    assert_eq!(ctx.stanza_id.as_deref(), Some("Q1"), "the quote stays");
}

#[tokio::test]
async fn an_edit_keeps_its_mentions() {
    let dir = tempfile::tempdir().unwrap();
    let client = offline_client(dir.path()).await;
    let mentions = vec![mention(6, "100000000000001@lid", "Alice")];
    let content = edit_content(&client, &Jid::group("123-456"), "again @Alice", mentions).await;
    let extended = content.extended_text_message.as_option().unwrap();
    assert_eq!(extended.text.as_deref(), Some("again @100000000000001"));
    let ctx = extended.context_info.as_option().unwrap();
    assert_eq!(ctx.mentioned_jid, ["100000000000001@lid"]);
}

#[tokio::test]
async fn targets_resolve_ids_and_remember_authors() {
    let (st, _rx, _d) = state();
    let conv = ConvId::new("whatsapp", CHAT);
    let unknown = st
        .target(&conv, "whatsapp:4917000000@s.whatsapp.net:MSG1")
        .await
        .unwrap();
    assert_eq!(unknown.stanza, "MSG1");
    assert_eq!(unknown.jid.to_non_ad_string(), CHAT);
    assert!(unknown.origin.is_none(), "nothing seen yet");
    unknown.ensure_own().unwrap();

    // A conversion records the author of the message under the schnattr id.
    st.convert(
        None,
        incoming("MSG1", false, "Bea", 5_000, false),
        &text("hello"),
    )
    .await;
    st.convert(
        None,
        incoming("MSG2", true, "me", 6_000, false),
        &text("mine"),
    )
    .await;
    let theirs = st
        .target(&conv, "whatsapp:4917000000@s.whatsapp.net:MSG1")
        .await
        .unwrap();
    assert_eq!(
        theirs.origin,
        Some(Origin {
            from_me: false,
            sender_key: CHAT.into(),
            participant: None,
        })
    );
    let err = theirs.ensure_own().unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    let mine = st
        .target(&conv, "whatsapp:4917000000@s.whatsapp.net:MSG2")
        .await
        .unwrap();
    assert_eq!(
        mine.origin,
        Some(Origin {
            from_me: true,
            sender_key: "me".into(),
            participant: None,
        })
    );
    mine.ensure_own().unwrap();

    for (remote, id) in [
        ("not a jid", "whatsapp:not a jid:MSG1"),
        (CHAT, "whatsapp:4917000000@s.whatsapp.net:"),
    ] {
        let err = st
            .target(&ConvId::new("whatsapp", remote), id)
            .await
            .unwrap_err();
        assert!(is_permanent(&err), "{err:#}");
    }
}

#[tokio::test]
async fn reaction_targets_know_their_writer_from_the_wire_or_the_store() {
    let (st, _rx, _d) = state();
    let group = ConvId::new("whatsapp", GROUP);
    let dm = ConvId::new("whatsapp", CHAT);
    st.remember_origin("whatsapp:123-456@g.us:THEIRS", false, CHAT, Some(LID))
        .await;
    st.remember_origin("whatsapp:123-456@g.us:MINE", true, ME, None)
        .await;
    st.remember_origin("whatsapp:4917000000@s.whatsapp.net:DM", false, CHAT, None)
        .await;
    let target = |conv: &ConvId, id: &str| {
        let (st, conv, id) = (&st, conv.clone(), id.to_owned());
        async move { st.target(&conv, &id).await.unwrap() }
    };

    // Seen this run: the participant exactly as it arrived (here a LID), whatever is stored.
    let theirs = target(&group, "whatsapp:123-456@g.us:THEIRS").await;
    assert_eq!(writer(&theirs, CHAT), (false, Writer::Wire(LID.into())));
    // Our own message sent from schnattr: our JID, in the group's mode (resolved live).
    let mine = target(&group, "whatsapp:123-456@g.us:MINE").await;
    assert_eq!(writer(&mine, "anything"), (true, Writer::Us));
    // Before a restart, only the store knows: ours by `ME`, theirs by the stored id.
    let old = target(&group, "whatsapp:123-456@g.us:OLD").await;
    assert_eq!(writer(&old, ME), (true, Writer::Us));
    assert_eq!(writer(&old, CHAT), (false, Writer::Stored(CHAT.into())));
    // Direct chats never name a participant. `from_me` still comes from the store.
    let seen = target(&dm, "whatsapp:4917000000@s.whatsapp.net:DM").await;
    assert_eq!(writer(&seen, ME), (false, Writer::Direct), "the wire wins");
    let old_dm = target(&dm, "whatsapp:4917000000@s.whatsapp.net:OLD").await;
    assert_eq!(writer(&old_dm, ME), (true, Writer::Direct));
}

#[tokio::test]
async fn reaction_keys_carry_what_the_writer_resolved_to() {
    let (st, _rx, _d) = state();
    let group = ConvId::new("whatsapp", GROUP);
    let theirs = st
        .target(&group, "whatsapp:123-456@g.us:THEIRS")
        .await
        .unwrap();
    let key = target_key(&theirs, false, Some(LID.into()));
    assert_eq!(key.remote_jid.as_deref(), Some(GROUP));
    assert_eq!(key.from_me, Some(false));
    assert_eq!(key.id.as_deref(), Some("THEIRS"));
    assert_eq!(key.participant.as_deref(), Some(LID));
    assert_eq!(
        key_text(&key),
        format!("chat={GROUP} id=THEIRS from_me=false participant={LID}")
    );
    let key = target_key(&theirs, true, None);
    assert_eq!(
        key_text(&key),
        format!("chat={GROUP} id=THEIRS from_me=true participant=-")
    );
}

#[tokio::test]
async fn group_messages_remember_their_wire_participant() {
    let (st, _rx, _d) = state();
    let mut from_group = incoming("G1", false, "Bea", 5_000, true);
    from_group.chat = GROUP;
    from_group.participant = Some(LID);
    st.convert(None, from_group, &text("hi all")).await;
    let target = st
        .target(&ConvId::new("whatsapp", GROUP), "whatsapp:123-456@g.us:G1")
        .await
        .unwrap();
    assert_eq!(
        target.origin.and_then(|o| o.participant).as_deref(),
        Some(LID)
    );
}

#[test]
fn own_reactions_edits_and_deletes_become_events() {
    let conv = ConvId::new("whatsapp", CHAT);
    let id = "whatsapp:4917000000@s.whatsapp.net:MSG1".to_owned();
    match Event::own_reaction(conv.clone(), id.clone(), "👍", false, 5_000) {
        Event::Reaction {
            conv: c,
            message_id,
            reaction,
            removed,
        } => {
            assert_eq!(c, conv);
            assert_eq!(message_id, id);
            assert_eq!(
                (
                    reaction.emoji.as_str(),
                    reaction.sender.as_str(),
                    reaction.sender_id.as_str()
                ),
                ("👍", "me", "me")
            );
            assert_eq!(reaction.ts, 5_000);
            assert!(!removed);
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        Event::own_reaction(conv.clone(), id.clone(), "👍", true, 5_001),
        Event::Reaction { removed: true, .. }
    ));

    let Event::Message(edited) = edited_event(conv.clone(), id.clone(), "again".into(), 6_000)
    else {
        panic!("edit is a message")
    };
    assert_eq!(
        (edited.id.as_str(), edited.body.as_str()),
        (id.as_str(), "again")
    );
    assert!(edited.from_me);
    assert_eq!(edited.kind, MsgKind::Text);
    assert_eq!(edited.edited_at, Some(6_000));
    assert_eq!(edited.delivery, Delivery::Sent);

    let Event::Message(deleted) = Event::own_tombstone(conv, id.clone(), 7_000) else {
        panic!("delete is a tombstone")
    };
    assert_eq!(deleted.id, id);
    assert_eq!(deleted.kind, MsgKind::Deleted);
    assert!(deleted.from_me);
    assert_eq!(
        (deleted.sender.as_str(), deleted.sender_id.as_str()),
        ("me", "me")
    );
    assert!(deleted.body.is_empty());
}

#[tokio::test]
async fn sent_messages_echo_with_their_attachments() {
    let (st, mut rx, _d) = state();
    let conv = ConvId::new("whatsapp", CHAT);
    let att = sent_attachment(
        "/tmp/photo.jpg".into(),
        "image/jpeg".into(),
        4,
        Some("photo.jpg".into()),
    );
    assert_eq!(
        (att.id.as_str(), att.size, att.filename.as_deref()),
        ("", Some(4), Some("photo.jpg"))
    );
    assert_eq!(att.local_path.as_deref(), Some(Path::new("/tmp/photo.jpg")));
    st.echo_sent(&conv, "S1", "look".into(), Some(MSG.into()), vec![att])
        .await;
    let evs = drain_events(&mut rx);
    let m = only_message(&evs);
    let id = MSG.replace("MSG1", "S1");
    assert_eq!((m.id.as_str(), m.body.as_str()), (id.as_str(), "look"));
    assert_eq!(m.reply_to.as_deref(), Some(MSG));
    assert!(m.from_me);
    assert_eq!(m.attachments[0].id, format!("{id}:a0"));
    let target = st.target(&conv, &id).await.unwrap();
    assert!(target.origin.is_some_and(|o| o.from_me), "ours to edit");
}

#[test]
fn files_upload_as_their_media_kind() {
    for (mime, kind) in [
        ("image/jpeg", "image"),
        ("video/mp4", "video"),
        ("audio/ogg", "audio"),
        ("application/pdf", "document"),
        ("", "document"),
    ] {
        assert_eq!(media_type_name(media_type_of(mime)), kind, "{mime}");
    }
}

#[test]
fn audio_with_a_caption_goes_out_as_a_document() {
    let kind = |mime, caption, voice| media_type_name(upload_type(mime, caption, voice));
    assert_eq!(kind("audio/mpeg", Some("listen"), false), "document");
    assert_eq!(kind("audio/mpeg", None, false), "audio");
    assert_eq!(kind("audio/mpeg", Some(""), false), "audio");
    assert_eq!(kind(VOICE_MIME, Some("listen"), true), "audio");
    assert_eq!(kind("image/jpeg", Some("look"), false), "image");
}

#[tokio::test]
async fn a_file_above_the_whatsapp_limit_is_refused_for_good_before_the_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("huge.mov");
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(MAX_UPLOAD).unwrap();
    refuse_too_large(&path).await.unwrap();
    file.set_len(MAX_UPLOAD + 1).unwrap();
    let err = refuse_too_large(&path).await.unwrap_err();
    assert!(
        is_permanent(&err) && err.to_string().contains("larger than WhatsApp's limit"),
        "{err:#}"
    );
}

#[test]
fn voice_sends_are_push_to_talk_with_duration_and_waveform() {
    let info = VoiceInfo {
        duration_ms: 7_250,
        samples: [0_i16, 400, 800, 1_600].repeat(64),
    };
    let options = voice_options(&info);
    assert_eq!(options.ptt, Some(true));
    assert_eq!(options.mimetype.as_deref(), Some(VOICE_MIME));
    assert_eq!(media_type_name(media_type_of(VOICE_MIME)), "audio");
    assert_eq!(options.duration_seconds, Some(7));
    let waveform = options.waveform.unwrap();
    assert_eq!(waveform.len(), 64);
    assert!(waveform.iter().all(|&level| level <= 100), "{waveform:?}");
    assert!(waveform.contains(&100), "{waveform:?}");

    // Without ffprobe and ffmpeg, the voice note goes out without both.
    let unknown = voice_options(&VoiceInfo::default());
    assert_eq!(unknown.ptt, Some(true));
    assert_eq!((unknown.duration_seconds, unknown.waveform), (None, None));
}

#[test]
fn a_queued_send_keeps_its_message_id_on_each_retry() {
    use super::send::stable_message_id;
    let conv = ConvId::new("whatsapp", "4915@s.whatsapp.net");
    let id = stable_message_id(&conv, 1_700);
    assert_eq!(id, stable_message_id(&conv, 1_700));
    assert_ne!(id, stable_message_id(&conv, 1_701));
    assert_ne!(
        id,
        stable_message_id(&ConvId::new("whatsapp", "4916@s.whatsapp.net"), 1_700)
    );
    assert!(id.starts_with("3EB0") && id.len() == 22, "{id}");
    assert!(
        id.bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
    );
}

#[test]
fn an_invalid_send_and_a_group_that_we_left_are_permanent() {
    use super::send::send_error;
    use whatsapp_rust::send::SendError;
    let refused = |code| {
        SendError::Iq(IqError::ServerError {
            code,
            text: String::new(),
            error_type: None,
            backoff: None,
        })
    };
    assert!(is_permanent(&send_error(
        &SendError::InvalidRequest("bad".into()),
        false
    )));
    assert!(!is_permanent(&send_error(&SendError::NotLoggedIn, true)));
    let left = send_error(&refused(403), true);
    assert!(is_permanent(&left));
    assert!(left.to_string().contains("not a member"), "{left}");
    assert!(is_permanent(&send_error(&refused(404), true)));
    assert!(
        !is_permanent(&send_error(&refused(404), false)),
        "only groups"
    );
    assert!(!is_permanent(&send_error(&refused(500), true)));
}

#[tokio::test]
async fn the_author_memory_drops_the_oldest_messages() {
    use super::send::ORIGIN_CACHE;
    let (st, _rx, _dir) = state();
    st.remember_origin("whatsapp:c:first", true, ME, None).await;
    for index in 0..ORIGIN_CACHE.get() {
        st.remember_origin(&format!("whatsapp:c:{index}"), true, ME, None)
            .await;
    }
    assert!(st.origins.lock().await.get("whatsapp:c:first").is_none());
    assert_eq!(st.origins.lock().await.len(), ORIGIN_CACHE.get());
}
