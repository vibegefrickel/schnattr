//! Conversation rows: mute, pictures, pins, blocks, deletes, unlisted chats and drafts.

use super::*;

#[tokio::test]
async fn dotted_workspace_accounts_survive_the_store() {
    let (_dir, store) = temp_store().await;
    let id: ConvId = "slack.acme:C123".parse().unwrap();
    store.put_conv("slack.acme:C123").await;
    store.put_conv("slack.other:C123").await;
    let message = msg(
        "slack.acme:C123:1712345678.123456",
        "slack.acme:C123",
        1_712_345_678_123,
        false,
        "hi",
    );
    store.put_msg(&message).await;
    assert_eq!(
        store.conversation_ids("slack.acme").await.unwrap(),
        ["slack.acme:C123".parse::<ConvId>().unwrap()]
    );
    assert_eq!(store.stored_row(&id).await.id, id);
    let history = store.history(&id, None, 10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].conv, id);
    assert_eq!(history[0].id, "slack.acme:C123:1712345678.123456");
    assert!(
        store
            .history(&"slack.other:C123".parse().unwrap(), None, 10)
            .await
            .unwrap()
            .is_empty(),
        "the same channel id in another workspace is another conversation"
    );
}

/// `conv` as an adapter announces it, with the network's mute (`None`: not reported).
fn announced(id: &str, network_muted: Option<bool>) -> Conversation {
    Conversation {
        network_muted,
        ..conv(id)
    }
}

async fn muted(store: &Store, id: &ConvId) -> bool {
    store.stored_row(id).await.muted
}

#[tokio::test]
async fn an_unreported_mute_keeps_the_stored_one() {
    let (_dir, store) = temp_store().await;
    let id: ConvId = "signal:alice".parse().unwrap();
    assert!(!store.set_muted(&id, true).await.unwrap(), "unknown chat");
    let loud = Conversation {
        muted: true,
        ..conv("signal:alice")
    };
    store.put_row(&loud).await;
    assert!(
        !muted(&store, &id).await,
        "an adapter's `muted` is not a report"
    );
    assert!(store.set_muted(&id, true).await.unwrap());
    assert!(
        !store.set_muted(&id, true).await.unwrap(),
        "no change, nothing to push"
    );
    store.put_row(&announced("signal:alice", None)).await;
    assert!(muted(&store, &id).await);
    assert!(store.set_muted(&id, false).await.unwrap());
    store.put_row(&loud).await;
    assert!(!muted(&store, &id).await);
}

#[tokio::test]
async fn a_reported_mute_follows_the_network_both_ways() {
    let (_dir, store) = temp_store().await;
    let id: ConvId = "telegram:7".parse().unwrap();
    store.put_row(&announced("telegram:7", Some(true))).await;
    assert!(
        muted(&store, &id).await,
        "a new chat takes the network's mute"
    );
    store.put_row(&announced("telegram:7", Some(false))).await;
    assert!(!muted(&store, &id).await, "unmuted on the phone");
    store.set_muted(&id, true).await.unwrap();
    store.put_row(&announced("telegram:7", None)).await;
    assert!(
        muted(&store, &id).await,
        "a confirmed `:mute` holds until the next report"
    );
    store.put_row(&announced("telegram:7", Some(false))).await;
    assert!(!muted(&store, &id).await, "and the report wins");
}

