//! Display names from history, push names, group metadata and macOS Contacts, the
//! conversation description built from them, and profile and group pictures.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use whatsapp_rust::{
    GroupMetadata,
    features::{ContactError, ProfilePicture},
    http::HttpRequest,
    prelude::*,
};

use super::{Live, State, ids::is_group};
use crate::{
    adapter::Event,
    adapters::common::{self, lock},
    model::{ConvKind, Conversation, now_ms},
};

/// Title of a group whose metadata is not (yet) known.
const GROUP_PLACEHOLDER: &str = "(group)";

/// `+<number>` for a phone-number JID; LID and group JIDs have no number to show or look up.
fn phone_of(chat_key: &str) -> Option<String> {
    let user = chat_key.strip_suffix("@s.whatsapp.net")?;
    Some(format!("+{user}"))
}

impl State {
    /// Contact name > macOS Contacts > push name > number.
    pub(super) fn name_for(&self, chat_key: &str, push_name: Option<&str>) -> String {
        if let Some(n) = self.names.get(chat_key) {
            return n;
        }
        if let Some(n) = self.contact_name(chat_key) {
            return n;
        }
        if let Some(p) = push_name.map(str::trim).filter(|p| !p.is_empty()) {
            return p.to_owned();
        }
        phone_of(chat_key)
            .unwrap_or_else(|| chat_key.split('@').next().unwrap_or(chat_key).to_owned())
    }

    /// The macOS Contacts name for a phone-number JID.
    pub(super) fn contact_name(&self, chat_key: &str) -> Option<String> {
        self.ctx.contacts.name_for(&phone_of(chat_key)?)
    }

    /// `fresh` skips the cached group title, for a group whose metadata just changed.
    pub(super) async fn conversation(
        &self,
        client: Live<'_>,
        chat_key: &str,
        push_name: Option<&str>,
        fresh: bool,
    ) -> Conversation {
        let jid: Option<Jid> = chat_key.parse().ok();
        let group = jid.as_ref().is_some_and(is_group);
        let (title, participants) = match &jid {
            Some(jid) if group => self.group_description(client, jid, chat_key, fresh).await,
            _ => (self.name_for(chat_key, push_name), Vec::new()),
        };
        let kind = if group { ConvKind::Group } else { ConvKind::Dm };
        let mut c = Conversation::new(self.conv(chat_key), self.ctx.network, kind, title);
        c.participants = participants;
        c.avatar = self.avatar(chat_key);
        c
    }

    /// Cached title, else the group metadata (remembered for next time), else a placeholder.
    /// A failed refresh keeps the cached title rather than blanking a known group.
    async fn group_description(
        &self,
        client: Live<'_>,
        jid: &Jid,
        chat_key: &str,
        fresh: bool,
    ) -> (String, Vec<String>) {
        let cached = self.names.get(chat_key);
        if !fresh && let Some(title) = &cached {
            return (title.clone(), Vec::new());
        }
        let fallback = || {
            (
                cached
                    .clone()
                    .unwrap_or_else(|| GROUP_PLACEHOLDER.to_owned()),
                Vec::new(),
            )
        };
        let Some(client) = client else {
            return fallback();
        };
        let Ok(meta) = client.groups().get_metadata(jid).await else {
            return fallback();
        };
        let (title, participants) = describe_group(&meta);
        self.names.remember(chat_key, &title);
        (title, participants)
    }
}

/// Title (the placeholder for an empty subject) and member keys from group metadata.
pub(super) fn describe_group(meta: &GroupMetadata) -> (String, Vec<String>) {
    let title = if meta.subject.trim().is_empty() {
        GROUP_PLACEHOLDER.to_owned()
    } else {
        meta.subject.clone()
    };
    let participants = meta
        .participants
        .iter()
        .map(|p| p.jid.to_non_ad_string())
        .collect();
    (title, participants)
}

/// A checked picture is asked for again after a week; a `PictureUpdate` asks at once.
const PICTURE_REFRESH_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// Pause between two picture requests: the first sync announces hundreds of chats at once,
/// and a burst of profile queries is what gets a linked device rate limited.
const PICTURE_PACE: Duration = Duration::from_secs(2);
/// The wait after "too many requests" when `WhatsApp` names no `backoff` of its own.
const PICTURE_BACKOFF: Duration = Duration::from_secs(300);
/// A full picture is a few hundred kB; anything larger is not a picture worth caching.
const PICTURE_LIMIT: u64 = 1024 * 1024;
/// How long the picture worker waits for a connection before it looks again.
const CONNECTED_WAIT: Duration = Duration::from_secs(3600);

/// What we last learned about a chat's picture: its id (`None`: none, or hidden from us) and
/// when we asked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Picture {
    pub id: Option<String>,
    pub checked_ms: i64,
}

