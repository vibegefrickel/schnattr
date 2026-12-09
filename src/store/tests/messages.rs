//! Messages: the round trip, history pages and updates in place.

use super::*;
use crate::store::messages;

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one end-to-end store scenario")]
async fn round_trip_history_unread_and_search() {
    let (dir, store) = temp_store().await;
    store.put_conv("signal:alice").await;
    store
        .put_msg(&msg(
            "signal:alice:1",
            "signal:alice",
            1000,
            false,
            "hello world",
        ))
        .await;
    store
        .put_msg(&msg(
            "signal:alice:2",
            "signal:alice",
            2000,
            true,
            "hi there",
        ))
        .await;
    store
        .put_msg(&msg(
            "signal:alice:3",
            "signal:alice",
            3000,
            false,
            "Kitty graphics rock",
        ))
        .await;
    store
        .put_msg(&msg(
            "signal:alice:3",
            "signal:alice",
            3000,
            false,
            "Kitty graphics rock",
        ))
        .await;
    store
        .touch_conversation(&"signal:alice".parse().unwrap(), 3000)
        .await
        .unwrap();

    let hist = store
        .history(&"signal:alice".parse().unwrap(), None, 10)
        .await
        .unwrap();
    assert_eq!(
        hist.iter().map(|m| m.ts).collect::<Vec<_>>(),
        vec![1000, 2000, 3000]
    );
    let older = store
        .history(&"signal:alice".parse().unwrap(), Some(3000), 1)
        .await
        .unwrap();
    assert_eq!(older.len(), 1);
    assert_eq!(older[0].ts, 2000);

    let convs = store.conversations().await.unwrap();
    assert_eq!(convs[0].unread, 2);
    assert_eq!(convs[0].last_activity, 3000);
    assert_eq!(
        store
            .unreceipted(&"signal:alice".parse().unwrap(), 0, 3000, 200)
            .await
            .unwrap()
            .len(),
        2
    );
    store
        .mark_read(&"signal:alice".parse().unwrap(), 2500)
        .await
        .unwrap();
    assert_eq!(store.conversations().await.unwrap()[0].unread, 1);
    assert_eq!(
        store
            .read_marker(&"signal:alice".parse().unwrap())
            .await
            .unwrap(),
        2500
    );

    let hits = store.search("kitty", 10, &SearchScope::All).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "signal:alice:3");
    let hits = store.search("hel", 10, &SearchScope::All).await.unwrap(); // prefix
    assert_eq!(hits.len(), 1);
    assert!(
        store
            .search("", 10, &SearchScope::All)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .search("\"quoted\" odd*chars", 10, &SearchScope::All)
            .await
            .unwrap()
            .is_empty()
    );

    // `mark_all_read` works per account and stays local.
    store
        .put_msg(&msg(
            "imessage:x:1",
            "imessage:x",
            9_000,
            false,
            "other account",
        ))
        .await;
    assert_eq!(store.mark_all_read(Some("signal")).await.unwrap(), 1);
    assert_eq!(
        store
            .read_marker(&"signal:alice".parse().unwrap())
            .await
            .unwrap(),
        3000
    );
    assert_eq!(
        store
            .read_marker(&"imessage:x".parse().unwrap())
            .await
            .unwrap(),
        0,
        "other accounts untouched"
    );
    store.mark_all_read(None).await.unwrap();
    assert_eq!(
        store
            .read_marker(&"imessage:x".parse().unwrap())
            .await
            .unwrap(),
        9_000
    );
    assert!(store.delete_message("imessage:x:1").await.unwrap());

    // The outbox: enqueue, due, backoff, permanent failure, retry and done.
    let conv_id: ConvId = "signal:alice".parse().unwrap();
    let id = store.queue_text(&conv_id, "later", None).await;
    assert_eq!(store.outbox_due("signal", 0).await.unwrap().len(), 1);
    assert!(store.outbox_due("imessage", 0).await.unwrap().is_empty());
    assert!(store.outbox_claim(id).await.unwrap());
    assert!(
        !store.outbox_claim(id).await.unwrap(),
        "one attempt at a time"
    );
    assert!(
        store.outbox_due("signal", 0).await.unwrap().is_empty(),
        "sending items are not due"
    );
    store
        .outbox_fail(id, "offline", false, 5_000)
        .await
        .unwrap();
    assert!(
        store.outbox_due("signal", 4_999).await.unwrap().is_empty(),
        "backoff respected"
    );
    let due = store.outbox_due("signal", 5_000).await.unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].attempts, 1);
    assert_eq!(due[0].last_error.as_deref(), Some("offline"));
    store.outbox_fail(id, "read-only", true, 0).await.unwrap();
    assert!(
        store
            .outbox_due("signal", i64::MAX)
            .await
            .unwrap()
            .is_empty(),
        "failed items wait for retry"
    );
    assert_eq!(
        store
            .outbox_by_local_id("signal:local:1")
            .await
            .unwrap()
            .unwrap()
            .state,
        "failed"
    );
    store.outbox_retry(id).await.unwrap();
    assert_eq!(store.outbox_due("signal", 0).await.unwrap()[0].attempts, 0);
    assert!(store.outbox_claim(id).await.unwrap());
    assert_eq!(store.outbox_recover().await.unwrap(), 1);
    assert!(
        !store.outbox_finish(id, "signal:local:1").await.unwrap(),
        "no optimistic message to remove"
    );
    assert!(store.outbox_item(id).await.unwrap().is_none());
    assert!(store.delete_message("signal:alice:2").await.unwrap());
    assert!(!store.delete_message("signal:alice:2").await.unwrap());

    // A reopen keeps the data and the FTS index.
    drop(store);
    let store = Store::open(&dir.path().join("t.db")).await.unwrap();
    assert_eq!(store.counts().await.unwrap(), (1, 2));
    assert_eq!(
        store
            .search("world", 10, &SearchScope::All)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn history_after_pages_forward_oldest_first() {
    let dir = tempfile::tempdir().unwrap();
    let store = search_store(dir.path(), &["a", "b", "c", "d", "e"]).await;
    let id: ConvId = "signal:alice".parse().unwrap();
    let ts = |(page, _): (Vec<Message>, bool)| page.into_iter().map(|m| m.ts).collect::<Vec<_>>();
    assert_eq!(ts(store.history_after(&id, 1, 2).await.unwrap()), [2, 3]);
    assert_eq!(ts(store.history_after(&id, 3, 10).await.unwrap()), [4, 5]);
    assert!(store.history_after(&id, 5, 10).await.unwrap().0.is_empty());
}

#[tokio::test]
async fn a_row_that_does_not_parse_keeps_a_page_full() {
    let dir = tempfile::tempdir().unwrap();
    let store = search_store(dir.path(), &["a", "b", "c", "d", "e"]).await;
    let id: ConvId = "signal:alice".parse().unwrap();
    sqlx::query("UPDATE messages SET data = '{\"shape\":\"unknown\"}' WHERE ts IN (2, 4)")
        .execute(&store.pool)
        .await
        .unwrap();
    let (older, full) = store.history_page(&id, None, 3).await.unwrap();
    assert_eq!(older.iter().map(|m| m.ts).collect::<Vec<_>>(), [3, 5]);
    assert!(full, "older rows are still in reach");
    let (newer, full) = store.history_after(&id, 0, 3).await.unwrap();
    assert_eq!(newer.iter().map(|m| m.ts).collect::<Vec<_>>(), [1, 3]);
    assert!(full, "newer rows are still in reach");
}

#[tokio::test]
async fn history_pages_keep_every_row_of_a_timestamp_tie() {
    let (_dir, store) = temp_store().await;
    let id: ConvId = "telegram:4711".parse().unwrap();
    // An album: five photos sharing one second, between two ordinary messages.
    for (n, ts) in [(1, 1), (2, 5), (3, 5), (4, 5), (5, 5), (6, 5), (7, 9)] {
        let m = msg(
            &format!("telegram:4711:{n}"),
            "telegram:4711",
            ts,
            false,
            "p",
        );
        store.put_msg(&m).await;
    }
    let newest = store.history(&id, None, 3).await.unwrap();
    assert_eq!(newest.len(), 6, "the page grows to the end of the tie");
    assert_eq!(newest.first().unwrap().ts, 5);
    let older = store
        .history(&id, Some(newest.first().unwrap().ts), 3)
        .await
        .unwrap();
    assert_eq!(older.len(), 1, "nothing of the tie was skipped");
    let (forward, _) = store.history_after(&id, 1, 2).await.unwrap();
    assert_eq!(forward.len(), 5, "paging forward completes the tie as well");
    assert_eq!(store.history_after(&id, 5, 2).await.unwrap().0.len(), 1);
    // A flood sharing one timestamp (a sender's choice on Signal) grows a page by a bounded
    // number of rows.
    for n in 0..messages::EDGE_RUN_MAX + 10 {
        let m = msg(
            &format!("telegram:4711:f{n}"),
            "telegram:4711",
            20,
            false,
            "f",
        );
        store.put_msg(&m).await;
    }
    let newest = store.history(&id, None, 3).await.unwrap();
    assert_eq!(newest.len(), 3 + messages::EDGE_RUN_MAX);
    assert!(newest.iter().all(|m| m.ts == 20));
}

#[tokio::test]
async fn update_message_changes_one_row_in_place() {
    let (_dir, store) = temp_store().await;
    store
        .put_msg(&msg("signal:alice:1", "signal:alice", 1, false, "hi"))
        .await;
    let changed = store
        .update_message("signal:alice:1", |m| {
            m.body.push('!');
            true
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(changed.body, "hi!");
    assert_eq!(store.stored_msg("signal:alice:1").await.body, "hi!");
    let untouched = store
        .update_message("signal:alice:1", |m| {
            m.body.clear();
            false
        })
        .await
        .unwrap()
        .unwrap();
    assert!(untouched.body.is_empty(), "the closure's view");
    assert_eq!(
        store.stored_msg("signal:alice:1").await.body,
        "hi!",
        "not written"
    );
    assert!(
        store
            .update_message("signal:alice:9", |_| true)
            .await
            .unwrap()
            .is_none()
    );
    let merged = store
        .store_message(
            msg("signal:alice:1", "signal:alice", 1, false, "new"),
            |_| Ok(conv("signal:alice")),
            |new, old| {
                let mut m = new;
                m.body = format!("{} {}", old.body, m.body);
                m
            },
        )
        .await
        .unwrap();
    assert_eq!(merged.unwrap().body, "hi! new");
    // The placeholder chat and its activity came in the same transaction.
    let c = store.stored_row(&"signal:alice".parse().unwrap()).await;
    assert_eq!(c.last_activity, 1);
}

#[tokio::test]
async fn a_replayed_message_writes_nothing() {
    let (_dir, store) = temp_store().await;
    let replay = || msg("signal:alice:1", "signal:alice", 5, false, "hi");
    let first = store
        .store_message(replay(), |_| Ok(conv("signal:alice")), |new, _| new)
        .await
        .unwrap();
    assert!(first.is_some());
    // Rewind the activity, so a second touch shows.
    sqlx::query("UPDATE conversations SET last_activity = 1 WHERE id = 'signal:alice'")
        .execute(&store.pool)
        .await
        .unwrap();
    let again = store
        .store_message(replay(), |_| Ok(conv("signal:alice")), |new, _| new)
        .await
        .unwrap();
    assert!(again.is_none(), "unchanged");
    let c = store.stored_row(&"signal:alice".parse().unwrap()).await;
    assert_eq!(c.last_activity, 1, "no touch of the activity");
}

#[tokio::test]
async fn a_stored_row_that_does_not_parse_gives_way_to_the_new_message() {
    let (_dir, store) = temp_store().await;
    store.put_conv("signal:alice").await;
    store
        .put_msg(&msg("signal:alice:1", "signal:alice", 1, false, "old"))
        .await;
    sqlx::query("UPDATE messages SET data = '{\"shape\":\"unknown\"}' WHERE id = 'signal:alice:1'")
        .execute(&store.pool)
        .await
        .unwrap();

    let stored = store
        .store_message(
            msg("signal:alice:1", "signal:alice", 1, false, "new"),
            |_| Ok(conv("signal:alice")),
            |_, _| panic!("nothing to merge with"),
        )
        .await
        .unwrap();
    assert_eq!(stored.unwrap().body, "new");
    assert_eq!(store.stored_msg("signal:alice:1").await.body, "new");
}

#[tokio::test]
async fn chat_media_lists_the_cached_pictures_and_videos_of_one_chat_oldest_first() {
    let (_dir, store) = temp_store().await;
    store.put_conv("signal:alice").await;
    store.put_conv("signal:bob").await;
    let cached = |id: &str, mime: &str| Attachment {
        local_path: Some(PathBuf::from(format!("/cache/{id}"))),
        ..Attachment::new(id.into(), mime)
    };
    let mut newest = msg("signal:alice:3", "signal:alice", 30, true, "");
    newest.attachments = vec![
        cached("3-0.png", "image/png"),
        cached("3-1.mp4", "video/mp4"),
    ];
    let mut middle = msg("signal:alice:2", "signal:alice", 20, false, "");
    middle.attachments = vec![
        Attachment {
            remote_ref: Some("r".into()),
            ..Attachment::new("2-0.jpg".into(), "image/jpeg")
        },
        cached("2-1.mov", "video/quicktime"),
    ];
    let mut oldest = msg("signal:alice:1", "signal:alice", 10, false, "");
    oldest.attachments = vec![
        cached("1-0.jpg", "image/jpeg"),
        cached("1-1.pdf", "application/pdf"),
        cached("1-2.ogg", "audio/ogg"),
    ];
    let mut other_chat = msg("signal:bob:1", "signal:bob", 15, false, "");
    other_chat.attachments = vec![cached("b-0.jpg", "image/jpeg")];
    for m in [&newest, &middle, &oldest, &other_chat] {
        store.put_msg(m).await;
    }

    let media = store
        .chat_media(&"signal:alice".parse().unwrap())
        .await
        .unwrap();
    let found: Vec<(&str, usize, String)> = media
        .iter()
        .map(|item| {
            let path = item.path.display().to_string();
            (item.message_id.as_str(), item.index, path)
        })
        .collect();
    assert_eq!(
        found,
        [
            ("signal:alice:1", 0, "/cache/1-0.jpg".to_owned()),
            ("signal:alice:2", 1, "/cache/2-1.mov".to_owned()),
            ("signal:alice:3", 0, "/cache/3-0.png".to_owned()),
            ("signal:alice:3", 1, "/cache/3-1.mp4".to_owned()),
        ]
    );
}

#[tokio::test]
async fn the_animation_mark_and_the_motion_of_an_attachment_survive_the_store() {
    let (_dir, store) = temp_store().await;
    store.put_conv("imessage:alice").await;
    let mut m = msg("imessage:alice:1", "imessage:alice", 1, false, "");
    m.attachments = vec![
        Attachment {
            animated: true,
            ..Attachment::new("imessage:alice:1:a0".into(), "video/mp4")
        },
        Attachment {
            motion: Some(PathBuf::from("/cache/1-1.mov")),
            ..Attachment::new("imessage:alice:1:a1".into(), "image/heic")
        },
    ];
    store
        .store_message(
            m,
            |_| Ok(conv("imessage:alice")),
            |_, _| panic!("nothing to merge with"),
        )
        .await
        .unwrap();
    let stored = store.stored_msg("imessage:alice:1").await;
    assert!(stored.attachments[0].animated && stored.attachments[0].motion.is_none());
    assert!(!stored.attachments[1].animated);
    assert_eq!(
        stored.attachments[1].motion.as_deref(),
        Some(Path::new("/cache/1-1.mov"))
    );
}

/// A row that this build cannot parse fails no batch, and it still counts as a row. A row
/// outside the accepted chats is not even parsed.
#[tokio::test]
async fn an_unreadable_row_counts_in_a_network_id_batch() {
    let (_dir, store) = temp_store().await;
    for id in ["telegram:4711", "telegram:4712", "telegram:-1000000000456"] {
        store.put_conv(id).await;
    }
    store
        .put_msg(&msg("telegram:4711:7", "telegram:4711", 1, false, "a"))
        .await;
    store
        .put_unreadable_message("telegram:4712:7", "telegram:4712")
        .await;
    store
        .put_unreadable_message("telegram:-1000000000456:7", "telegram:-1000000000456")
        .await;
    let mut found: Vec<(String, Option<String>)> = store
        .messages_with_network_ids("telegram", &["7".to_owned()], |remote| {
            !remote.starts_with("-100")
        })
        .await
        .unwrap()
        .into_iter()
        .map(|(network_id, m)| (network_id, m.map(|m| m.id)))
        .collect();
    found.sort();
    assert_eq!(
        found,
        [
            ("7".to_owned(), None),
            ("7".to_owned(), Some("telegram:4711:7".to_owned()))
        ]
    );
}

#[tokio::test]
async fn a_row_that_does_not_parse_fails_no_page_and_no_chat_list() {
    let (_dir, store) = temp_store().await;
    store.put_conv("signal:alice").await;
    let id: ConvId = "signal:alice".parse().unwrap();
    store
        .put_msg(&msg("signal:alice:1", "signal:alice", 1, false, "hello"))
        .await;
    store
        .put_unreadable_message("signal:alice:2", "signal:alice")
        .await;
    let page = store.history(&id, None, 10).await.unwrap();
    assert_eq!(page.len(), 1, "the readable row stays");
    let found = store.search("hello", 10, &SearchScope::All).await.unwrap();
    assert_eq!(found.len(), 1);
    store.put_conv("signal:bob").await;
    sqlx::query("UPDATE conversations SET network = '\"future\"' WHERE id = 'signal:bob'")
        .execute(&store.pool)
        .await
        .unwrap();
    let chats = store.conversations().await.unwrap();
    assert_eq!(chats.iter().map(|c| &c.id).collect::<Vec<_>>(), [&id]);
}

#[tokio::test]
async fn a_network_id_finds_its_messages_in_every_chat_of_the_account() {
    let (_dir, store) = temp_store().await;
    for id in ["telegram:4711", "telegram:-4712", "telegram:-1000000000456"] {
        store.put_conv(id).await;
    }
    store.put_conv("signal:alice").await;
    store
        .put_msg(&msg("telegram:4711:48211", "telegram:4711", 1, false, "a"))
        .await;
    store
        .put_msg(&msg(
            "telegram:-1000000000456:48211",
            "telegram:-1000000000456",
            2,
            false,
            "b",
        ))
        .await;
    store
        .put_msg(&msg(
            "telegram:-4712:482110",
            "telegram:-4712",
            3,
            false,
            "c",
        ))
        .await;
    store
        .put_msg(&msg("signal:alice:48211", "signal:alice", 4, false, "d"))
        .await;
    let network_ids = ["48211".to_owned(), "482110".to_owned()];
    let mut ids: Vec<String> = store
        .messages_with_network_ids("telegram", &network_ids, |_| true)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|(_, m)| m.map(|m| m.id))
        .collect();
    ids.sort();
    assert_eq!(
        ids,
        [
            "telegram:-1000000000456:48211",
            "telegram:-4712:482110",
            "telegram:4711:48211"
        ]
    );
    let dms_only = store
        .messages_with_network_ids("telegram", &network_ids, |remote| {
            !remote.starts_with("-100")
        })
        .await
        .unwrap();
    assert_eq!(dms_only.len(), 2, "the filter reads the remote");
    assert!(
        dms_only
            .iter()
            .any(|(id, m)| id == "482110" && m.as_ref().is_some_and(|m| m.conv.remote == "-4712"))
    );
    let plan: Vec<String> = sqlx::query(
        "EXPLAIN QUERY PLAN SELECT DISTINCT c.id AS conv, j.value AS network_id, m.data
         FROM conversations c JOIN json_each(?) j
         JOIN messages m ON m.id = c.id || ':' || j.value
         WHERE c.account = ?",
    )
    .bind("[\"1\"]")
    .bind("telegram")
    .fetch_all(&store.pool)
    .await
    .unwrap()
    .iter()
    .map(|row| row.get("detail"))
    .collect();
    assert!(
        plan.iter().any(|step| step.contains("USING INDEX")),
        "one index probe per chat and id: {plan:?}"
    );
}
