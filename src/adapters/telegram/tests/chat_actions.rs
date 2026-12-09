//! Reads, mutes, leaves, edits, deletes and blocks through the command handler.

use super::*;

#[test]
fn a_mute_keeps_the_other_notification_settings() {
    let tl::enums::PeerNotifySettings::Settings(mut current) = notify(Some(5));
    current.show_previews = Some(false);
    current.silent = Some(true);
    current.other_sound = Some(tl::enums::NotificationSound::Default);
    for (muted, until) in [(true, i32::MAX), (false, 0)] {
        let tl::enums::InputPeerNotifySettings::Settings(s) =
            notify_settings(&current.clone().into(), muted);
        assert_eq!(s.mute_until, Some(until), "muted {muted}");
        assert_eq!((s.show_previews, s.silent), (Some(false), Some(true)));
        assert!(matches!(
            s.sound,
            Some(tl::enums::NotificationSound::Default)
        ));
    }
}

#[test]
fn message_commands_need_an_id_of_the_same_chat() {
    let conv = ConvId::new("telegram", "4711");
    assert_eq!(target(&conv, "telegram:4711:9").unwrap(), (4711, 9));
    let group = ConvId::new("telegram", "-1001234");
    assert_eq!(
        target(&group, "telegram:-1001234:3").unwrap(),
        (-1_001_234, 3)
    );

    for (conv, id) in [
        (conv.clone(), "telegram:4712:9"),
        (conv.clone(), "telegram:4711:x"),
        (conv.clone(), "signal:4711:9"),
        (conv, "9"),
        (ConvId::new("telegram", "self"), "telegram:self:9"),
    ] {
        let err = target(&conv, id).unwrap_err();
        assert!(is_permanent(&err), "{id}: {err:#}");
    }
}

#[test]
fn a_chat_we_cannot_read_any_more_is_refused_for_good() {
    for name in [
        "CHANNEL_PRIVATE",
        "CHANNEL_INVALID",
        "CHAT_ID_INVALID",
        "PEER_ID_INVALID",
        "USER_BANNED_IN_CHANNEL",
    ] {
        assert!(is_permanent(&rpc_error("mark read", &rpc(name))), "{name}");
    }
}

#[test]
fn a_read_reaches_only_up_to_the_newest_receipt() {
    let conv = ConvId::new("telegram", "4711");
    let ids = ["telegram:4711:7", "telegram:4711:12", "telegram:4711:9"];
    assert_eq!(newest_read_id(&conv, &ids.map(read_receipt)), Some(12));
    let foreign = ["telegram:4712:99", "telegram:4711:x", "telegram:4711:3"];
    assert_eq!(
        newest_read_id(&conv, &foreign.map(read_receipt)),
        Some(3),
        "other chats and malformed ids do not move it"
    );
    assert_eq!(
        newest_read_id(&conv, &[]),
        None,
        "nothing read, nothing to mark"
    );
}

#[tokio::test]
async fn reads_reach_telegram_under_every_policy_but_only_with_receipts() {
    use crate::adapters::common::Commands as _;
    let (st, client, mut rx, _dir) = harness();
    know(&st, CHAT).await;
    let mut handler = Handler {
        state: Arc::new(st),
        client,
    };
    let conv = ConvId::new("telegram", "4711");
    // No own-device sync on Telegram: `never` still marks the chat read on the network.
    for notify_senders in [false, true] {
        let read = vec![read_receipt("telegram:4711:9")];
        let read = MarkRead::new(conv.clone(), read, notify_senders);
        let answer = handler.mark_read(read).await;
        let err = answer.unwrap_err();
        assert!(!is_permanent(&err), "tried, offline, stays owed: {err:#}");
        let read = MarkRead::new(conv.clone(), Vec::new(), notify_senders);
        let answer = handler.mark_read(read).await;
        answer.expect("no receipts, no network call");
    }
    assert!(drain_events(&mut rx).is_empty());
}

#[tokio::test]
async fn muting_tries_telegram_and_a_bad_chat_id_is_permanent() {
    use crate::adapters::common::Commands as _;
    let (st, client, mut rx, _dir) = harness();
    know(&st, CHAT).await;
    let mut handler = Handler {
        state: Arc::new(st),
        client,
    };
    let answer = handler
        .set_muted(ConvId::new("telegram", "4711"), true)
        .await;
    let err = answer.unwrap_err();
    assert!(
        !is_permanent(&err),
        "tried, offline, worth a retry: {err:#}"
    );
    let answer = handler
        .set_muted(ConvId::new("telegram", "123"), true)
        .await;
    let err = answer.unwrap_err();
    assert!(
        !is_permanent(&err),
        "the look-up of the chat failed: {err:#}"
    );
    let answer = handler
        .set_muted(ConvId::new("telegram", "abc"), true)
        .await;
    assert!(is_permanent(&answer.unwrap_err()));
    assert!(
        drain_events(&mut rx).is_empty(),
        "the daemon stores the mute"
    );
}

