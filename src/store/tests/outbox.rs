//! The outbox and the read receipts that reads owe.

use super::*;

#[tokio::test]
async fn a_queued_send_comes_with_its_message_and_activity() {
    let (_dir, store) = temp_store().await;
    let conv_id: ConvId = "signal:alice".parse().unwrap();
    store.put_conv("signal:alice").await;
    let send = NewSend {
        conv: &conv_id,
        kind: OutboxKind::Text,
        body: "hi",
        path: None,
        reply_to: None,
    };
    let (id, m) = store
        .outbox_enqueue(send, |local_id| {
            Message::own(
                conv_id.clone(),
                local_id.to_owned(),
                77,
                "hi".into(),
                None,
                Vec::new(),
            )
        })
        .await
        .unwrap();
    assert_eq!(m.id, format!("signal:local:{id}"));
    assert_eq!(store.stored_msg(&m.id).await.body, "hi");
    let item = store.outbox_item(id).await.unwrap().unwrap();
    assert_eq!((item.local_id, item.kind), (m.id, OutboxKind::Text));
    assert_eq!(store.stored_row(&conv_id).await.last_activity, 77);
}

#[tokio::test]
async fn two_sends_in_one_millisecond_get_keys_one_apart() {
    let (_dir, store) = temp_store().await;
    let alice: ConvId = "signal:alice".parse().unwrap();
    let telegram: ConvId = "telegram:bob".parse().unwrap();
    store.put_conv("signal:alice").await;
    store.put_conv("telegram:bob").await;
    let mut keys = Vec::new();
    // The third send comes after the clock went back: its key still grows.
    for (conv, now) in [
        (&alice, 1000),
        (&alice, 1000),
        (&alice, 500),
        (&telegram, 1000),
    ] {
        let send = NewSend {
            conv,
            kind: OutboxKind::Text,
            body: "hi",
            path: None,
            reply_to: None,
        };
        let conv_id = conv.to_string();
        let (id, _) = store
            .outbox_enqueue_at(send, |local| msg(local, &conv_id, now, true, "hi"), now)
            .await
            .unwrap();
        keys.push(store.outbox_item(id).await.unwrap().unwrap().created);
    }
    assert_eq!(keys, [1000, 1001, 1002, 1000], "the keys are per account");
}

/// What `conv` owes, as the store lists it.
fn owed(conv: &ConvId, receipted_upto: i64, owed_upto: i64) -> OwedReceipts {
    OwedReceipts {
        conv: conv.clone(),
        receipted_upto,
        owed_upto,
    }
}

#[tokio::test]
async fn receipts_owed_by_reads_here_survive_reads_elsewhere() {
    let (_dir, store) = temp_store().await;
    let alice: ConvId = "signal:alice".parse().unwrap();
    let bob: ConvId = "signal:bob".parse().unwrap();
    let other: ConvId = "signal2:carol".parse().unwrap();

    // Read elsewhere with nothing owed: the receipted position follows, nothing is owed.
    store.mark_read_settled(&alice, 50).await.unwrap();
    assert_eq!(store.receipted_marker(&alice).await.unwrap(), 50);
    assert_eq!(store.mark_read(&alice, 40).await.unwrap(), None);

    // Read here: owed until the network accepts it. Reading back only re-reports what is owed.
    assert_eq!(
        store.mark_read(&alice, 100).await.unwrap(),
        Some(owed(&alice, 50, 100))
    );
    assert_eq!(
        store.mark_read(&alice, 80).await.unwrap(),
        Some(owed(&alice, 50, 100))
    );
    assert_eq!(store.read_marker(&alice).await.unwrap(), 100);

    // A read elsewhere short of the owed end neither settles nor widens it.
    store.mark_read_settled(&alice, 90).await.unwrap();
    store.mark_read(&bob, 300).await.unwrap();
    store.mark_read(&other, 400).await.unwrap();
    assert_eq!(
        store.owed_receipts("signal", 10).await.unwrap(),
        [owed(&bob, 0, 300), owed(&alice, 50, 100)],
        "most recently read first, other accounts left out"
    );
    assert_eq!(
        store.owed_receipts("signal", 1).await.unwrap(),
        [owed(&bob, 0, 300)]
    );

    // A read elsewhere covering it settles it, and the marker follows.
    store.mark_read_settled(&alice, 200).await.unwrap();
    assert_eq!(store.read_marker(&alice).await.unwrap(), 200);
    assert_eq!(store.receipted_marker(&alice).await.unwrap(), 200);
    assert_eq!(
        store.owed_receipts("signal", 10).await.unwrap(),
        [owed(&bob, 0, 300)]
    );

    // Confirmations only move forward and start the failed passes over.
    assert_eq!(store.receipt_failed(&bob).await.unwrap(), 1);
    assert_eq!(store.receipt_failed(&bob).await.unwrap(), 2);
    store.receipted(&bob, 300).await.unwrap();
    store.receipted(&bob, 100).await.unwrap();
    assert_eq!(store.receipted_marker(&bob).await.unwrap(), 300);
    assert_eq!(store.receipt_failed(&bob).await.unwrap(), 1);
    let nobody: ConvId = "signal:nobody".parse().unwrap();
    assert_eq!(store.receipt_failed(&nobody).await.unwrap(), 0);
}

