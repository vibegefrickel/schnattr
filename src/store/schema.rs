//! Table definitions (with the FTS5 index) and the store version.

use anyhow::Result;
use sqlx::sqlite::SqlitePool;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS conversations (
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
    pinned        INTEGER NOT NULL DEFAULT 0,
    unlisted      INTEGER NOT NULL DEFAULT 0,
    unlisted_since INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS read_markers (
    conv           TEXT PRIMARY KEY,
    upto_ts        INTEGER NOT NULL,
    receipted_upto INTEGER NOT NULL DEFAULT 0,
    owed_upto      INTEGER NOT NULL DEFAULT 0,
    receipt_attempts INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS outbox (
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
CREATE TABLE IF NOT EXISTS blocked (
    conv       TEXT PRIMARY KEY,
    blocked_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS deleted_chats (
    conv    TEXT PRIMARY KEY,
    upto_ts INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS own_ids (
    account    TEXT NOT NULL,
    id         TEXT NOT NULL,
    PRIMARY KEY (account, id)
);
CREATE TABLE IF NOT EXISTS drafts (
    conv       TEXT PRIMARY KEY,
    body       TEXT NOT NULL,
    reply_to   TEXT,
    updated_at INTEGER NOT NULL
);
-- `seq` is an explicit INTEGER PRIMARY KEY: the FTS index points at it, and unlike an
-- implicit rowid a VACUUM never renumbers it.
CREATE TABLE IF NOT EXISTS messages (
    seq       INTEGER PRIMARY KEY,
    id        TEXT NOT NULL UNIQUE,
    conv      TEXT NOT NULL,
    account   TEXT NOT NULL,
    ts        INTEGER NOT NULL,
    from_me   INTEGER NOT NULL,
    data      TEXT NOT NULL,
    body      TEXT NOT NULL DEFAULT '',
    has_local INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS messages_conv_ts ON messages(conv, ts);
CREATE INDEX IF NOT EXISTS messages_unread ON messages(conv, ts) WHERE from_me = 0;
-- `has_local`: an attachment of the row has a cached file. The cache trim reads only these.
CREATE INDEX IF NOT EXISTS messages_local ON messages(has_local) WHERE has_local = 1;
-- Trigram tokens find any substring of three or more characters ('schön' in 'dankeschön'),
-- folding case and accents. The triggers keep the external-content index in sync.
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(body, content='messages', content_rowid='seq', tokenize='trigram remove_diacritics 1');
CREATE TRIGGER IF NOT EXISTS messages_fts_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts(rowid, body) VALUES (new.seq, new.body);
END;
CREATE TRIGGER IF NOT EXISTS messages_fts_ad AFTER DELETE ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, body) VALUES ('delete', old.seq, old.body);
END;
CREATE TRIGGER IF NOT EXISTS messages_fts_au AFTER UPDATE ON messages WHEN old.body IS NOT new.body BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, body) VALUES ('delete', old.seq, old.body);
    INSERT INTO messages_fts(rowid, body) VALUES (new.seq, new.body);
END;
";

/// Create all tables in their current shape (idempotent). A new file gets [`USER_VERSION`] in
/// the same transaction. If something interrupts it, the file has neither. It never has
/// unversioned tables that the next open takes for a pre-release store.
pub(super) async fn create(pool: &SqlitePool) -> Result<()> {
    let mut tx = pool.begin().await?;
    let new = version(&mut *tx).await? == 0;
    sqlx::raw_sql(SCHEMA).execute(&mut *tx).await?;
    if new {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "PRAGMA user_version = {USER_VERSION}"
        )))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Current `PRAGMA user_version`. Stores with tables and a version below [`OLDEST_MIGRATED`]
/// are from before the first release, and `Store::open` refuses them.
pub(super) const USER_VERSION: i64 = 11;

/// The oldest store version that [`migrate`] lifts to [`USER_VERSION`].
pub(super) const OLDEST_MIGRATED: i64 = 7;

/// Run each step from the stored version to [`USER_VERSION`] and stamp it, in one transaction.
/// If something interrupts it, the store keeps its old version and its old shape. The function
/// reads the version again inside the lock, so a second opener runs no step twice.
pub(super) async fn migrate(pool: &SqlitePool) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let version = version(&mut *tx).await?;
    if version < 8 {
        sqlx::query("ALTER TABLE conversations ADD COLUMN unlisted INTEGER NOT NULL DEFAULT 0")
            .execute(&mut *tx)
            .await?;
    }
    if version < 9 {
        add_has_local(&mut tx).await?;
    }
    if version < 10 {
        sqlx::query(
            "ALTER TABLE conversations ADD COLUMN unlisted_since INTEGER NOT NULL DEFAULT 0",
        )
        .execute(&mut *tx)
        .await?;
    }
    if version < 11 {
        // The members become `{id, name}` objects. The next listing of each chat fills the ids.
        sqlx::query(
            "UPDATE conversations SET participants = (SELECT json_group_array(json_object('id', '', 'name', value)) FROM json_each(conversations.participants))",
        )
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "PRAGMA user_version = {USER_VERSION}"
    )))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Version 9: `messages.has_local` and its index, filled from the stored JSON, so the cache trim
/// no longer reads every row.
async fn add_has_local(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    for sql in [
        "ALTER TABLE messages ADD COLUMN has_local INTEGER NOT NULL DEFAULT 0",
        "UPDATE messages SET has_local = 1 WHERE instr(data, '\"local_path\":\"') > 0",
        "CREATE INDEX messages_local ON messages(has_local) WHERE has_local = 1",
    ] {
        sqlx::query(sql).execute(&mut **tx).await?;
    }
    Ok(())
}

/// The store's `PRAGMA user_version` (0 for a new file and for a file that never got a version).
pub(super) async fn version(db: impl sqlx::SqliteExecutor<'_>) -> Result<i64> {
    Ok(sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(db)
        .await?)
}

/// Whether the file has `table`, rows or not.
pub(super) async fn table_exists(pool: &SqlitePool, table: &str) -> Result<bool> {
    Ok(
        sqlx::query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?")
            .bind(table)
            .fetch_optional(pool)
            .await?
            .is_some(),
    )
}
