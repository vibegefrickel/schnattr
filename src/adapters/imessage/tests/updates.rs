//! The poll: new rows, edits, unsends, deliveries, reads and the chat set.

use super::*;

#[tokio::test]
async fn poll_is_silent_while_nothing_changed() {
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.seed(now).await;
    f.update(
        "UPDATE message SET is_read = 1, date_read = date WHERE ROWID = ?",
        1,
    )
    .await;
    let mut state = f.imported().await;
    state.poll().await.unwrap();
    assert!(
        f.drain().is_empty(),
        "first poll seeds the markers without re-reporting"
    );
    state.poll().await.unwrap();
    assert!(f.drain().is_empty());
    assert_ne!(state.chats_marker, (0, 0));
    assert_ne!(state.reads_marker, ((0, 0), 0));
}

#[tokio::test]
async fn poll_picks_up_new_rows_edits_and_unsends() {
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.seed(now).await;
    let mut state = f.imported().await;

    f.message(1, Row::incoming(20, "N1", "new", now - 60_000))
        .await;
    state.poll().await.unwrap();
    let events = f.drain();
    let msgs = messages(&events);
    assert_eq!(msgs.len(), 1);
    assert_eq!(
        (msgs[0].id.as_str(), msgs[0].body.as_str()),
        ("imessage:+4917000000001:N1", "new")
    );
    assert!(
        conversations(&events).is_empty(),
        "known chat is not announced again"
    );
    assert_eq!(state.last_rowid, 20);

    // Edited in place: the rowid does not move, date_edited does.
    f.update(
        &format!(
            "UPDATE message SET text = 'edited', date_edited = {} WHERE ROWID = ?",
            apple(now + 1000)
        ),
        20,
    )
    .await;
    state.poll().await.unwrap();
    let events = f.drain();
    let msgs = messages(&events);
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].body, "edited");
    assert_eq!(msgs[0].edited_at, Some(now + 1000));
    state.poll().await.unwrap();
    assert!(f.drain().is_empty(), "an edit is reported once");

    f.update(
        &format!(
            "UPDATE message SET date_retracted = {} WHERE ROWID = ?",
            apple(now + 2000)
        ),
        20,
    )
    .await;
    state.poll().await.unwrap();
    let events = f.drain();
    let msgs = messages(&events);
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].kind, MsgKind::Deleted);
    assert_eq!(msgs[0].id, "imessage:+4917000000001:N1");
}

#[tokio::test]
async fn poll_follows_delivery_of_outgoing_rows_until_read() {
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.seed(now).await;
    let mut state = f.imported().await;

    f.message(1, Row::outgoing(30, "O1", "sent", now - 30_000))
        .await;
    state.poll().await.unwrap();
    let events = f.drain();
    assert_eq!(messages(&events)[0].delivery, Delivery::Sent);
    assert!(state.watched.contains_key(&30));

    f.update(
        &format!(
            "UPDATE message SET date_delivered = {} WHERE ROWID = ?",
            apple(now - 20_000)
        ),
        30,
    )
    .await;
    state.poll().await.unwrap();
    let events = f.drain();
    assert_eq!(messages(&events)[0].delivery, Delivery::Delivered);

    state.poll().await.unwrap();
    assert!(
        f.drain().is_empty(),
        "unchanged delivery state is not re-emitted"
    );

    f.update(
        &format!(
            "UPDATE message SET date_read = {} WHERE ROWID = ?",
            apple(now - 10_000)
        ),
        30,
    )
    .await;
    state.poll().await.unwrap();
    let events = f.drain();
    assert_eq!(messages(&events)[0].delivery, Delivery::Read);
    assert!(!state.watched.contains_key(&30), "read is final");

    f.message(
        1,
        Row {
            error: 22,
            ..Row::outgoing(31, "O2", "failed", now - 5_000)
        },
    )
    .await;
    state.poll().await.unwrap();
    let events = f.drain();
    assert_eq!(
        messages(&events)[0].delivery,
        Delivery::Failed("error 22".into())
    );
    assert!(!state.watched.contains_key(&31), "failed is final");
}

