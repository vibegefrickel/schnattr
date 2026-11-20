//! The presage store: one SQLite file per account under `accounts/signal/`.
//!
//! `OnNewIdentity::Trust` accepts a changed safety number without a sign: presage has no hook
//! that reports it. `is_trusted_identity` returns `Ok(true)` without a log. The
//! `ReplacedExisting` of `save_identity` stays in libsignal. `Received` has no identity variant,
//! and nothing calls `save_trusted_identity_message`. Look again at each presage update.

use anyhow::{Context as _, Result};
use presage::model::identity::OnNewIdentity;
use presage_store_sqlite::SqliteStore;

use crate::adapters::sqlite_files;

/// Whether the store at `path` holds a link (`schnattr doctor`): presage keeps the
/// registration under `kv.registration`. An unlinked start creates the table without it.
/// The probe is read-only beside the daemon. A store that is locked for longer than the busy
/// timeout of the probe, or unreadable for another reason, is an error, not "not linked".
pub(super) async fn is_linked(path: &std::path::Path) -> Result<bool> {
    sqlite_files::probe(
        path,
        "kv",
        "SELECT count(*) FROM kv WHERE key = 'registration'",
    )
    .await
}

pub(super) async fn open_store(path: &std::path::Path) -> Result<SqliteStore> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    SqliteStore::open(
        &format!("sqlite://{}", path.display()),
        OnNewIdentity::Trust,
    )
    .await
    .with_context(|| format!("open presage store {}", path.display()))
}
