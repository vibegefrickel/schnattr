//! Who is who: display names (contact, macOS Contacts, profile name, number), first-sight
//! conversation descriptions, and profile/group pictures cached under `<media>/avatars/`.

use std::{
    collections::HashSet,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::Mutex,
};

use lru::LruCache;

use presage::{
    libsignal_service::{
        Profile, content::GroupContextV2, prelude::Uuid, protocol::ServiceId,
        zkgroup::profiles::ProfileKey,
    },
    model::{contacts::Contact, groups::Group},
    store::{ContentsStore, Thread},
};

use super::{Mgr, ids::thread_remote};
use crate::{
    adapter::AdapterContext,
    adapters::common::{self, NameCache, short_id},
    model::{ConvId, ConvKind, Conversation, ME, Member},
};

/// The name cache plus the threads that the adapter already announced as conversations. It is
/// interior-mutable like `NameCache`, so the import and the receive loop share one instance
/// without `&mut`.
#[derive(Default)]
pub(super) struct Names {
    pub(super) by_id: NameCache,
    known_threads: Mutex<HashSet<String>>,
    pub(super) authors: Authors,
}

/// How many authors the adapter remembers: the newest messages that the import and this run
/// converted. An entry is about 100 bytes, so the record stays near 10 MB.
pub(super) const AUTHORS: NonZeroUsize = NonZeroUsize::new(100_000).unwrap();

/// The sender of each message that the import and the live stream of this run converted, by
/// remote and sent timestamp. presage writes the nil ACI over the author of a deleted message
/// in its store, so a delete looks up its author here first.
pub(super) struct Authors(Mutex<LruCache<(String, u64), ServiceId>>);

impl Default for Authors {
    fn default() -> Self {
        Self(Mutex::new(LruCache::new(AUTHORS)))
    }
}

impl Authors {
    /// Remember `sender` as the author of the message sent at `sent` in `remote`.
    pub(super) fn remember(&self, remote: &str, sent: u64, sender: ServiceId) {
        common::lock(&self.0).put((remote.to_owned(), sent), sender);
    }

    /// If this run saw it, the author of the message sent at `sent` in `remote`.
    pub(super) fn get(&self, remote: &str, sent: u64) -> Option<ServiceId> {
        common::lock(&self.0)
            .get(&(remote.to_owned(), sent))
            .copied()
    }
}

impl Names {
    /// Mark a thread as announced. The result is `true` the first time. Then a conversation event
    /// is due.
    pub(super) fn announce(&self, remote: &str) -> bool {
        common::lock(&self.known_threads).insert(remote.to_owned())
    }

    /// Let the next message describe the thread again (a placeholder can have a real name).
    pub(super) fn forget_thread(&self, remote: &str) {
        common::lock(&self.known_threads).remove(remote);
    }

    /// The display name of `id`: `ME` for ourselves, else cached for the rest of the run.
    pub(super) async fn resolve(
        &self,
        manager: &Mgr,
        ctx: &AdapterContext,
        id: &ServiceId,
        me: Uuid,
    ) -> String {
        if id.raw_uuid() == me {
            return ME.to_owned();
        }
        let key = id.service_id_string();
        if let Some(n) = self.by_id.get(&key) {
            return n;
        }
        let name = lookup_name(manager, ctx, id)
            .await
            .unwrap_or_else(|| short_id(&key));
        self.by_id.remember(&key, &name);
        name
    }

    /// The name for a mention of `id`, from this run or the local stores only: a message can
    /// name many people, and Signal-Server rate-limits profile fetches. Our own ACI gets our own
    /// name, else our phone number, never `ME`.
    pub(super) async fn mention_name(
        &self,
        manager: &Mgr,
        ctx: &AdapterContext,
        id: &ServiceId,
        me: Uuid,
    ) -> String {
        let key = id.service_id_string();
        if let Some(n) = self.by_id.get(&key) {
            return n;
        }
        let ours = id.raw_uuid() == me;
        let profile_key = if ours {
            Some(manager.registration_data().profile_key())
        } else {
            manager.store().profile_key(id).await.ok().flatten()
        };
        if let Some(name) = stored_member_name(manager, ctx, id, profile_key).await {
            self.by_id.remember(&key, &name);
            return name;
        }
        if ours {
            return manager.registration_data().phone_number.to_string();
        }
        short_id(&key)
    }
}