#[tokio::test]
async fn poll_reports_reads_on_the_phone_once() {
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.seed(now).await;
    f.message(1, Row::incoming(20, "N1", "new", now - 60_000))
        .await;
    let mut state = f.imported().await;

    f.update(
        "UPDATE message SET is_read = 1, date_read = date WHERE ROWID = ?",
        20,
    )
    .await;
    state.poll().await.unwrap();
    assert_eq!(
        read_markers(&f.drain()),
        vec![(ALICE.to_owned(), now - 60_000)]
    );
    state.poll().await.unwrap();
    assert!(f.drain().is_empty(), "no duplicate Read");

    // When an older row becomes read, the marker does not move backwards.
    f.update(
        "UPDATE message SET is_read = 1, date_read = date WHERE ROWID = ?",
        1,
    )
    .await;
    state.poll().await.unwrap();
    assert!(read_markers(&f.drain()).is_empty());
}

#[tokio::test]
async fn poll_reports_reads_of_rows_older_than_a_week() {
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.seed(now).await;
    let month_ago = now - 30 * 24 * HOUR;
    f.message(4, Row::incoming(20, "OLD", "old", month_ago))
        .await;
    // An unread row in a chat that Messages files as junk does not hold the floor down.
    f.chat(5, "junk", None, 45).await;
    f.update("UPDATE chat SET is_filtered = 1 WHERE ROWID = ?", 5)
        .await;
    f.message(5, Row::incoming(21, "JUNK", "win", now - 300 * 24 * HOUR))
        .await;
    let mut state = f.imported().await;
    assert_eq!(
        state.read_floor,
        apple(month_ago) - 1,
        "the import sets the floor"
    );
    state.poll().await.unwrap();
    f.drain();

    f.update(
        "UPDATE message SET is_read = 1, date_read = date WHERE ROWID = ?",
        20,
    )
    .await;
    state.poll().await.unwrap();
    assert_eq!(
        read_markers(&f.drain()),
        vec![(BOB.to_owned(), month_ago)],
        "the poll starts at the oldest unread row, not a week back"
    );
    assert!(
        state.read_floor >= apple(now - 8 * 24 * HOUR),
        "no unread row is left, so the floor moves back to a week"
    );
}

#[tokio::test]
async fn chats_messages_files_under_unknown_senders_or_junk_are_hidden_until_listed() {
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.seed(now).await;
    // Bob wrote once, but Messages filed him under unknown senders.
    f.message(
        4,
        Row {
            handle_id: Some(2),
            ..Row::incoming(40, "B1", "hey", now - 2 * HOUR)
        },
    )
    .await;
    f.update("UPDATE chat SET is_filtered = 1 WHERE ROWID = ?", 4)
        .await;
    let mut state = f.imported().await;
    assert!(
        !state.chat_by_rowid.contains_key(&4),
        "hidden, like in Messages"
    );
    state.poll().await.unwrap();
    assert!(f.drain().is_empty(), "nothing changed");

    // The user adds Bob to Contacts. Messages lists the chat, and so do we, with what it already
    // has.
    f.update("UPDATE chat SET is_filtered = 0 WHERE ROWID = ?", 4)
        .await;
    state.poll().await.unwrap();
    let events = f.drain();
    let convs = conversations(&events);
    assert_eq!(convs.len(), 1, "{events:?}");
    assert_eq!(convs[0].id.remote, BOB);
    let msgs = messages(&events);
    assert_eq!(msgs.len(), 1);
    assert_eq!(
        (msgs[0].sender_id.as_str(), msgs[0].body.as_str()),
        (BOB, "hey")
    );
    state.poll().await.unwrap();
    assert!(f.drain().is_empty(), "announced once");

    // Reported as junk: gone, like in Messages.
    f.update("UPDATE chat SET is_filtered = 2 WHERE ROWID = ?", 4)
        .await;
    state.poll().await.unwrap();
    let events = f.drain();
    assert!(
        matches!(&events[..], [Event::ConversationRemoved { conv }] if conv.remote == BOB),
        "{events:?}"
    );
    assert!(!state.chat_by_rowid.contains_key(&4));
}

