//! Live updates: the events that Socket Mode (`socket.rs`) hands over. The adapter maps them
//! like history and applies them to the conversations, the people and the custom emoji.

use std::{collections::BTreeSet, num::NonZeroUsize};

use serde::Deserialize;

use super::{
    State,
    convert::{Convert, MessageJson},
    emoji::emoji_of,
    ids::{is_user_id, ts_to_ms},
    import::Media,
    limiter::Priority,
    names::{ChannelJson, UserJson, is_member, is_person, of_team},
    session::slack_error,
};
use crate::{
    adapter::Event,
    adapters::common::{self, lock},
    model::{Author, ConvId, Reaction, now_ms},
};

/// How long a conversation that Slack refused stays refused without a new question, in
/// milliseconds of the wall clock. The monotonic clock stops while the Mac sleeps.
const REFUSED_FOR_MS: i64 = 60 * 60 * 1000;
/// The most refused conversations that the adapter remembers. The oldest goes first.
pub(super) const REFUSED_KEPT: NonZeroUsize = NonZeroUsize::new(1000).unwrap();

/// The events that the manifest subscribes to (`user_events`). The adapter ignores all others.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum EventJson {
    Message(Box<MessageEvent>),
    ReactionAdded(ReactionEvent),
    ReactionRemoved(ReactionEvent),
    #[serde(alias = "group_rename")]
    ChannelRename {
        channel: Renamed,
    },
    /// Archived: the channel goes from the list, as from the sidebar of Slack.
    #[serde(rename = "channel_archive", alias = "group_archive")]
    Archive {
        channel: String,
    },
    /// Unarchived: the channel comes back, as one that we joined.
    #[serde(rename = "channel_unarchive", alias = "group_unarchive")]
    Unarchive {
        channel: String,
    },
    MemberJoinedChannel {
        channel: String,
        user: String,
    },
    #[serde(alias = "group_left")]
    ChannelLeft {
        channel: String,
    },
    /// The conversation is gone for everyone.
    #[serde(alias = "group_deleted")]
    ChannelDeleted {
        channel: String,
    },
    /// Someone joined the workspace: a new person to write to.
    TeamJoin {
        user: Box<UserJson>,
    },
    UserChange {
        user: Box<UserJson>,
    },
    EmojiChanged(EmojiChange),
    #[serde(other)]
    Other,
}

/// A `message` event: the message itself, in its channel.
#[derive(Debug, Deserialize)]
pub(super) struct MessageEvent {
    #[serde(default)]
    pub(super) channel: String,
    #[serde(flatten)]
    pub(super) message: MessageJson,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct ReactionEvent {
    pub(super) user: String,
    /// Shortcode without colons, maybe with `::skin-tone-N`.
    pub(super) reaction: String,
    pub(super) item: Item,
    pub(super) event_ts: String,
}

/// What a reaction is on. The adapter shows only reactions on messages.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Item {
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) channel: String,
    pub(super) ts: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Renamed {
    pub(super) id: String,
    pub(super) name: String,
}

/// `emoji_changed`: `add` (`name`, `value`), `remove` (`names`) or `rename`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct EmojiChange {
    pub(super) subtype: String,
    pub(super) name: String,
    pub(super) names: Vec<String>,
    pub(super) value: String,
    pub(super) old_name: String,
    pub(super) new_name: String,
}

/// A message that adds to the timeline, not a change to an earlier one.
fn is_new(m: &MessageJson) -> bool {
    !matches!(
        m.subtype.as_str(),
        "message_changed" | "message_deleted" | "message_replied" | "tombstone"
    )
}

/// A reaction event for the daemon, ours under `ME`. Slack gives a reaction no time except the
/// time of the event.
pub(super) fn reaction_event(cx: &Convert<'_>, r: &ReactionEvent, removed: bool) -> Event {
    let author = Author::of(r.user == cx.me, cx.names.user_name(&r.user), &r.user);
    let at = ts_to_ms(&r.event_ts).unwrap_or_else(now_ms);
    Event::Reaction {
        conv: ConvId::new(cx.account, cx.remote),
        message_id: common::message_id(cx.account, cx.remote, &r.item.ts),
        reaction: Reaction::new(emoji_of(cx.names, &r.reaction), author, at),
        removed,
    }
}