#[tokio::test]
async fn a_picture_goes_only_when_the_network_removes_it() {
    let (_dir, store) = temp_store().await;
    let id: ConvId = "signal:alice".parse().unwrap();
    let avatar = async |c: Conversation| {
        store.put_row(&c).await;
        store.stored_row(&id).await.avatar
    };
    let picture = PathBuf::from("/m/avatars/alice.img");
    let with_picture = Conversation {
        avatar: Some(picture.clone()),
        ..conv("signal:alice")
    };
    assert_eq!(avatar(with_picture.clone()).await, Some(picture.clone()));
    assert_eq!(
        avatar(conv("signal:alice")).await,
        Some(picture.clone()),
        "an announce without a picture keeps it"
    );
    let removed = Conversation {
        avatar_removed: true,
        ..conv("signal:alice")
    };
    assert_eq!(
        avatar(removed.clone()).await,
        None,
        "removed on the network"
    );
    assert_eq!(avatar(conv("signal:alice")).await, None);
    assert_eq!(
        avatar(with_picture).await,
        Some(picture.clone()),
        "a new picture"
    );
    let removed_but_named = Conversation {
        avatar: Some(picture),
        ..removed
    };
    assert_eq!(
        avatar(removed_but_named).await,
        None,
        "removal wins over a stale path"
    );
}

#[tokio::test]
async fn a_group_announce_without_members_keeps_the_stored_names() {
    let (_dir, store) = temp_store().await;
    let id: ConvId = "telegram:-7".parse().unwrap();
    let names = async |c: Conversation| {
        store.put_row(&c).await;
        let names = store.stored_row(&id).await.participants;
        crate::model::fixtures::names_of(&names)
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let group = |participants: &[&str]| Conversation {
        kind: ConvKind::Group,
        participants: crate::model::fixtures::members(participants),
        ..conv("telegram:-7")
    };
    assert_eq!(names(group(&["Anna", "Bea"])).await, ["Anna", "Bea"]);
    assert_eq!(
        names(group(&[])).await,
        ["Anna", "Bea"],
        "no member list in this run"
    );
    assert_eq!(names(group(&["Anna"])).await, ["Anna"], "a new list wins");
    let direct = Conversation {
        kind: ConvKind::Dm,
        ..group(&[])
    };
    assert!(names(direct).await.is_empty(), "a direct chat lists nobody");
}

#[tokio::test]
async fn pins_are_the_users_alone() {
    let (_dir, store) = temp_store().await;
    let id: ConvId = "signal:alice".parse().unwrap();
    assert!(!store.set_pinned(&id, true).await.unwrap(), "unknown chat");
    let pinned = Conversation {
        pinned: true,
        ..conv("signal:alice")
    };
    store.put_row(&pinned).await;
    assert!(!store.stored_row(&id).await.pinned, "an adapter cannot pin");
    assert!(store.set_pinned(&id, true).await.unwrap());
    store.put_conv("signal:alice").await;
    assert!(store.stored_row(&id).await.pinned);
    assert!(store.conversations().await.unwrap()[0].pinned);
    assert!(store.set_pinned(&id, false).await.unwrap());
    store.put_row(&pinned).await;
    assert!(!store.stored_row(&id).await.pinned, "nor re-pin");
}

#[tokio::test]
async fn empty_conversations_go_unless_pinned_or_muted() {
    let (_dir, store) = temp_store().await;
    for id in [
        "signal:empty",
        "signal:pinned",
        "signal:muted",
        "signal:alice",
    ] {
        store.put_conv(id).await;
    }
    store
        .set_pinned(&"signal:pinned".parse().unwrap(), true)
        .await
        .unwrap();
    store
        .set_muted(&"signal:muted".parse().unwrap(), true)
        .await
        .unwrap();
    store
        .put_msg(&msg("signal:alice:1", "signal:alice", 1, false, "hi"))
        .await;
    assert_eq!(store.delete_empty_conversations().await.unwrap(), 1);
    let mut ids: Vec<String> = store
        .conversations()
        .await
        .unwrap()
        .iter()
        .map(|c| c.id.to_string())
        .collect();
    ids.sort();
    assert_eq!(ids, ["signal:alice", "signal:muted", "signal:pinned"]);
}

#[tokio::test]
async fn blocking_forgets_the_conversation_and_survives_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::open(&path).await.unwrap();
    let spam: ConvId = "telegram:666".parse().unwrap();
    let kept: ConvId = "telegram:42".parse().unwrap();
    for id in [&spam, &kept] {
        store.put_conv(&id.to_string()).await;
        let m = msg(&format!("{id}:1"), &id.to_string(), 10, false, "hi");
        store.put_msg(&m).await;
        store.mark_read(id, 5).await.unwrap();
        store.queue_text(id, "queued", None).await;
    }

    store.block_conversation(&spam).await.unwrap();
    store.block_conversation(&spam).await.unwrap();

    assert!(store.conversation(&spam).await.unwrap().is_none());
    assert!(store.message("telegram:666:1").await.unwrap().is_none());
    assert!(store.conversation(&kept).await.unwrap().is_some());
    assert!(store.message("telegram:42:1").await.unwrap().is_some());
    let queued = store.outbox_due("telegram", i64::MAX).await.unwrap();
    assert_eq!(
        queued.iter().map(|o| o.conv.clone()).collect::<Vec<_>>(),
        [kept]
    );
    let markers: Vec<String> = sqlx::query_scalar("SELECT conv FROM read_markers")
        .fetch_all(&store.pool)
        .await
        .unwrap();
    assert_eq!(markers, ["telegram:42"]);
    drop(store);

    let reopened = Store::open(&path).await.unwrap();
    assert_eq!(reopened.blocked_conversations().await.unwrap(), [spam]);
}