#[tokio::test]
async fn mark_all_read_never_widens_what_reads_here_owe() {
    let (_dir, store) = temp_store().await;
    let alice: ConvId = "signal:alice".parse().unwrap();
    for ts in [10, 20, 30] {
        let id = format!("signal:alice:{ts}");
        let m = msg(&id, "signal:alice", ts, false, "hi");
        store.put_msg(&m).await;
    }
    store.mark_read(&alice, 10).await.unwrap();
    store.mark_all_read(None).await.unwrap();
    assert_eq!(store.read_marker(&alice).await.unwrap(), 30);
    assert_eq!(
        store.owed_receipts("signal", 10).await.unwrap(),
        [owed(&alice, 0, 10)],
        "local only: (0, 10] stays owed, (10, 30] never becomes owed"
    );
    // Once that went out, nothing stays owed and opening the chat again sends nothing new.
    store.receipted(&alice, 10).await.unwrap();
    assert_eq!(store.mark_read(&alice, 10).await.unwrap(), None);
    assert!(store.owed_receipts("signal", 10).await.unwrap().is_empty());
}

#[tokio::test]
async fn mark_all_read_stops_at_now_when_a_sender_dates_a_message_ahead() {
    let (_dir, store) = temp_store().await;
    let alice: ConvId = "signal:alice".parse().unwrap();
    let ahead = crate::model::now_ms() + 3_600_000;
    let m = msg("signal:alice:1", "signal:alice", ahead, false, "hi");
    store.put_msg(&m).await;
    store.mark_all_read(None).await.unwrap();
    let marker = store.read_marker(&alice).await.unwrap();
    assert!(
        marker > 0 && marker <= crate::model::now_ms(),
        "the next real message still counts as unread, marker {marker}"
    );
}

#[tokio::test]
async fn a_finished_send_takes_its_optimistic_message_along() {
    let (_dir, store) = temp_store().await;
    let conv_id: ConvId = "signal:alice".parse().unwrap();
    store.put_conv("signal:alice").await;
    let send = NewSend {
        conv: &conv_id,
        kind: OutboxKind::Text,
        body: "hi",
        path: None,
        reply_to: None,
    };
    let (id, message) = store
        .outbox_enqueue(send, |local| msg(local, "signal:alice", 10, true, "hi"))
        .await
        .unwrap();
    assert!(store.outbox_finish(id, &message.id).await.unwrap());
    assert!(store.outbox_item(id).await.unwrap().is_none());
    assert!(store.message(&message.id).await.unwrap().is_none());
    assert!(
        !store.outbox_finish(id, &message.id).await.unwrap(),
        "a second finish finds nothing"
    );
}

#[tokio::test]
async fn a_send_waits_while_an_older_one_of_its_chat_waits_for_its_backoff() {
    let (_dir, store) = temp_store().await;
    let alice: ConvId = "signal:alice".parse().unwrap();
    let bob: ConvId = "signal:bob".parse().unwrap();
    let first = store.queue_text(&alice, "first", None).await;
    let second = store.queue_text(&alice, "second", None).await;
    let other = store.queue_text(&bob, "other chat", None).await;
    store
        .outbox_fail(first, "offline", false, 5_000)
        .await
        .unwrap();
    let due = |now| {
        let store = store.clone();
        async move {
            let due = store.outbox_due("signal", now).await.unwrap();
            due.iter().map(|item| item.id).collect::<Vec<_>>()
        }
    };
    assert_eq!(due(4_999).await, [other], "the second waits for the first");
    assert_eq!(due(5_000).await, [first, second, other]);
    store
        .outbox_fail(first, "read-only", true, 0)
        .await
        .unwrap();
    assert_eq!(
        due(0).await,
        [second, other],
        "a failed send waits for a retry, the later ones go"
    );
}

