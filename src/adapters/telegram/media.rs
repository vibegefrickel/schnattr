//! Attachments: the adapter fetches a small one during the import, and any other one on demand.
use std::path::PathBuf;

use anyhow::{Result, anyhow};
use grammers_client::{Client, InvocationError, media::Media, message::Message as GrammersMessage};

use super::{
    IMPORT_PHOTO_LIMIT, LIVE_DOCUMENT_LIMIT, State,
    convert::{PHOTO, STATIC_STICKER},
};
use crate::{
    adapters::common,
    model::{Attachment, Message},
};

/// `<account>:<chat>:<message id>:a<index>` -> (chat, Telegram message id).
pub(super) fn message_parts(attachment_id: &str) -> Result<(&str, i32)> {
    let mut parts = attachment_id.split(':');
    let (_, chat, msg_id) = (parts.next(), parts.next(), parts.next());
    let chat = chat.ok_or_else(|| anyhow!("bad attachment id {attachment_id}"))?;
    let msg_id: i32 = msg_id
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow!("bad attachment id {attachment_id}"))?;
    Ok((chat, msg_id))
}

/// The adapter fetches photos and static stickers live and on import, up to
/// `IMPORT_PHOTO_LIMIT`. It fetches GIFs and animated stickers on import up to the same limit,
/// and live up to `LIVE_DOCUMENT_LIMIT`. It fetches other documents only live, up to
/// `LIVE_DOCUMENT_LIMIT`. An unknown size counts as too large.
pub(super) fn fetch_now(att: &Attachment, live: bool) -> bool {
    let size = att.size.unwrap_or(u64::MAX);
    let is_picture = att.filename.is_none() && [PHOTO, STATIC_STICKER].contains(&att.mime.as_str());
    if is_picture {
        live || size <= IMPORT_PHOTO_LIMIT
    } else if att.animated {
        size <= if live {
            LIVE_DOCUMENT_LIMIT
        } else {
            IMPORT_PHOTO_LIMIT
        }
    } else {
        live && size <= LIVE_DOCUMENT_LIMIT
    }
}

impl State {
    /// When the attachment is small enough, fetch it now (photos on import, live documents).
    pub(super) async fn with_media(
        &self,
        client: &Client,
        m: &GrammersMessage,
        mut msg: Message,
        live: bool,
    ) -> Message {
        let Some(att) = msg.attachments.first_mut() else {
            return msg;
        };
        if !fetch_now(att, live) {
            return msg;
        }
        if let Some(media) = m.media() {
            let res = self.fetch(client, &media, att).await;
            common::attach_fetched(att, "telegram", res);
        }
        msg
    }

    pub(super) async fn fetch(
        &self,
        client: &Client,
        media: &Media,
        att: &Attachment,
    ) -> Result<PathBuf> {
        let (message_id, index) = common::attachment_parts(&att.id).unwrap_or((&att.id, 0));
        let path = common::media_path(
            &self.ctx.media_dir,
            message_id,
            index,
            att.filename.as_deref(),
            &att.mime,
        );
        let part = common::PartFile::beside(&path).await?;
        let temporary = part.temporary().to_owned();
        quarantined(part, client.download_media(media, &temporary)).await?;
        Ok(path)
    }

    pub(super) async fn download(&self, client: &Client, att: &Attachment) -> Result<PathBuf> {
        let (chat, msg_id) = message_parts(&att.id)?;
        let peer = self.known_peer(client, chat).await?;
        let found = client.get_messages_by_id(peer, &[msg_id]).await?;
        let media = media_of(found, msg_id)?;
        self.fetch(client, &media, att).await
    }
}

/// Run the download into the temporary file of `part`. Mark the file for Gatekeeper as a
/// browser does. Then rename it into place. A failed or cut download drops `part` and its file.
pub(super) async fn quarantined(
    part: common::PartFile,
    download: impl Future<Output = Result<(), InvocationError>>,
) -> Result<()> {
    download.await.map_err(|e| anyhow!("download: {e}"))?;
    part.quarantine();
    Ok(part.finish().await?)
}

/// The media of the message that the adapter fetches again. Meanwhile, its sender can delete
/// the message or edit it to plain text.
pub(super) fn media_of(found: Vec<Option<GrammersMessage>>, msg_id: i32) -> Result<Media> {
    found
        .into_iter()
        .flatten()
        .next()
        .and_then(|m| m.media())
        .ok_or_else(|| anyhow!("message {msg_id} has no media any more"))
}
