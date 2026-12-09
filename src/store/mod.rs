//! schnattr's own SQLite store (sqlx). The store keeps messages as JSON in a `data` column, with
//! a few indexed columns next to it (plus `body` for full-text search).
//!
//! One `Store` type, split by table: `conversations`, `messages`, `read_markers`, `outbox`,
//! `drafts`, and `merge` for re-keyed chats. `schema` holds the DDL and the store version (see
//! AGENTS.md, Store schema).

mod cache_paths;
mod conversations;
mod drafts;
mod merge;
mod messages;
mod outbox;
mod read_markers;
mod schema;
#[cfg(test)]
mod tests;

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use sqlx::{
    Row,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool},
};

pub(crate) use cache_paths::MovedPaths;
pub(crate) use conversations::Unlisted;
pub(crate) use outbox::{Cancel, NewSend, OutboxItem, OutboxKind};
pub(crate) use read_markers::OwedReceipts;

/// How long a write waits for the lock of another one before it fails.
const BUSY_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub(crate) struct Store {
    pool: SqlitePool,
}

impl Store {
    pub(crate) async fn open(path: &Path) -> Result<Self> {
        Self::open_waiting(path, BUSY_TIMEOUT).await
    }

    /// A store whose writes give up on a lock sooner, so that tests of a busy store stay fast.
    #[cfg(test)]
    pub(crate) async fn open_impatient(path: &Path, busy_timeout: Duration) -> Result<Self> {
        Self::open_waiting(path, busy_timeout).await
    }

    async fn open_waiting(path: &Path, busy_timeout: Duration) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            // WAL with NORMAL survives a crash: the crash loses at most the last transactions
            // and corrupts nothing. FULL fsyncs twice per message during an import.
            .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
            .foreign_keys(true)
            // Long write transactions (a merge, a logout, mark-all-read) run beside the
            // dispatcher. The dispatcher waits for them instead of failing after the default 5 s.
            .busy_timeout(busy_timeout);

