//! Opening the store: schema versions, migrations, backups and the busy timeout.

use super::*;
use crate::store::schema;

#[tokio::test]
async fn a_store_from_a_newer_schnattr_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::open(&path).await.unwrap();
    sqlx::query("PRAGMA user_version = 99")
        .execute(&store.pool)
        .await
        .unwrap();
    store.close().await;
    let Err(e) = Store::open(&path).await else {
        panic!("opened a newer store");
    };
    let e = format!("{e:#}");
    assert!(e.contains("newer schnattr") && e.contains("backups"), "{e}");
}

#[tokio::test]
async fn an_older_store_is_refused_and_a_new_store_needs_no_copy() {
    let dir = tempfile::tempdir().unwrap();
    let fresh = dir.path().join("fresh").join("t.db");
    Store::open(&fresh).await.unwrap().close().await;
    assert!(!backup_dir(&fresh).exists(), "nothing to keep");
    let path = dir.path().join("old.db");
    let store = Store::open(&path).await.unwrap();
    store
        .put_msg(&msg("signal:alice:1", "signal:alice", 1, false, "kept"))
        .await;
    sqlx::query("PRAGMA user_version = 6")
        .execute(&store.pool)
        .await
        .unwrap();
    store.close().await;
    let Err(e) = Store::open(&path).await else {
        panic!("opened a pre-release store");
    };
    let e = format!("{e:#}");
    assert!(
        e.contains(&format!(
            "pre-release schnattr (store version 6, this one needs {} or later)",
            schema::OLDEST_MIGRATED
        )) && e.contains("backups"),
        "{e}"
    );
    assert!(!backup_dir(&path).exists(), "a refused store is not copied");
    // Refused as it was: the rows are still there for a restore.
    let pool = SqlitePool::connect_with(SqliteConnectOptions::new().filename(&path))
        .await
        .unwrap();
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 1);
}

/// The tables, indexes and triggers of a store at [`schema::OLDEST_MIGRATED`] (version 7), as
/// that build wrote them. They are frozen, so a migration test starts from the real old shape.
const VERSION_7: &str = "
CREATE TABLE conversations (
    id            TEXT PRIMARY KEY,
    account       TEXT NOT NULL,
    network       TEXT NOT NULL,
    kind          TEXT NOT NULL,
    title         TEXT NOT NULL,
    participants  TEXT NOT NULL,
    last_activity INTEGER NOT NULL DEFAULT 0,
    muted         INTEGER NOT NULL DEFAULT 0,
    can_send      INTEGER NOT NULL DEFAULT 1,
    participants_count INTEGER,
    avatar        TEXT,
    pinned        INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE read_markers (
    conv           TEXT PRIMARY KEY,
    upto_ts        INTEGER NOT NULL,
    receipted_upto INTEGER NOT NULL DEFAULT 0,
    owed_upto      INTEGER NOT NULL DEFAULT 0,
    receipt_attempts INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE outbox (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    account      TEXT NOT NULL,
    conv         TEXT NOT NULL,
    kind         TEXT NOT NULL,
    body         TEXT NOT NULL DEFAULT '',
    path         TEXT,
    reply_to     TEXT,
    local_id     TEXT NOT NULL,
    created      INTEGER NOT NULL,
    attempts     INTEGER NOT NULL DEFAULT 0,
    next_attempt INTEGER NOT NULL DEFAULT 0,
    state        TEXT NOT NULL DEFAULT 'pending',
    last_error   TEXT
);
CREATE TABLE blocked (
    conv       TEXT PRIMARY KEY,
    blocked_at INTEGER NOT NULL
);
CREATE TABLE deleted_chats (
    conv    TEXT PRIMARY KEY,
    upto_ts INTEGER NOT NULL
);
CREATE TABLE own_ids (
    account    TEXT NOT NULL,
    id         TEXT NOT NULL,
    PRIMARY KEY (account, id)
);
CREATE TABLE drafts (
    conv       TEXT PRIMARY KEY,
    body       TEXT NOT NULL,
    reply_to   TEXT,
    updated_at INTEGER NOT NULL
);
CREATE TABLE messages (
    seq       INTEGER PRIMARY KEY,
    id        TEXT NOT NULL UNIQUE,
    conv      TEXT NOT NULL,
    account   TEXT NOT NULL,
    ts        INTEGER NOT NULL,
    from_me   INTEGER NOT NULL,
    data      TEXT NOT NULL,
    body      TEXT NOT NULL DEFAULT ''
);
CREATE INDEX messages_conv_ts ON messages(conv, ts);
CREATE INDEX messages_unread ON messages(conv, ts) WHERE from_me = 0;
CREATE VIRTUAL TABLE messages_fts USING fts5(body, content='messages', content_rowid='seq', tokenize='trigram remove_diacritics 1');
CREATE TRIGGER messages_fts_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts(rowid, body) VALUES (new.seq, new.body);
END;
CREATE TRIGGER messages_fts_ad AFTER DELETE ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, body) VALUES ('delete', old.seq, old.body);
END;
CREATE TRIGGER messages_fts_au AFTER UPDATE ON messages WHEN old.body IS NOT new.body BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, body) VALUES ('delete', old.seq, old.body);
    INSERT INTO messages_fts(rowid, body) VALUES (new.seq, new.body);