#[tokio::test]
async fn a_send_given_up_marks_its_message_failed_in_the_same_write() {
    use crate::model::Delivery;

    let (_dir, store) = temp_store().await;
    let conv_id: ConvId = "signal:alice".parse().unwrap();
    store.put_conv("signal:alice").await;
    let send = NewSend {
        conv: &conv_id,
        kind: OutboxKind::Text,
        body: "hi",
        path: None,
        reply_to: None,
    };
    let (id, m) = store
        .outbox_enqueue(send, |local_id| {
            Message::own(
                conv_id.clone(),
                local_id.to_owned(),
                77,
                "hi".into(),
                None,
                Vec::new(),
            )
        })
        .await
        .unwrap();

    let retried = store.outbox_fail(id, "offline", false, 5_000).await;
    assert!(
        retried.unwrap().is_none(),
        "a retry leaves the message pending"
    );
    assert_eq!(store.stored_msg(&m.id).await.delivery, m.delivery);

    let failed = store.outbox_fail(id, "read-only", true, 0).await.unwrap();
    let expected = Delivery::Failed("read-only".into());
    assert_eq!(failed.map(|m| m.delivery), Some(expected.clone()));
    assert_eq!(store.stored_msg(&m.id).await.delivery, expected);
    assert_eq!(
        store.outbox_item(id).await.unwrap().unwrap().state,
        "failed"
    );
}

/// Queue a text with its optimistic message. Returns the outbox id and the local id.
async fn queue_with_message(store: &Store, conv: &ConvId, body: &str) -> (i64, String) {
    let send = NewSend {
        conv,
        kind: OutboxKind::Text,
        body,
        path: None,
        reply_to: None,
    };
    let (id, m) = store
        .outbox_enqueue(send, |local| msg(local, &conv.to_string(), 10, true, body))
        .await
        .unwrap();
    (id, m.id)
}

#[tokio::test]
async fn a_cancelled_send_takes_its_message_along_unless_its_attempt_runs() {
    let (_dir, store) = temp_store().await;
    let conv_id: ConvId = "signal:alice".parse().unwrap();
    store.put_conv("signal:alice").await;
    let (runs, runs_local) = queue_with_message(&store, &conv_id, "runs").await;
    let (failed, failed_local) = queue_with_message(&store, &conv_id, "failed").await;

    assert!(store.outbox_claim(runs).await.unwrap());
    assert_eq!(
        store.outbox_cancel(&runs_local).await.unwrap(),
        Cancel::Sending
    );
    assert!(store.outbox_item(runs).await.unwrap().is_some());
    assert!(store.message(&runs_local).await.unwrap().is_some());
    // The attempt fails, and the item waits for its next one: now the cancel removes it.
    store.outbox_fail(runs, "offline", false, 0).await.unwrap();
    assert_eq!(
        store.outbox_cancel(&runs_local).await.unwrap(),
        Cancel::Removed(conv_id.clone())
    );
    assert!(store.outbox_item(runs).await.unwrap().is_none());
    assert!(store.message(&runs_local).await.unwrap().is_none());
    assert!(
        !store.outbox_claim(runs).await.unwrap(),
        "a worker with an old due scan gets nothing"
    );
    assert_eq!(
        store.outbox_cancel(&runs_local).await.unwrap(),
        Cancel::NotQueued
    );

    // A send that the worker gave up on goes the same way.
    store
        .outbox_fail(failed, "read-only", true, 0)
        .await
        .unwrap();
    assert_eq!(
        store.outbox_cancel(&failed_local).await.unwrap(),
        Cancel::Removed(conv_id)
    );
    assert!(store.message(&failed_local).await.unwrap().is_none());
    assert_eq!(
        store.outbox_cancel("signal:alice:2").await.unwrap(),
        Cancel::NotQueued,
        "a message on the network is not in the outbox"
    );
}

#[tokio::test]
async fn a_retry_resets_only_a_failed_send() {
    let (_dir, store) = temp_store().await;
    let conv_id: ConvId = "signal:alice".parse().unwrap();
    store.put_conv("signal:alice").await;
    let (id, local) = queue_with_message(&store, &conv_id, "hi").await;
    assert!(!store.outbox_retry(id).await.unwrap(), "a pending send");
    assert!(store.outbox_claim(id).await.unwrap());
    assert!(!store.outbox_retry(id).await.unwrap(), "a send that runs");
    assert_eq!(store.outbox_cancel(&local).await.unwrap(), Cancel::Sending);
    store.outbox_fail(id, "read-only", true, 0).await.unwrap();
    assert!(store.outbox_retry(id).await.unwrap());
    assert_eq!(
        store.outbox_item(id).await.unwrap().unwrap().state,
        "pending"
    );
}