/// Picture ids per chat, kept in a file beside the store so a restart does not ask again, and
/// the queue of chats to ask about, worked off one at a time by [`fetch_pictures`].
pub(super) struct Pictures {
    file: PathBuf,
    known: std::sync::Mutex<HashMap<String, Picture>>,
    queued: std::sync::Mutex<HashSet<String>>,
    queue: mpsc::UnboundedSender<String>,
}

impl Pictures {
    /// The index in `file` (missing or unreadable: empty) and the receiving end of the queue.
    pub(super) fn open(file: PathBuf) -> (Self, mpsc::UnboundedReceiver<String>) {
        let known = common::read_json(&file).ok().flatten().unwrap_or_default();
        let (queue, rx) = mpsc::unbounded_channel();
        let pictures = Self {
            file,
            known: std::sync::Mutex::new(known),
            queued: std::sync::Mutex::default(),
            queue,
        };
        (pictures, rx)
    }

    /// Whether the chat's picture was ever asked for.
    pub(super) fn knows(&self, chat: &str) -> bool {
        lock(&self.known).contains_key(chat)
    }

    /// The chat's current picture id, when it has one we know of.
    pub(super) fn id_of(&self, chat: &str) -> Option<String> {
        lock(&self.known).get(chat)?.id.clone()
    }

    /// Queue `chat` unless it is queued already or was checked within the refresh time;
    /// `force` skips the latter. Returns whether it was queued.
    pub(super) fn want(&self, chat: &str, force: bool, now_ms: i64) -> bool {
        if !force && !is_due(lock(&self.known).get(chat), now_ms) {
            return false;
        }
        let mut queued = lock(&self.queued);
        if queued.contains(chat) || self.queue.send(chat.to_owned()).is_err() {
            return false;
        }
        queued.insert(chat.to_owned())
    }

    /// Every chat whose picture is due again, for the start of a run.
    pub(super) fn want_due(&self, now_ms: i64) {
        let due: Vec<String> = lock(&self.known)
            .iter()
            .filter(|(_, p)| is_due(Some(p), now_ms))
            .map(|(chat, _)| chat.clone())
            .collect();
        for chat in due {
            self.want(&chat, false, now_ms);
        }
    }

    /// The worker is done with `chat`; the next announce can queue it again.
    pub(super) fn taken(&self, chat: &str) {
        lock(&self.queued).remove(chat);
    }

    /// Remember the chat's picture id as of `now_ms` and save the index; returns the id it
    /// replaces.
    pub(super) fn record(&self, chat: &str, id: Option<String>, now_ms: i64) -> Option<String> {
        let (old, json) = {
            let mut known = lock(&self.known);
            let checked = Picture {
                id,
                checked_ms: now_ms,
            };
            let old = known.insert(chat.to_owned(), checked).and_then(|p| p.id);
            (old, serde_json::to_vec(&*known))
        };
        let saved = json
            .map_err(anyhow::Error::from)
            .and_then(|json| common::write_private(&self.file, &json));
        if let Err(e) = saved {
            tracing::warn!("whatsapp: picture index {}: {e:#}", self.file.display());
        }
        old
    }
}

/// Never checked, or checked longer ago than the refresh time.
pub(super) fn is_due(picture: Option<&Picture>, now_ms: i64) -> bool {
    picture.is_none_or(|p| now_ms.saturating_sub(p.checked_ms) >= PICTURE_REFRESH_MS)
}

/// People and groups have pictures; broadcasts, newsletters and the like are not asked.
pub(super) fn has_picture(jid: &Jid) -> bool {
    is_group(jid) || jid.is_pn() || jid.is_lid()
}

/// How long to wait before asking again when `WhatsApp` says "too many requests".
pub(super) fn rate_limited(e: &ContactError) -> Option<Duration> {
    match e {
        ContactError::Iq(IqError::ServerError {
            code: 429, backoff, ..
        }) => Some(backoff.map_or(PICTURE_BACKOFF, |secs| Duration::from_secs(u64::from(secs)))),
        _ => None,
    }
}

/// A failed picture request for the log: the server's code, never a JID (the disconnect
/// variant carries the whole stanza).
pub(super) fn describe_failure(e: &ContactError) -> String {
    match e {
        ContactError::Iq(IqError::ServerError { code, text, .. }) => format!("{code} {text}"),
        ContactError::Iq(IqError::Disconnected(_)) => "disconnected".to_owned(),
        ContactError::Iq(other) => other.to_string(),
        ContactError::InvalidJid(_) => "not a contact".to_owned(),
        _ => "failed".to_owned(),
    }
}

/// Where the chat's picture with this id is cached; a new picture gets a new file.
pub(super) fn picture_path(media_dir: &Path, chat: &str, id: &str) -> PathBuf {
    common::avatar_path(media_dir, &format!("{chat}-{id}.jpg"))
}