impl State {
    /// Hand one event to its handler.
    pub(super) async fn on_event(&self, event: EventJson) {
        match event {
            EventJson::Message(m) => self.on_message(m).await,
            EventJson::ReactionAdded(r) => self.on_reaction(r, false).await,
            EventJson::ReactionRemoved(r) => self.on_reaction(r, true).await,
            EventJson::ChannelRename {
                channel: Renamed { id, .. },
            } => self.refresh(&id).await,
            EventJson::Unarchive { channel } => self.joined(&channel).await,
            EventJson::MemberJoinedChannel { channel, user } if user == self.me => {
                self.joined(&channel).await;
            }
            EventJson::ChannelLeft { channel }
            | EventJson::ChannelDeleted { channel }
            | EventJson::Archive { channel } => self.left(&channel).await,
            EventJson::TeamJoin { user } => self.joined_workspace(&user).await,
            EventJson::UserChange { user } => self.user_changed(&user).await,
            EventJson::EmojiChanged(change) => self.on_emoji(change),
            EventJson::MemberJoinedChannel { .. } | EventJson::Other => {}
        }
    }

    /// A new, edited or deleted message (thread replies and broadcasts included). A new one
    /// moves the newest message of the conversation unless a gap lies before it.
    async fn on_message(&self, event: Box<MessageEvent>) {
        let channel = event.channel.as_str();
        if !self.admit(channel).await {
            return;
        }
        let m = &event.message;
        self.emit_page(
            channel,
            std::slice::from_ref(m),
            Priority::User,
            Media::Live,
        )
        .await;
        if is_new(m) && lock(&self.coverage).is_current(channel) {
            self.update(channel, |p| p.saw(&m.ts));
        }
    }

    async fn on_reaction(&self, r: ReactionEvent, removed: bool) {
        if r.item.kind != "message" || !self.admit(&r.item.channel).await {
            return;
        }
        self.ensure_users(BTreeSet::from([r.user.clone()]), Priority::User)
            .await;
        let remote = self.remote_of(&r.item.channel);
        let cx = Convert {
            account: &self.ctx.account,
            remote: &remote,
            me: &self.me,
            names: &self.names,
        };
        self.ctx.emit(reaction_event(&cx, &r, removed)).await;
    }

    /// Whether the adapter wants the events of `channel`: every imported conversation, and a
    /// new one after Slack describes it as ours. The adapter announces a new one then. Socket
    /// Mode also sends events of public channels that we are not in. Slack can refuse a
    /// conversation (not a member, the self DM, not found). The adapter then does not ask for
    /// it again during [`REFUSED_FOR_MS`], unless we join it.
    pub(super) async fn admit(&self, channel: &str) -> bool {
        if lock(&self.known).contains(channel) {
            return true;
        }
        if channel.is_empty() || self.was_refused(channel) {
            return false;
        }
        match self.info(channel, Priority::User).await {
            Ok(ch) if self.is_self_dm(&ch) || ch.is_member == Some(false) => {
                self.refuse(channel);
                false
            }
            Ok(ch) => {
                self.discover(&ch).await;
                true
            }
            Err(e) => {
                tracing::debug!("{}: conversations.info {channel}: {e:#}", self.ctx.account);
                if slack_error(&e).is_some_and(|s| s.code == "channel_not_found") {
                    self.refuse(channel);
                }
                false
            }
        }
    }

    /// Whether Slack refused `channel` less than [`REFUSED_FOR_MS`] ago.
    fn was_refused(&self, channel: &str) -> bool {
        let mut refused = lock(&self.refused);
        let fresh = refused
            .peek(channel)
            .map(|at| now_ms() - at < REFUSED_FOR_MS);
        if fresh == Some(false) {
            refused.pop(channel);
        }
        fresh == Some(true)
    }

    /// Remember that Slack refused `channel`, so its next events cost no request.
    fn refuse(&self, channel: &str) {
        lock(&self.refused).put(channel.to_owned(), now_ms());
    }

    /// A conversation met live, as `conversations.info` describes it. Announce it (a DM under
    /// its person). Follow it from now on, and
    /// let the backfill bring its history.
    async fn discover(&self, ch: &ChannelJson) {
        if ch.is_im && is_user_id(&ch.user) {
            self.remember_im(&ch.user, &ch.id);
        } else if !ch.is_im && !ch.is_mpim {
            self.names.remember_channel(&ch.id, &ch.name);
        }
        let (conv, last_read) = self.described(ch, ch).await;
        self.ctx.emit(Event::Conversation(conv)).await;
        self.track(&ch.id);
        self.observe_read(&ch.id, &last_read).await;
        tracing::info!("{}: new conversation {}", self.ctx.account, ch.id);
    }

