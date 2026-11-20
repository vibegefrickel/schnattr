//! Encrypted media: the reference kept on an attachment, and fetching it into the media cache.

use std::{path::PathBuf, sync::Arc};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use whatsapp_rust::prelude::*;
use whatsapp_rust::{download::DownloadParams, wacore::download::MediaType};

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
/// download passes `None`.
pub(super) async fn fetch_to_media(
    client: &Arc<Client>,
    ctx: &AdapterContext,
    r: &MediaRef,
    message_id: &str,
    index: usize,
    limit: Option<u64>,
) -> Result<PathBuf> {
    let bytes = client
        .download(&download_params(r))
        .await
        .map_err(|e| anyhow!("download: {e}"))?;
    common::check_fetched(bytes.len(), limit)?;
    save_media(ctx, r, message_id, index, &bytes).await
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

/// Write fetched bytes to the attachment's place in the media cache.
pub(super) async fn save_media(
    ctx: &AdapterContext,
    r: &MediaRef,
    message_id: &str,
    index: usize,
    bytes: &[u8],
) -> Result<PathBuf> {
    let file_name = r.file_name.as_deref();
    common::save_attachment(&ctx.media_dir, message_id, index, file_name, &r.mime, bytes).await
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