impl State {
    /// The chat's cached picture. Queues a request when none was asked for lately, or at once
    /// when the known picture is no longer on disk.
    pub(super) fn avatar(&self, chat: &str) -> Option<PathBuf> {
        if !chat.parse::<Jid>().is_ok_and(|jid| has_picture(&jid)) {
            return None;
        }
        let path = self
            .pictures
            .id_of(chat)
            .map(|id| picture_path(&self.ctx.media_dir, chat, &id));
        let cached = path.as_ref().is_some_and(|p| p.exists());
        if !cached {
            self.pictures.want(chat, path.is_some(), now_ms());
        }
        path.filter(|_| cached)
    }

    /// A chat opened or read in schnattr: one quiet since the picture came along gets it now.
    pub(super) fn want_picture(&self, chat: &str) {
        let _ = self.avatar(chat);
    }

    /// At start, for the stored chats: a chat without an entry in `pictures.json` (its first
    /// request got lost) or without its cached file is asked for. `want_due` refreshes the rest.
    pub(super) fn want_pictures_of(&self, chats: &[String]) {
        for chat in chats {
            self.want_picture(chat);
        }
    }

    /// A contact or group changed its picture: ask again at once, for a chat we have.
    pub(super) async fn picture_update(&self, chat: &str, picture_id: Option<&str>) {
        if picture_id.is_some() && picture_id == self.pictures.id_of(chat).as_deref() {
            return;
        }
        if self.pictures.knows(chat) || self.known.lock().await.contains(chat) {
            self.pictures.want(chat, true, now_ms());
        }
    }

    /// Ask `WhatsApp` for the chat's picture, cache a new one and announce a new or removed
    /// picture. `Some` when rate limited: wait that long, then ask again. The full picture,
    /// not the preview: a preview is 96 px, and the header box is bigger than that.
    pub(super) async fn refresh_picture(
        &self,
        client: &Arc<Client>,
        chat: &str,
    ) -> Option<Duration> {
        let jid = chat.parse::<Jid>().ok()?;
        let picture = match client.contacts().get_profile_picture(&jid, false).await {
            Ok(picture) => picture,
            Err(e) => {
                let conv = self.conv(chat).redacted();
                tracing::debug!("whatsapp: picture of {conv}: {}", describe_failure(&e));
                return rate_limited(&e);
            }
        };
        if let Some(p) = &picture
            && let Err(e) = self.cache_picture(client, chat, p).await
        {
            let conv = self.conv(chat).redacted();
            tracing::debug!("whatsapp: picture of {conv}: {e:#}");
            return None;
        }
        self.settle_picture(Some(client), chat, picture.map(|p| p.id))
            .await;
        None
    }

    /// Record the chat's new picture id and announce a change: the new picture, or
    /// `avatar_removed` when a picture we had is gone. A chat that never had one stays quiet.
    pub(super) async fn settle_picture(&self, client: Live<'_>, chat: &str, id: Option<String>) {
        let old = self.pictures.record(chat, id.clone(), now_ms());
        if old == id {
            return;
        }
        if id.is_some() || old.is_some() {
            let mut c = self.conversation(client, chat, None, false).await;
            c.avatar_removed = id.is_none();
            self.ctx.emit(Event::Conversation(c)).await;
        }
        // The change is announced first, so the stored path never names a missing file.
        if let Some(old) = old {
            let _ = tokio::fs::remove_file(picture_path(&self.ctx.media_dir, chat, &old)).await;
        }
    }

    /// Download the picture unless this id is cached already. The URL is signed: `WhatsApp`'s
    /// CDN needs no session for it.
    async fn cache_picture(
        &self,
        client: &Client,
        chat: &str,
        picture: &ProfilePicture,
    ) -> anyhow::Result<()> {
        let path = picture_path(&self.ctx.media_dir, chat, &picture.id);
        if tokio::fs::try_exists(&path).await.unwrap_or(false) {
            return Ok(());
        }
        let resp = client
            .http_client
            .execute(HttpRequest::get(picture.url.as_str()))
            .await?;
        anyhow::ensure!(resp.status_code == 200, "HTTP {}", resp.status_code);
        common::check_fetched(resp.body.len(), Some(PICTURE_LIMIT))?;
        common::write_media(&path, &resp.body).await
    }
}

/// Works off the picture queue one chat at a time, [`PICTURE_PACE`] apart and only while
/// connected, so no sync burst turns into a burst of profile queries.
pub(super) async fn fetch_pictures(
    state: Arc<State>,
    client: Arc<Client>,
    mut queue: mpsc::UnboundedReceiver<String>,
) {
    while let Some(chat) = queue.recv().await {
        while client.wait_for_connected(CONNECTED_WAIT).await.is_err() {}
        let limited = state.refresh_picture(&client, &chat).await;
        state.pictures.taken(&chat);
        let pause = match limited {
            Some(wait) => {
                tracing::info!("whatsapp: pictures rate limited, waiting {wait:?}");
                state.pictures.want(&chat, true, now_ms());
                wait
            }
            None => PICTURE_PACE,
        };
        tokio::time::sleep(pause).await;
    }
}