    /// Follow `channel` from now on. The adapter takes its events, the channel counts as
    /// complete up to now, and the backfill brings what came before.
    pub(super) fn track(&self, channel: &str) {
        lock(&self.known).insert(channel.to_owned());
        lock(&self.file)
            .conversations
            .entry(channel.to_owned())
            .or_default();
        {
            let mut coverage = lock(&self.coverage);
            let link = coverage.link();
            coverage.covered(channel, link);
        }
        self.wake.notify_one();
    }

    /// Announce an imported `channel` again as Slack describes it now, for example renamed.
    async fn refresh(&self, channel: &str) {
        if !lock(&self.known).contains(channel) {
            return;
        }
        match self.info(channel, Priority::User).await {
            Ok(ch) => {
                if !ch.is_im && !ch.is_mpim {
                    self.names.remember_channel(&ch.id, &ch.name);
                }
                let conv = self.conversation(&ch);
                self.ctx.emit(Event::Conversation(conv)).await;
            }
            Err(e) => tracing::debug!("{}: conversations.info {channel}: {e:#}", self.ctx.account),
        }
    }

    /// We joined `channel`, and it becomes part of the set. A refusal of Slack before the join
    /// does not matter.
    async fn joined(&self, channel: &str) {
        lock(&self.refused).pop(channel);
        if lock(&self.known).contains(channel) {
            self.refresh(channel).await;
        } else {
            self.admit(channel).await;
        }
    }

    /// We left `channel`, or someone archived or deleted it. It goes from the list, and its
    /// progress goes with it.
    async fn left(&self, channel: &str) {
        if !lock(&self.known).remove(channel) {
            return;
        }
        lock(&self.file).conversations.remove(channel);
        lock(&self.coverage).forget(channel);
        self.save_progress();
        let conv = ConvId::new(&self.ctx.account, self.remote_of(channel));
        self.ctx.emit(Event::ConversationRemoved { conv }).await;
    }

    /// Someone joined the workspace. The adapter makes a DM chat, as the import does for every
    /// member. This covers people only, and not a person whose DM is in the list already.
    async fn joined_workspace(&self, user: &UserJson) {
        self.names.remember_user(user, &self.ctx.contacts);
        if !is_member(user, &self.me) || lock(&self.file).im_with(&user.id).is_some() {
            return;
        }
        self.ctx.emit(Event::Conversation(self.person(user))).await;
        tracing::info!("{}: new member {}", self.ctx.account, user.id);
    }

    /// A changed profile: the new name for senders. When the person is deactivated or active
    /// again, their chat changes as the import shows it.
    async fn user_changed(&self, user: &UserJson) {
        let before = self.names.is_deactivated(&user.id);
        self.names.remember_user(user, &self.ctx.contacts);
        // The adapter leaves a user that it did not know to the import. The import lists only the
        // members of our workspace. `users.info` also adds Slack Connect users of other
        // workspaces to the directory. These users get no DM chat.
        let ours = of_team(user, &lock(&self.file).team_id);
        if before.is_none_or(|was| was == user.deleted) || !is_person(user, &self.me) || !ours {
            return;
        }
        let has_dm = lock(&self.file).im_with(&user.id).is_some();
        // Without a DM, the import does not list a deactivated person.
        let event = if user.deleted && !has_dm {
            let conv = ConvId::new(&self.ctx.account, &user.id);
            Event::ConversationRemoved { conv }
        } else {
            Event::Conversation(self.person(user))
        };
        self.ctx.emit(event).await;
        let state = if user.deleted {
            "deactivated"
        } else {
            "active"
        };
        tracing::info!("{}: member {} is {state}", self.ctx.account, user.id);
    }

    /// Custom emoji added, removed or renamed: aliases of standard ones show as Unicode.
    fn on_emoji(&self, change: EmojiChange) {
        match change.subtype.as_str() {
            "add" => self.names.add_emoji(&change.name, &change.value),
            "remove" => self.names.remove_emoji(&change.names),
            "rename" => {
                self.names.remove_emoji(&[change.old_name]);
                self.names.add_emoji(&change.new_name, &change.value);
            }
            _ => {}
        }
    }
}