#[tokio::test]
async fn a_deleted_chat_is_forgotten_and_its_marker_only_moves_forward() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::open(&path).await.unwrap();
    let gone: ConvId = "telegram:666".parse().unwrap();
    let kept: ConvId = "telegram:42".parse().unwrap();
    for id in [&gone, &kept] {
        store.put_conv(&id.to_string()).await;
        let m = msg(&format!("{id}:1"), &id.to_string(), 10, false, "hi");
        store.put_msg(&m).await;
        store.mark_read(id, 5).await.unwrap();
        store.queue_text(id, "queued", None).await;
    }

    store.forget_conversation(&gone, 30).await.unwrap();
    store.forget_conversation(&gone, 20).await.unwrap();

    assert!(store.conversation(&gone).await.unwrap().is_none());
    assert!(store.message("telegram:666:1").await.unwrap().is_none());
    assert!(store.message("telegram:42:1").await.unwrap().is_some());
    let queued = store.outbox_due("telegram", i64::MAX).await.unwrap();
    assert_eq!(
        queued.iter().map(|o| o.conv.clone()).collect::<Vec<_>>(),
        [kept]
    );
    assert!(
        store.blocked_conversations().await.unwrap().is_empty(),
        "deleted, not blocked"
    );
    drop(store);

    let reopened = Store::open(&path).await.unwrap();
    assert_eq!(
        reopened.deleted_conversations().await.unwrap(),
        [(gone, 30)],
        "a second, older delete keeps the newer marker"
    );
}

