//! Attachments: `files[]` -> `Attachment`s. The adapter fetches small pictures and thumbnails
//! with the start-up page. Everything else (and all backfilled media) comes on demand with the
//! user token.

use std::{path::PathBuf, time::Duration};

use anyhow::{Result, anyhow};
use serde::Deserialize;

use super::{
    State,
    ids::{parse_remote_ref, remote_ref},
    limiter::Priority,
};
use crate::{
    adapter::permanent,
    adapters::common,
    model::{Attachment, Message},
};

/// The adapter fetches pictures up to this size with the start-up page. Larger ones show their
/// thumbnail until the user downloads them.
const IMPORT_IMAGE_LIMIT: u64 = 2 * 1024 * 1024;
/// How long a fetch beside a page can take. The other messages of the page wait for it.
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
/// The slowest download (bytes per second) a `download` command still waits for.
const DOWNLOAD_RATE: u64 = 64 * 1024;
/// What a `download` of a file of unknown size can take.
const DOWNLOAD_UNSIZED: Duration = Duration::from_mins(10);

/// How long a `download` of `size` bytes can take: a minute, plus the time [`DOWNLOAD_RATE`]
/// needs for the file.
pub(super) fn download_timeout(size: Option<u64>) -> Duration {
    size.map_or(DOWNLOAD_UNSIZED, |size| {
        FETCH_TIMEOUT + Duration::from_secs(size / DOWNLOAD_RATE)
    })
}

/// A file as messages and `files.info` describe it.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub(super) struct FileJson {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) title: String,
    pub(super) mimetype: String,
    pub(super) filetype: String,
    /// `hosted`, `external`, `snippet`, `post`, `tombstone` (deleted), `hidden_by_limit`.
    pub(super) mode: String,
    pub(super) size: Option<u64>,
    pub(super) original_w: Option<u32>,
    pub(super) original_h: Option<u32>,
    pub(super) duration_ms: Option<u32>,
    pub(super) url_private: String,
    pub(super) url_private_download: String,
    pub(super) thumb_720: String,
    pub(super) thumb_480: String,
    pub(super) thumb_video: String,
    pub(super) permalink: String,
}

impl FileJson {
    /// The URL that a download starts from.
    fn url(&self) -> &str {
        if self.url_private_download.is_empty() {
            &self.url_private
        } else {
            &self.url_private_download
        }
    }

    /// The preview that Slack makes: a smaller image, or the still of a video.
    fn thumbnail_url(&self) -> Option<&str> {
        [&self.thumb_720, &self.thumb_480, &self.thumb_video]
            .into_iter()
            .map(String::as_str)
            .find(|u| !u.is_empty())
    }

    /// Canvases, posts and lists exist in Slack only. A line with the link stands in for them.
    fn is_document(&self) -> bool {
        matches!(
            self.filetype.as_str(),
            "quip" | "canvas" | "post" | "space" | "list"
        ) || matches!(self.mode.as_str(), "post" | "space")
    }

    /// Gone (deleted) or hidden by the workspace's plan: nothing to show or fetch.
    fn is_gone(&self) -> bool {
        matches!(self.mode.as_str(), "tombstone" | "hidden_by_limit")
    }
}

#[derive(Deserialize)]
struct FileInfo {
    file: FileJson,
}

/// The files that become attachments, in attachment order.
pub(super) fn attachable(files: &[FileJson]) -> impl Iterator<Item = &FileJson> {
    files.iter().filter(|f| !f.is_gone() && !f.is_document())
}

/// `files` as attachments of `message_id`, and the link lines of Slack-only documents.
pub(super) fn attachments_of(
    message_id: &str,
    files: &[FileJson],
) -> (Vec<Attachment>, Vec<String>) {
    let attachments = attachable(files)
        .enumerate()
        .map(|(index, f)| attachment(message_id, index, f))
        .collect();
    let links = files
        .iter()
        .filter(|f| !f.is_gone() && f.is_document())
        .map(|f| {
            let title = [&f.title, &f.name]
                .into_iter()
                .find(|t| !t.trim().is_empty())
                .map_or("Slack document", |t| t.as_str());
            if f.permalink.is_empty() {
                title.to_owned()
            } else {
                format!("{title}: {}", f.permalink)
            }
        })
        .collect();
    (attachments, links)
}

