//! Commands without a connection, and the chat actions: mute, leave, delete, block and spam report.

use super::*;

#[tokio::test]
async fn muting_offline_fails_for_a_retry_and_a_bad_chat_for_good() {
    let (mut h, mut rx, _d) = offline_handler().await;
    for muted in [true, false] {
        let answer = h.set_muted(ConvId::new("whatsapp", CHAT), muted).await;
        let err = answer.unwrap_err();
        assert!(!is_permanent(&err), "{err:#}");
        assert!(err.to_string().contains("mute: "), "{err:#}");
    }
    let answer = h
        .set_muted(ConvId::new("whatsapp", "not a jid"), true)
        .await;
    assert!(is_permanent(&answer.unwrap_err()));
    assert!(
        drain_events(&mut rx).is_empty(),
        "the daemon stores the mute"
    );
}

#[tokio::test]
async fn offline_sends_fail_without_an_echo() {
    let (mut h, mut rx, d) = offline_handler().await;
    let conv = ConvId::new("whatsapp", CHAT);
    let text = SendText {
        reply_to: Some(MSG.into()),
        ..SendText::new(conv.clone(), "hi")
    };
    let answer = h.send_text(text).await;
    let err = answer.unwrap_err();
    assert!(err.to_string().starts_with("send: "), "{err:#}");
    assert!(!is_permanent(&err), "the outbox retries it");

    let bad = ConvId::new("whatsapp", "not a jid");
    let answer = h.send_text(SendText::new(bad, "hi")).await;
    assert!(is_permanent(&answer.unwrap_err()));

    let photo = d.path().join("photo.jpg");
    std::fs::write(&photo, b"jpeg").unwrap();
    for (path, expected) in [(photo, "upload: "), (d.path().join("gone.pdf"), "read ")] {
        let file = SendFile {
            path,
            caption: Some("look".into()),
            ..SendFile::new(conv.clone(), "")
        };
        let answer = h.send_file(file).await.answered().await;
        let err = answer.unwrap_err();
        assert!(err.to_string().starts_with(expected), "{err:#}");
    }
    assert!(drain_events(&mut rx).is_empty(), "nothing is echoed");
}

#[tokio::test]
async fn offline_reactions_edits_and_deletes_fail() {
    let (mut h, mut rx, _d) = offline_handler().await;
    let conv = ConvId::new("whatsapp", CHAT);
    h.state.remember_origin(MSG, true, "me", None).await;
    let reaction = React {
        conv: conv.clone(),
        message_id: MSG.into(),
        sender_id: ME.into(),
        emoji: "👍".into(),
        remove: false,
    };
    let answer = h.react(reaction).await;
    let err = answer.unwrap_err();
    assert!(err.to_string().starts_with("react: "), "{err:#}");
    let answer = h
        .edit(conv.clone(), MSG.into(), "again".into(), Vec::new())
        .await;
    let err = answer.unwrap_err();
    assert!(err.to_string().starts_with("edit: "), "{err:#}");
    let answer = h.delete(conv.clone(), MSG.into()).await;
    let err = answer.unwrap_err();
    assert!(err.to_string().starts_with("delete: "), "{err:#}");

    let theirs = MSG.replace("MSG1", "THEIRS");
    h.state.remember_origin(&theirs, false, CHAT, None).await;
    let answer = h
        .edit(conv.clone(), theirs.clone(), "no".into(), Vec::new())
        .await;
    assert!(is_permanent(&answer.unwrap_err()));
    let answer = h.delete(conv, theirs).await;
    assert!(is_permanent(&answer.unwrap_err()));
    assert!(drain_events(&mut rx).is_empty(), "nothing is echoed");
}

#[tokio::test]
async fn offline_downloads_fail_and_read_markers_say_so() {
    let (mut h, mut rx, _d) = offline_handler().await;
    let mut att = Attachment::new(format!("{MSG}:a0"), "image/jpeg");
    let answer = h.download(att.clone()).await.answered().await;
    let err = answer.unwrap_err();
    assert!(err.to_string().contains("no media reference"), "{err:#}");
    att.remote_ref = Some(serde_json::to_string(&media_ref()).unwrap());
    let answer = h.download(att).await.answered().await;
    let err = answer.unwrap_err();
    assert!(err.to_string().starts_with("download: "), "{err:#}");

    // Offline, receipts and the read sync fail transiently: the daemon keeps them owed. The
    // read sync goes out without `notify_senders` too. Without receipts, nothing goes out.
    for notify_senders in [true, false] {
        let receipts = vec![wa_receipt(CHAT, "A", CHAT)];
        let conv = ConvId::new("whatsapp", CHAT);
        let answer = h
            .mark_read(MarkRead::new(conv, receipts, notify_senders))
            .await;
        let err = answer.unwrap_err();
        assert!(!is_permanent(&err), "{err:#}");
        let conv = ConvId::new("whatsapp", CHAT);
        let answer = h
            .mark_read(MarkRead::new(conv, Vec::new(), notify_senders))
            .await;
        answer.expect("no receipts, no app state write");
    }
    let bad = ConvId::new("whatsapp", "not a jid");
    let answer = h.mark_read(MarkRead::new(bad, Vec::new(), true)).await;
    let err = answer.unwrap_err();
    assert!(
        is_permanent(&err),
        "a bad chat id never gets better: {err:#}"
    );
    assert!(drain_events(&mut rx).is_empty());
}

