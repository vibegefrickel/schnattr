//! The contract between the daemon and a network adapter.
//!
//! The daemon starts an adapter once. Then the adapter communicates only through channels: it
//! receives [`Command`]s and emits [`Event`]s. This keeps `!Send` network libraries (presage)
//! on their own thread while the daemon stays on the multi-thread runtime.

use std::{path::PathBuf, sync::Arc};

use anyhow::Result;
use tokio::sync::{mpsc, oneshot};

use crate::model::{
    AccountId, Attachment, Author, ConnState, ConvId, Conversation, Delivery, Mention, Message,
    Network, PollVote, Reaction, Receipt,
};

pub(crate) enum Command {
    SendText(SendText, oneshot::Sender<Result<()>>),
    SendFile(SendFile, oneshot::Sender<Result<()>>),
    /// Fetch an attachment that only has a `remote_ref`. The reply holds the local path.
    Download {
        attachment: Attachment,
        reply: oneshot::Sender<Result<PathBuf>>,
    },
    /// The adapter answers after the network part is done (with nothing to send, `Ok`). Only
    /// then the daemon counts the receipts as delivered. If not, it sends them again after the
    /// next reconnect.
    MarkRead(MarkRead, oneshot::Sender<Result<()>>),
    React(React, oneshot::Sender<Result<()>>),
    /// Cast or change our vote on a poll. The adapter emits the `Event::PollVote` that results.
    Vote(Vote, oneshot::Sender<Result<()>>),
    /// Replace the text of our own message. The adapter emits the edited `Event::Message`.
    Edit {
        conv: ConvId,
        message_id: String,
        body: String,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Delete our own message for everyone. The adapter emits the tombstone.
    Delete {
        conv: ConvId,
        message_id: String,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Report `conv` as spam. Block its sender, or leave the group. Then delete the chat on the
    /// network. When the network cannot block, the answer is `false`, so the daemon only hides
    /// the chat.
    Block {
        conv: ConvId,
        messages: Box<BlockMessages>,
        reply: oneshot::Sender<Result<bool>>,
    },
    /// Lift a block on the network, where a block exists. When the network had no block (schnattr
    /// only hid the chat), the answer is `false`. The chat returns with its next message or
    /// listing.
    Unblock {
        conv: ConvId,
        reply: oneshot::Sender<Result<bool>>,
    },
    /// Delete `conv` for us (not for the others) on the network, on all our devices. The
    /// daemon already forgot it. `newest` are its newest stored messages, newest first,
    /// for networks that delete up to a message. If the network has no such delete, the answer
    /// is `false`: then the chat is gone only here.
    DeleteConversation {
        conv: ConvId,
        newest: Vec<Message>,
        reply: oneshot::Sender<Result<bool>>,
    },
    /// Mute or unmute `conv` on the network. A network without a mute answers a permanent
    /// error. After the adapter answers `Ok`, the daemon stores the flag.
    SetMuted {
        conv: ConvId,
        muted: bool,
        reply: oneshot::Sender<Result<()>>,
    },

    /// Pair the account inside the adapter, for networks whose first connection the adapter must
    /// not miss (`WhatsApp` sends its history once). The adapter answers after the pairing
    /// started. Then `Event::LoginCode`s follow.
    Login {
        reply: oneshot::Sender<Result<()>>,
    },
    /// `schnattr logout`: revoke this device or token on the network where the API allows it.
    /// The answer is one line that says what happened there ("nothing to revoke" on networks
    /// without a way). An error means that the revoke failed, and the user must unlink by hand.
    /// Afterwards, the daemon stops the adapter and deletes its data.
    Logout {
        reply: oneshot::Sender<Result<String>>,
    },
    Shutdown,
}

/// A text message to send.
pub(crate) struct SendText {
    pub conv: ConvId,
    pub body: String,
    pub reply_to: Option<String>,
    /// Stable across retries of the same queued send (its enqueue time in ms). A network that
    /// lets the client pick the message id or timestamp uses it. So a send that repeats after a
    /// timeout cannot land twice.
    pub key: i64,
    /// The "@name"s of `body` that name a stored member with an id, in text order. The daemon
    /// finds them at send time (`model::mentions_in`).
    #[expect(
        dead_code,
        reason = "the adapters read it once the mention workers merge"
    )]
    pub mentions: Vec<Mention>,
}