#[tokio::test]
async fn deleting_an_account_leaves_no_row_of_it_and_every_row_of_the_others() {
    let (_dir, store) = temp_store().await;
    // `slack.acme` next to `slack.acme_old`: the prefix ends at the colon, never at a dot or
    // an underscore.
    let gone: ConvId = "slack.acme:C1".parse().unwrap();
    let kept = ["slack.acme_old:C1", "signal:alice", "telegram:42"]
        .map(|id| id.parse::<ConvId>().unwrap());
    for id in std::iter::once(&gone).chain(&kept) {
        let mut c = conv(&id.to_string());
        c.network = Network::Slack;
        store.put_row(&c).await;
        let m = msg(&format!("{id}:1"), &id.to_string(), 10, false, "searchable");
        store.put_msg(&m).await;
        store.mark_read(id, 5).await.unwrap();
        let draft = crate::model::Draft {
            body: "later".into(),
            reply_to: None,
        };
        store.set_draft(id, &draft).await.unwrap();
        store.queue_text(id, "queued", None).await;
    }
    let spam: ConvId = "slack.acme:C2".parse().unwrap();
    store.put_conv(&spam.to_string()).await;
    store.block_conversation(&spam).await.unwrap();
    let deleted: ConvId = "slack.acme:C3".parse().unwrap();
    store.forget_conversation(&deleted, 10).await.unwrap();
    assert_eq!(store.account_counts("slack.acme").await.unwrap(), (1, 1));
    assert_eq!(store.account_counts("signal").await.unwrap(), (1, 1));
    for account in ["slack.acme", "signal"] {
        store.set_own_ids(account, &["U1".into()]).await.unwrap();
    }

    store.delete_account("slack.acme").await.unwrap();
    assert!(store.own_ids("slack.acme").await.unwrap().is_empty());
    assert_eq!(store.own_ids("signal").await.unwrap(), ["U1"]);

    assert_eq!(store.account_counts("slack.acme").await.unwrap(), (0, 0));
    for (table, column) in [
        ("conversations", "id"),
        ("messages", "conv"),
        ("read_markers", "conv"),
        ("drafts", "conv"),
        ("outbox", "conv"),
        ("blocked", "conv"),
        ("deleted_chats", "conv"),
    ] {
        assert_eq!(
            rows_starting(&store, table, column, "slack.acme:").await,
            0,
            "{table} still has rows of the account"
        );
        assert_eq!(
            rows_starting(&store, table, column, "slack.acme_old:").await,
            i64::from(table != "blocked" && table != "deleted_chats"),
            "{table} lost rows of the sibling account"
        );
    }
    assert_eq!(store.account_counts("signal").await.unwrap(), (1, 1));
    assert_eq!(store.account_counts("telegram").await.unwrap(), (1, 1));
    let scope = SearchScope::All;
    let found = store.search("searchable", 10, &scope).await.unwrap();
    assert_eq!(found.len(), 3, "the search index followed the deleted rows");
    assert!(found.iter().all(|m| m.conv.account != "slack.acme"));
    assert!(store.blocked_conversations().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_stale_chat_is_deleted_only_while_it_stays_idle() {
    let (_dir, store) = temp_store().await;
    for id in ["signal:idle", "signal:active", "signal:newer"] {
        store.put_conv(id).await;
        store
            .put_msg(&msg(&format!("{id}:1"), id, 10, false, "old"))
            .await;
        store
            .touch_conversation(&id.parse().unwrap(), 10)
            .await
            .unwrap();
    }
    let seen = store.conversation_activity("signal").await.unwrap();
    assert_eq!(seen.len(), 3);
    assert!(seen.iter().all(|(_, activity)| *activity == 10));
    let (idle, active, newer) = (
        "signal:idle".parse::<ConvId>().unwrap(),
        "signal:active".parse::<ConvId>().unwrap(),
        "signal:newer".parse::<ConvId>().unwrap(),
    );
    // Both chats get content after the snapshot, one with a message, one with activity only.
    store
        .put_msg(&msg("signal:newer:2", "signal:newer", 20, false, "back"))
        .await;
    store.touch_conversation(&active, 30).await.unwrap();

    // The first listing marks the idle chat, a listing a day later removes it, and the snapshot
    // spares the other two each time.
    for round in [Unlisted::Marked, Unlisted::Removed] {
        for (conv, outcome) in [
            (&idle, round),
            (&active, Unlisted::Untouched),
            (&newer, Unlisted::Untouched),
        ] {
            let done = store.delete_unlisted(conv, Some(10)).await.unwrap();
            assert_eq!(done, outcome, "{conv}");
        }
        if round == Unlisted::Marked {
            store.age_first_miss(&idle).await;
        }
    }
    assert_eq!(
        store.delete_unlisted(&idle, Some(10)).await.unwrap(),
        Unlisted::Untouched,
        "gone already"
    );
    assert_eq!(store.unlisted_mark(&active).await, 0);
    assert_eq!(store.unlisted_mark(&newer).await, 0);
    assert!(store.conversation(&idle).await.unwrap().is_none());
    assert!(store.conversation(&active).await.unwrap().is_some());
    assert!(store.message("signal:newer:2").await.unwrap().is_some());
}

/// A signal chat `id` with one message at 10.
async fn chat_with_a_message(store: &Store, id: &str) -> ConvId {
    store.put_conv(id).await;
    store
        .put_msg(&msg(&format!("{id}:1"), id, 10, false, "old"))
        .await;
    id.parse().unwrap()
}

#[tokio::test]
async fn one_listing_marks_a_chat_that_the_clients_still_see_as_listed() {
    let (_dir, store) = temp_store().await;
    let id = chat_with_a_message(&store, "signal:plain").await;
    assert_eq!(
        store.delete_unlisted(&id, Some(10)).await.unwrap(),
        Unlisted::Marked
    );
    assert_eq!(store.unlisted_mark(&id).await, 1);
    assert!(
        !store.stored_row(&id).await.unlisted,
        "a first miss looks normal"
    );
    assert!(store.message("signal:plain:1").await.unwrap().is_some());
    assert!(
        !store.release_unlisted(&id).await.unwrap(),
        "one miss: a later listing decides"
    );
}

#[tokio::test]
async fn a_second_miss_within_a_day_changes_nothing_and_one_a_day_later_forgets() {
    let (_dir, store) = temp_store().await;
    let id = chat_with_a_message(&store, "signal:plain").await;
    assert_eq!(
        store.delete_unlisted(&id, Some(10)).await.unwrap(),
        Unlisted::Marked
    );
    let since = |store: &Store, id: &ConvId| {
        let (store, id) = (store.clone(), id.to_string());
        async move {
            sqlx::query_scalar::<_, i64>("SELECT unlisted_since FROM conversations WHERE id = ?")
                .bind(id)
                .fetch_one(&store.pool)
                .await
                .unwrap()
        }
    };
    let first = since(&store, &id).await;
    assert!(first > 0, "the first miss notes its time");

    // A reconnect lists again within the hour: the chat, its mark and its time stay.
    for _ in 0..2 {
        assert_eq!(
            store.delete_unlisted(&id, Some(10)).await.unwrap(),
            Unlisted::Marked
        );
        assert_eq!(store.unlisted_mark(&id).await, 1);
        assert_eq!(since(&store, &id).await, first);
        assert!(store.message("signal:plain:1").await.unwrap().is_some());
    }

    store.age_first_miss(&id).await;
    assert_eq!(
        store.delete_unlisted(&id, Some(10)).await.unwrap(),
        Unlisted::Removed
    );
    assert!(store.conversation(&id).await.unwrap().is_none());
    assert!(store.message("signal:plain:1").await.unwrap().is_none());
}

#[tokio::test]
async fn a_listing_that_names_a_marked_chat_starts_the_count_again() {
    let (_dir, store) = temp_store().await;
    let id = chat_with_a_message(&store, "signal:plain").await;
    let names = std::collections::HashSet::from([id.clone()]);
    assert_eq!(
        store.delete_unlisted(&id, Some(10)).await.unwrap(),
        Unlisted::Marked
    );
    store.age_first_miss(&id).await;
    assert_eq!(
        store.relist_listed("signal", &names).await.unwrap(),
        std::slice::from_ref(&id)
    );
    assert_eq!(store.unlisted_mark(&id).await, 0);

    // The miss after the relist is a first miss again, with a new time.
    assert_eq!(
        store.delete_unlisted(&id, Some(10)).await.unwrap(),
        Unlisted::Marked
    );
    assert_eq!(
        store.delete_unlisted(&id, Some(10)).await.unwrap(),
        Unlisted::Marked,
        "the older first miss does not count"
    );
    assert!(store.conversation(&id).await.unwrap().is_some());
}

#[tokio::test]
async fn a_marked_chat_goes_at_once_when_the_network_removes_it() {
    let (_dir, store) = temp_store().await;
    let id = chat_with_a_message(&store, "signal:plain").await;
    assert_eq!(
        store.delete_unlisted(&id, Some(10)).await.unwrap(),
        Unlisted::Marked
    );
    assert_eq!(
        store.delete_unlisted(&id, None).await.unwrap(),
        Unlisted::Removed
    );
    assert!(store.conversation(&id).await.unwrap().is_none());
}

#[tokio::test]
async fn a_pinned_chat_stays_kept_through_both_misses_and_goes_with_its_pin() {
    let (_dir, store) = temp_store().await;
    let id = chat_with_a_message(&store, "signal:pinned").await;
    assert!(store.set_pinned(&id, true).await.unwrap());
    // First miss, early miss, second miss in time: kept each time, gone for the clients at the
    // end.
    for (age, gone) in [(false, false), (true, false), (false, true)] {
        assert_eq!(
            store.delete_unlisted(&id, Some(10)).await.unwrap(),
            Unlisted::Kept
        );
        assert_eq!(store.stored_row(&id).await.unlisted, gone);
        assert!(store.message("signal:pinned:1").await.unwrap().is_some());
        if age {
            store.age_first_miss(&id).await;
        }
    }

    // Two misses a day apart: the pin was the only thing that kept the chat.
    assert!(store.set_pinned(&id, false).await.unwrap());
    assert!(store.release_unlisted(&id).await.unwrap());
    assert!(store.conversation(&id).await.unwrap().is_none());
}

#[tokio::test]
async fn a_chat_kept_after_one_miss_waits_for_a_later_listing_when_its_pin_goes() {
    let (_dir, store) = temp_store().await;
    let id = chat_with_a_message(&store, "signal:pinned").await;
    assert!(store.set_pinned(&id, true).await.unwrap());
    assert_eq!(
        store.delete_unlisted(&id, Some(10)).await.unwrap(),
        Unlisted::Kept
    );
    assert!(store.set_pinned(&id, false).await.unwrap());
    assert!(!store.release_unlisted(&id).await.unwrap());
    assert_eq!(store.unlisted_mark(&id).await, 1);
    store.age_first_miss(&id).await;
    assert_eq!(
        store.delete_unlisted(&id, Some(10)).await.unwrap(),
        Unlisted::Removed
    );
}

#[tokio::test]
async fn a_message_or_an_announce_clears_the_mark_of_one_miss() {
    let (_dir, store) = temp_store().await;
    let [written, announced] =
        ["signal:written", "signal:announced"].map(|id| id.parse::<ConvId>().unwrap());
    for id in [&written, &announced] {
        store.put_conv(&id.to_string()).await;
        assert_eq!(
            store.delete_unlisted(id, Some(10)).await.unwrap(),
            Unlisted::Marked
        );
    }
    store
        .store_message(
            msg("signal:written:1", "signal:written", 5, false, "back"),
            |_| Ok(conv("signal:written")),
            |new, _| new,
        )
        .await
        .unwrap();
    store.put_conv("signal:announced").await;
    for id in [&written, &announced] {
        assert_eq!(store.unlisted_mark(id).await, 0, "{id}");
    }
}

#[tokio::test]
async fn an_unlisted_chat_stays_while_it_is_pinned_or_drafted() {
    let (_dir, store) = temp_store().await;
    let [pinned, drafted, plain] =
        ["signal:pinned", "signal:drafted", "signal:plain"].map(|id| id.parse::<ConvId>().unwrap());
    for id in [&pinned, &drafted, &plain] {
        store.put_conv(&id.to_string()).await;
        store
            .put_msg(&msg(&format!("{id}:1"), &id.to_string(), 10, false, "old"))
            .await;
    }
    assert!(store.set_pinned(&pinned, true).await.unwrap());
    let draft = crate::model::Draft {
        body: "later".into(),
        reply_to: None,
    };
    assert!(store.set_draft(&drafted, &draft).await.unwrap());

    for (id, snapshot) in [(&pinned, Some(10)), (&drafted, None)] {
        assert_eq!(
            store.delete_unlisted(id, snapshot).await.unwrap(),
            Unlisted::Kept
        );
        assert!(store.conversation(id).await.unwrap().is_some());
        assert!(store.message(&format!("{id}:1")).await.unwrap().is_some());
    }
    assert_eq!(
        store.delete_unlisted(&plain, None).await.unwrap(),
        Unlisted::Removed,
        "no snapshot: removed whatever its activity"
    );
    assert!(store.message("signal:plain:1").await.unwrap().is_none());
}

#[tokio::test]
async fn a_kept_chat_is_marked_unlisted_until_the_network_shows_it_again() {
    let (_dir, store) = temp_store().await;
    let [listed, written, announced] = ["signal:listed", "signal:written", "signal:announced"]
        .map(|id| id.parse::<ConvId>().unwrap());
    for id in [&listed, &written, &announced] {
        store.put_conv(&id.to_string()).await;
        assert!(!store.stored_row(id).await.unlisted, "a new chat is listed");
        assert!(store.set_pinned(id, true).await.unwrap());
        assert_eq!(
            store.delete_unlisted(id, None).await.unwrap(),
            Unlisted::Kept
        );
        assert!(store.stored_row(id).await.unlisted, "{id}");
    }

    // A listing that names the chat clears it, and only that chat.
    let names: std::collections::HashSet<ConvId> = [listed.clone()].into();
    assert_eq!(
        store.relist_listed("signal", &names).await.unwrap(),
        std::slice::from_ref(&listed)
    );
    assert!(!store.stored_row(&listed).await.unlisted);
    assert!(store.stored_row(&written).await.unlisted);
    assert!(
        store
            .relist_listed("signal", &names)
            .await
            .unwrap()
            .is_empty()
    );

    // A message from the network clears it.
    store
        .store_message(
            msg("signal:written:1", "signal:written", 5, false, "back"),
            |_| Ok(conv("signal:written")),
            |new, _| new,
        )
        .await
        .unwrap();
    assert!(!store.stored_row(&written).await.unlisted);

    // An announce clears it, and the pin stays.
    store.put_conv("signal:announced").await;
    let row = store.stored_row(&announced).await;
    assert!(!row.unlisted && row.pinned);
}

#[tokio::test]
async fn a_block_can_be_lifted_once() {
    let (_dir, store) = temp_store().await;
    let spam: ConvId = "telegram:666".parse().unwrap();
    store.put_conv("telegram:666").await;
    store.block_conversation(&spam).await.unwrap();
    assert_eq!(
        store.blocked_conversations().await.unwrap(),
        std::slice::from_ref(&spam)
    );
    assert!(store.unblock_conversation(&spam).await.unwrap());
    assert!(store.blocked_conversations().await.unwrap().is_empty());
    assert!(
        !store.unblock_conversation(&spam).await.unwrap(),
        "nothing left to lift"
    );
}

#[tokio::test]
async fn a_forgotten_conversation_takes_its_queued_sends_along() {
    let (_dir, store) = temp_store().await;
    let gone: ConvId = "signal:gone".parse().unwrap();
    let kept: ConvId = "signal:kept".parse().unwrap();
    for c in [&gone, &kept] {
        store.put_conv(&c.to_string()).await;
        store.queue_text(c, "later", None).await;
    }
    store.delete_conversation(&gone).await.unwrap();
    let due = store.outbox_due("signal", i64::MAX).await.unwrap();
    assert_eq!(due.len(), 1, "{due:?}");
    assert_eq!(due[0].conv, kept);
}

async fn stored_draft(store: &Store, id: &ConvId) -> Option<crate::model::Draft> {
    store.stored_row(id).await.draft
}

#[tokio::test]
async fn drafts_are_set_replaced_and_dropped_when_empty() {
    let (_dir, store) = temp_store().await;
    let id: ConvId = "signal:alice".parse().unwrap();
    assert!(
        !store
            .set_draft(&id, &crate::model::Draft::of("hi", None))
            .await
            .unwrap(),
        "unknown chat"
    );
    assert!(
        !store
            .set_draft(&id, &crate::model::Draft::of("", None))
            .await
            .unwrap()
    );
    store.put_conv("signal:alice").await;
    assert_eq!(stored_draft(&store, &id).await, None);
    let first = crate::model::Draft::of("half a thought", Some("signal:alice:1"));
    assert!(store.set_draft(&id, &first).await.unwrap());
    assert_eq!(stored_draft(&store, &id).await, Some(first));
    assert_eq!(
        store.conversations().await.unwrap()[0].draft,
        Some(crate::model::Draft::of(
            "half a thought",
            Some("signal:alice:1")
        ))
    );
    let second = crate::model::Draft::of("a whole thought", None);
    assert!(store.set_draft(&id, &second).await.unwrap());
    assert_eq!(stored_draft(&store, &id).await, Some(second));
    let reply_only = crate::model::Draft::of("", Some("signal:alice:2"));
    assert!(store.set_draft(&id, &reply_only).await.unwrap());
    assert_eq!(stored_draft(&store, &id).await, Some(reply_only));
    assert!(
        store
            .set_draft(&id, &crate::model::Draft::of(" \n", None))
            .await
            .unwrap()
    );
    assert_eq!(stored_draft(&store, &id).await, None, "blank is no draft");
    assert!(
        !store.drop_draft(&id).await.unwrap(),
        "nothing left to drop"
    );
    store
        .set_draft(&id, &crate::model::Draft::of("sent", None))
        .await
        .unwrap();
    assert!(store.drop_draft(&id).await.unwrap());
    assert_eq!(stored_draft(&store, &id).await, None);
}

#[tokio::test]
async fn adapter_upserts_leave_drafts_alone() {
    let (_dir, store) = temp_store().await;
    let id: ConvId = "telegram:7".parse().unwrap();
    store.put_conv("telegram:7").await;
    store
        .set_draft(&id, &crate::model::Draft::of("kept", None))
        .await
        .unwrap();
    let renamed = Conversation {
        title: "Renamed".into(),
        ..announced("telegram:7", Some(true))
    };
    store.put_row(&renamed).await;
    let c = store.stored_row(&id).await;
    assert_eq!(
        (c.title.as_str(), c.draft),
        ("Renamed", Some(crate::model::Draft::of("kept", None)))
    );
}

#[tokio::test]
async fn drafts_go_with_their_conversation_and_keep_an_empty_one() {
    let (_dir, store) = temp_store().await;
    let ids: Vec<ConvId> = [
        "signal:blocked",
        "signal:deleted",
        "signal:drafted",
        "signal:empty",
    ]
    .iter()
    .map(|id| id.parse().unwrap())
    .collect();
    for id in &ids {
        store.put_conv(&id.to_string()).await;
    }
    for id in &ids[..3] {
        store
            .set_draft(id, &crate::model::Draft::of("unsent", None))
            .await
            .unwrap();
    }
    store.block_conversation(&ids[0]).await.unwrap();
    store.delete_conversation(&ids[1]).await.unwrap();
    assert_eq!(store.delete_empty_conversations().await.unwrap(), 1);
    let left: Vec<String> = store
        .conversations()
        .await
        .unwrap()
        .iter()
        .map(|c| c.id.to_string())
        .collect();
    assert_eq!(left, ["signal:drafted"], "a draft keeps an empty chat");
    let drafts: Vec<String> = sqlx::query_scalar("SELECT conv FROM drafts")
        .fetch_all(&store.pool)
        .await
        .unwrap();
    assert_eq!(drafts, ["signal:drafted"]);
    // Coming back (unblocked elsewhere, re-announced) brings no old draft along.
    store.put_conv("signal:deleted").await;
    assert_eq!(stored_draft(&store, &ids[1]).await, None);
}