/// The contact that presage stores for `id`. A store error counts as no contact.
async fn contact_of(manager: &Mgr, id: &ServiceId) -> Option<Contact> {
    manager.store().contact_by_id(id).await.ok().flatten()
}

/// Contact name, else macOS Contacts by phone number, else the Signal profile name, else the
/// phone number.
async fn lookup_name(manager: &Mgr, ctx: &AdapterContext, id: &ServiceId) -> Option<String> {
    let contact = contact_of(manager, id).await;
    if let Some(n) = contact_or_address_book_name(ctx, contact.as_ref()) {
        return Some(n);
    }
    if let Some(n) = profile_name_for(manager, id).await {
        return Some(n);
    }
    contact.and_then(|c| c.phone_number).map(|p| p.to_string())
}

/// The contact name, else the macOS Contacts name by the phone number of the contact.
fn contact_or_address_book_name(ctx: &AdapterContext, contact: Option<&Contact>) -> Option<String> {
    let contact = contact?;
    if !contact.name.trim().is_empty() {
        return Some(contact.name.clone());
    }
    ctx.contacts
        .name_for(&contact.phone_number.as_ref()?.to_string())
}

/// The name of a group member from the local stores only. The order is the contact name, the
/// macOS Contacts name, else the stored profile under `key` (the key that a group shares). The
/// start-up import describes every group before `Connected`, so a member must not cost a
/// profile fetch.
async fn stored_member_name(
    manager: &Mgr,
    ctx: &AdapterContext,
    id: &ServiceId,
    key: Option<ProfileKey>,
) -> Option<String> {
    let contact = contact_of(manager, id).await;
    if let Some(n) = contact_or_address_book_name(ctx, contact.as_ref()) {
        return Some(n);
    }
    match manager.store().profile(id.raw_uuid(), key?).await {
        Ok(Some(profile)) => profile_name(&profile),
        _ => None,
    }
}

/// The contact's Signal profile name (what the phone shows for people who hide their number).
async fn profile_name_for(manager: &Mgr, id: &ServiceId) -> Option<String> {
    let key = profile_key_for(manager, id).await?;
    let uuid = id.raw_uuid();
    if let Ok(Some(profile)) = manager.store().profile(uuid, key).await
        && let Some(n) = profile_name(&profile)
    {
        return Some(n);
    }
    let mut m = manager.clone();
    match m.retrieve_profile_by_uuid(uuid, key).await {
        Ok(profile) => profile_name(&profile),
        Err(e) => {
            tracing::debug!("signal: profile fetch for {}: {e}", id.service_id_string());
            None
        }
    }
}

/// The key that a contact shared with us. Without it, we cannot decrypt their profile.
async fn profile_key_for(manager: &Mgr, id: &ServiceId) -> Option<ProfileKey> {
    match manager.store().profile_key(id).await {
        Ok(Some(k)) => Some(k),
        Ok(None) => {
            let key = group_member_key(manager, id).await;
            if key.is_none() {
                tracing::debug!("signal: no profile key for {}", id.service_id_string());
            }
            key
        }
        Err(e) => {
            tracing::debug!(
                "signal: profile key lookup for {}: {e}",
                id.service_id_string()
            );
            None
        }
    }
}

/// The key from the member list of a shared group. Group members who never wrote to us
/// directly and are not in the contact sync still share it there.
async fn group_member_key(manager: &Mgr, id: &ServiceId) -> Option<ProfileKey> {
    let uuid = id.raw_uuid();
    let groups = manager.store().groups().await.ok()?;
    groups.flatten().find_map(|(_, g)| member_key(&g, uuid))
}

/// The profile key that a group lists for one member.
pub(super) fn member_key(group: &Group, uuid: Uuid) -> Option<ProfileKey> {
    group
        .members
        .iter()
        .find(|m| Uuid::from(m.aci) == uuid)
        .map(|m| m.profile_key)
}