#[cfg(test)]
impl SendText {
    /// `body` to `conv`, no reply, key 0.
    pub(crate) fn new(conv: ConvId, body: &str) -> Self {
        Self {
            conv,
            body: body.into(),
            reply_to: None,
            key: 0,
            mentions: Vec::new(),
        }
    }
}

/// A file to send.
pub(crate) struct SendFile {
    pub conv: ConvId,
    pub path: PathBuf,
    pub caption: Option<String>,
    /// The message that the file answers, where the network threads or quotes files.
    pub reply_to: Option<String>,
    /// See [`SendText::key`].
    pub key: i64,
    /// A voice message: Signal sets the voice flag, `WhatsApp` sends push-to-talk audio, and
    /// Telegram sends a voice document. The other networks send the file as it is.
    pub voice: bool,
}

#[cfg(test)]
impl SendFile {
    /// `path` to `conv`, no caption, no reply, key 0.
    pub(crate) fn new(conv: ConvId, path: &str) -> Self {
        Self {
            conv,
            path: path.into(),
            caption: None,
            reply_to: None,
            key: 0,
            voice: false,
        }
    }
}

/// The user read `conv`. `receipts` lists the incoming messages that became read. The adapter
/// always tells our own other devices (read sync). It tells the senders only with
/// `notify_senders` (read receipts, `read_receipts = "on_open"`).
pub(crate) struct MarkRead {
    pub conv: ConvId,
    pub receipts: Vec<Receipt>,
    pub notify_senders: bool,
}

#[cfg(test)]
impl MarkRead {
    pub(crate) fn new(conv: ConvId, receipts: Vec<Receipt>, notify_senders: bool) -> Self {
        Self {
            conv,
            receipts,
            notify_senders,
        }
    }
}

/// Add (or with `remove` take back) our reaction on a message. The adapter itself emits the
/// `Event::Reaction` that results.
pub(crate) struct React {
    pub conv: ConvId,
    pub message_id: String,
    /// The stored author (`ME` for ours). When the adapter does not remember who wrote the target
    /// (sent before the last restart), this field names the author.
    pub sender_id: String,
    pub emoji: String,
    pub remove: bool,
}

/// Our vote on a poll: the option indexes (none takes the vote back) and its count, one above
/// our stored vote. Networks without polls answer with a permanent error.
pub(crate) struct Vote {
    pub conv: ConvId,
    pub message_id: String,
    /// The stored author of the poll (`ME` for ours), as `React::sender_id`.
    pub sender_id: String,
    pub options: Vec<u32>,
    /// The number of this vote of ours on this poll (`PollVote::count`).
    pub count: u32,
}

/// The messages that a block names, for networks that report or delete up to a message.
#[derive(Clone, Debug, Default)]
pub(crate) struct BlockMessages {
    /// The newest incoming message: the one that the block reports as spam.
    pub last_incoming: Option<Message>,
    /// The newest message overall, ours included: the chat delete reaches up to it.
    pub newest: Option<Message>,
}

