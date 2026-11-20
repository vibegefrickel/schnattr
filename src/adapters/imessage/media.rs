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

/// The type of the moving part of a Live Photo.
const MOTION_MIME: &str = "video/quicktime";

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
    if let Some(library) = &library {
        add_motion(&mut attachments, library, media_dir).await;
    }
    Ok(attachments)
}

/// A Live Photo is a still and a `QuickTime` video with the same name stem. Each still with a
/// cached copy gets a copy of its video as `motion`. The video comes from a second attachment of
/// the message, or else from the folder of the still. A video row that became the motion of its
/// still leaves the list, so the message shows one picture. If the copy fails, the row stays, so
/// the user can still download the video.
pub(super) async fn add_motion(
    attachments: &mut Vec<Attachment>,
    library: &Path,
    media_dir: &Path,
) {
    let pairs = live_photo_pairs(attachments);
    let mut moved = Vec::new();
    for still in 0..attachments.len() {
        let att = &attachments[still];
        if att.local_path.is_none() || !att.is_image() {
            continue;
        }
        let paired = pairs
            .iter()
            .find(|(paired_still, _)| *paired_still == still)
            .map(|(_, video)| *video);
        let Some(source) = paired
            .and_then(|video| attachments[video].remote_ref.as_deref().map(PathBuf::from))
            .or_else(|| sibling_video(Path::new(att.remote_ref.as_deref()?), library))
        else {
            continue;
        };
        let copied = motion_copy(att, &source, media_dir).await;
        match copied {
            Ok(path) => {
                attachments[still].motion = Some(path);
                moved.extend(paired);
            }
            Err(e) => tracing::debug!("imessage: Live Photo without motion: {e:#}"),
        }
    }
    *attachments = std::mem::take(attachments)
        .into_iter()
        .enumerate()
        .filter(|(index, _)| !moved.contains(index))
        .map(|(_, att)| att)
        .collect();
}

/// The (still, video) positions of the Live Photos of one message. Both files have the same
/// transfer name stem, and the video is a `QuickTime` file.
fn live_photo_pairs(attachments: &[Attachment]) -> Vec<(usize, usize)> {
    attachments
        .iter()
        .enumerate()
        .filter(|(_, still)| still.is_image())
        .filter_map(|(still, att)| {
            let stem = name_stem(att)?;
            let video = attachments
                .iter()
                .position(|v| v.mime == MOTION_MIME && name_stem(v) == Some(stem))?;
            Some((still, video))
        })
        .collect()
}

/// The transfer name without its last extension: `IMG_0001` for `IMG_0001.HEIC`.
fn name_stem(att: &Attachment) -> Option<&str> {
    Path::new(att.filename.as_deref()?).file_stem()?.to_str()
}

/// The video of a Live Photo that Messages keeps only next to its still: `<stem>.MOV` or
/// `<stem>.mov` in the folder of the still, inside `library`.
fn sibling_video(still: &Path, library: &Path) -> Option<PathBuf> {
    let stem = still.file_stem()?;
    ["MOV", "mov"].into_iter().find_map(|extension| {
        let mut name = stem.to_os_string();
        name.push(".");
        name.push(extension);
        Some(still.with_file_name(name)).filter(|video| is_inside(video, library))
    })
}

/// Copy the video of a Live Photo into the media cache, next to the copy of its still. If the
/// file is in the cache already, the function does not copy it again.
async fn motion_copy(still: &Attachment, source: &Path, media_dir: &Path) -> Result<PathBuf> {
    let (message_id, index) = common::attachment_parts(&still.id)
        .ok_or_else(|| anyhow!("bad attachment id {}", still.id))?;
    let name = source.file_name().and_then(|n| n.to_str());
    let path = common::media_path(media_dir, message_id, index, name, MOTION_MIME);
    if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
        copy_quarantined(source, &path).await?;
    }
    Ok(path)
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
        .map(|b| u64::try_from(b).unwrap_or(0));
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