END;
PRAGMA user_version = 7;
";

/// A store file at version 7 at `path`, with one chat and one message per entry of `messages`.
async fn store_at_version_7(path: &Path, messages: &[Message]) {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    let pool = SqlitePool::connect_with(options).await.unwrap();
    sqlx::raw_sql(VERSION_7).execute(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO conversations (id, account, network, kind, title, participants)
         VALUES ('signal:alice', 'signal', '\"signal\"', 'dm', 'Alice', '[\"Bob\"]')",
    )
    .execute(&pool)
    .await
    .unwrap();
    for m in messages {
        sqlx::query(
            "INSERT INTO messages (id, conv, account, ts, from_me, data, body)
             VALUES (?, ?, ?, ?, 0, ?, ?)",
        )
        .bind(&m.id)
        .bind(m.conv.to_string())
        .bind(&m.conv.account)
        .bind(m.ts)
        .bind(serde_json::to_string(m).unwrap())
        .bind(&m.body)
        .execute(&pool)
        .await
        .unwrap();
    }
    pool.close().await;
}

#[tokio::test]
async fn a_store_at_version_7_migrates_after_a_copy_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let mut cached = msg("signal:alice:2", "signal:alice", 2, false, "picture");
    cached.attachments.push(Attachment {
        local_path: Some("/cache/media/signal/2-0-pic.jpg".into()),
        ..Attachment::new("signal:alice:2:a0".into(), "image/jpeg")
    });
    let plain = msg("signal:alice:1", "signal:alice", 1, false, "kept");
    store_at_version_7(&path, &[plain, cached]).await;

    let store = Store::open(&path).await.unwrap();
    assert_eq!(
        schema::version(&store.pool).await.unwrap(),
        schema::USER_VERSION
    );
    let row = store.stored_row(&"signal:alice".parse().unwrap()).await;
    assert!(!row.unlisted);
    assert_eq!(
        row.participants,
        crate::model::fixtures::members(&["Bob"]),
        "the step makes each stored name a member without an id"
    );
    assert!(store.message("signal:alice:1").await.unwrap().is_some());
    let local: Vec<String> =
        sqlx::query_scalar("SELECT id FROM messages WHERE has_local = 1 ORDER BY id")
            .fetch_all(&store.pool)
            .await
            .unwrap();
    assert_eq!(local, ["signal:alice:2"], "the step fills has_local");
    store.close().await;

    // The copy is the store as it was before the step.
    let copy = backup_dir(&path).join(format!("before-v{}.db", schema::USER_VERSION));
    let pool = SqlitePool::connect_with(SqliteConnectOptions::new().filename(&copy))
        .await
        .unwrap();
    assert_eq!(schema::version(&pool).await.unwrap(), 7);
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 2);
    pool.close().await;
    // A second open runs no step again.
    Store::open(&path).await.unwrap().close().await;
}

#[tokio::test]
async fn a_migrated_store_has_the_schema_of_a_new_store() {
    let dir = tempfile::tempdir().unwrap();
    let migrated_path = dir.path().join("migrated.db");
    store_at_version_7(&migrated_path, &[]).await;
    let migrated = Store::open(&migrated_path).await.unwrap();
    let fresh = Store::open(&dir.path().join("fresh.db")).await.unwrap();
    assert_eq!(schema_of(&migrated).await, schema_of(&fresh).await);
}

/// Every table, index and trigger with its SQL, the white space folded: `ALTER TABLE` writes
/// an added column on the line of the one before it.
async fn schema_of(store: &Store) -> Vec<(String, String, String)> {
    let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT type, name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
    )
    .fetch_all(&store.pool)
    .await
    .unwrap();
    rows.into_iter()
        .map(|(kind, name, sql)| (kind, name, fold_white_space(&sql.unwrap_or_default())))
        .collect()
}

/// `sql` with each run of white space as one space, and none before `,` and `)`.
fn fold_white_space(sql: &str) -> String {
    sql.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace(" ,", ",")
        .replace(" )", ")")
}

#[tokio::test]
async fn a_new_store_is_versioned_with_its_tables_and_unversioned_tables_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::open(&path).await.unwrap();
    assert_eq!(
        schema::version(&store.pool).await.unwrap(),
        schema::USER_VERSION
    );
    // A store from before the counter: tables at version 0, without a single row.
    sqlx::query("PRAGMA user_version = 0")
        .execute(&store.pool)
        .await
        .unwrap();
    store.close().await;
    let Err(e) = Store::open(&path).await else {
        panic!("opened unversioned tables");
    };
    assert!(format!("{e:#}").contains("store version 0"), "{e:#}");
}