#[derive(Clone, Debug)]
pub(crate) enum Event {
    State(ConnState),
    Conversation(Conversation),
    Message(Message),
    /// Deletes that name no chat: Telegram private chats and basic groups share one message id
    /// space. For each of `network_ids`, the daemon turns the one stored message of the account
    /// with that network id in a chat whose remote passes `in_chat` into a tombstone. No match
    /// or two matches change nothing.
    DeletedSomewhere {
        network_ids: Vec<String>,
        in_chat: fn(&str) -> bool,
    },
    Reaction {
        conv: ConvId,
        message_id: String,
        reaction: Reaction,
        removed: bool,
    },
    /// Every reaction on a message as the network has it now (Telegram sends the whole state).
    /// It replaces the stored ones. If the network did not say which one is ours, `keep_own` is
    /// true. Then our stored reaction stays, but a reaction of ours in `reactions` replaces it.
    Reactions {
        conv: ConvId,
        message_id: String,
        reactions: Vec<Reaction>,
        keep_own: bool,
    },
    /// Someone voted on a poll, or took the vote back (empty options). The daemon records it
    /// on the poll message.
    PollVote {
        conv: ConvId,
        message_id: String,
        vote: PollVote,
    },
    /// The author ended a poll.
    PollClosed {
        conv: ConvId,
        message_id: String,
    },
    Receipt {
        conv: ConvId,
        message_id: String,
        delivery: Delivery,
    },
    /// The user read this conversation on another device up to `upto_ts` (local marker only).
    Read {
        conv: ConvId,
        upto_ts: i64,
    },
    /// The network muted or unmuted the chat (another device, a sync): the stored flag
    /// follows.
    Muted {
        conv: ConvId,
        muted: bool,
    },
    /// A conversation no longer exists on the network side (for example, the user deleted it in
    /// Messages.app).
    ConversationRemoved {
        conv: ConvId,
    },
    /// The complete current conversation list of this account. Stored ones that are missing here
    /// are stale.
    ConversationsComplete {
        ids: Vec<ConvId>,
    },
    /// A direct chat that the network now keys differently (`WhatsApp`: a contact's LID chat after
    /// the adapter knows its phone number). The daemon moves `from`'s history, read state, draft
    /// and queued sends into `into`, and removes `from`. When the store has no `from`, the daemon
    /// ignores the event.
    MergeConversation {
        from: ConvId,
        into: ConvId,
    },
    LoginRequired,
    Log(String),
    /// A pairing code to show (a QR payload), valid for `valid_secs`.
    LoginCode {
        code: String,
        valid_secs: u64,
    },
    /// Pairing succeeded. The account is linked and connecting.
    Linked,
    /// Pairing ended without a link (codes ran out, refused).
    LoginFailed(String),
    /// The account's own network ids: content that the network attributes to any of them is
    /// ours, and the daemon files it under `ME`. The adapter sends it as soon as it knows who it
    /// is.
    Identity {
        ids: Vec<String>,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct AdapterEvent {
    pub account: AccountId,
    pub event: Event,
}

#[derive(Clone)]
pub(crate) struct AdapterContext {
    pub account: AccountId,
    pub network: Network,
    pub media_dir: PathBuf,
    pub events: mpsc::Sender<AdapterEvent>,
    /// macOS Contacts, for names of phone numbers and e-mail addresses.
    pub contacts: Arc<crate::adapters::contacts::Contacts>,
    /// The remotes of the chats that the store holds for this account at the daemon start. With
    /// them, an adapter can catch up on what it missed for them (`WhatsApp` chat pictures).
    pub stored_chats: Arc<[String]>,
}

impl Event {
    /// What the store learns about our own reaction after the network accepted it.
    pub(crate) fn own_reaction(
        conv: ConvId,
        message_id: String,
        emoji: impl Into<String>,
        removed: bool,
        ts: i64,
    ) -> Self {
        Self::Reaction {
            conv,
            message_id,
            reaction: Reaction::new(emoji, Author::Me, ts),
            removed,
        }
    }

    /// What the store learns about our own vote after the network accepted it.
    pub(crate) fn own_vote(
        conv: ConvId,
        message_id: String,
        options: Vec<u32>,
        count: u32,
        ts: i64,
    ) -> Self {
        Self::PollVote {
            conv,
            message_id,
            vote: PollVote::new(Author::Me, options, count, ts),
        }
    }

    /// What the store learns about our own message after the network accepted the delete.
    pub(crate) fn own_tombstone(conv: ConvId, message_id: String, ts: i64) -> Self {
        Self::Message(Message::tombstone(message_id, conv, ts, Author::Me))
    }
}

/// An adapter context against a temporary media directory, with the event receiver and the
/// directory that keeps it alive.
#[cfg(test)]
pub(crate) fn test_context(
    account: &str,
    network: Network,
) -> (
    AdapterContext,
    mpsc::Receiver<AdapterEvent>,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    let (tx, rx) = mpsc::channel(256);
    let ctx = AdapterContext {
        account: account.into(),
        network,
        media_dir: dir.path().join("media"),
        events: tx,
        contacts: Arc::new(crate::adapters::contacts::Contacts::default()),
        stored_chats: Arc::default(),
    };
    (ctx, rx, dir)
}

/// Start `adapter` for the account named after `network`. Let it answer one text send to
/// `remote`, then shut it down. The result is the events that it emitted and the send's error.
#[cfg(test)]
pub(crate) async fn start_and_shutdown(
    adapter: impl Adapter + 'static,
    network: Network,
    remote: &str,
) -> (Vec<Event>, anyhow::Error) {
    let (ctx, mut rx, _dir) = test_context(network.name(), network);
    let (tx, cmds) = mpsc::channel(4);
    let (reply, answer) = oneshot::channel();
    let text = SendText::new(ConvId::new(network.name(), remote), "hi");
    tx.send(Command::SendText(text, reply))
        .await
        .expect("queued");
    tx.send(Command::Shutdown).await.expect("queued");
    Box::new(adapter)
        .start(ctx, cmds)
        .await
        .expect("stopped")
        .expect("a clean stop");
    let err = answer.await.expect("answered").expect_err("refused");
    (drain_events(&mut rx), err)
}

/// Every event that an adapter emitted so far.
#[cfg(test)]
pub(crate) fn drain_events(rx: &mut mpsc::Receiver<AdapterEvent>) -> Vec<Event> {
    std::iter::from_fn(|| rx.try_recv().ok().map(|e| e.event)).collect()
}

/// The messages among `events`, in order.
#[cfg(test)]
pub(crate) fn messages(events: &[Event]) -> Vec<&Message> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Message(m) => Some(m),
            _ => None,
        })
        .collect()
}

