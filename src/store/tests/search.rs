//! Message search: the trigram index, short tokens and scopes.

use super::*;
use crate::store::schema;

#[tokio::test]
async fn messages_mentioning_match_literally_within_one_account() {
    let (_dir, store) = temp_store().await;
    for (id, conv_id, sender_id) in [
        ("signal:a:1", "signal:a", "own_aci"),
        ("signal:a:2", "signal:a", "ownXaci"),
        ("telegram:b:1", "telegram:b", "own_aci"),
    ] {
        store.put_conv(conv_id).await;
        let mut m = msg(id, conv_id, 10, false, "hi");
        m.sender_id = sender_id.into();
        store.put_msg(&m).await;
    }
    let found = store
        .messages_mentioning("signal", "own_aci")
        .await
        .unwrap();
    let ids: Vec<_> = found.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        ["signal:a:1"],
        "`_` is no wildcard, other accounts stay out"
    );
    assert!(
        store
            .messages_mentioning("signal", "nobody")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn messages_are_found_by_cached_attachment_path() {
    let (_dir, store) = temp_store().await;
    let mut with = msg("signal:alice:1", "signal:alice", 1, false, "pic");
    with.attachments.push(Attachment {
        local_path: Some("/cache/media/signal/1-0-pic_1.jpg".into()),
        ..Attachment::new("signal:alice:1:a0".into(), "image/jpeg")
    });
    store.put_msg(&with).await;
    // Same text in the body, but no attachment at that path.
    store
        .put_msg(&msg(
            "signal:alice:2",
            "signal:alice",
            2,
            false,
            "/cache/media/signal/1-0-pic_1.jpg",
        ))
        .await;
    let paths = |p: &str| std::collections::HashSet::from([PathBuf::from(p)]);
    let found = store
        .messages_with_local_paths(&paths("/cache/media/signal/1-0-pic_1.jpg"))
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, "signal:alice:1");
    assert!(
        store
            .messages_with_local_paths(&paths("/cache/media/signal/1-0-pic_2.jpg"))
            .await
            .unwrap()
            .is_empty(),
        "a near miss is not a hit"
    );
}

#[tokio::test]
async fn search_matches_every_token_literally() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("t.db")).await.unwrap();
    for (n, body) in [
        (1, "100% sure_thing"),
        (2, "50 percent"),
        (3, "1000 sureXthing"),
    ] {
        store
            .put_msg(&msg(
                &format!("signal:alice:{n}"),
                "signal:alice",
                n,
                false,
                body,
            ))
            .await;
    }
    let ids = async |q: &str| -> Vec<String> {
        let mut ids: Vec<String> = store
            .search(q, 10, &SearchScope::All)
            .await
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(ids("100%").await, ["signal:alice:1"], "% is literal");
    assert_eq!(ids("sure_").await, ["signal:alice:1"], "_ is literal");
    assert_eq!(ids("0%").await, ["signal:alice:1"], "% is literal in LIKE");
    assert_eq!(ids("e_").await, ["signal:alice:1"], "_ is literal in LIKE");
    assert_eq!(
        ids("percent 50").await,
        ["signal:alice:2"],
        "all tokens match"
    );
    assert_eq!(ids("100").await, ["signal:alice:1", "signal:alice:3"]);
}

/// Ids of the hits, in the order the store returns them (newest first).
async fn hits(store: &Store, query: &str, limit: usize) -> Vec<String> {
    store
        .search(query, limit, &SearchScope::All)
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect()
}