#[test]
fn leaving_a_chat_we_are_no_longer_in_counts_as_done() {
    leave_result(Ok(())).unwrap();
    for name in ["USER_NOT_PARTICIPANT", "CHANNEL_PRIVATE"] {
        assert!(leave_result(Err(rpc(name))).is_ok(), "{name}");
    }
    let flood = leave_result(Err(rpc("FLOOD_WAIT"))).unwrap_err();
    assert!(!is_permanent(&flood), "a retry can help: {flood:#}");
    assert!(
        flood.to_string().starts_with("telegram leave:"),
        "{flood:#}"
    );
    let unknown = leave_result(Err(rpc("PEER_ID_INVALID"))).unwrap_err();
    assert!(is_permanent(&unknown), "{unknown:#}");
}

#[tokio::test]
async fn chat_actions_fail_transiently_offline_and_answer_false_where_nothing_applies() {
    let (st, client, mut rx, _dir) = harness();
    know(&st, CHAT).await;
    know_group_and_channel(&st).await;
    let user = ConvId::new("telegram", "4711");
    let group = ConvId::new("telegram", "-4712");
    let channel = ConvId::new("telegram", CHANNEL.to_string());
    let nobody = ConvId::new("telegram", "nope");

    // Block: the adapter blocks a user and leaves a group or channel. Offline, each fails, and
    // a retry can help.
    for conv in [&user, &group, &channel] {
        let err = st.block(&client, conv).await.unwrap_err();
        assert!(!is_permanent(&err), "{}: {err:#}", conv.remote);
    }
    let err = st.block(&client, &user).await.unwrap_err();
    assert!(err.to_string().starts_with("telegram block:"), "{err:#}");
    let err = st.block(&client, &nobody).await.unwrap_err();
    assert!(is_permanent(&err), "unknown chat: {err:#}");

    // Delete chat: a channel needs a message to delete up to.
    assert!(!st.delete_chat(&client, &channel, None).await.unwrap());
    let newest = Message::own(
        channel.clone(),
        format!("telegram:{CHANNEL}:7"),
        1,
        "x".into(),
        None,
        Vec::new(),
    );
    let err = st
        .delete_chat(&client, &channel, Some(&newest))
        .await
        .unwrap_err();
    assert!(
        err.to_string().starts_with("telegram delete chat:"),
        "{err:#}"
    );
    for conv in [&user, &group] {
        let err = st.delete_chat(&client, conv, None).await.unwrap_err();
        assert!(!is_permanent(&err), "{err:#}");
    }
    let err = st.delete_chat(&client, &nobody, None).await.unwrap_err();
    assert!(is_permanent(&err), "{err:#}");

    // Unblock only exists for users.
    assert!(!st.unblock(&client, &group).await.unwrap());
    assert!(!st.unblock(&client, &channel).await.unwrap());
    let err = st.unblock(&client, &user).await.unwrap_err();
    assert!(err.to_string().starts_with("telegram unblock:"), "{err:#}");
    assert!(is_permanent(
        &st.unblock(&client, &nobody).await.unwrap_err()
    ));

    // Mute reads the settings first.
    let err = st.set_muted(&client, &user, true).await.unwrap_err();
    assert!(
        err.to_string()
            .starts_with("telegram read notification settings:"),
        "{err:#}"
    );
    assert!(is_permanent(
        &st.set_muted(&client, &nobody, false).await.unwrap_err()
    ));

    // Marking read goes through the channel request for channels.
    let read = [read_receipt(&format!("telegram:{CHANNEL}:9"))];
    let err = st.mark_read(&client, &channel, &read).await.unwrap_err();
    assert!(
        err.to_string().starts_with("telegram mark read:"),
        "{err:#}"
    );
    assert!(drain_events(&mut rx).is_empty(), "nothing was accepted");
}

