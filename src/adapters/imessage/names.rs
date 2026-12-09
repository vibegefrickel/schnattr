//! Titles, participants and pictures from chat.db, the macOS Contacts app and the photos that
//! people share through iMessage ("Share Name and Photo").

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use super::{
    ids::{apple_to_unix_ms, conv_id},
    session::ChatRow,
};
use crate::{
    adapter::AdapterContext,
    adapters::common,
    model::{ConvKind, Conversation, Member},
};

/// The photos that people share through iMessage, by handle (phone number or e-mail address).
/// Messages keeps them in `NickNameCache`: a PNG per record, and the map from handle to record
/// in `nicknameRecordsStore.db`. The adapter does not need the `*KeyStore.db` files there.
#[derive(Debug, Default)]
pub(super) struct SharedPhotos(HashMap<String, PathBuf>);

impl SharedPhotos {
    /// The photos in `dir` (`~/Library/Messages/NickNameCache`). If anything is missing, there
    /// are none.
    pub(super) async fn load(dir: &Path) -> Self {
        let store = dir.join("nicknameRecordsStore.db");
        if !store.exists() {
            return Self::default();
        }
        let Ok(pool) = super::session::open(&store).await else {
            return Self::default();
        };
        let record = sqlx::query_scalar::<_, Vec<u8>>(
            "SELECT value FROM kvtable WHERE key = 'activeNicknameRecords'",
        )
        .fetch_optional(&pool)
        .await;
        pool.close().await;
        match record {
            Ok(Some(bytes)) => Self::from_records(dir, &handle_records(&bytes).unwrap_or_default()),
            Ok(None) => Self::default(),
            Err(e) => {
                tracing::debug!("imessage: shared photos: {e:#}");
                Self::default()
            }
        }
    }

    /// Each handle whose record has a photo file in `dir` (`<record id, / as _>-ad`).
    pub(super) fn from_records(dir: &Path, records: &HashMap<String, String>) -> Self {
        Self(
            records
                .iter()
                .map(|(handle, id)| (handle, dir.join(format!("{}-ad", id.replace('/', "_")))))
                .filter(|(_, path)| path.is_file())
                .map(|(handle, path)| (handle.clone(), path))
                .collect(),
        )
    }

    /// The shared photo of `handle`, copied into the media cache like a Contacts photo.
    pub(super) fn photo_file(&self, handle: &str, media_dir: &Path) -> Option<PathBuf> {
        let bytes = std::fs::read(self.0.get(handle)?).ok()?;
        common::cache_picture(media_dir, "shared", &bytes)
    }
}

/// The handle -> record id map from an `NSKeyedArchiver` archive of an `NSDictionary`. The root
/// object names its keys and values by their index in `$objects`.
pub(super) fn handle_records(bytes: &[u8]) -> Option<HashMap<String, String>> {
    let archive = plist::Value::from_reader(std::io::Cursor::new(bytes)).ok()?;
    let archive = archive.as_dictionary()?;
    let objects = archive.get("$objects")?.as_array()?;
    let at = |v: &plist::Value| match v {
        plist::Value::Uid(uid) => objects.get(usize::try_from(uid.get()).ok()?),
        _ => None,
    };
    let root = at(archive.get("$top")?.as_dictionary()?.get("root")?)?.as_dictionary()?;
    let keys = root.get("NS.keys")?.as_array()?;
    let values = root.get("NS.objects")?.as_array()?;
    Some(
        keys.iter()
            .zip(values)
            .filter_map(|(k, v)| {
                Some((
                    at(k)?.as_string()?.to_owned(),
                    at(v)?.as_string()?.to_owned(),
                ))
            })
            .collect(),
    )
}

pub(super) fn conv_from_chat(
    ctx: &AdapterContext,
    chat: &ChatRow,
    photos: &SharedPhotos,
) -> Conversation {
    let is_group = chat.style == 43;
    let names: Vec<String> = chat
        .participants
        .iter()
        .map(|h| ctx.contacts.display(h))
        .collect();
    let title = chat.display_name.clone().unwrap_or_else(|| {
        if is_group && !names.is_empty() {
            names.join(", ")
        } else {
            ctx.contacts.display(&chat.identifier)
        }
    });
    let kind = if is_group {
        ConvKind::Group
    } else {
        ConvKind::Dm
    };
    let mut c = Conversation::new(conv_id(ctx, chat), ctx.network, kind, title);
    // chat.db lists the other members only, and the count includes us.
    if is_group && !names.is_empty() {
        c.participants_count = u32::try_from(names.len() + 1).ok();
    }
    c.participants = names
        .into_iter()
        .map(|name| Member::new("", name))
        .collect();
    c.last_activity = apple_to_unix_ms(chat.last_date);
    c.can_send = super::send::can_send(chat);
    // Groups have no picture in chat.db. The picture of a person comes from the macOS Contacts
    // app, else from the photo that they share through iMessage.
    if !is_group {
        c.avatar = ctx
            .contacts
            .photo_file(&chat.identifier, &ctx.media_dir)
            .or_else(|| photos.photo_file(&chat.identifier, &ctx.media_dir));
    }
    c
}