/// The profile name as the apps show it: given and family name, or `None` for a blank name.
pub(super) fn profile_name(p: &Profile) -> Option<String> {
    p.name
        .as_ref()
        .map(|n| match &n.family_name {
            Some(f) if !f.trim().is_empty() => format!("{} {}", n.given_name, f),
            _ => n.given_name.clone(),
        })
        .filter(|s| !s.trim().is_empty())
}

/// The conversation event for a thread that is new to the adapter (a new DM, or a group that
/// the sync did not bring yet).
pub(super) async fn describe_thread(
    manager: &Mgr,
    ctx: &AdapterContext,
    names: &Names,
    me: Uuid,
    thread: &Thread,
) -> Conversation {
    let id = ConvId::new(ctx.account.clone(), thread_remote(thread));
    match thread {
        Thread::Contact(sid) => {
            let title = names.resolve(manager, ctx, sid, me).await;
            let mut conv = Conversation::new(id, ctx.network, ConvKind::Dm, title);
            if let Some(c) = contact_of(manager, sid).await {
                contact_avatar(manager, ctx, &c).await.apply(&mut conv);
            }
            conv
        }
        Thread::Group(key) => {
            let group = manager.store().group(*key).await.ok().flatten();
            let title = group
                .as_ref()
                .map(|g| g.title.trim().to_owned())
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| {
                    format!(
                        "group {}",
                        hex::encode(key).chars().take(6).collect::<String>()
                    )
                });
            let mut conv = Conversation::new(id, ctx.network, ConvKind::Group, title);
            if let Some(g) = &group {
                conv.participants = members_of(manager, ctx, names, me, g).await;
                conv.participants_count = u32::try_from(g.members.len()).ok();
                group_avatar(manager, ctx, key, g).await.apply(&mut conv);
            }
            conv
        }
    }
}

/// The names of the members of a group without ourselves, so the header can list them. Each
/// entry is a name that this run knows or that the local stores hold, else the short id. The
/// adapter does not cache a short id, so a message of the member still resolves the full name.
async fn members_of(
    manager: &Mgr,
    ctx: &AdapterContext,
    names: &Names,
    me: Uuid,
    group: &Group,
) -> Vec<Member> {
    let mut found = Vec::with_capacity(group.members.len());
    for member in &group.members {
        let id = ServiceId::from(member.aci);
        if id.raw_uuid() == me {
            continue;
        }
        let key = id.service_id_string();
        let name = if let Some(name) = names.by_id.get(&key) {
            name
        } else if let Some(name) =
            stored_member_name(manager, ctx, &id, Some(member.profile_key)).await
        {
            names.by_id.remember(&key, &name);
            name
        } else {
            short_id(&key)
        };
        found.push(Member::new(key, name));
    }
    found
}

/// The picture of a conversation as the cache holds it. When the network removed a picture
/// that we had, the result is `removed`: the adapter deleted its files, and the store must
/// forget the path.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Picture {
    pub(super) path: Option<PathBuf>,
    pub(super) removed: bool,
}

impl Picture {
    fn apply(self, conv: &mut Conversation) {
        conv.avatar_removed = self.removed;
        conv.avatar = self.path;
    }
}

/// Signal profile picture of a contact, else the macOS Contacts picture, cached on disk.
pub(super) async fn contact_avatar(manager: &Mgr, ctx: &AdapterContext, c: &Contact) -> Picture {
    let signal = match profile_avatar_path(manager, c).await {
        Some(remote) => {
            settle_picture(&ctx.media_dir, &c.uuid.to_string(), &remote, || {
                profile_avatar_bytes(manager, c)
            })
            .await
        }
        None => Picture::default(),
    };
    let path = signal.path.or_else(|| {
        c.phone_number
            .as_ref()
            .and_then(|p| ctx.contacts.photo_file(&p.to_string(), &ctx.media_dir))
    });
    Picture {
        removed: signal.removed && path.is_none(),
        path,
    }
}

/// The profile key of a contact. The key in the contact sync of the phone comes first, else
/// the one that presage kept from a message of the contact. The sync carries a key for few
/// contacts (5 of 105 on 2026-10-21). The messages carry one for many more.
async fn contact_profile_key(manager: &Mgr, c: &Contact) -> Option<ProfileKey> {
    match c.profile_key.as_slice().try_into() {
        Ok(key) => Some(ProfileKey::create(key)),
        Err(_) => profile_key_for(manager, &ServiceId::Aci(c.uuid.into())).await,
    }
}