#[test]
fn spam_reports_name_the_message_as_its_stanza_arrived() {
    let chat: Jid = CHAT.parse().unwrap();
    let m = fixtures::message(
        &format!("whatsapp:{CHAT}:SPAM1"),
        &format!("whatsapp:{CHAT}"),
        1_700_000_000_500,
        false,
        "win",
    );
    let r = spam_report(&chat, &m, Some(chat.clone())).unwrap();
    assert_eq!(r.message_id, "SPAM1");
    assert_eq!(r.message_timestamp, 1_700_000_000);
    assert_eq!(r.from_jid.as_ref(), Some(&chat));
    assert!(r.participant_jid.is_none() && r.group_jid.is_none());
    assert_eq!(r.spam_flow, SpamFlow::MessageMenu);

    let group: Jid = GROUP.parse().unwrap();
    let m = fixtures::message(
        &format!("whatsapp:{GROUP}:SPAM2"),
        &format!("whatsapp:{GROUP}"),
        1_700_000_000_000,
        false,
        "join",
    );
    let lid: Jid = LID.parse().unwrap();
    let r = spam_report(&group, &m, Some(lid.clone())).unwrap();
    assert_eq!(r.from_jid.as_ref(), Some(&group));
    assert_eq!(
        r.participant_jid.as_ref(),
        Some(&lid),
        "the participant as the caller resolved it"
    );
    assert_eq!(r.group_jid.as_ref(), Some(&group));
    assert_eq!(r.spam_flow, SpamFlow::GroupSpamBannerReport);

    let unnamed = fixtures::message("whatsapp:x:", "whatsapp:x", 1, false, "");
    assert!(
        spam_report(&chat, &unnamed, None).is_none(),
        "no stanza id, nothing to report"
    );
}

#[test]
fn a_leave_refused_because_we_are_out_already_is_done() {
    let refused = |code| {
        whatsapp_rust::features::GroupError::Iq(IqError::ServerError {
            code,
            text: String::new(),
            error_type: None,
            backoff: None,
        })
    };
    assert!(already_left(&refused(403)), "not in the group");
    assert!(already_left(&refused(404)), "the group is gone");
    assert!(!already_left(&refused(500)));
    assert!(!already_left(&whatsapp_rust::features::GroupError::Iq(
        IqError::NotConnected
    )));
}

#[test]
fn a_chat_delete_covers_the_newest_message_in_seconds() {
    let group: Jid = GROUP.parse().unwrap();
    let lid: Jid = LID.parse().unwrap();
    let m = fixtures::message(
        &format!("whatsapp:{GROUP}:LAST"),
        &format!("whatsapp:{GROUP}"),
        1_700_000_000_900,
        false,
        "spam",
    );
    let range = range_upto(&group, &m.id, m.ts, m.from_me, Some(&lid)).unwrap();
    assert_eq!(range.last_message_timestamp, Some(1_700_000_000));
    assert_eq!(range.last_system_message_timestamp, None);
    let [message] = &range.messages[..] else {
        panic!("{range:?}")
    };
    assert_eq!(message.timestamp, Some(1_700_000_000));
    let key = message.key.as_option().unwrap();
    assert_eq!(key.id.as_deref(), Some("LAST"));
    assert_eq!(key.remote_jid.as_deref(), Some(GROUP));
    assert_eq!(key.from_me, Some(false));
    assert_eq!(key.participant.as_deref(), Some(LID));
    assert!(range_upto(&group, "whatsapp:x:", 1, false, None).is_none());
}