#[tokio::test]
async fn poll_announces_new_chats_and_removes_deleted_ones() {
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.seed(now).await;
    let mut state = f.imported().await;

    // Bob's empty chat gets its first message.
    f.message(
        4,
        Row {
            handle_id: Some(2),
            ..Row::incoming(40, "B1", "hey", now - 1000)
        },
    )
    .await;
    state.poll().await.unwrap();
    let events = f.drain();
    let convs = conversations(&events);
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].id.remote, BOB);
    assert_eq!(messages(&events)[0].sender_id, BOB);

    // The user deletes the chat of Alice in Messages.app. Its messages move to Recently Deleted,
    // and the chat row stays.
    sqlx::raw_sql(
        "INSERT INTO chat_recoverable_message_join (chat_id, message_id, delete_date)
             SELECT chat_id, message_id, 1 FROM chat_message_join WHERE chat_id = 1;
         DELETE FROM chat_message_join WHERE chat_id = 1;",
    )
    .execute(&f.writer)
    .await
    .unwrap();
    state.poll().await.unwrap();
    let events = f.drain();
    assert!(
        matches!(&events[..], [Event::ConversationRemoved { conv }] if conv.remote == ALICE),
        "{events:?}"
    );
    assert!(!state.chat_by_rowid.contains_key(&1));
    assert!(state.chat_by_rowid.contains_key(&4));

    // A delete that drops the chat row removes the chat too.
    sqlx::raw_sql(
        "DELETE FROM chat WHERE ROWID = 4; DELETE FROM chat_message_join WHERE chat_id = 4;",
    )
    .execute(&f.writer)
    .await
    .unwrap();
    state.poll().await.unwrap();
    let events = f.drain();
    assert!(
        matches!(&events[..], [Event::ConversationRemoved { conv }] if conv.remote == BOB),
        "{events:?}"
    );
}

#[tokio::test]
async fn a_chat_whose_messages_expired_stays() {
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.seed(now).await;
    let mut state = f.imported().await;

    // "Keep Messages" deletes the old messages of Alice. The chat row stays.
    sqlx::raw_sql(
        "DELETE FROM chat_message_join WHERE chat_id = 1; DELETE FROM message WHERE ROWID = 1;",
    )
    .execute(&f.writer)
    .await
    .unwrap();
    state.poll().await.unwrap();
    let events = f.drain();
    assert!(events.is_empty(), "our copy is the only one: {events:?}");
    assert!(!state.chat_by_rowid.contains_key(&1));

    // A new message lists the chat again.
    f.message(1, Row::incoming(30, "N1", "back", now - 1000))
        .await;
    state.poll().await.unwrap();
    let events = f.drain();
    assert_eq!(conversations(&events).len(), 1, "{events:?}");
    assert_eq!(messages(&events).len(), 1, "{events:?}");
}

#[tokio::test]
async fn a_failed_emit_keeps_the_row_for_the_next_poll() {
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.seed(now).await;
    let mut state = f.imported().await;

    // A row with an attachment, while the attachment query fails (as on SQLITE_BUSY).
    f.message(
        1,
        Row {
            has_attachments: true,
            ..Row::incoming(20, "N1", "pic", now - 1000)
        },
    )
    .await;
    sqlx::raw_sql("ALTER TABLE attachment RENAME TO attachment_away")
        .execute(&f.writer)
        .await
        .unwrap();
    state.poll().await.unwrap_err();
    assert!(messages(&f.drain()).is_empty());
    assert_eq!(state.last_rowid, 2, "the cursor stays before the row");

    sqlx::raw_sql("ALTER TABLE attachment_away RENAME TO attachment")
        .execute(&f.writer)
        .await
        .unwrap();
    state.poll().await.unwrap();
    let events = f.drain();
    assert_eq!(messages(&events).len(), 1, "{events:?}");
    assert_eq!(state.last_rowid, 20);
}

#[tokio::test]
async fn a_group_rename_or_member_change_announces_the_chat_again() {
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.seed(now).await;
    f.message(
        2,
        Row {
            handle_id: Some(1),
            ..Row::incoming(10, "G1", "hello team", now - HOUR)
        },
    )
    .await;
    let mut state = f.imported().await;

    // Messages renames the chat and writes the event row. The chat ids stay the same.
    f.update("UPDATE chat SET display_name = 'Crew' WHERE ROWID = ?", 2)
        .await;
    f.message(
        2,
        Row {
            handle_id: Some(1),
            item_type: 2,
            group_title: Some("Crew"),
            ..Row::incoming(11, "G2", "", now - 1000)
        },
    )
    .await;
    state.poll().await.unwrap();
    let events = f.drain();
    let convs = conversations(&events);
    assert_eq!(convs.len(), 1, "{events:?}");
    assert_eq!(convs[0].id.remote, "chat123");
    assert_eq!(convs[0].title, "Crew");
    assert_eq!(convs[0].participants.len(), 2, "the members come along");

    // A third member joins.
    f.handle(3, "+4917000000003", &[2]).await;
    f.message(
        2,
        Row {
            handle_id: Some(1),
            item_type: 1,
            ..Row::incoming(12, "G3", "", now - 500)
        },
    )
    .await;
    state.poll().await.unwrap();
    let events = f.drain();
    let convs = conversations(&events);
    assert_eq!(convs.len(), 1, "{events:?}");
    assert_eq!(convs[0].participants.len(), 3);

    // A plain message does not announce the chat again.
    f.message(1, Row::incoming(13, "N1", "hi", now - 100)).await;
    state.poll().await.unwrap();
    assert!(conversations(&f.drain()).is_empty());
}