/// The CDN path of the contact's profile picture (`""`: none), which changes with the picture.
/// If the path is unknown (no profile key, a profile that presage cannot fetch), the result is
/// `None`: keep what is cached. presage answers from its stored profile. It fetches only a
/// profile that it did not see before.
async fn profile_avatar_path(manager: &Mgr, c: &Contact) -> Option<String> {
    let key = contact_profile_key(manager, c).await?;
    let mut m = manager.clone();
    match m.retrieve_profile_by_uuid(c.uuid, key).await {
        Ok(profile) => Some(profile.avatar.unwrap_or_default()),
        Err(e) => {
            tracing::debug!("signal: profile fetch for {}: {e}", c.uuid);
            None
        }
    }
}

/// presage keeps the picture bytes by uuid only. If profiles get a refresh, the refresh must
/// also remove that row. If not, these are the stale bytes under a new name.
async fn profile_avatar_bytes(manager: &Mgr, c: &Contact) -> anyhow::Result<Option<Vec<u8>>> {
    let key = contact_profile_key(manager, c)
        .await
        .ok_or_else(|| anyhow::anyhow!("no profile key"))?;
    let mut m = manager.clone();
    Ok(m.retrieve_profile_avatar_by_uuid(c.uuid, key).await?)
}

/// Group picture, cached on disk.
pub(super) async fn group_avatar(
    manager: &Mgr,
    ctx: &AdapterContext,
    key: &[u8; 32],
    g: &Group,
) -> Picture {
    settle_picture(
        &ctx.media_dir,
        &format!("g-{}", hex::encode(key)),
        &g.avatar,
        async || {
            let mut m = manager.clone();
            Ok(m.retrieve_group_avatar(GroupContextV2 {
                master_key: Some(key.to_vec()),
                revision: Some(g.revision),
                ..Default::default()
            })
            .await?)
        },
    )
    .await
}

/// Cache the picture that the network names by `remote` (`""`: none). The file name comes from
/// that path, so a new picture is a new file. Files of other versions go only after this call
/// wrote the current one. Without a picture, every file of the stem goes. The result then says
/// `removed`, also for a file that is already gone.
pub(super) async fn settle_picture<Fut>(
    media_dir: &Path,
    stem: &str,
    remote: &str,
    fetch: impl FnOnce() -> Fut,
) -> Picture
where
    Fut: Future<Output = anyhow::Result<Option<Vec<u8>>>>,
{
    if remote.is_empty() {
        drop_other_versions(media_dir, stem, None).await;
        return Picture {
            path: None,
            removed: true,
        };
    }
    let path = common::avatar_path(media_dir, &version_name(stem, remote));
    let cached = tokio::fs::try_exists(&path).await.unwrap_or(false);
    let path = common::cached_file(path, fetch).await;
    if !cached && path.is_some() {
        drop_other_versions(media_dir, stem, path.as_deref()).await;
    }
    Picture {
        path,
        removed: false,
    }
}

/// File name of one version of a picture. The name holds a hash of `remote` (FNV-1a, stable
/// across releases).
pub(super) fn version_name(stem: &str, remote: &str) -> String {
    let hash = crate::hash::fnv1a(remote.as_bytes());
    format!("{stem}-{hash:016x}.img")
}

/// Delete the cached pictures of `stem` other than `keep`.
async fn drop_other_versions(media_dir: &Path, stem: &str, keep: Option<&Path>) {
    let Some(dir) = common::avatar_path(media_dir, "x")
        .parent()
        .map(Path::to_path_buf)
    else {
        return;
    };
    let Ok(mut entries) = tokio::fs::read_dir(&dir).await else {
        return;
    };
    let versioned = format!("{stem}-");
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        let ours = name.starts_with(&versioned)
            && Path::new(&name).extension().is_some_and(|e| e == "img");
        let path = entry.path();
        if ours && keep != Some(path.as_path()) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "an old picture that stays only takes space in the media cache, and the cap of the cache limits that space"
            )]
            let _ = tokio::fs::remove_file(&path).await;
        }
    }
}