/// One file as an attachment. `remote_ref` is `<file id> <url_private_download>`.
fn attachment(message_id: &str, index: usize, f: &FileJson) -> Attachment {
    let mime = if f.mimetype.is_empty() {
        "application/octet-stream"
    } else {
        f.mimetype.as_str()
    };
    let mut att = Attachment::new(common::attachment_id(message_id, index), mime);
    att.size = f.size;
    att.filename = [&f.name, &f.title]
        .into_iter()
        .find(|n| !n.trim().is_empty())
        .cloned();
    att.width = f.original_w;
    att.height = f.original_h;
    att.duration_ms = f.duration_ms;
    att.remote_ref = Some(remote_ref(&f.id, f.url()));
    att
}

impl State {
    /// The fetch policy: the files of a `live` message whole, up to the live limit, and the
    /// small pictures of a start-up or catch-up page. The rest comes as its thumbnail.
    /// Backfilled messages skip this, and their media comes on demand.
    pub(super) async fn with_media(
        &self,
        mut msg: Message,
        files: &[FileJson],
        live: bool,
    ) -> Message {
        for (att, file) in msg.attachments.iter_mut().zip(attachable(files)) {
            let whole = (live || att.is_image())
                && common::should_fetch(live, att.size, IMPORT_IMAGE_LIMIT);
            if whole {
                match self.fetch(att, file.url(), FETCH_TIMEOUT).await {
                    Ok(path) => att.local_path = Some(path),
                    Err(e) => tracing::debug!("{}: fetch {}: {e:#}", self.ctx.account, att.id),
                }
            } else if let Some(url) = file.thumbnail_url() {
                att.thumbnail = self.fetch_thumbnail(att, url).await;
            }
        }
        msg
    }

    /// The `download` command: the file behind the `remote_ref` of an attachment, into the
    /// cache. The time limit comes from its size.
    pub(super) async fn download(&self, att: &Attachment) -> Result<PathBuf> {
        let (file_id, url) = att
            .remote_ref
            .as_deref()
            .and_then(parse_remote_ref)
            .ok_or_else(|| permanent(anyhow!("no Slack file behind {}", att.id)))?;
        let url = if url.is_empty() {
            self.file_url(file_id).await?
        } else {
            url.to_owned()
        };
        self.fetch(att, &url, download_timeout(att.size)).await
    }

    /// Download `url` to the attachment's place in the media cache, unless it is there.
    async fn fetch(&self, att: &Attachment, url: &str, timeout: Duration) -> Result<PathBuf> {
        self.fetch_as(att, url, att.filename.as_deref(), &att.mime, timeout)
            .await
    }

    /// The preview of an attachment, cached beside it.
    async fn fetch_thumbnail(&self, att: &Attachment, url: &str) -> Option<PathBuf> {
        let name = format!("thumb-{}", url.rsplit('/').next().unwrap_or("preview.jpg"));
        self.fetch_as(att, url, Some(&name), "image/jpeg", FETCH_TIMEOUT)
            .await
            .inspect_err(|e| tracing::debug!("{}: thumbnail {}: {e:#}", self.ctx.account, att.id))
            .ok()
    }

    /// Download `url` into the media cache as a file of `att` named `name`, unless it is there.
    async fn fetch_as(
        &self,
        att: &Attachment,
        url: &str,
        name: Option<&str>,
        mime: &str,
        timeout: Duration,
    ) -> Result<PathBuf> {
        let (message_id, index) = common::attachment_parts(&att.id)
            .ok_or_else(|| permanent(anyhow!("bad attachment id {}", att.id)))?;
        let path = common::media_path(&self.ctx.media_dir, message_id, index, name, mime);
        if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
            self.api.download(url, &path, timeout).await?;
        }
        Ok(path)
    }

    /// The download URL that `files.info` names, for files that a message listed without one
    /// (`check_file_info` of Slack Connect).
    async fn file_url(&self, file_id: &str) -> Result<String> {
        let info: FileInfo = self
            .ask(Priority::User, "files.info", &[("file", file_id)])
            .await?;
        let url = info.file.url();
        if url.is_empty() {
            return Err(permanent(anyhow!(
                "Slack has no download for file {file_id}"
            )));
        }
        Ok(url.to_owned())
    }
}
