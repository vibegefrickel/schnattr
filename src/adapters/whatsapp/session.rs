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
/// `device` row with the phone number the pairing wrote (an unlinked daemon start creates the
/// row without one; a store never opened has no table). Read-only beside the daemon; a store
/// locked for longer than the probe's busy timeout or otherwise unreadable is an error, not
/// "not linked".
pub async fn is_linked(path: &Path) -> Result<bool> {
    sqlite_files::probe(path, "device", "SELECT count(*) FROM device WHERE pn != ''").await
}

/// Remove the store with its WAL and shared-memory files: after a logout, or before linking
/// anew. A missing store is fine.
pub fn remove_store(path: &Path) -> Result<()> {
    sqlite_files::remove_with_sidecars(path)
}
