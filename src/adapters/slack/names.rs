//! Names and pictures of the workspace: every member, the titles of channels, group DMs and
//! DMs, avatars, member counts, the members of each channel, and the custom emoji. At start-up,
//! `users.list` reads all pages, one Tier-2 call per 1000 members. `users.info` covers anyone
//! that the adapter meets before or beyond it. Every person is a DM chat, also before a DM
//! exists (`ids.rs`).

use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroUsize,
    path::PathBuf,
    sync::Mutex as StdMutex,
};

use serde::Deserialize;

use super::{
    LruCache, State,
    convert::{MessageJson, user_ids},
    ids::{is_user_id, remote_of_listed},
    limiter::Priority,
    session::{Cursor, none_readable, readable},
};
use crate::{
    adapter::is_permanent,
    adapters::{
        common::{self, NameCache, lock},
        contacts::Contacts,
    },
    model::{ConvId, ConvKind, Conversation, Member},
};

/// A user as `users.list` and `users.info` describe them.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub(super) struct UserJson {
    pub(super) id: String,
    /// The workspace of the user. A Slack Connect user of a shared channel has another one.
    pub(super) team_id: String,
    /// The handle (`alice`), also the part of group DM names.
    pub(super) name: String,
    pub(super) real_name: String,
    pub(super) profile: ProfileJson,
    /// Whether the user is deactivated.
    pub(super) deleted: bool,
    pub(super) is_bot: bool,
    pub(super) is_app_user: bool,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub(super) struct ProfileJson {
    pub(super) display_name: String,
    pub(super) real_name: String,
    pub(super) email: String,
    pub(super) image_72: String,
}

