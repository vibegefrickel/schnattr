//! Attachments: pointers from Signal become `Attachment`s. The adapter fetches them at once or
//! on demand. This file also holds the uploads for sending.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow};
use base64::prelude::*;
use presage::libsignal_service::{
    content::DataMessage,
    proto::{AttachmentPointer, attachment_pointer::Flags},
    sender::AttachmentSpec,
};
use prost::Message as _;

use super::Mgr;
use crate::{
    adapter::{AdapterContext, permanent},
    adapters::common,
    model::{Attachment, is_long_text_mime},
};

/// The initial import does not fetch attachments larger than this.
const IMPORT_ATTACHMENT_LIMIT: u64 = 5 * 1024 * 1024;

/// The type of a sticker whose pointer names none. The Signal apps send stickers as WebP.
const STICKER_MIME: &str = "image/webp";

/// The sticker types that always move. An animated WebP has the type of a still WebP.
const MOVING_STICKERS: [&str; 2] = ["image/apng", "image/gif"];

/// The picture of a sticker, so the timeline shows it, and whether its type always moves.
/// Signal sends no flag for an animated sticker. The pointer gets the sticker type when it
/// names none, so the file gets the right extension.
pub(super) fn sticker_pointer(dm: &DataMessage) -> Option<(AttachmentPointer, bool)> {
    let mut ap = dm.sticker.as_ref()?.data.clone()?;
    let mime = ap
        .content_type
        .get_or_insert_with(|| STICKER_MIME.to_owned());
    let animated = MOVING_STICKERS.contains(&mime.as_str());
    Some((ap, animated))
}

/// The long-text attachment of a message, with its position: the text that the body lacks
/// (`model::LONG_TEXT_MIME`).
pub(super) fn long_text_pointer(dm: &DataMessage) -> Option<(usize, &AttachmentPointer)> {
    dm.attachments
        .iter()
        .enumerate()
        .find(|(_, ap)| ap.content_type.as_deref().is_some_and(is_long_text_mime))
}

/// The full text of a long message. A text that an earlier run fetched comes from the cache,
/// else the fetch saves it there. Unlike a file, the import still fetches it (size policy of the
/// import), because a re-emit without it cuts the stored body. When the fetch fails, the
/// result is `None`: the cut body and the file stay, and the next import tries again.
pub(super) async fn long_text(
    manager: &Mgr,
    ctx: &AdapterContext,
    message_id: &str,
    index: usize,
    ap: &AttachmentPointer,
    live: bool,
) -> Option<String> {
    if let Some(text) = cached_text(&ctx.media_dir, message_id, index, ap).await {
        return Some(text);
    }
    let size = ap.size.map(u64::from);
    if !common::should_fetch(live, size, IMPORT_ATTACHMENT_LIMIT) {
        return None;
    }
    let limit = common::fetch_limit(live, IMPORT_ATTACHMENT_LIMIT);
    match fetch_text(manager, ap, limit).await {
        Ok(text) => {
            if let Err(e) = save(ctx, ap, message_id, index, text.as_bytes()).await {
                tracing::warn!("signal: cache long text: {e:#}");
            }
            Some(text)
        }
        Err(e) => {
            tracing::warn!("signal: fetch long text: {e:#}");
            None
        }
    }
}

/// The long text that an earlier run fetched into the cache.
async fn cached_text(
    media_dir: &Path,
    message_id: &str,
    index: usize,
    ap: &AttachmentPointer,
) -> Option<String> {
    let path = cached(media_dir, message_id, index, ap)?;
    tokio::fs::read_to_string(&path)
        .await
        .inspect_err(|e| tracing::warn!("signal: read cached long text: {e:#}"))
        .ok()
}

/// Download the long text and decode it as UTF-8.
async fn fetch_text(manager: &Mgr, ap: &AttachmentPointer, limit: u64) -> Result<String> {
    let bytes = manager.get_attachment(ap).await?;
    common::check_fetched(bytes.len(), Some(limit))?;
    String::from_utf8(bytes).context("long text is not UTF-8")
}

/// The cached file of an attachment, when an earlier run fetched it. The import replays the
/// whole presage store at each start, and presage keeps no attachment files.
fn cached(
    media_dir: &Path,
    message_id: &str,
    index: usize,
    ap: &AttachmentPointer,
) -> Option<PathBuf> {
    let path = common::media_path(
        media_dir,
        message_id,
        index,
        ap.file_name.as_deref(),
        mime_of(ap),
    );
    path.is_file().then_some(path)
}

/// The type of a pointer, as the cache names its file.
fn mime_of(ap: &AttachmentPointer) -> &str {
    ap.content_type
        .as_deref()
        .unwrap_or("application/octet-stream")
}

/// An attachment of a received message. When the policy allows it, a live message fetches the
/// file at once. The import replays every message that already came live, so it takes only a
/// cached file: a fetch there brings back what the cache trim evicted, before `Connected`.
pub(super) async fn attachment(
    manager: &Mgr,
    ctx: &AdapterContext,
    message_id: &str,
    index: usize,
    ap: &AttachmentPointer,
    live: bool,
) -> Attachment {
    let mut att = from_pointer(common::attachment_id(message_id, index), ap);
    if let Some(path) = cached(&ctx.media_dir, message_id, index, ap) {
        att.local_path = Some(path);
    } else if live && common::should_fetch(live, att.size, IMPORT_ATTACHMENT_LIMIT) {
        let limit = Some(common::fetch_limit(live, IMPORT_ATTACHMENT_LIMIT));
        let res = fetch_to_media(manager, ctx, ap, message_id, index, limit).await;
        common::attach_fetched(&mut att, "signal", res);
    }
    att
}