#[test]
fn a_chat_delete_up_to_our_own_reply_names_it_without_a_participant() {
    let group: Jid = GROUP.parse().unwrap();
    let lid: Jid = LID.parse().unwrap();
    let mine = fixtures::message(
        &format!("whatsapp:{GROUP}:MINE"),
        &format!("whatsapp:{GROUP}"),
        1_700_000_100_000,
        true,
        "stop it",
    );
    // `block` passes the author of the newest incoming message. Our own key must not carry it.
    let range = range_upto(&group, &mine.id, mine.ts, mine.from_me, Some(&lid)).unwrap();
    assert_eq!(range.last_message_timestamp, Some(1_700_000_100));
    let [message] = &range.messages[..] else {
        panic!("{range:?}")
    };
    let key = message.key.as_option().unwrap();
    assert_eq!(key.id.as_deref(), Some("MINE"));
    assert_eq!(key.from_me, Some(true));
    assert_eq!(key.participant, None);
}

#[tokio::test]
async fn offline_blocks_hide_unblockable_contacts_and_keep_groups_for_a_retry() {
    let (mut h, _rx, _d) = offline_handler().await;
    let last = fixtures::message(MSG, &format!("whatsapp:{CHAT}"), 1_000, false, "spam");
    let messages = BlockMessages {
        last_incoming: Some(last),
        newest: None,
    };
    let answer = h.block(ConvId::new("whatsapp", CHAT), messages).await;
    assert!(
        !answer.unwrap(),
        "no LID mapping: reported and deleted where possible, hidden locally only"
    );

    let answer = h
        .block(ConvId::new("whatsapp", GROUP), BlockMessages::default())
        .await;
    let err = answer.unwrap_err();
    assert!(err.to_string().starts_with("leave group: "), "{err:#}");
    assert!(!is_permanent(&err), "the user can try again");
}

#[tokio::test]
async fn offline_unblocks_and_chat_deletes_fail_for_the_right_reason() {
    let (mut h, mut rx, _d) = offline_handler().await;
    let contact = ConvId::new("whatsapp", CHAT);
    let bad = ConvId::new("whatsapp", "not a jid");

    assert!(is_permanent(&h.unblock(bad.clone()).await.unwrap_err()));
    let group = ConvId::new("whatsapp", GROUP);
    assert!(
        !h.unblock(group.clone()).await.unwrap(),
        "a left group has no block"
    );
    let err = h.unblock(contact.clone()).await.unwrap_err();
    assert!(is_permanent(&err), "an invalid JID is permanent");
    assert!(err.to_string().starts_with("unblock: "), "{err:#}");

    let answer = h.delete_conversation(bad, Vec::new()).await;
    assert!(is_permanent(&answer.unwrap_err()));
    let theirs = fixtures::message(MSG, &contact.to_string(), 1_000, false, "hi");
    for (conv, newest) in [
        (contact.clone(), Vec::new()),
        (contact, vec![theirs.clone()]),
        (group, vec![theirs]),
    ] {
        let err = h.delete_conversation(conv, newest).await.unwrap_err();
        assert!(err.to_string().starts_with("delete chat: "), "{err:#}");
        assert!(!is_permanent(&err), "{err:#}");
    }
    assert!(
        drain_events(&mut rx).is_empty(),
        "a failed delete emits nothing"
    );
}

#[tokio::test]
async fn an_offline_logout_says_the_device_was_not_deregistered() {
    let (mut h, _rx, _d) = offline_handler().await;
    let err = h.logout().await.unwrap_err();
    assert!(err.to_string().contains("not connected"), "{err:#}");
}

#[tokio::test]
async fn offline_group_reactions_edits_and_deletes_fail_for_a_retry() {
    let (mut h, mut rx, _d) = offline_handler().await;
    let conv = ConvId::new("whatsapp", GROUP);
    let mine = format!("whatsapp:{GROUP}:MINE");
    let theirs = format!("whatsapp:{GROUP}:THEIRS");
    h.state.remember_origin(&mine, true, "me", None).await;
    h.state.remember_origin(&theirs, false, CHAT, None).await;
    for (message_id, sender_id) in [(&mine, ME), (&theirs, CHAT)] {
        let reaction = React {
            conv: conv.clone(),
            message_id: message_id.clone(),
            sender_id: sender_id.into(),
            emoji: "👍".into(),
            remove: false,
        };
        let err = h.react(reaction).await.unwrap_err();
        assert!(err.to_string().starts_with("react: "), "{err:#}");
        assert!(!is_permanent(&err), "{err:#}");
    }
    let err = h
        .edit(conv.clone(), mine.clone(), "again".into(), Vec::new())
        .await;
    assert!(err.unwrap_err().to_string().starts_with("edit: "));
    let err = h.delete(conv, mine).await.unwrap_err();
    assert!(err.to_string().starts_with("delete: "), "{err:#}");
    assert!(drain_events(&mut rx).is_empty(), "nothing is echoed");
}