#[tokio::test]
async fn an_edit_inside_the_window_is_found_at_once_and_one_outside_by_the_full_pass() {
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.seed(now).await;
    // Sent 10 minutes before the start: an edit is still allowed.
    f.message(1, Row::incoming(20, "E1", "typo", now - 10 * 60_000))
        .await;
    // Sent an hour before the start: no edit can arrive any more.
    f.message(1, Row::incoming(21, "E2", "old", now - HOUR))
        .await;
    let mut state = f.imported().await;

    f.update(
        &format!(
            "UPDATE message SET text = 'fixed', date_edited = {} WHERE ROWID = ?",
            apple(now + 1000)
        ),
        20,
    )
    .await;
    // An edit date far after the send: the windowed poll cannot see it.
    f.update(
        &format!(
            "UPDATE message SET text = 'late', date_edited = {} WHERE ROWID = ?",
            apple(now + 2000)
        ),
        21,
    )
    .await;
    state.poll().await.unwrap();
    let events = f.drain();
    let msgs = messages(&events);
    assert_eq!(msgs.len(), 1, "{events:?}");
    assert_eq!(msgs[0].id, "imessage:+4917000000001:E1");
    assert_eq!(msgs[0].body, "fixed");
    state.poll().await.unwrap();
    assert!(
        messages(&f.drain()).is_empty(),
        "the window hides the late edit"
    );

    // After `FULL_CHANGE_PASS`, one pass without the window brings it.
    state.full_change_pass_at = std::time::Instant::now();
    state.poll().await.unwrap();
    let events = f.drain();
    let msgs = messages(&events);
    assert_eq!(msgs.len(), 1, "{events:?}");
    assert_eq!(msgs[0].id, "imessage:+4917000000001:E2");
    assert_eq!(msgs[0].body, "late");
    assert!(state.full_change_pass_at > std::time::Instant::now());
    state.poll().await.unwrap();
    assert!(
        messages(&f.drain()).is_empty(),
        "the late edit is reported once"
    );

    // The fixture has no Apple indexes. chat.db has an index on `date`, so add one.
    sqlx::query("CREATE INDEX message_idx_date ON message (date)")
        .execute(&f.writer)
        .await
        .unwrap();
    // A fresh read-only pool, as the adapter has: an older connection can keep the old schema.
    let reader = open(&f.path).await.unwrap();
    let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
        "EXPLAIN QUERY PLAN {MESSAGE_SELECT} {CHANGED_ROWS}"
    )))
    .bind(apple(now) - CHANGE_WINDOW)
    .bind(apple(now))
    .fetch_all(&reader)
    .await
    .unwrap()
    .iter()
    .map(|r| sqlx::Row::get(r, "detail"))
    .collect();
    assert!(
        plan.iter()
            .any(|d| d.starts_with("SEARCH m USING INDEX message_idx_date (date>?)")),
        "{plan:?}"
    );
}