        let pool = SqlitePool::connect_with(opts)
            .await
            .with_context(|| format!("open store {}", path.display()))?;
        let version = schema::version(&pool).await?;
        ensure!(
            version <= schema::USER_VERSION,
            "{} was written by a newer schnattr (store version {version}, this one knows {}): \
             update schnattr, or restore a copy from {}",
            path.display(),
            schema::USER_VERSION,
            backup_dir(path).display()
        );
        // Tables older than every migration step, even empty ones, are a pre-release shape.
        let tables = schema::table_exists(&pool, "messages").await?;
        ensure!(
            version >= schema::OLDEST_MIGRATED || !tables,
            "{} is from a pre-release schnattr (store version {version}, this one needs {} or \
             later): move it away to start over (accounts re-import), or restore a copy from {}",
            path.display(),
            schema::OLDEST_MIGRATED,
            backup_dir(path).display()
        );
        if tables && version < schema::USER_VERSION {
            migrate(&pool, path, version).await?;
        }
        schema::create(&pool).await?;
        Ok(Self { pool })
    }

    /// The store as it is, for `schnattr doctor`: read-only, so that it creates, migrates and
    /// stamps nothing under a running daemon (or in a wrong folder).
    pub(crate) async fn open_read_only(path: &Path) -> Result<Self> {
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .create_if_missing(false);
        let pool = SqlitePool::connect_with(opts)
            .await
            .with_context(|| format!("open store {}", path.display()))?;
        Ok(Self { pool })
    }

    /// The stored schema version when it is older than this build: the next daemon start
    /// migrates it, and the tables can lack what newer queries read.
    pub(crate) async fn migration_due(&self) -> Result<Option<i64>> {
        let version = schema::version(&self.pool).await?;
        Ok((version < schema::USER_VERSION).then_some(version))
    }

    pub(crate) async fn counts(&self) -> Result<(i64, i64)> {
        let row = sqlx::query("SELECT (SELECT COUNT(*) FROM conversations) AS c, (SELECT COUNT(*) FROM messages) AS m")
            .fetch_one(&self.pool)
            .await?;
        Ok((row.get("c"), row.get("m")))
    }

    /// How many conversations and messages `account` has in the store.
    pub(crate) async fn account_counts(&self, account: &str) -> Result<(i64, i64)> {
        let row = sqlx::query(
            "SELECT (SELECT COUNT(*) FROM conversations WHERE account = ?1) AS c,
                    (SELECT COUNT(*) FROM messages WHERE account = ?1) AS m",
        )
        .bind(account)
        .fetch_one(&self.pool)
        .await?;
        Ok((row.get("c"), row.get("m")))
    }

    /// `schnattr logout`: everything of `account`, all or nothing. Rows keyed by account go by
    /// it. Rows keyed by conversation go by the `<account>:` prefix of their id. This includes
    /// `blocked` and `deleted_chats`, so a fresh login starts without them. The FTS triggers
    /// follow the messages.
    pub(crate) async fn delete_account(&self, account: &str) -> Result<()> {
        let prefix = format!("{account}:");
        let mut tx = self.pool.begin().await?;
        for sql in [
            "DELETE FROM messages WHERE account = ?1",
            "DELETE FROM outbox WHERE account = ?1",
            "DELETE FROM own_ids WHERE account = ?1",
            "DELETE FROM conversations WHERE account = ?1",
        ] {
            sqlx::query(sql).bind(account).execute(&mut *tx).await?;
        }
        for sql in [
            "DELETE FROM read_markers WHERE substr(conv, 1, length(?1)) = ?1",
            "DELETE FROM drafts WHERE substr(conv, 1, length(?1)) = ?1",
            "DELETE FROM blocked WHERE substr(conv, 1, length(?1)) = ?1",
            "DELETE FROM deleted_chats WHERE substr(conv, 1, length(?1)) = ?1",
        ] {
            sqlx::query(sql).bind(&prefix).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// At most one row, mapped through `map`: the shape every "by id" lookup shares.
    async fn fetch_one<'q, T>(
        &self,
        query: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
        map: fn(&sqlx::sqlite::SqliteRow) -> Result<T>,
    ) -> Result<Option<T>> {
        let row = query.fetch_optional(&self.pool).await?;
        row.as_ref().map(map).transpose()
    }

    /// Today's copy of the store in `dir` (`schnattr-YYYY-MM-DD.db`), unless there is one. The
    /// function removes the oldest daily copies beyond `keep`. Returns the new file. The store
    /// holds history that a linked device never gets again. A Time Machine copy of a live WAL
    /// database is no backup.
    pub(crate) async fn backup(&self, dir: &Path, keep: usize) -> Result<Option<PathBuf>> {
        tokio::fs::create_dir_all(dir).await?;
        let today = jiff::Timestamp::now()
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .date();
        let path = dir.join(format!("{DAILY_PREFIX}{today}.db"));
        let made = if tokio::fs::try_exists(&path).await? {
            None
        } else {
            vacuum_into(&self.pool, &path).await?;
            Some(path)
        };
        let mut daily = Vec::new();
        let mut entries = tokio::fs::read_dir(dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let p = entry.path();
            if p.extension().is_some_and(|e| e == "db")
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(DAILY_PREFIX))
            {
                daily.push(p);
            }
        }
        daily.sort();
        for old in daily.iter().rev().skip(keep) {
            tokio::fs::remove_file(old).await?;
        }
        Ok(made)
    }

    /// Make a fresh copy of the store as today's copy in `dir`, then remove every other file
    /// there. After a logout, each older copy holds the history of the removed account. A failed
    /// copy leaves the older copies alone, because they are then the only backup. A failed
    /// removal does not stop the others.
    pub(crate) async fn replace_backups(&self, dir: &Path) -> Backups {
        let today = jiff::Timestamp::now()
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .date();
        let path = dir.join(format!("{DAILY_PREFIX}{today}.db"));
        let copied = async {
            tokio::fs::create_dir_all(dir).await?;
            vacuum_into(&self.pool, &path).await
        };
        if let Err(e) = copied.await {
            return Backups::Failed(format!("{e:#}"));
        }
        let mut removed = 0;
        let mut stayed = Vec::new();
        if let Err(e) = remove_all_but(dir, &path, &mut removed, &mut stayed).await {
            stayed.push(format!("{} ({e})", dir.display()));
        }
        if stayed.is_empty() {
            Backups::Replaced { path, removed }
        } else {
            Backups::Stayed {
                path,
                removed,
                stayed,
            }
        }
    }

    /// Daily upkeep: fresh query planner statistics, merged search index segments, and a WAL
    /// file that shrinks back after the writes of the day.
    pub(crate) async fn optimize(&self) -> Result<()> {
        sqlx::query("PRAGMA optimize").execute(&self.pool).await?;
        // The work is bounded, because a full `optimize` of years of trigrams holds the write
        // lock.
        sqlx::query("INSERT INTO messages_fts(messages_fts, rank) VALUES ('merge', 500)")
            .execute(&self.pool)
            .await?;
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Flush and close every connection. Call this once at shutdown.
    pub(crate) async fn close(&self) {
        self.pool.close().await;
    }
}

