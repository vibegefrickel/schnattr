//! SQLite account file helpers shared by adapters with a SQLite store.

use std::{path::Path, time::Duration};

use anyhow::{Context as _, Result};

/// How long a probe waits for a store that the daemon holds locked before it says "unknown".
const PROBE_BUSY: Duration = Duration::from_secs(1);

/// Whether `path` is a SQLite store whose `table` exists and satisfies `sql`.
/// `sql` must be a `SELECT count(*)` query. A missing table returns `Ok(false)`.
/// A locked or otherwise unreadable store returns `Err`.
///
/// Both `table` and `sql` are `&'static str` because they are always literals and
/// sqlx otherwise requires an explicit `AssertSqlSafe` waiver.
pub(crate) async fn probe(path: &Path, table: &'static str, sql: &'static str) -> Result<bool> {
    use sqlx::Connection as _;
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .busy_timeout(PROBE_BUSY);
    let mut conn = sqlx::SqliteConnection::connect_with(&opts)
        .await
        .with_context(|| format!("open {}", path.display()))?;
    let found: Result<bool> = async {
        let tables: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
        )
        .bind(table)
        .fetch_one(&mut conn)
        .await?;
        if tables == 0 {
            return Ok(false);
        }
        let matched: i64 = sqlx::query_scalar(sql).fetch_one(&mut conn).await?;
        Ok(matched > 0)
    }
    .await;
    // A dropped connection closes later and keeps its shared lock until then.
    let closed = conn.close().await;
    let found = found?;
    closed?;
    Ok(found)
}

/// Remove a SQLite file with its `-wal` and `-shm` sidecars. Missing files are fine.
pub(crate) fn remove_with_sidecars(path: &Path) -> Result<()> {
    for file in sidecars(path) {
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                // Keep the original context: the store path, not the sidecar that failed.
                return Err(e).with_context(|| format!("remove {}", path.display()));
            }
            _ => {}
        }
    }
    Ok(())
}

/// The SQLite file plus its `-wal` and `-shm` sidecars.
pub(crate) fn sidecars(path: &Path) -> Vec<std::path::PathBuf> {
    let name = path.as_os_str().to_owned();
    ["", "-wal", "-shm"]
        .iter()
        .map(|suffix| {
            let mut file = name.clone();
            file.push(suffix);
            std::path::PathBuf::from(file)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn sidecars_are_the_file_plus_wal_and_shm() {
        assert_eq!(
            sidecars(Path::new("a/b.db")),
            [
                PathBuf::from("a/b.db"),
                PathBuf::from("a/b.db-wal"),
                PathBuf::from("a/b.db-shm"),
            ]
        );
    }

    #[test]
    fn removing_a_file_takes_its_sidecars_and_tolerates_none() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("store.db");
        for name in ["store.db", "store.db-wal", "store.db-shm", "other.db"] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        remove_with_sidecars(&db).unwrap();
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["other.db"]);
        remove_with_sidecars(&db).unwrap();
    }

    #[test]
    fn removing_a_file_reports_what_is_not_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("store.db");
        std::fs::create_dir(&db).unwrap();
        let err = remove_with_sidecars(&db).unwrap_err();
        assert!(err.to_string().starts_with("remove "), "{err:#}");
    }
}