#[tokio::test]
async fn the_reads_marker_reads_only_the_read_index() {
    let f = Fixture::new().await;
    // The read index of chat.db, with the column that the fixture leaves out.
    sqlx::raw_sql(
        "ALTER TABLE message ADD COLUMN is_finished INTEGER;
         CREATE INDEX message_idx_is_read ON message (is_read, is_from_me, is_finished);",
    )
    .execute(&f.writer)
    .await
    .unwrap();
    // A fresh read-only pool, as the adapter has: an older connection can keep the old schema.
    let reader = open(&f.path).await.unwrap();
    let plan = async |query: &str| -> String {
        sqlx::query(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {query}")))
            .fetch_all(&reader)
            .await
            .unwrap()
            .iter()
            .map(|r| sqlx::Row::get::<String, _>(r, "detail"))
            .collect::<Vec<_>>()
            .join("; ")
    };
    let marker = plan(READS_MARKER).await;
    assert!(
        marker.contains("USING COVERING INDEX message_idx_is_read"),
        "{marker}"
    );
    // The marker before: each read incoming row goes to the table for its `date_read`.
    let before =
        plan("SELECT COUNT(*), MAX(date_read) FROM message WHERE is_from_me = 0 AND is_read = 1")
            .await;
    assert!(!before.contains("COVERING"), "{before}");
}

#[tokio::test]
async fn poll_reports_a_new_row_that_arrives_read() {
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.seed(now).await;
    let mut state = f.imported().await;
    state.poll().await.unwrap();
    f.drain();

    let mut row = Row::incoming(20, "N1", "read on the phone", now - 60_000);
    row.is_read = true;
    row.date_read_ms = now - 30_000;
    f.message(1, row).await;
    state.poll().await.unwrap();
    assert_eq!(
        read_markers(&f.drain()),
        vec![(ALICE.to_owned(), now - 60_000)]
    );
}

#[tokio::test]
async fn an_edit_that_syncs_after_a_newer_one_is_reported_once() {
    async fn edit(f: &Fixture, rowid: i64, text: &str, at: i64) {
        f.update(
            &format!(
                "UPDATE message SET text = '{text}', date_edited = {} WHERE ROWID = ?",
                apple(at)
            ),
            rowid,
        )
        .await;
    }
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.seed(now).await;
    f.message(1, Row::incoming(20, "E1", "one", now - 5 * 60_000))
        .await;
    f.message(1, Row::incoming(21, "E2", "two", now - 5 * 60_000))
        .await;
    f.message(1, Row::incoming(22, "E3", "three", now - HOUR))
        .await;
    let mut state = f.imported().await;
    let bodies = |events: &[Event]| -> Vec<String> {
        messages(events).iter().map(|m| m.body.clone()).collect()
    };

    // Edited before the start, synced after it.
    edit(&f, 20, "one, fixed", now - 60_000).await;
    state.poll().await.unwrap();
    assert_eq!(bodies(&f.drain()), ["one, fixed"]);

    edit(&f, 21, "two, fixed", now + 10 * 60_000).await;
    state.poll().await.unwrap();
    assert_eq!(bodies(&f.drain()), ["two, fixed"]);
    // An older edit that syncs after the newer one.
    edit(&f, 20, "one, again", now + 5 * 60_000).await;
    state.poll().await.unwrap();
    assert_eq!(bodies(&f.drain()), ["one, again"]);
    state.poll().await.unwrap();
    assert!(f.drain().is_empty(), "each edit is reported once");

    // 25 minutes older than the newest edit: only the full pass reaches it, and only once.
    edit(&f, 22, "three, fixed", now - 15 * 60_000).await;
    state.poll().await.unwrap();
    assert!(f.drain().is_empty(), "the window hides it");
    state.full_change_pass_at = std::time::Instant::now();
    state.poll().await.unwrap();
    assert_eq!(bodies(&f.drain()), ["three, fixed"]);
    state.full_change_pass_at = std::time::Instant::now();
    state.poll().await.unwrap();
    assert!(f.drain().is_empty(), "the full pass reports each edit once");
}

#[tokio::test]
async fn an_edit_from_a_clock_ahead_does_not_hide_the_next_edits() {
    let mut f = Fixture::new().await;
    let now = now_ms();
    f.seed(now).await;
    f.message(1, Row::incoming(20, "E1", "one", now - 5 * 60_000))
        .await;
    f.message(1, Row::incoming(21, "E2", "two", now - 5 * 60_000))
        .await;
    let mut state = f.imported().await;
    let edit = |text: &str, at: i64| {
        format!(
            "UPDATE message SET text = '{text}', date_edited = {} WHERE ROWID = ?",
            apple(at)
        )
    };

    f.update(&edit("one, ahead", now + 2 * 24 * HOUR), 20).await;
    state.poll().await.unwrap();
    assert_eq!(messages(&f.drain())[0].body, "one, ahead");

    f.update(&edit("two, fixed", now_ms()), 21).await;
    state.poll().await.unwrap();
    let events = f.drain();
    let bodies: Vec<&str> = messages(&events).iter().map(|m| m.body.as_str()).collect();
    assert_eq!(
        bodies,
        ["two, fixed"],
        "the window still reaches the rows of now"
    );
}
