//! The rewrite of the stored cache paths after the cache folder moved (`cli::folder_move`).
//!
//! The store keeps absolute paths into the cache: `Attachment::local_path`, `thumbnail` and
//! `motion` in the JSON of `messages.data`, `conversations.avatar` and `outbox.path` (a voice
//! file waits in the cache).

use std::path::{Path, PathBuf};

use anyhow::Result;
use sqlx::Row as _;

use super::{Store, messages::write_message};
use crate::model::Message;

/// What [`Store::move_cache_paths`] changed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MovedPaths {
    /// The rows with at least one changed path, of all three tables.
    pub rows: u64,
    /// The message rows that name the old folder but do not parse. They keep their text.
    pub unreadable: u64,
}

impl Store {
    /// Point each stored path below `from` at the same file below `to`, all in one transaction.
    /// A path outside `from` stays as it is.
    pub(crate) async fn move_cache_paths(&self, from: &Path, to: &Path) -> Result<MovedPaths> {
        let mut moved = MovedPaths::default();
        let mut tx = self.pool.begin().await?;
        // A cheap filter first: the JSON text of a moved path contains the JSON text of `from`.
        let needle = serde_json::to_string(from)?;
        let needle = needle.trim_matches('"');
        let rows = sqlx::query("SELECT data FROM messages WHERE instr(data, ?) > 0")
            .bind(needle)
            .fetch_all(&mut *tx)
            .await?;
        for row in rows {
            let Ok(mut message) = serde_json::from_str::<Message>(&row.get::<String, _>("data"))
            else {
                moved.unreadable += 1;
                continue;
            };
            if move_attachments(&mut message, from, to) {
                write_message(&mut *tx, &message).await?;
                moved.rows += 1;
            }
        }
        for queries in [AVATARS, OUTBOX_PATHS] {
            moved.rows += move_column(&mut tx, queries, from, to).await?;
        }
        tx.commit().await?;
        Ok(moved)
    }
}

/// Move each cache path of the attachments of `message`. Whether one changed.
fn move_attachments(message: &mut Message, from: &Path, to: &Path) -> bool {
    let mut changed = false;
    for attachment in &mut message.attachments {
        for path in [
            &mut attachment.local_path,
            &mut attachment.thumbnail,
            &mut attachment.motion,
        ]
        .into_iter()
        .flatten()
        {
            if let Some(new) = moved_path(path, from, to) {
                *path = new;
                changed = true;
            }
        }
    }
    changed
}

/// The query that reads a path column with its rowid, and the query that writes it.
type ColumnQueries = (&'static str, &'static str);

const AVATARS: ColumnQueries = (
    "SELECT rowid, avatar FROM conversations WHERE avatar IS NOT NULL",
    "UPDATE conversations SET avatar = ? WHERE rowid = ?",
);

const OUTBOX_PATHS: ColumnQueries = (
    "SELECT rowid, path FROM outbox WHERE path IS NOT NULL",
    "UPDATE outbox SET path = ? WHERE rowid = ?",
);

/// Move the paths below `from` in one path column. The number of changed rows.
async fn move_column(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    (select, update): ColumnQueries,
    from: &Path,
    to: &Path,
) -> Result<u64> {
    let rows = sqlx::query(select).fetch_all(&mut **tx).await?;
    let mut changed = 0;
    for row in rows {
        let stored: String = row.get(1);
        let Some(new) = moved_path(Path::new(&stored), from, to) else {
            continue;
        };
        sqlx::query(update)
            .bind(new.to_string_lossy().into_owned())
            .bind(row.get::<i64, _>(0))
            .execute(&mut **tx)
            .await?;
        changed += 1;
    }
    Ok(changed)
}

/// `path` below `to` in place of `from`, by whole path components. `None` for a path outside
/// `from`.
fn moved_path(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    path.strip_prefix(from).ok().map(|rest| to.join(rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_moves_only_below_the_whole_old_folder() {
        let (from, to) = (Path::new("/old/schnattr"), Path::new("/new/schnattr"));
        assert_eq!(
            moved_path(Path::new("/old/schnattr/media/a.png"), from, to),
            Some(PathBuf::from("/new/schnattr/media/a.png"))
        );
        assert_eq!(
            moved_path(Path::new("/old/schnattr2/a.png"), from, to),
            None
        );
        assert_eq!(moved_path(Path::new("/elsewhere/a.png"), from, to), None);
    }
}