#[tokio::test]
async fn the_command_handler_passes_chat_actions_on_and_keeps_errors_apart() {
    use crate::{adapter::BlockMessages, adapters::common::Commands as _};
    let (st, client, mut rx, _dir) = harness();
    know(&st, CHAT).await;
    let mut handler = Handler {
        state: Arc::new(st),
        client,
    };
    let user = || ConvId::new("telegram", "4711");
    let nobody = || ConvId::new("telegram", "nope");
    let id = || "telegram:4711:9".to_owned();

    let err = handler
        .edit(user(), id(), "x".into(), Vec::new())
        .await
        .unwrap_err();
    assert!(err.to_string().starts_with("telegram edit:"), "{err:#}");
    let err = handler.delete(user(), id()).await.unwrap_err();
    assert!(err.to_string().starts_with("telegram delete:"), "{err:#}");
    let err = handler
        .block(user(), BlockMessages::default())
        .await
        .unwrap_err();
    assert!(err.to_string().starts_with("telegram block:"), "{err:#}");
    assert!(is_permanent(
        &handler
            .block(nobody(), BlockMessages::default())
            .await
            .unwrap_err()
    ));
    let err = handler.unblock(user()).await.unwrap_err();
    assert!(err.to_string().starts_with("telegram unblock:"), "{err:#}");
    let err = handler
        .delete_conversation(user(), Vec::new())
        .await
        .unwrap_err();
    assert!(
        err.to_string().starts_with("telegram delete chat:"),
        "{err:#}"
    );
    assert!(is_permanent(
        &handler
            .delete_conversation(nobody(), Vec::new())
            .await
            .unwrap_err()
    ));
    let err = handler.logout().await.unwrap_err();
    assert!(err.to_string().starts_with("sign out:"), "{err:#}");
    assert!(drain_events(&mut rx).is_empty());
}

#[tokio::test]
async fn message_commands_fail_permanently_only_for_bad_targets() {
    let (st, client, mut rx, _dir) = harness();
    let conv = ConvId::new("telegram", "4711");
    let id = || "telegram:4711:9".to_owned();
    let err = st
        .react(&client, &conv, id(), "👍".into(), false)
        .await
        .unwrap_err();
    assert!(
        !is_permanent(&err),
        "the look-up of the chat failed: {err:#}"
    );
    let err = st
        .edit(
            &client,
            &conv,
            "telegram:4712:9".into(),
            "x".into(),
            Vec::new(),
        )
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    know(&st, CHAT).await;
    for remove in [false, true] {
        let err = st
            .react(&client, &conv, id(), "👍".into(), remove)
            .await
            .unwrap_err();
        assert!(!is_permanent(&err), "{err:#}");
    }
    let err = st
        .edit(&client, &conv, id(), "x".into(), Vec::new())
        .await
        .unwrap_err();
    assert!(err.to_string().starts_with("telegram edit:"), "{err:#}");
    let err = st.delete(&client, &conv, id()).await.unwrap_err();
    assert!(err.to_string().starts_with("telegram delete:"), "{err:#}");
    assert!(
        drain_events(&mut rx).is_empty(),
        "nothing happened, nothing shown"
    );
}

#[tokio::test]
async fn accepted_changes_are_emitted() {
    let (st, client, mut rx, _dir) = harness();
    let conv = ConvId::new("telegram", "4711");
    st.emit_reaction(&conv, "telegram:4711:9".into(), "👍".into(), true)
        .await;
    assert!(matches!(
        &drain_events(&mut rx)[..],
        [Event::Reaction { removed: true, reaction, .. }] if reaction.emoji == "👍"
    ));

    st.remember(&msg(9, true), false);
    st.emit_deleted(&conv, "telegram:4711:9".into(), CHAT, 9)
        .await;
    st.emit_deleted(&conv, "telegram:4711:8".into(), CHAT, 8)
        .await;
    let events = drain_events(&mut rx);
    assert!(
        matches!(&events[..], [Event::Message(a), Event::Message(b)] if a.ts == 1_009 && b.ts > 1_009),
        "remembered messages keep their date: {events:?}"
    );

    let fetched = Ok(vec![Some(text(&client, 9, 2, "server copy"))]);
    st.emit_edited(&client, CHAT, 9, fetched, "x".into()).await;
    st.emit_edited(&client, CHAT, 9, Ok(vec![None]), "rebuilt".into())
        .await;
    let failed = Err(InvocationError::Dropped("test"));
    st.emit_edited(&client, CHAT, 9, failed, "again".into())
        .await;
    st.emit_edited(&client, CHAT, 9, Ok(Vec::new()), String::new())
        .await;
    let bodies: Vec<_> = drain_events(&mut rx)
        .into_iter()
        .filter(|e| !matches!(e, Event::Reactions { .. }))
        .map(|e| match e {
            Event::Message(m) => m.body,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(bodies, ["server copy", "rebuilt", "again"]);
}