/// The conversation rows among `events`, in order.
#[cfg(test)]
pub(crate) fn conversations(events: &[Event]) -> Vec<&Conversation> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Conversation(c) => Some(c),
            _ => None,
        })
        .collect()
}

impl AdapterContext {
    pub(crate) async fn emit(&self, event: Event) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the event channel closes only when the daemon stops, and then nobody needs the event"
        )]
        let _ = self
            .events
            .send(AdapterEvent {
                account: self.account.clone(),
                event,
            })
            .await;
    }
}

/// A send failure that the outbox must not retry: wrong input, unsupported operation, account
/// not linked. The outbox treats every other failure as transient and retries it with backoff.
#[derive(Debug)]
pub(crate) struct Permanent(pub anyhow::Error);

impl std::fmt::Display for Permanent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for Permanent {}

/// Mark `err` as not worth retrying.
pub(crate) fn permanent(err: impl Into<anyhow::Error>) -> anyhow::Error {
    anyhow::Error::new(Permanent(err.into()))
}

/// Whether `err` (or any cause in its chain) carries the mark of [`permanent`].
pub(crate) fn is_permanent(err: &anyhow::Error) -> bool {
    err.chain()
        .any(<dyn std::error::Error + 'static>::is::<Permanent>)
}

pub(crate) trait Adapter: Send {
    /// Start the adapter. The call must return quickly. The adapter owns its own tasks or thread.
    /// The returned channel resolves after the adapter stopped, with the reason, so the daemon
    /// can restart it.
    fn start(
        self: Box<Self>,
        ctx: AdapterContext,
        cmds: mpsc::Receiver<Command>,
    ) -> oneshot::Receiver<Result<()>>;
}

pub(crate) struct AdapterHandle {
    pub network: Network,
    pub cmds: mpsc::Sender<Command>,
    /// The supervisor's own inbox: pause and resume around `schnattr login`.
    pub control: mpsc::Sender<Control>,
}

/// Requests to an account's supervisor rather than to its adapter. The supervisor answers each
/// one after it is done.
#[derive(Debug)]
pub(crate) enum Control {
    /// Stop the adapter and hold it stopped, so a login can use its store or session.
    Pause(oneshot::Sender<()>),
    /// Build and start the adapter again at once, without the restart backoff.
    Resume(oneshot::Sender<()>),
}
