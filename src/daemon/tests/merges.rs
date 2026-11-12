//! Merges of re-keyed chats.

use super::*;

#[tokio::test]
async fn a_merge_moves_the_chat_under_its_new_key_and_tells_clients() {
    let mut h = harness().await;
    let (old, new): (ConvId, ConvId) =
        ("signal:old".parse().unwrap(), "signal:new".parse().unwrap());
    h.daemon
        .event(
            "signal",
            Event::Message(incoming("signal:old:1", "signal:old", 10, "hi")),
        )
        .await;
    drain_pushes(&mut h.pushes);
    let merge = |source: &ConvId, target: &ConvId| {
        let event = Event::MergeConversation {
            from: source.clone(),
            into: target.clone(),
        };
        from("signal", event)
    };
    let elsewhere: ConvId = "telegram:old".parse().unwrap();
    h.daemon.dispatch(merge(&elsewhere, &new)).await.unwrap();
    h.daemon.dispatch(merge(&old, &old)).await.unwrap();
    assert!(
        drain_pushes(&mut h.pushes).is_empty(),
        "not this account's to merge"
    );
    assert!(h.daemon.store.conversation(&old).await.unwrap().is_some());

    h.daemon.dispatch(merge(&old, &new)).await.unwrap();

    let pushed = drain_pushes(&mut h.pushes);
    assert!(
        matches!(&pushed[..], [Push::Conversation(c), Push::ConversationMerged { from, into }]
            if c.id == new && c.unread == 1 && *from == old && *into == new),
        "{pushed:?}"
    );
    let moved = h.daemon.stored_msg("signal:new:1").await;
    assert_eq!(moved.conv, new);
    assert!(
        h.daemon
            .store
            .message("signal:old:1")
            .await
            .unwrap()
            .is_none()
    );

    h.daemon.dispatch(merge(&old, &new)).await.unwrap();
    assert!(
        drain_pushes(&mut h.pushes).is_empty(),
        "a source not stored is a no-op"
    );
}

#[tokio::test]
async fn a_merge_retried_after_its_commit_still_tells_clients() {
    let mut h = harness().await;
    let (old, new): (ConvId, ConvId) =
        ("signal:old".parse().unwrap(), "signal:new".parse().unwrap());
    h.daemon
        .event(
            "signal",
            Event::Message(incoming("signal:old:1", "signal:old", 10, "hi")),
        )
        .await;
    // The first attempt stored the merge, then met a busy store before its pushes.
    let event = merge_event("signal:old", "signal:new");
    h.daemon
        .merges_due
        .lock()
        .await
        .insert((old.clone(), new.clone()));
    assert!(
        h.daemon
            .store
            .merge_conversation(&old, &new, super::super::merge::merge_message)
            .await
            .unwrap()
    );
    drain_pushes(&mut h.pushes);

    h.daemon.dispatch_retrying(event.clone()).await;
    let pushed = drain_pushes(&mut h.pushes);
    assert!(
        matches!(&pushed[..], [Push::Conversation(c), Push::ConversationMerged { from, into }]
            if c.id == new && *from == old && *into == new),
        "{pushed:?}"
    );
    assert!(h.daemon.merges_due.lock().await.is_empty());
    h.daemon.dispatch_retrying(event).await;
    assert!(
        drain_pushes(&mut h.pushes).is_empty(),
        "a merge whose pushes went out is a no-op"
    );
}

#[tokio::test]
async fn a_merge_keeps_a_deletion_only_the_old_key_saw() {
    let h = harness().await;
    let (old, new): (ConvId, ConvId) =
        ("signal:old".parse().unwrap(), "signal:new".parse().unwrap());
    let mut tombstone = incoming("signal:old:1", "signal:old", 10, "");
    tombstone.kind = MsgKind::Deleted;
    let copy = incoming("signal:new:1", "signal:new", 10, "deleted content");
    for (c, m) in [(&old, &tombstone), (&new, &copy)] {
        h.daemon.put_conv(&c.to_string()).await;
        h.daemon.put_msg(m).await;
    }
    let event = Event::MergeConversation {
        from: old,
        into: new,
    };
    h.daemon.event("signal", event).await;
    let kept = h.daemon.stored_msg("signal:new:1").await;
    assert_eq!((kept.kind, kept.body.as_str()), (MsgKind::Deleted, ""));
}

/// The adapter's word that `source` is now `target`, on the Signal account.
fn merge_event(source: &str, target: &str) -> AdapterEvent {
    let event = Event::MergeConversation {
        from: source.parse().unwrap(),
        into: target.parse().unwrap(),
    };
    from("signal", event)
}

