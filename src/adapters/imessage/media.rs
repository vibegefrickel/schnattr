//! Attachments are on disk under `~/Library/Messages/Attachments` with the name of the sender.
//! The TUI never opens these files, because `open` picks the app by the extension of the
//! sender. A copy in the media cache under a `media_path` name takes their place: a picture at
//! import, a document on download.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow};
use sqlx::{
    Row,
    sqlite::{SqlitePool, SqliteRow},
};

use crate::{adapter::permanent, adapters::common, model::Attachment, paths::expand_tilde};

/// The Messages library, canonical, the only place that holds chat attachments.
fn messages_library() -> Option<PathBuf> {
    let messages = crate::paths::home_dir().ok()?.join("Library/Messages");
    std::fs::canonicalize(messages).ok()
}

/// Only files that Messages.app itself stores are chat attachments. The adapter trusts chat.db,
/// but a path that points elsewhere is never an attachment. `p` must exist and resolve under
/// the canonical `library`.
pub(super) fn is_inside(p: &Path, library: &Path) -> bool {
    std::fs::canonicalize(p).is_ok_and(|real| real.starts_with(library))
}

/// The attachments of a message, each with its Messages file as the remote ref, and pictures
/// with their cached copy as the local path.
pub(super) async fn load_attachments(
    pool: &SqlitePool,
    media_dir: &Path,
    message_id: &str,
    message_rowid: i64,
) -> Result<Vec<Attachment>> {
    let rows = sqlx::query(
        "SELECT a.ROWID AS rowid, a.filename, a.mime_type, a.transfer_name, a.total_bytes, a.uti
         FROM message_attachment_join j JOIN attachment a ON a.ROWID = j.attachment_id
         WHERE j.message_id = ? ORDER BY a.ROWID",
    )
    .bind(message_rowid)
    .fetch_all(pool)
    .await?;
    let library = messages_library();
    let mut attachments = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let (mut att, filename) = attachment_of(row, message_id, index);
        if let Some(library) = &library {
            place(&mut att, filename.as_deref(), library, media_dir).await;
        }
        attachments.push(att);
    }
    Ok(attachments)
}

/// An attachment row as chat.db lists it, and the stored path of its file.
fn attachment_of(row: &SqliteRow, message_id: &str, index: usize) -> (Attachment, Option<String>) {
    let name: Option<String> = row.get("transfer_name");
    let mime = row
        .get::<Option<String>, _>("mime_type")
        .or_else(|| {
            name.as_deref()
                .and_then(|n| mime_guess::from_path(n).first().map(|m| m.to_string()))
        })
        .unwrap_or_else(|| "application/octet-stream".into());
    let mut att = Attachment::new(common::attachment_id(message_id, index), mime);
    att.size = row
        .get::<Option<i64>, _>("total_bytes")
        .map(|b| b.max(0) as u64);
    att.filename = name;
    (att, row.get("filename"))
}

/// A file in `library` becomes the remote ref. A picture also gets its copy at once, so the
/// timeline shows it. A document waits for the download: only an open needs its cache room.
pub(super) async fn place(
    att: &mut Attachment,
    filename: Option<&str>,
    library: &Path,
    media_dir: &Path,
) {
    let Some(source) = filename
        .and_then(|f| expand_tilde(f).ok())
        .filter(|p| is_inside(p, library))
    else {
        return;
    };
    att.remote_ref = Some(source.to_string_lossy().into_owned());
    if att.is_image() {
        match cache_copy(library, media_dir, att).await {
            Ok(path) => att.local_path = Some(path),
            Err(e) => tracing::debug!("imessage: picture stays pointer-only: {e:#}"),
        }
    }
}

/// The download of a document or of an evicted picture: a copy in the media cache, the file
/// of the sender never.
pub(super) async fn download(media_dir: PathBuf, att: Attachment) -> Result<PathBuf> {
    let library = messages_library()
        .ok_or_else(|| permanent(anyhow!("the Messages library is not readable")))?;
    cache_copy(&library, &media_dir, &att).await
}

/// Copy the Messages file of `att` into the media cache under the name of `media_path`, which
/// takes the extension from the mime type. If the file is in the cache already, the function
/// does not copy it again.
pub(super) async fn cache_copy(
    library: &Path,
    media_dir: &Path,
    att: &Attachment,
) -> Result<PathBuf> {
    let (message_id, index) = common::attachment_parts(&att.id)
        .ok_or_else(|| permanent(anyhow!("bad attachment id {}", att.id)))?;
    let file_name = att.filename.as_deref();
    let path = common::media_path(media_dir, message_id, index, file_name, &att.mime);
    if tokio::fs::try_exists(&path).await.unwrap_or(false) {
        return Ok(path);
    }
    let source = att
        .remote_ref
        .as_deref()
        .map(PathBuf::from)
        .filter(|p| is_inside(p, library))
        .ok_or_else(|| {
            permanent(anyhow!(
                "{} is no longer in ~/Library/Messages",
                att.display_name()
            ))
        })?;
    copy_quarantined(&source, &path).await?;
    Ok(path)
}

/// Copy through a [`common::PartFile`] that gets the quarantine attribute before the rename.
/// The cache then never holds a cut copy or a copy without the attribute.
async fn copy_quarantined(source: &Path, path: &Path) -> Result<()> {
    let part = common::PartFile::beside(path).await?;
    tokio::fs::copy(source, part.temporary())
        .await
        .with_context(|| format!("copy {}", source.display()))?;
    part.quarantine();
    part.finish()
        .await
        .with_context(|| format!("write {}", path.display()))
}