/// Daily copies have the name `schnattr-<date>.db`. The cleanup leaves other files in
/// `backups/` alone.
const DAILY_PREFIX: &str = "schnattr-";

/// Whether `e` is a lock that another write held past the busy timeout (`SQLITE_BUSY`,
/// `SQLITE_LOCKED` or one of their extended codes). This is the one store error that a retry
/// can fix.
pub(crate) fn is_busy(e: &anyhow::Error) -> bool {
    e.chain()
        .filter_map(|cause| cause.downcast_ref::<sqlx::Error>())
        .filter_map(sqlx::Error::as_database_error)
        .filter_map(|db| db.code()?.parse::<i32>().ok())
        .any(|code| matches!(code & 0xff, 5 | 6))
}

/// Where the copies of the store at `path` go: the daily ones.
pub(crate) fn backup_dir(path: &Path) -> PathBuf {
    path.with_file_name("backups")
}

/// What `Store::replace_backups` did with the copies of the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Backups {
    /// The new copy exists, and every older copy is gone.
    Replaced { path: PathBuf, removed: usize },
    /// The new copy exists, but these older copies stayed (name and error).
    Stayed {
        path: PathBuf,
        removed: usize,
        stayed: Vec<String>,
    },
    /// No new copy exists, so the older copies stay as the only backup.
    Failed(String),
}

impl Backups {
    /// Whether no older copy stayed behind.
    #[must_use]
    pub(crate) const fn complete(&self) -> bool {
        matches!(self, Self::Replaced { .. })
    }
}

impl std::fmt::Display for Backups {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Replaced { path, removed } => write!(
                f,
                "store copied to {}, {removed} older copies removed",
                path.display()
            ),
            Self::Stayed {
                path,
                removed,
                stayed,
            } => write!(
                f,
                "store copied to {}, {removed} older copies removed, these stayed: {}",
                path.display(),
                stayed.join(", ")
            ),
            Self::Failed(e) => write!(f, "store backup failed, the older copies stay: {e}"),
        }
    }
}

/// Remove every entry of `dir` except `keep`, and count them in `removed`. `stayed` names each
/// entry that stays, and the others still go. An error means that the listing failed.
async fn remove_all_but(
    dir: &Path,
    keep: &Path,
    removed: &mut usize,
    stayed: &mut Vec<String>,
) -> std::io::Result<()> {
    let mut entries = tokio::fs::read_dir(dir).await?;
    while let Some(entry) = entries.next_entry().await? {
        let old = entry.path();
        if old == keep {
            continue;
        }
        let gone = match entry.file_type().await {
            Ok(kind) if kind.is_dir() => tokio::fs::remove_dir_all(&old).await,
            Ok(_) => tokio::fs::remove_file(&old).await,
            Err(e) => Err(e),
        };
        match gone {
            Ok(()) => *removed += 1,
            Err(e) => stayed.push(format!("{} ({e})", entry.file_name().to_string_lossy())),
        }
    }
    Ok(())
}

/// Copy an older store to `backups/before-v<version>.db`, then lift it to the current version.
async fn migrate(pool: &SqlitePool, path: &Path, version: i64) -> Result<()> {
    let dir = backup_dir(path);
    let copy = dir.join(format!("before-v{}.db", schema::USER_VERSION));
    // A copy from an interrupted step stays, because the store is then still at the old version.
    if !tokio::fs::try_exists(&copy).await? {
        tokio::fs::create_dir_all(&dir).await?;
        vacuum_into(pool, &copy).await?;
    }
    tracing::info!(
        "store version {version} becomes {}, a copy of the old store is in {}",
        schema::USER_VERSION,
        copy.display()
    );
    schema::migrate(pool).await
}

/// A consistent copy of the open database at `path`. The copy goes to a temporary name and then
/// gets the final name, so an interrupted copy never looks like a backup.
async fn vacuum_into(pool: &SqlitePool, path: &Path) -> Result<()> {
    let partial = path.with_extension("partial");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the part file of an earlier copy is usually absent, and `VACUUM INTO` reports a file that stays"
    )]
    let _ = tokio::fs::remove_file(&partial).await;
    sqlx::query("VACUUM INTO ?")
        .bind(partial.to_string_lossy().into_owned())
        .execute(pool)
        .await
        .with_context(|| format!("copy the store to {}", partial.display()))?;
    tokio::fs::rename(&partial, path).await?;
    Ok(())
}