#[tokio::test]
async fn a_merge_of_a_blocked_chat_blocks_its_new_key_instead() {
    let mut h = harness().await;
    let (old, new): (ConvId, ConvId) =
        ("signal:old".parse().unwrap(), "signal:new".parse().unwrap());
    h.daemon.put_conv("signal:old").await;
    h.daemon.store.block_conversation(&old).await.unwrap();
    h.daemon.blocked.write().await.insert(old.clone());
    // Something stored under the old key all the same, and the chat under the new one.
    let leftover = incoming("signal:old:1", "signal:old", 10, "old");
    h.daemon.put_msg(&leftover).await;
    for event in [
        Event::Conversation(conv("signal:new")),
        Event::Message(incoming("signal:new:2", "signal:new", 20, "new")),
    ] {
        h.daemon.event("signal", event).await;
    }
    drain_pushes(&mut h.pushes);

    h.daemon
        .dispatch(merge_event("signal:old", "signal:new"))
        .await
        .unwrap();

    assert_eq!(
        h.daemon.store.blocked_conversations().await.unwrap(),
        std::slice::from_ref(&new)
    );
    let blocked = h.daemon.blocked.read().await.clone();
    assert!(
        blocked.contains(&new) && !blocked.contains(&old),
        "{blocked:?}"
    );
    assert!(h.daemon.store.conversation(&new).await.unwrap().is_none());
    for id in ["signal:new:1", "signal:new:2", "signal:old:1"] {
        assert!(h.daemon.store.message(id).await.unwrap().is_none(), "{id}");
    }
    let pushed = drain_pushes(&mut h.pushes);
    assert!(
        matches!(&pushed[..], [Push::ConversationRemoved { conv }] if *conv == new),
        "{pushed:?}"
    );

    // The new key is blocked like any chat: what arrives for it stays out.
    let later = incoming("signal:new:3", "signal:new", 30, "again");
    h.daemon.event("signal", Event::Message(later)).await;
    assert!(h.daemon.store.conversation(&new).await.unwrap().is_none());
}

#[tokio::test]
async fn a_merge_into_a_blocked_chat_forgets_the_old_key() {
    let mut h = harness().await;
    let (old, new): (ConvId, ConvId) =
        ("signal:old".parse().unwrap(), "signal:new".parse().unwrap());
    h.daemon.store.block_conversation(&new).await.unwrap();
    h.daemon.blocked.write().await.insert(new.clone());
    let m = incoming("signal:old:1", "signal:old", 10, "old");
    h.daemon.event("signal", Event::Message(m)).await;
    h.daemon
        .store
        .set_draft(&old, &crate::model::Draft::of("unsent", None))
        .await
        .unwrap();
    drain_pushes(&mut h.pushes);

    h.daemon
        .dispatch(merge_event("signal:old", "signal:new"))
        .await
        .unwrap();

    assert!(h.daemon.store.conversation(&old).await.unwrap().is_none());
    assert!(h.daemon.store.conversation(&new).await.unwrap().is_none());
    for id in ["signal:old:1", "signal:new:1"] {
        assert!(h.daemon.store.message(id).await.unwrap().is_none(), "{id}");
    }
    assert_eq!(
        h.daemon.store.blocked_conversations().await.unwrap(),
        std::slice::from_ref(&new)
    );
    let pushed = drain_pushes(&mut h.pushes);
    assert!(
        matches!(&pushed[..], [Push::ConversationRemoved { conv }] if *conv == old),
        "{pushed:?}"
    );

    // Named again after it is gone: nothing to forget, nothing pushed.
    h.daemon
        .dispatch(merge_event("signal:old", "signal:new"))
        .await
        .unwrap();
    assert!(drain_pushes(&mut h.pushes).is_empty());
}

/// A chat `signal:lid` holding messages at `times`, stored past `dispatch` (as a merge finds it).
async fn lid_chat(daemon: &Daemon, times: &[i64]) {
    daemon.put_conv("signal:lid").await;
    for ts in times {
        let m = incoming(&format!("signal:lid:{ts}"), "signal:lid", *ts, "lid");
        daemon.put_msg(&m).await;
    }
}

