//! Encrypted media: the reference kept on an attachment, and fetching it into the media cache.

use std::{
    io::{self, Seek, Write},
    path::PathBuf,
    sync::Arc,
};

use anyhow::{Context as _, Result, anyhow};
use serde::{Deserialize, Serialize};
use whatsapp_rust::prelude::*;
use whatsapp_rust::{
    download::{DownloadParams, DownloadWriter},
    wacore::download::MediaType,
};

use crate::{adapter::AdapterContext, adapters::common, model::Attachment};

/// The mime type of a push-to-talk voice note, as the `WhatsApp` apps send it: the send and the
/// conversion of incoming notes agree on it.
pub(super) const VOICE_MIME: &str = "audio/ogg; codecs=opus";

/// Everything that the adapter needs to fetch a media file later, kept in
/// `Attachment::remote_ref` as JSON.
#[derive(Serialize, Deserialize)]
pub(super) struct MediaRef {
    pub(super) direct_path: String,
    pub(super) media_key: Vec<u8>,
    pub(super) file_sha256: Vec<u8>,
    pub(super) file_enc_sha256: Vec<u8>,
    pub(super) file_length: u64,
    pub(super) media_type: String,
    pub(super) mime: String,
    pub(super) file_name: Option<String>,
}

pub(super) const fn media_type_name(t: MediaType) -> &'static str {
    match t {
        MediaType::Image => "image",
        MediaType::Video => "video",
        MediaType::Audio => "audio",
        MediaType::Sticker => "sticker",
        _ => "document",
    }
}

pub(super) fn media_type_from_name(s: &str) -> MediaType {
    match s {
        "image" => MediaType::Image,
        "video" => MediaType::Video,
        "audio" => MediaType::Audio,
        "sticker" => MediaType::Sticker,
        _ => MediaType::Document,
    }
}

/// Download and cache one attachment. `limit` caps an automatic fetch, and an explicit
/// download passes `None`. The body streams into the temporary file, so a body above the cap
/// never sits in memory.
pub(super) async fn fetch_to_media(
    client: &Arc<Client>,
    ctx: &AdapterContext,
    r: &MediaRef,
    message_id: &str,
    index: usize,
    limit: Option<u64>,
) -> Result<PathBuf> {
    let path = cache_path(ctx, r, message_id, index);
    let part = common::PartFile::beside(&path).await?;
    let file = part.create().await?.into_std().await;
    client
        .download_to_writer(&download_params(r), Capped::new(file, limit))
        .await
        .map_err(|e| anyhow!("download: {e}"))?;
    part.quarantine();
    part.finish()
        .await
        .with_context(|| format!("write {}", path.display()))?;
    Ok(path)
}

/// The encrypted-download request for a stored reference.
pub(super) fn download_params(r: &MediaRef) -> DownloadParams {
    DownloadParams::encrypted(
        r.direct_path.clone(),
        &r.media_key,
        &r.file_sha256,
        &r.file_enc_sha256,
        r.file_length,
        media_type_from_name(&r.media_type),
    )
}

/// The place of an attachment in the media cache, named only through `media_path`.
pub(super) fn cache_path(
    ctx: &AdapterContext,
    r: &MediaRef,
    message_id: &str,
    index: usize,
) -> PathBuf {
    let file_name = r.file_name.as_deref();
    common::media_path(&ctx.media_dir, message_id, index, file_name, &r.mime)
}

/// A download sink that fails once the body passes `limit`. The sender declares the size, so
/// only the bytes that arrive tell the truth.
pub(super) struct Capped<W> {
    inner: W,
    written: u64,
    limit: Option<u64>,
}

impl<W> Capped<W> {
    /// Wrap `inner`. `None` lets any size through.
    pub(super) const fn new(inner: W, limit: Option<u64>) -> Self {
        Self {
            inner,
            written: 0,
            limit,
        }
    }
}

impl<W: Write> Write for Capped<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = u64::try_from(buf.len()).unwrap_or(u64::MAX);
        let total = self.written.saturating_add(len);
        if let Some(cap) = self.limit
            && total > cap
        {
            return Err(io::Error::other(format!(
                "attachment is over {cap} bytes, declared under it"
            )));
        }
        let n = self.inner.write(buf)?;
        self.written = self
            .written
            .saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<W: Seek> Seek for Capped<W> {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

impl<W: DownloadWriter> DownloadWriter for Capped<W> {
    fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.inner.truncate(len)?;
        self.written = self.written.min(len);
        Ok(())
    }
}

pub(super) async fn download(
    client: &Arc<Client>,
    ctx: &AdapterContext,
    att: &Attachment,
) -> Result<PathBuf> {
    common::check_explicit(att)?;
    let (r, message_id, index) = media_target(att)?;
    fetch_to_media(client, ctx, &r, message_id, index, None).await
}

/// The stored reference, message id and attachment index that an attachment points at.
pub(super) fn media_target(att: &Attachment) -> Result<(MediaRef, &str, usize)> {
    let r: MediaRef = serde_json::from_str(
        att.remote_ref
            .as_deref()
            .ok_or_else(|| anyhow!("no media reference"))?,
    )?;
    let (message_id, index) =
        common::attachment_parts(&att.id).ok_or_else(|| anyhow!("bad attachment id {}", att.id))?;
    Ok((r, message_id, index))
}