/// What a pointer tells about its file. The pointer itself stays, so the adapter can fetch the
/// attachment later on demand.
pub(super) fn from_pointer(id: String, ap: &AttachmentPointer) -> Attachment {
    let mut att = Attachment::new(
        id,
        ap.content_type
            .as_deref()
            .unwrap_or("application/octet-stream"),
    );
    att.size = ap.size.map(u64::from);
    att.filename.clone_from(&ap.file_name);
    att.width = ap.width;
    att.height = ap.height;
    att.animated = ap.flags.is_some_and(|flags| flags & Flags::Gif as u32 != 0);
    att.remote_ref = Some(BASE64_STANDARD.encode(ap.encode_to_vec()));
    att
}

/// Download and cache one attachment. `limit` caps an automatic fetch, and an explicit download
/// passes `None`.
async fn fetch_to_media(
    manager: &Mgr,
    ctx: &AdapterContext,
    ap: &AttachmentPointer,
    message_id: &str,
    index: usize,
    limit: Option<u64>,
) -> Result<PathBuf> {
    let bytes = manager.get_attachment(ap).await?;
    common::check_fetched(bytes.len(), limit)?;
    save(ctx, ap, message_id, index, &bytes).await
}

/// Write fetched bytes to the media cache under the name that `media_path` gives them.
pub(super) async fn save(
    ctx: &AdapterContext,
    ap: &AttachmentPointer,
    message_id: &str,
    index: usize,
    bytes: &[u8],
) -> Result<PathBuf> {
    let file_name = ap.file_name.as_deref();
    common::save_attachment(
        &ctx.media_dir,
        message_id,
        index,
        file_name,
        mime_of(ap),
        bytes,
    )
    .await
}
/// Fetch an attachment on demand: the pointer that `from_pointer` kept names the file.
pub(super) async fn download(
    manager: &Mgr,
    ctx: &AdapterContext,
    att: &Attachment,
) -> Result<PathBuf> {
    common::check_explicit(att)?;
    let (ap, message_id, index) = pointer_of(att)?;
    fetch_to_media(manager, ctx, &ap, message_id, index, None).await
}

/// The pointer that `from_pointer` kept, and the message and the position of the attachment.
pub(super) fn pointer_of(att: &Attachment) -> Result<(AttachmentPointer, &str, usize)> {
    let encoded = att
        .remote_ref
        .as_deref()
        .ok_or_else(|| anyhow!("attachment has no remote reference"))?;
    let bytes = BASE64_STANDARD.decode(encoded)?;
    let ap = AttachmentPointer::decode(bytes.as_slice())?;
    let (message_id, index) =
        common::attachment_parts(&att.id).ok_or_else(|| anyhow!("bad attachment id {}", att.id))?;
    Ok((ap, message_id, index))
}

/// The largest file that Signal takes as an attachment. A larger file fails each retry, after
/// a read of all of it into memory.
pub(super) const MAX_UPLOAD: u64 = 100 * 1024 * 1024;

/// Upload a file before the adapter sends the message that points to it.
pub(super) async fn upload(
    manager: &Mgr,
    path: &Path,
    voice: bool,
) -> Result<Vec<AttachmentPointer>> {
    let size = tokio::fs::metadata(path)
        .await
        .with_context(|| format!("read {}", path.display()))?
        .len();
    if size > MAX_UPLOAD {
        return Err(permanent(anyhow!(
            "{} is larger than Signal's limit of {} MiB",
            path.display(),
            MAX_UPLOAD / (1024 * 1024)
        )));
    }
    let data = tokio::fs::read(path)
        .await
        .with_context(|| format!("read {}", path.display()))?;
    let spec = spec_for(path, data.len(), voice);
    let uploaded = manager.upload_attachments(vec![(spec, data)]).await?;
    Ok(uploaded.into_iter().collect::<Result<Vec<_>, _>>()?)
}

/// The content type of a voice note, as the Signal apps send their AAC recordings in M4A.
pub(super) const VOICE_MIME: &str = "audio/aac";

/// What presage needs to know about a file before the upload: type, size and name. A voice
/// note carries the flag that makes the apps show a player instead of a file. As the Signal
/// apps send it, a voice note carries no name, so no name shows next to the player.
pub(super) fn spec_for(path: &Path, length: usize, voice: bool) -> AttachmentSpec {
    AttachmentSpec {
        content_type: if voice {
            VOICE_MIME.to_owned()
        } else {
            common::mime_of_path(path)
        },
        length,
        file_name: path
            .file_name()
            .filter(|_| !voice)
            .map(|s| s.to_string_lossy().into_owned()),
        preview: None,
        voice_note: voice.then_some(true),
        borderless: None,
        width: None,
        height: None,
        caption: None,
        blur_hash: None,
    }
}