#[tokio::test]
async fn a_merge_into_a_deleted_chat_moves_only_what_is_newer_than_the_delete() {
    let mut h = harness().await;
    let id = deleted_thread(&mut h).await;
    let mut listed = conv("signal:+49");
    listed.title = "Alice Liddell".into();
    h.daemon.event("signal", Event::Conversation(listed)).await;

    // Nothing newer than the delete (at 30): the old key goes, the chat stays deleted.
    lid_chat(&h.daemon, &[10, 30]).await;
    h.daemon
        .dispatch(merge_event("signal:lid", "signal:+49"))
        .await
        .unwrap();
    let lid: ConvId = "signal:lid".parse().unwrap();
    assert!(h.daemon.store.conversation(&lid).await.unwrap().is_none());
    assert!(h.daemon.store.conversation(&id).await.unwrap().is_none());
    assert!(
        h.daemon
            .store
            .message("signal:+49:10")
            .await
            .unwrap()
            .is_none()
    );
    let pushed = drain_pushes(&mut h.pushes);
    assert!(
        matches!(&pushed[..], [Push::ConversationRemoved { conv }] if *conv == lid),
        "{pushed:?}"
    );

    // Something newer brings the chat back under the name it was listed with, alone.
    lid_chat(&h.daemon, &[20, 40]).await;
    h.daemon
        .dispatch(merge_event("signal:lid", "signal:+49"))
        .await
        .unwrap();
    let back = h.daemon.stored_row(&id).await;
    assert_eq!(back.title, "Alice Liddell");
    let history = h.daemon.store.history(&id, None, 50).await.unwrap();
    assert_eq!(
        history.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["signal:+49:40"]
    );
    let pushed = drain_pushes(&mut h.pushes);
    assert!(
        matches!(&pushed[..], [Push::Conversation(c), Push::ConversationMerged { from, into }]
            if c.id == id && *from == lid && *into == id),
        "{pushed:?}"
    );
}

#[tokio::test]
async fn a_merge_from_a_deleted_chat_moves_nothing_older_than_its_delete() {
    let h = harness().await;
    let lid: ConvId = "signal:lid".parse().unwrap();
    h.daemon.put_conv("signal:lid").await;
    h.daemon.store.forget_conversation(&lid, 30).await.unwrap();
    lid_chat(&h.daemon, &[20, 40]).await;
    let pn = incoming("signal:+49:5", "signal:+49", 5, "phone");
    h.daemon.event("signal", Event::Message(pn)).await;

    h.daemon
        .dispatch(merge_event("signal:lid", "signal:+49"))
        .await
        .unwrap();

    let into: ConvId = "signal:+49".parse().unwrap();
    let history = h.daemon.store.history(&into, None, 50).await.unwrap();
    assert_eq!(
        history.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["signal:+49:5", "signal:+49:40"]
    );
    assert!(h.daemon.store.conversation(&lid).await.unwrap().is_none());
}

#[tokio::test]
async fn a_deleted_chat_merged_into_a_new_key_stays_deleted_until_something_newer() {
    let mut h = harness().await;
    let old = deleted_thread(&mut h).await;
    let new: ConvId = "signal:new".parse().unwrap();
    h.daemon
        .dispatch(merge_event("signal:+49", "signal:new"))
        .await
        .unwrap();

    // The old history imported again under the new key stays out.
    let again = incoming("signal:new:2", "signal:new", 20, "alice 2");
    h.daemon.event("signal", Event::Message(again)).await;
    assert!(h.daemon.store.conversation(&new).await.unwrap().is_none());
    assert!(
        h.daemon
            .store
            .message("signal:new:2")
            .await
            .unwrap()
            .is_none()
    );
    let markers = h.daemon.store.deleted_conversations().await.unwrap();
    assert!(markers.contains(&(new.clone(), 30)), "{markers:?}");
    assert!(markers.contains(&(old, 30)), "{markers:?}");

    // A newer message brings the chat back under the new key.
    let fresh = incoming("signal:new:5", "signal:new", 40, "hello again");
    h.daemon.event("signal", Event::Message(fresh)).await;
    let history = h.daemon.store.history(&new, None, 50).await.unwrap();
    assert_eq!(
        history.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["signal:new:5"]
    );
    assert!(h.daemon.store.conversation(&new).await.unwrap().is_some());
    drain_pushes(&mut h.pushes);
}

#[tokio::test]
async fn a_merge_from_a_deleted_chat_hands_its_delete_marker_to_the_new_key() {
    let h = harness().await;
    let lid: ConvId = "signal:lid".parse().unwrap();
    h.daemon.put_conv("signal:lid").await;
    h.daemon.store.forget_conversation(&lid, 30).await.unwrap();
    lid_chat(&h.daemon, &[40]).await;

    h.daemon
        .dispatch(merge_event("signal:lid", "signal:+49"))
        .await
        .unwrap();

    let into: ConvId = "signal:+49".parse().unwrap();
    let markers = h.daemon.store.deleted_conversations().await.unwrap();
    assert!(markers.contains(&(into, 30)), "{markers:?}");
}