#[tokio::test]
async fn search_matches_inside_words_ignoring_case_and_accents() {
    let dir = tempfile::tempdir().unwrap();
    let store = search_store(
        dir.path(),
        &[
            "Dankeschön für alles",
            "Herr MÜLLER kommt",
            "schon wieder",
            "Résumé attached",
        ],
    )
    .await;
    assert_eq!(
        hits(&store, "schön", 10).await,
        ["signal:alice:3", "signal:alice:1"]
    );
    assert_eq!(
        hits(&store, "SCHON", 10).await,
        ["signal:alice:3", "signal:alice:1"]
    );
    assert_eq!(
        hits(&store, "ankesch", 10).await,
        ["signal:alice:1"],
        "inside a word"
    );
    assert_eq!(hits(&store, "muller", 10).await, ["signal:alice:2"]);
    assert_eq!(hits(&store, "Müller", 10).await, ["signal:alice:2"]);
    assert_eq!(hits(&store, "resume", 10).await, ["signal:alice:4"]);
    assert_eq!(hits(&store, "ttach", 10).await, ["signal:alice:4"]);
    assert!(hits(&store, "dankeschoen", 10).await.is_empty());
}

#[tokio::test]
async fn search_needs_every_token_and_filters_short_ones_with_like() {
    let dir = tempfile::tempdir().unwrap();
    let store = search_store(
        dir.path(),
        &["ok see you at 5", "Ok bye", "see you later", "go to bed"],
    )
    .await;
    assert_eq!(
        hits(&store, "you see", 10).await,
        ["signal:alice:3", "signal:alice:1"]
    );
    assert_eq!(hits(&store, "you bed", 10).await, Vec::<String>::new());
    assert_eq!(
        hits(&store, "OK", 10).await,
        ["signal:alice:2", "signal:alice:1"],
        "short tokens alone: LIKE, case folded for ASCII"
    );
    assert_eq!(
        hits(&store, "ok see", 10).await,
        ["signal:alice:1"],
        "mixed"
    );
    assert_eq!(hits(&store, "5 you", 10).await, ["signal:alice:1"]);
    assert_eq!(
        hits(&store, "e ye", 10).await,
        ["signal:alice:2"],
        "two short ones"
    );
    assert_eq!(hits(&store, "to bed", 10).await, ["signal:alice:4"]);
    assert_eq!(hits(&store, "later 5", 10).await, Vec::<String>::new());
}

#[tokio::test]
async fn search_takes_quotes_and_operators_literally() {
    let dir = tempfile::tempdir().unwrap();
    let store = search_store(
        dir.path(),
        &[
            "she said \"hi there\"",
            "hi there",
            "this OR that",
            "50% off_now",
        ],
    )
    .await;
    assert_eq!(hits(&store, "\"hi", 10).await, ["signal:alice:1"]);
    assert_eq!(hits(&store, "there\"", 10).await, ["signal:alice:1"]);
    assert_eq!(hits(&store, "\"", 10).await, ["signal:alice:1"]);
    assert_eq!(hits(&store, "\"hi there\"", 10).await, ["signal:alice:1"]);
    assert!(hits(&store, "the* -that", 10).await.is_empty());
    assert!(hits(&store, "NEAR(hi", 10).await.is_empty());
    assert_eq!(hits(&store, "this OR", 10).await, ["signal:alice:3"]);
    assert_eq!(hits(&store, "0%", 10).await, ["signal:alice:4"]);
    assert_eq!(hits(&store, "f_n", 10).await, ["signal:alice:4"]);
    assert!(hits(&store, "fxn", 10).await.is_empty());
}

#[tokio::test]
async fn search_returns_the_newest_first_up_to_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let store = search_store(
        dir.path(),
        &["ping 1", "ping 2", "pong", "ping 4", "ping 5"],
    )
    .await;
    assert_eq!(
        hits(&store, "ping", 3).await,
        ["signal:alice:5", "signal:alice:4", "signal:alice:2"]
    );
    assert_eq!(
        hits(&store, "pi", 2).await,
        ["signal:alice:5", "signal:alice:4"]
    );
    assert_eq!(hits(&store, "ping 1", 3).await, ["signal:alice:1"]);
}

