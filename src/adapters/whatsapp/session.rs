//! The whatsapp-rust device store: one SQLite file per account under `accounts/whatsapp/`.

use std::path::Path;

use anyhow::{Context as _, Result, anyhow};
use whatsapp_rust_sqlite_storage::SqliteStore;

use crate::adapters::sqlite_files;

pub(super) async fn open_store(path: &Path) -> Result<SqliteStore> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    SqliteStore::new(path.to_str().context("store path is not utf-8")?)
        .await
        .map_err(|e| anyhow!("open whatsapp store {}: {e}", path.display()))
}

/// Whether the store at `path` holds a paired device (`schnattr doctor`): whatsapp-rust's
/// `device` row with the phone number that the pairing wrote. An unlinked daemon start creates
/// the row without one, and a store that nobody opened has no table. The probe is read-only
/// beside the daemon. A store that is locked for longer than the busy timeout of the probe, or
/// unreadable for another reason, is an error, not "not linked".
pub(crate) async fn is_linked(path: &Path) -> Result<bool> {
    sqlite_files::probe(path, "device", "SELECT count(*) FROM device WHERE pn != ''").await
}

/// Remove the store with its WAL and shared-memory files: after a logout, or before a new
/// link. A missing store is fine.
pub(crate) fn remove_store(path: &Path) -> Result<()> {
    sqlite_files::remove_with_sidecars(path)
}
