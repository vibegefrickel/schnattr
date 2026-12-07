//! One chat merged into another.

use super::*;

const LID_CHAT: &str = "whatsapp:111222@lid";
const PN_CHAT: &str = "whatsapp:4917000000@s.whatsapp.net";

/// A `WhatsApp` direct chat stored under `id`.
async fn whatsapp_chat(store: &Store, id: &str) {
    let mut c = conv(id);
    c.network = Network::Whatsapp;
    store.put_row(&c).await;
}

/// A `merge(new, old)` like the daemon's in miniature: the new copy wins, the old one adds its
/// reactions where the new has none.
fn new_wins(mut new: Message, old: Message) -> Message {
    if new.reactions.is_empty() {
        new.reactions = old.reactions;
    }
    new
}

#[tokio::test]
async fn merging_moves_history_read_state_draft_and_sends_under_the_new_key() {
    let (_dir, store) = temp_store().await;
    let (from, into): (ConvId, ConvId) = (LID_CHAT.parse().unwrap(), PN_CHAT.parse().unwrap());
    whatsapp_chat(&store, LID_CHAT).await;
    whatsapp_chat(&store, PN_CHAT).await;
    store.set_pinned(&from, true).await.unwrap();

    let peer = |mut m: Message| {
        m.sender_id = "111222@lid".into();
        m
    };
    let mut a = peer(msg(
        &format!("{LID_CHAT}:A"),
        LID_CHAT,
        10,
        false,
        "moved text",
    ));
    a.reply_to = Some(format!("{LID_CHAT}:B"));
    a.attachments = vec![Attachment::new(format!("{LID_CHAT}:A:a0"), "image/jpeg")];
    a.reactions = vec![crate::model::Reaction::new(
        "👍",
        crate::model::Author::of(false, "Bea", "111222@lid"),
        11,
    )];
    let mut b = peer(msg(
        &format!("{LID_CHAT}:B"),
        LID_CHAT,
        20,
        false,
        "lid copy",
    ));
    b.reactions = vec![crate::model::Reaction::new(
        "❤️",
        crate::model::Author::Me,
        21,
    )];
    let local = msg("whatsapp:local:7", LID_CHAT, 30, true, "queued");
    let stored_b = msg(&format!("{PN_CHAT}:B"), PN_CHAT, 20, false, "phone copy");
    for m in [&a, &b, &local, &stored_b] {
        store.put_msg(m).await;
    }
    store.mark_read(&from, 20).await.unwrap();
    store.mark_read(&into, 5).await.unwrap();
    let reply = crate::model::Draft::of("later", Some(&format!("{LID_CHAT}:A")));
    store.set_draft(&from, &reply).await.unwrap();
    store
        .queue_text(&from, "queued", Some(&format!("{LID_CHAT}:A")))
        .await;

    assert!(
        store
            .merge_conversation(&from, &into, new_wins)
            .await
            .unwrap()
    );

    assert!(store.conversation(&from).await.unwrap().is_none());
    let merged = store.stored_row(&into).await;
    assert!(merged.pinned, "the pin follows the chat");
    assert_eq!(merged.unread, 0, "the further read marker wins");
    assert_eq!(
        merged.draft,
        Some(crate::model::Draft::of(
            "later",
            Some(&format!("{PN_CHAT}:A"))
        ))
    );
    let moved = store.stored_msg(&format!("{PN_CHAT}:A")).await;
    assert_eq!(moved.conv, into);
    assert_eq!(moved.reply_to, Some(format!("{PN_CHAT}:B")));
    assert_eq!(moved.attachments[0].id, format!("{PN_CHAT}:A:a0"));
    assert_eq!(
        moved.sender_id, "4917000000@s.whatsapp.net",
        "the peer's id with the chat's"
    );
    assert_eq!(moved.reactions[0].sender_id, "4917000000@s.whatsapp.net");
    let twice = store.stored_msg(&format!("{PN_CHAT}:B")).await;
    assert_eq!(
        twice.body, "phone copy",
        "a message stored under both keys stays one row"
    );
    assert_eq!(twice.reactions.len(), 1, "merged with the moved copy");
    let kept = store.stored_msg("whatsapp:local:7").await;
    assert_eq!(kept.conv, into, "an id without the chat in it keeps its id");
    let history = store.history(&into, None, 10).await.unwrap();
    assert_eq!(history.len(), 3);
    let queued = store.outbox_due("whatsapp", i64::MAX).await.unwrap();
    assert_eq!(
        queued
            .iter()
            .map(|o| (&o.conv, o.reply_to.as_deref()))
            .collect::<Vec<_>>(),
        [(&into, Some(format!("{PN_CHAT}:A").as_str()))]
    );
    for (table, column) in [
        ("conversations", "id"),
        ("messages", "conv"),
        ("messages", "id"),
        ("read_markers", "conv"),
        ("drafts", "conv"),
        ("outbox", "conv"),
    ] {
        assert_eq!(
            rows_starting(&store, table, column, LID_CHAT).await,
            0,
            "{table}.{column}"
        );
    }
    let scope = SearchScope::All;
    let found = store.search("moved", 10, &scope).await.unwrap();
    assert_eq!(found.len(), 1, "the search index follows the moved rows");
    assert_eq!(found[0].id, format!("{PN_CHAT}:A"));
    assert!(
        store
            .search("lid copy", 10, &scope)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_merge_keeps_the_receipts_that_either_chat_owes() {
    let (_dir, store) = temp_store().await;
    let (from, into): (ConvId, ConvId) = (LID_CHAT.parse().unwrap(), PN_CHAT.parse().unwrap());
    whatsapp_chat(&store, LID_CHAT).await;
    whatsapp_chat(&store, PN_CHAT).await;
    store.mark_read(&into, 50).await.unwrap();
    store.mark_read(&from, 100).await.unwrap();
    store.receipted(&from, 100).await.unwrap();
    store
        .merge_conversation(&from, &into, new_wins)
        .await
        .unwrap();
    let owed = store.owed_receipts("whatsapp", 10).await.unwrap();
    let ranges: Vec<_> = owed
        .iter()
        .map(|o| (&o.conv, o.receipted_upto, o.owed_upto))
        .collect();
    assert_eq!(ranges, [(&into, 0, 100)]);
}

#[tokio::test]
async fn a_merge_leaves_a_row_that_does_not_parse() {
    let (_dir, store) = temp_store().await;
    let (from, into): (ConvId, ConvId) = (LID_CHAT.parse().unwrap(), PN_CHAT.parse().unwrap());
    whatsapp_chat(&store, LID_CHAT).await;
    whatsapp_chat(&store, PN_CHAT).await;
    let unreadable = format!("{LID_CHAT}:X");
    store.put_unreadable_message(&unreadable, LID_CHAT).await;
    store
        .put_msg(&msg(&format!("{LID_CHAT}:A"), LID_CHAT, 10, false, "moved"))
        .await;
    assert!(
        store
            .merge_conversation(&from, &into, new_wins)
            .await
            .unwrap()
    );
    assert_eq!(
        store.stored_msg(&format!("{PN_CHAT}:A")).await.body,
        "moved"
    );
    assert!(
        store.holds_message(&unreadable).await.unwrap(),
        "kept as it was"
    );
}

#[tokio::test]
async fn merging_into_an_unknown_key_renames_the_chat() {
    let (_dir, store) = temp_store().await;
    let (from, into): (ConvId, ConvId) = (LID_CHAT.parse().unwrap(), PN_CHAT.parse().unwrap());
    whatsapp_chat(&store, LID_CHAT).await;
    store
        .put_msg(&msg(&format!("{LID_CHAT}:A"), LID_CHAT, 10, false, "hi"))
        .await;

    assert!(
        store
            .merge_conversation(&from, &into, new_wins)
            .await
            .unwrap()
    );

    let renamed = store.stored_row(&into).await;
    assert_eq!(
        (renamed.title.as_str(), renamed.network, renamed.unread),
        ("Alice", Network::Whatsapp, 1)
    );
    assert_eq!(renamed.last_activity, 0, "as stored, the row is copied");
    assert!(store.conversation(&from).await.unwrap().is_none());
    assert_eq!(store.history(&into, None, 10).await.unwrap().len(), 1);
}

#[tokio::test]
async fn merging_a_conversation_never_stored_changes_nothing() {
    let (_dir, store) = temp_store().await;
    let (from, into): (ConvId, ConvId) = (LID_CHAT.parse().unwrap(), PN_CHAT.parse().unwrap());
    whatsapp_chat(&store, PN_CHAT).await;
    store
        .put_msg(&msg(&format!("{PN_CHAT}:A"), PN_CHAT, 10, false, "hi"))
        .await;

    assert!(
        !store
            .merge_conversation(&from, &into, new_wins)
            .await
            .unwrap()
    );

    assert_eq!(store.counts().await.unwrap(), (1, 1));
    assert!(store.conversation(&from).await.unwrap().is_none());
}

#[tokio::test]
async fn a_tombstone_or_a_later_edit_under_the_old_key_wins_the_merge() {
    use crate::model::MsgKind::{Deleted, Text};
    let (_dir, store) = temp_store().await;
    let (from, into): (ConvId, ConvId) = (LID_CHAT.parse().unwrap(), PN_CHAT.parse().unwrap());
    whatsapp_chat(&store, LID_CHAT).await;
    whatsapp_chat(&store, PN_CHAT).await;
    let pair = |id: &str, body: &str| {
        let old = msg(&format!("{LID_CHAT}:{id}"), LID_CHAT, 10, false, body);
        let new = msg(&format!("{PN_CHAT}:{id}"), PN_CHAT, 10, false, "original");
        (old, new)
    };
    let (mut gone, kept) = pair("D", "");
    gone.kind = Deleted;
    let (mut edited, plain) = pair("E", "edited");
    edited.edited_at = Some(20);
    let (mut stale, mut newer) = pair("F", "first edit");
    stale.edited_at = Some(20);
    newer.edited_at = Some(30);
    newer.body = "second edit".into();
    let (mut deleted_too, mut tombstone) = pair("G", "");
    deleted_too.edited_at = Some(40);
    tombstone.kind = Deleted;
    tombstone.body.clear();
    for m in [
        &gone,
        &kept,
        &edited,
        &plain,
        &stale,
        &newer,
        &deleted_too,
        &tombstone,
    ] {
        store.put_msg(m).await;
    }

    assert!(
        store
            .merge_conversation(&from, &into, new_wins)
            .await
            .unwrap()
    );

    let body = async |id: &str| {
        let m = store.stored_msg(&format!("{PN_CHAT}:{id}")).await;
        (m.kind, m.body)
    };
    assert_eq!(
        body("D").await,
        (Deleted, String::new()),
        "deleted content stays deleted"
    );
    assert_eq!(
        body("E").await,
        (Text, "edited".into()),
        "an edit only the old copy saw"
    );
    assert_eq!(
        body("F").await,
        (Text, "second edit".into()),
        "the later edit"
    );
    assert_eq!(
        body("G").await,
        (Deleted, String::new()),
        "a tombstone beats an edit"
    );
}