/// Two Signal chats and a Telegram one, "ping" in each (`ts` 1..=6), and their rows.
async fn scoped_store(dir: &Path) -> Store {
    let store = Store::open(&dir.join("scoped.db")).await.unwrap();
    let carol = Conversation::new(
        "telegram:carol".parse().unwrap(),
        Network::Telegram,
        ConvKind::Dm,
        "Carol",
    );
    for c in [conv("signal:alice"), conv("signal:bob"), carol] {
        store.put_row(&c).await;
    }
    let rows = [
        ("signal:alice", "ping ok"),
        ("signal:bob", "ping ok"),
        ("telegram:carol", "ping ok"),
        ("signal:alice", "ping later"),
        ("telegram:carol", "ping later"),
        ("signal:bob", "pong"),
    ];
    for (ts, (c, body)) in (1..).zip(rows) {
        let id = format!("{c}:{ts}");
        store.put_msg(&msg(&id, c, ts, false, body)).await;
    }
    store
}

/// Ids of the hits in `scope`, newest first.
async fn scoped_hits(store: &Store, query: &str, limit: usize, scope: SearchScope) -> Vec<String> {
    let found = store.search(query, limit, &scope).await.unwrap();
    found.into_iter().map(|m| m.id).collect()
}

#[tokio::test]
async fn search_keeps_to_its_scope_with_trigrams_and_short_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let store = scoped_store(dir.path()).await;
    let telegram = || SearchScope::Network(Network::Telegram);
    let signal = || SearchScope::Network(Network::Signal);
    let alice = || SearchScope::Conversation("signal:alice".parse().unwrap());
    assert_eq!(
        scoped_hits(&store, "ping", 10, SearchScope::All)
            .await
            .len(),
        5
    );
    assert_eq!(
        scoped_hits(&store, "ping", 10, telegram()).await,
        ["telegram:carol:5", "telegram:carol:3"]
    );
    assert_eq!(
        scoped_hits(&store, "ping", 2, signal()).await,
        ["signal:alice:4", "signal:bob:2"],
        "newest first, limited"
    );
    assert_eq!(
        scoped_hits(&store, "ok", 10, alice()).await,
        ["signal:alice:1"],
        "short token"
    );
    assert_eq!(
        scoped_hits(&store, "ok ping", 10, telegram()).await,
        ["telegram:carol:3"],
        "mixed"
    );
    assert!(
        scoped_hits(&store, "pong", 10, alice()).await.is_empty(),
        "another chat's hit"
    );
    assert!(
        scoped_hits(&store, "ping", 10, SearchScope::Network(Network::Slack))
            .await
            .is_empty()
    );
}

/// FTS5's structure record, rewritten by every write to the index.
async fn fts_structure(store: &Store) -> Vec<u8> {
    sqlx::query_scalar("SELECT block FROM messages_fts_data WHERE id = 10")
        .fetch_one(&store.pool)
        .await
        .unwrap()
}

/// A new store is at the current version. Its index follows body edits and skips updates that
/// leave the body alone.
#[tokio::test]
async fn a_fresh_store_indexes_body_edits_only() {
    let dir = tempfile::tempdir().unwrap();
    let store = search_store(dir.path(), &["Dankeschön", "hello world"]).await;
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(version, schema::USER_VERSION);
    let trigger: String =
        sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE name = 'messages_fts_au'")
            .fetch_one(&store.pool)
            .await
            .unwrap();
    assert!(
        trigger.contains("WHEN old.body IS NOT new.body"),
        "{trigger}"
    );
    assert_eq!(hits(&store, "schon", 10).await, ["signal:alice:1"]);
    let before = fts_structure(&store).await;
    sqlx::query("UPDATE messages SET ts = ts + 1")
        .execute(&store.pool)
        .await
        .unwrap();
    assert_eq!(fts_structure(&store).await, before, "no re-index");
    store
        .put_msg(&msg("signal:alice:2", "signal:alice", 2, false, "edited"))
        .await;
    assert!(hits(&store, "world", 10).await.is_empty());
    assert_eq!(hits(&store, "dite", 10).await, ["signal:alice:2"]);
}