#[tokio::test]
async fn daily_backups_are_made_once_a_day_and_the_oldest_go() {
    let (dir, store) = temp_store().await;
    store
        .put_msg(&msg("signal:alice:1", "signal:alice", 1, false, "hi"))
        .await;
    let backups = dir.path().join("backups");
    std::fs::create_dir_all(&backups).unwrap();
    for old in ["2020-01-01", "2020-01-02", "2020-01-03"] {
        std::fs::write(backups.join(format!("schnattr-{old}.db")), b"old").unwrap();
    }
    std::fs::write(backups.join("before-v3.db"), b"kept").unwrap();
    let made = store.backup(&backups, 3).await.unwrap().unwrap();
    assert!(
        store.backup(&backups, 3).await.unwrap().is_none(),
        "once a day"
    );
    let mut names: Vec<String> = std::fs::read_dir(&backups)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let today = made.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(
        names,
        [
            "before-v3.db".to_owned(),
            "schnattr-2020-01-02.db".to_owned(),
            "schnattr-2020-01-03.db".to_owned(),
            today
        ]
    );
    let copy = Store::open(&made).await.unwrap();
    assert_eq!(copy.counts().await.unwrap().1, 1, "a working copy");
    store.optimize().await.unwrap();
}

/// The names of the files in `dir`, sorted.
fn file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn replaced_backups_leave_one_fresh_copy() {
    let (dir, store) = temp_store().await;
    store
        .put_msg(&msg("signal:alice:1", "signal:alice", 1, false, "hi"))
        .await;
    let backups = dir.path().join("backups");
    let today = store.backup(&backups, 3).await.unwrap().unwrap();
    std::fs::write(backups.join("schnattr-2020-01-01.db"), b"old").unwrap();
    std::fs::write(backups.join("before-v3.db"), b"old").unwrap();

    let done = store.replace_backups(&backups).await;
    assert_eq!(
        done,
        Backups::Replaced {
            path: today.clone(),
            removed: 2
        },
        "today's copy, written again"
    );
    assert!(done.complete());
    let name = today.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(file_names(&backups), [name]);
    let copy = Store::open(&today).await.unwrap();
    assert_eq!(copy.counts().await.unwrap().1, 1, "a working copy");
}

#[tokio::test]
async fn a_copy_that_stays_does_not_stop_the_other_removals() {
    use std::os::unix::fs::PermissionsExt as _;
    let (dir, store) = temp_store().await;
    let backups = dir.path().join("backups");
    let locked = backups.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(locked.join("schnattr-2020-01-01.db"), b"old").unwrap();
    std::fs::write(backups.join("schnattr-2020-01-02.db"), b"old").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    // Root removes anyway, so there is nothing to show.
    if std::fs::write(locked.join("probe"), b"").is_ok() {
        return;
    }

    let done = store.replace_backups(&backups).await;
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    let Backups::Stayed {
        path,
        removed,
        stayed,
    } = &done
    else {
        panic!("{done:?}");
    };
    assert_eq!(*removed, 1);
    assert!(
        matches!(&stayed[..], [one] if one.starts_with("locked (")),
        "{stayed:?}"
    );
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(file_names(&backups), ["locked".to_owned(), name]);
    assert!(!done.complete());
    assert!(
        done.to_string().contains("these stayed: locked ("),
        "{done}"
    );
}

#[tokio::test]
async fn a_failed_replacement_keeps_the_older_backups() {
    use std::os::unix::fs::PermissionsExt as _;
    let (dir, store) = temp_store().await;
    let backups = dir.path().join("backups");
    std::fs::create_dir_all(&backups).unwrap();
    for old in ["schnattr-2020-01-01.db", "schnattr-2020-01-02.db"] {
        std::fs::write(backups.join(old), b"old").unwrap();
    }
    let read_only = std::fs::Permissions::from_mode(0o500);
    std::fs::set_permissions(&backups, read_only).unwrap();
    // Root writes anyway, so there is nothing to show.
    if std::fs::write(backups.join("probe"), b"").is_ok() {
        return;
    }

    let failed = store.replace_backups(&backups).await;
    std::fs::set_permissions(&backups, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(failed, Backups::Failed(_)), "{failed:?}");
    assert!(
        failed.to_string().contains("the older copies stay"),
        "{failed}"
    );
    assert_eq!(
        file_names(&backups),
        ["schnattr-2020-01-01.db", "schnattr-2020-01-02.db"]
    );
}

#[tokio::test]
async fn a_store_whose_directory_cannot_be_made_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("file");
    std::fs::write(&blocker, b"not a directory").unwrap();
    let Err(err) = Store::open(&blocker.join("sub").join("t.db")).await else {
        panic!("opened a store below a file");
    };
    assert!(
        err.downcast_ref::<std::io::Error>().is_some(),
        "the directory error comes through: {err:#}"
    );
}

#[tokio::test]
async fn writes_wait_thirty_seconds_for_a_busy_store() {
    let (_dir, store) = temp_store().await;
    let ms: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(ms, 30_000);
}