/// A conversation as `users.conversations` and `conversations.info` describe it.
#[derive(Debug, Default, Clone, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Slack's JSON has a flag per kind"
)]
#[serde(default)]
pub(super) struct ChannelJson {
    pub(super) id: String,
    /// The channel name without `#`, `mpdm-a--b--c-1` for group DMs, and empty for DMs.
    pub(super) name: String,
    pub(super) is_im: bool,
    pub(super) is_mpim: bool,
    pub(super) is_private: bool,
    pub(super) is_archived: bool,
    pub(super) is_user_deleted: bool,
    /// The other person of a DM.
    pub(super) user: String,
    /// Our read position (`conversations.info` only).
    pub(super) last_read: String,
    /// Whether we are in the channel. Slack leaves it out for DMs.
    pub(super) is_member: Option<bool>,
    pub(super) num_members: Option<u32>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct UsersPage {
    /// Raw, so the listing counts the members before [`readable`] drops the unreadable ones.
    members: Vec<serde_json::Value>,

    response_metadata: Cursor,
}

#[derive(Deserialize)]
struct UserInfo {
    user: UserJson,
}

#[derive(Deserialize)]
pub(super) struct ChannelInfo {
    pub(super) channel: ChannelJson,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Members {
    /// Raw, so an item that is no id makes the listing not whole.
    members: Vec<serde_json::Value>,
    response_metadata: Cursor,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct EmojiList {
    emoji: BTreeMap<String, String>,
}

/// The most new users of one message that the adapter looks up. The rest keep their id as the
/// name.
pub(super) const NEW_USERS_PER_MESSAGE: usize = 20;
/// The most ids that the adapter remembers as nobody. The oldest goes first.
pub(super) const UNKNOWN_KEPT: NonZeroUsize = NonZeroUsize::new(5000).unwrap();

/// The ids that `users.info` found nobody under, at most [`UNKNOWN_KEPT`].
struct Unknown(LruCache<String, ()>);

impl Default for Unknown {
    fn default() -> Self {
        Self(LruCache::new(UNKNOWN_KEPT))
    }
}

/// What converting messages and titling conversations needs to know about the workspace.
#[derive(Default)]
pub(super) struct Directory {
    users: NameCache,
    /// The ids that `users.info` found nobody under, so the adapter does not ask for them again.
    unknown: StdMutex<Unknown>,
    /// Deactivated users by id, so that a `user_change` shows a change of that state.
    deactivated: StdMutex<BTreeSet<String>>,
    /// Profile picture URLs (`image_72`) by user id.
    pictures: StdMutex<BTreeMap<String, String>>,
    /// Channel names by id, for `<#C…>` links without a label.
    channels: NameCache,
    /// Custom emoji: name -> picture URL or `alias:<name>`.
    emoji: StdMutex<BTreeMap<String, String>>,
}

impl Directory {
    /// The user's display name, or the id while it is unknown.
    pub(super) fn user_name(&self, id: &str) -> String {
        self.users.get(id).unwrap_or_else(|| id.to_owned())
    }

    /// Whether asking Slack about `id` again tells us anything new.
    pub(super) fn knows_user(&self, id: &str) -> bool {
        self.users.contains(id) || lock(&self.unknown).0.contains(id)
    }

    /// Remember the name, the picture and the deactivation of a user. The name from macOS
    /// Contacts (by e-mail) comes before the name from Slack.
    pub(super) fn remember_user(&self, user: &UserJson, contacts: &Contacts) {
        let email = user.profile.email.trim();
        let contact = (!email.is_empty())
            .then(|| contacts.name_for(email))
            .flatten();
        let name = contact.unwrap_or_else(|| display_name(user).to_owned());
        self.users.remember(&user.id, &name);
        if user.deleted {
            lock(&self.deactivated).insert(user.id.clone());
        } else {
            lock(&self.deactivated).remove(&user.id);
        }
        if !user.profile.image_72.is_empty() {
            lock(&self.pictures).insert(user.id.clone(), user.profile.image_72.clone());
        }
    }

    /// Whether the user `id` is deactivated. It is `None` while we know nothing about them.
    pub(super) fn is_deactivated(&self, id: &str) -> Option<bool> {
        self.users
            .contains(id)
            .then(|| lock(&self.deactivated).contains(id))
    }

    /// `users.info` found nobody under `id`.
    pub(super) fn not_found(&self, id: &str) {
        lock(&self.unknown).0.put(id.to_owned(), ());
    }

    pub(super) fn picture_of(&self, id: &str) -> Option<String> {
        lock(&self.pictures).get(id).cloned()
    }

    pub(super) fn channel_name(&self, id: &str) -> Option<String> {
        self.channels.get(id)
    }

    pub(super) fn remember_channel(&self, id: &str, name: &str) {
        self.channels.remember(id, name);
    }

    pub(super) fn remember_emoji(&self, emoji: BTreeMap<String, String>) {
        *lock(&self.emoji) = emoji;
    }

    /// A custom emoji added (or renamed) since `emoji.list`.
    pub(super) fn add_emoji(&self, name: &str, value: &str) {
        lock(&self.emoji).insert(name.to_owned(), value.to_owned());
    }

    /// Custom emoji removed since `emoji.list`.
    pub(super) fn remove_emoji(&self, names: &[String]) {
        let mut emoji = lock(&self.emoji);
        for name in names {
            emoji.remove(name);
        }
    }

    /// When a custom name is an alias (`alias:thumbsup`), the emoji that it stands for.
    pub(super) fn alias_of(&self, name: &str) -> Option<String> {
        lock(&self.emoji)
            .get(name)?
            .strip_prefix("alias:")
            .map(str::to_owned)
    }
}

/// The name Slack itself shows: display name, then real name, then the handle.
pub(super) fn display_name(user: &UserJson) -> &str {
    [
        &user.profile.display_name,
        &user.profile.real_name,
        &user.real_name,
        &user.name,
        &user.id,
    ]
    .into_iter()
    .map(|s| s.trim())
    .find(|s| !s.is_empty())
    .unwrap_or_default()
}

/// Slackbot, a user id that is a bot in all but its flag.
const SLACKBOT: &str = "USLACKBOT";

/// Whether `user` is someone to write to: a person, not deactivated, not a bot or app, not us.
pub(super) fn is_member(user: &UserJson, me: &str) -> bool {
    is_person(user, me) && !user.deleted
}

/// Whether `user` is a person other than us, deactivated or not: not a bot or app.
pub(super) fn is_person(user: &UserJson, me: &str) -> bool {
    is_user_id(&user.id)
        && user.id != me
        && user.id != SLACKBOT
        && !user.is_bot
        && !user.is_app_user
}

/// Whether `user` is of the workspace `team`. An answer without a `team_id` counts as ours.
/// On Enterprise Grid, `team_id` is the home workspace of the user. A member of `team` with
/// another home workspace thus fails this test (a known limit in `docs/todo.md`).
pub(super) fn of_team(user: &UserJson, team: &str) -> bool {
    user.team_id.is_empty() || user.team_id == team
}

/// The title of a group DM from its `mpdm-alice--bob--me-1` name, without our own `handle`.
/// This title is good enough until the adapter knows the display names of the members.
pub(super) fn mpim_title(name: &str, handle: &str) -> String {
    let inner = name.strip_prefix("mpdm-").unwrap_or(name);
    let inner = inner
        .rsplit_once('-')
        .filter(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .map_or(inner, |(rest, _)| rest);
    inner
        .split("--")
        .filter(|h| !h.is_empty() && *h != handle)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The members per `users.list` page, the most that Slack allows. The first conversation waits
/// for the whole list, so a 2000-member workspace takes two calls.
const MEMBERS_PAGE: &str = "1000";

/// The `conversations.members` page size that Slack recommends.
const CHANNEL_MEMBERS_PAGE: &str = "200";

/// The most members that the adapter lists for one channel, at most 5 pages. A larger channel
/// (`#general` of a large workspace) gets no member list: every row push would carry thousands
/// of names, and the listing would cost dozens of calls per start.
const MAX_CHANNEL_MEMBERS: usize = 1000;

impl State {
    /// The name and the picture of every member, all pages at user pace. The burst covers 4000
    /// members, and every page beyond waits 3.75 s. The result is the members that came, and
    /// whether that is all of them.
    pub(super) async fn load_members(&self) -> (Vec<UserJson>, bool) {
        let mut cursor = String::new();
        let mut members = Vec::new();
        let mut items = 0;
        loop {
            let params = with_cursor(&[("limit", MEMBERS_PAGE)], &cursor);
            let page: UsersPage = match self.ask(Priority::User, "users.list", &params).await {
                Ok(page) => page,
                Err(e) => {
                    tracing::warn!(
                        "{}: users.list: {e:#}. The people listed so far are shown. The rest \
                         will come after a restart.",
                        self.ctx.account
                    );
                    return (members, false);
                }
            };
            items += page.members.len();
            let page_members = readable::<UserJson>(page.members);
            for user in &page_members {
                self.names.remember_user(user, &self.ctx.contacts);
            }
            members.extend(page_members);
            cursor = page.response_metadata.next_cursor;
            if cursor.is_empty() {
                // A list where no member parses is not whole, so it drops nobody.
                let whole = !none_readable(items, members.len());
                return (members, whole);
            }
        }
    }

    /// The workspace's custom emoji, so aliases of standard ones show as Unicode.
    pub(super) async fn load_emoji(&self) {
        match self
            .ask::<EmojiList>(Priority::User, "emoji.list", &[])
            .await
        {
            Ok(list) => self.names.remember_emoji(list.emoji),
            Err(e) => tracing::warn!("{}: emoji.list: {e:#}", self.ctx.account),
        }
    }

    /// The users that `m` names and that we know nothing about, the author first. The list
    /// holds at most [`NEW_USERS_PER_MESSAGE`], so that a message full of mentions does not hold
    /// the worker.
    pub(super) fn new_users(&self, m: &MessageJson) -> Vec<String> {
        let ids = user_ids(m);
        std::iter::once(&m.user)
            .chain(ids.iter().filter(|id| **id != m.user))
            .filter(|id| is_user_id(id) && !self.names.knows_user(id))
            .take(NEW_USERS_PER_MESSAGE)
            .cloned()
            .collect()
    }

    /// Look up the users among `ids` that we have no name for yet. The adapter does not ask
    /// again for a user that Slack does not know. A failed lookup gets another try next time.
    pub(super) async fn ensure_users(&self, ids: BTreeSet<String>, priority: Priority) {
        for id in ids {
            if !is_user_id(&id) || self.names.knows_user(&id) {
                continue;
            }
            match self
                .ask::<UserInfo>(priority, "users.info", &[("user", &id)])
                .await
            {
                Ok(info) => self.names.remember_user(&info.user, &self.ctx.contacts),
                Err(e) => {
                    tracing::debug!("{}: users.info {id}: {e:#}", self.ctx.account);
                    if is_permanent(&e) {
                        self.names.not_found(&id);
                    }
                }
            }
        }
    }

    /// The conversation as far as the list tells. This makes no request.
    pub(super) fn conversation(&self, ch: &ChannelJson) -> Conversation {
        let (kind, title) = if ch.is_im {
            (ConvKind::Dm, self.names.user_name(&ch.user))
        } else if ch.is_mpim {
            (ConvKind::Group, mpim_title(&ch.name, &self.handle))
        } else {
            (ConvKind::Group, format!("#{}", ch.name))
        };
        let mut conv = Conversation::new(
            ConvId::new(&self.ctx.account, remote_of_listed(ch)),
            self.ctx.network,
            kind,
            title,
        );
        conv.can_send = !ch.is_archived && !ch.is_user_deleted;
        conv.participants_count = ch.num_members.filter(|_| !ch.is_im);
        conv.avatar = ch
            .is_im
            .then(|| self.avatar_path(&ch.user))
            .flatten()
            .filter(|p| p.exists());
        conv.last_activity = lock(&self.file)
            .conversations
            .get(&ch.id)
            .map_or(0, |p| p.last_activity);
        conv
    }

    /// A person as a DM chat, whether a DM exists or not. An empty one sorts to the bottom and
    /// opens on the first message. The chat is writable unless the person is deactivated.
    /// Without a cached picture, the chat has no picture.
    pub(super) fn person(&self, user: &UserJson) -> Conversation {
        let mut conv = Conversation::new(
            ConvId::new(&self.ctx.account, &user.id),
            self.ctx.network,
            ConvKind::Dm,
            self.names.user_name(&user.id),
        );
        conv.can_send = !user.deleted;
        conv.avatar = self.avatar_path(&user.id).filter(|p| p.exists());
        let file = lock(&self.file);
        conv.last_activity = file
            .im_with(&user.id)
            .and_then(|im| file.conversations.get(im))
            .map_or(0, |p| p.last_activity);
        conv
    }

    /// The conversation with what `conversations.info` adds (member count, our read position),
    /// the names of the group DM members and the picture of the DM peer. The `last_read` of
    /// Slack comes beside it.
    pub(super) async fn describe(&self, ch: &ChannelJson) -> (Conversation, String) {
        let info = match self.info(&ch.id, Priority::User).await {
            Ok(info) => info,
            Err(e) => {
                tracing::debug!("{}: conversations.info {}: {e:#}", self.ctx.account, ch.id);
                ch.clone()
            }
        };
        self.described(ch, &info).await
    }

    /// [`State::describe`] with the `conversations.info` answer at hand, so a chat met live
    /// costs no second request.
    pub(super) async fn described(
        &self,
        ch: &ChannelJson,
        info: &ChannelJson,
    ) -> (Conversation, String) {
        if ch.is_im {
            let peer = BTreeSet::from([ch.user.clone()]);
            self.ensure_users(peer, Priority::User).await;
        }
        let mut conv = self.conversation(&ChannelJson {
            num_members: info.num_members,
            ..ch.clone()
        });
        if !ch.is_im
            && let Some(ids) = self.channel_members(ch, info.num_members).await
        {
            let others: Vec<String> = ids.iter().filter(|m| **m != self.me).cloned().collect();
            if ch.is_mpim {
                self.ensure_users(others.iter().cloned().collect(), Priority::User)
                    .await;
            }
            conv.participants = others
                .iter()
                .map(|id| Member::new(id, self.names.user_name(id)))
                .collect();
            if ch.is_mpim && !others.is_empty() {
                let names: Vec<&str> = conv.participants.iter().map(|m| m.name.as_str()).collect();
                conv.title = names.join(", ");
                conv.participants_count = Some(u32::try_from(ids.len()).unwrap_or(u32::MAX));
            }
        }
        if ch.is_im {
            conv.avatar = self.fetch_avatar(&ch.user).await;
        }
        (conv, info.last_read.clone())
    }

    /// `conversations.info` of one channel.
    pub(super) async fn info(
        &self,
        channel: &str,
        priority: Priority,
    ) -> anyhow::Result<ChannelJson> {
        let params = [("channel", channel), ("include_num_members", "true")];
        let info: ChannelInfo = self.ask(priority, "conversations.info", &params).await?;
        Ok(info.channel)
    }

    /// Every member id of a channel or a group DM, all pages. Without a whole list (a failed
    /// or unreadable page, more than [`MAX_CHANNEL_MEMBERS`]) the answer is `None`, so the stored
    /// members stay.
    async fn channel_members(
        &self,
        ch: &ChannelJson,
        num_members: Option<u32>,
    ) -> Option<Vec<String>> {
        let too_many = |n: usize| n > MAX_CHANNEL_MEMBERS;
        if num_members
            .and_then(|n| usize::try_from(n).ok())
            .is_some_and(too_many)
        {
            return None;
        }
        let mut ids = Vec::new();
        let mut cursor = String::new();
        loop {
            let base = [("channel", ch.id.as_str()), ("limit", CHANNEL_MEMBERS_PAGE)];
            let params = with_cursor(&base, &cursor);
            let page: Members = match self
                .ask(Priority::User, "conversations.members", &params)
                .await
            {
                Ok(page) => page,
                Err(e) => {
                    tracing::debug!("{}: members of {}: {e:#}", self.ctx.account, ch.id);
                    return None;
                }
            };
            let items = page.members.len();
            let page_ids = readable::<String>(page.members);
            if page_ids.len() != items || too_many(ids.len() + items) {
                return None;
            }
            ids.extend(page_ids);
            cursor = page.response_metadata.next_cursor;
            if cursor.is_empty() {
                return Some(ids);
            }
        }
    }

    /// Where the cache holds the current picture of the user. The file name of the URL changes
    /// with the picture.
    pub(super) fn avatar_path(&self, user: &str) -> Option<PathBuf> {
        let url = self.names.picture_of(user)?;
        let file = url.rsplit('/').next().unwrap_or_default();
        Some(common::avatar_path(
            &self.ctx.media_dir,
            &format!("{user}-{file}"),
        ))
    }

    /// The picture of the user, fetched once (the CDN of Slack needs no token).
    pub(super) async fn fetch_avatar(&self, user: &str) -> Option<PathBuf> {
        let path = self.avatar_path(user)?;
        let url = self.names.picture_of(user)?;
        common::cached_file(path, || self.api.picture(&url)).await
    }
}

/// `params` with the paging cursor. Without a cursor, `params` stays as it is.
pub(super) fn with_cursor<'a>(
    params: &[(&'a str, &'a str)],
    cursor: &'a str,
) -> Vec<(&'a str, &'a str)> {
    let mut all = params.to_vec();
    if !cursor.is_empty() {
        all.push(("cursor", cursor));
    }
    all
}
