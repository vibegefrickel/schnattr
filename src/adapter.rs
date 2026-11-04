//! The contract between the daemon and a network adapter.
//!
//! An adapter is started once and then communicates only through channels: it receives
//! [`Command`]s and emits [`Event`]s. This keeps `!Send` network libraries (presage) on their
//! own thread while the daemon stays on the multi-thread runtime.

use std::{path::PathBuf, sync::Arc};

use anyhow::Result;
use tokio::sync::{mpsc, oneshot};

use crate::model::{
    AccountId, Attachment, Author, ConnState, ConvId, Conversation, Delivery, Message, Network,
    PollVote, Reaction, Receipt,
};

pub enum Command {
    SendText(SendText, oneshot::Sender<Result<()>>),
    SendFile(SendFile, oneshot::Sender<Result<()>>),
    /// Fetch an attachment that only has a `remote_ref`; replies with the local path.
    Download {
        attachment: Attachment,
        reply: oneshot::Sender<Result<PathBuf>>,
    },
    /// Answered once the network part is done (`Ok` when there is nothing to send): only then
    /// the daemon counts the receipts as delivered, otherwise it sends them again after the
    /// next reconnect.
    MarkRead(MarkRead, oneshot::Sender<Result<()>>),
    React(React, oneshot::Sender<Result<()>>),
    /// Cast or change our vote on a poll; the adapter emits the resulting `Event::PollVote`.
    Vote(Vote, oneshot::Sender<Result<()>>),
    /// Replace the text of our own message; the adapter emits the edited `Event::Message`.
    Edit {
        conv: ConvId,
        message_id: String,
        body: String,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Delete our own message for everyone; the adapter emits the tombstone.
    Delete {
        conv: ConvId,
        message_id: String,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Report `conv` as spam, block its sender (or leave the group) and delete the chat on the
    /// network. Answers `false` when the network cannot block, so the daemon only hides the chat.
    Block {
        conv: ConvId,
        messages: Box<BlockMessages>,
        reply: oneshot::Sender<Result<bool>>,
    },
    /// Lift a block on the network where one was placed; `false` when the network had none
    /// (the chat was only hidden here). The chat returns with its next message or listing.
    Unblock {
        conv: ConvId,
        reply: oneshot::Sender<Result<bool>>,
    },
    /// Delete `conv` for us (not for the others) on the network, on all our devices; the
    /// daemon already forgot it. `newest` are its newest stored messages, newest first,
    /// for networks that delete up to a message. Answers `false` where the network has no such
    /// delete: the chat is then gone here only.
    DeleteConversation {
        conv: ConvId,
        newest: Vec<Message>,
        reply: oneshot::Sender<Result<bool>>,
    },
    /// Mute or unmute `conv` on the network; a network without a mute answers a permanent
    /// error. The daemon stores the flag once this is answered `Ok`.
    SetMuted {
        conv: ConvId,
        muted: bool,
        reply: oneshot::Sender<Result<()>>,
    },

    /// Pair the account inside the adapter, for networks whose first connection must not be
    /// missed (`WhatsApp` sends its history once); answered once pairing has started, then
    /// `Event::LoginCode`s follow.
    Login {
        reply: oneshot::Sender<Result<()>>,
    },
    /// `schnattr logout`: revoke this device or token on the network where the API allows it.
    /// Answers one line saying what happened there ("nothing to revoke" on networks without a
    /// way); an error means the revoke failed and the user has to unlink by hand. The daemon
    /// stops the adapter and deletes its data afterwards.
    Logout {
        reply: oneshot::Sender<Result<String>>,
    },
    Shutdown,
}

/// A text message to send.
pub struct SendText {
    pub conv: ConvId,
    pub body: String,
    pub reply_to: Option<String>,
    /// Stable across retries of the same queued send (its enqueue time in ms): a network that
    /// lets the client pick the message id or timestamp uses it, so a send repeated after a
    /// timeout cannot land twice.
    pub key: i64,
}

#[cfg(test)]
impl SendText {
    /// `body` to `conv`, no reply, key 0.
    pub fn new(conv: ConvId, body: &str) -> Self {
        Self {
            conv,
            body: body.into(),
            reply_to: None,
            key: 0,
        }
    }
}

/// A file to send.
pub struct SendFile {
    pub conv: ConvId,
    pub path: PathBuf,
    pub caption: Option<String>,
    /// The message the file answers, where the network threads or quotes files.
    pub reply_to: Option<String>,
    /// See [`SendText::key`].
    pub key: i64,
    /// A voice message: Signal sets the voice flag, `WhatsApp` sends push-to-talk audio,
    /// Telegram a voice document. The other networks send the file as it is.
    pub voice: bool,
}

#[cfg(test)]
impl SendFile {
    /// `path` to `conv`, no caption, no reply, key 0.
    pub fn new(conv: ConvId, path: &str) -> Self {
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

/// The user has read `conv`; `receipts` lists the incoming messages that became read. Our own
/// other devices are always told (read sync); the senders only with `notify_senders` (read
/// receipts, `read_receipts = "on_open"`).
pub struct MarkRead {
    pub conv: ConvId,
    pub receipts: Vec<Receipt>,
    pub notify_senders: bool,
}

#[cfg(test)]
impl MarkRead {
    pub fn new(conv: ConvId, receipts: Vec<Receipt>, notify_senders: bool) -> Self {
        Self {
            conv,
            receipts,
            notify_senders,
        }
    }
}

/// Add (or with `remove` take back) our reaction on a message; the adapter emits the
/// resulting `Event::Reaction` itself.
pub struct React {
    pub conv: ConvId,
    pub message_id: String,
    /// The stored author (`ME` for ours): who wrote the target when the adapter does not
    /// remember it (sent before the last restart).
    pub sender_id: String,
    pub emoji: String,
    pub remove: bool,
}

/// Our vote on a poll: the option indexes (none takes the vote back) and its count, one above
/// our stored vote. Networks without polls answer with a permanent error.
pub struct Vote {
    pub conv: ConvId,
    pub message_id: String,
    /// The stored author of the poll (`ME` for ours), as `React::sender_id`.
    pub sender_id: String,
    pub options: Vec<u32>,
    /// The number of this vote of ours on this poll (`PollVote::count`).
    pub count: u32,
}

/// The messages a block names, for networks that report or delete up to a message.
#[derive(Clone, Debug, Default)]
pub struct BlockMessages {
    /// The newest incoming message: the one reported as spam.
    pub last_incoming: Option<Message>,
    /// The newest message overall, ours included: the chat delete reaches up to it.
    pub newest: Option<Message>,
}

#[derive(Clone, Debug)]
pub enum Event {
    State(ConnState),
    Conversation(Conversation),
    Message(Message),
    Reaction {
        conv: ConvId,
        message_id: String,
        reaction: Reaction,
        removed: bool,
    },
    /// Every reaction on a message as the network has it now (Telegram sends the whole state):
    /// replaces the stored ones. `keep_own` where the network did not say which one is ours;
    /// our stored reaction then stays unless `reactions` names one.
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
    /// The chat was muted or unmuted on the network (another device, a sync): the stored flag
    /// follows.
    Muted {
        conv: ConvId,
        muted: bool,
    },
    /// A conversation no longer exists on the network side (for example, deleted in Messages.app).
    ConversationRemoved {
        conv: ConvId,
    },
    /// The complete current conversation list of this account; stored ones missing here are stale.
    ConversationsComplete {
        ids: Vec<ConvId>,
    },
    /// A direct chat the network now keys differently (`WhatsApp`: a contact's LID chat once
    /// its phone number is known): the daemon moves `from`'s history, read state, draft and
    /// queued sends into `into` and drops `from`. Ignored when the store has no `from`.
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
    /// Pairing succeeded; the account is linked and connecting.
    Linked,
    /// Pairing ended without a link (codes ran out, refused).
    LoginFailed(String),
    /// The account's own network ids: content the network attributes to any of them is ours,
    /// and the daemon files it under `ME`. Sent as soon as the adapter knows who it is.
    Identity {
        ids: Vec<String>,
    },
}

#[derive(Clone, Debug)]
pub struct AdapterEvent {
    pub account: AccountId,
    pub event: Event,
}

#[derive(Clone)]
pub struct AdapterContext {
    pub account: AccountId,
    pub network: Network,
    pub media_dir: PathBuf,
    pub events: mpsc::Sender<AdapterEvent>,
    /// macOS Contacts, for names of phone numbers and e-mail addresses.
    pub contacts: Arc<crate::adapters::contacts::Contacts>,
    /// The remotes of the chats that the store holds for this account at the daemon start, so
    /// an adapter can catch up on what it missed for them (`WhatsApp` chat pictures).
    pub stored_chats: Arc<[String]>,
}

impl Event {
    /// What the store learns about our own reaction once the network accepted it.
    pub fn own_reaction(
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

    /// What the store learns about our own vote once the network accepted it.
    pub fn own_vote(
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

    /// What the store learns about our own message once the network accepted the delete.
    pub fn own_tombstone(conv: ConvId, message_id: String, ts: i64) -> Self {
        Self::Message(Message::tombstone(message_id, conv, ts, Author::Me))
    }
}

/// An adapter context against a temporary media directory, with the event receiver and the
/// directory that keeps it alive.
#[cfg(test)]
pub fn test_context(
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

/// Start `adapter` for the account named after `network`, let it answer one text send to
/// `remote`, shut it down: the events it emitted and the send's error.
#[cfg(test)]
pub async fn start_and_shutdown(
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

/// Every event an adapter has emitted so far.
#[cfg(test)]
pub fn drain_events(rx: &mut mpsc::Receiver<AdapterEvent>) -> Vec<Event> {
    std::iter::from_fn(|| rx.try_recv().ok().map(|e| e.event)).collect()
}

/// The messages among `events`, in order.
#[cfg(test)]
pub fn messages(events: &[Event]) -> Vec<&Message> {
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
pub fn conversations(events: &[Event]) -> Vec<&Conversation> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Conversation(c) => Some(c),
            _ => None,
        })
        .collect()
}

impl AdapterContext {
    pub async fn emit(&self, event: Event) {
        let _ = self
            .events
            .send(AdapterEvent {
                account: self.account.clone(),
                event,
            })
            .await;
    }
}

/// A send failure the outbox must not retry: wrong input, unsupported operation, account not
/// linked. Everything else is treated as transient and retried with backoff.
#[derive(Debug)]
pub struct Permanent(pub anyhow::Error);

impl std::fmt::Display for Permanent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for Permanent {}

/// Mark `err` as not worth retrying.
pub fn permanent(err: impl Into<anyhow::Error>) -> anyhow::Error {
    anyhow::Error::new(Permanent(err.into()))
}

/// Whether `err` (or any cause in its chain) was marked with [`permanent`].
pub fn is_permanent(err: &anyhow::Error) -> bool {
    err.chain()
        .any(<dyn std::error::Error + 'static>::is::<Permanent>)
}

pub trait Adapter: Send {
    /// Start the adapter. Must return quickly; the adapter owns its own tasks or thread. The
    /// returned channel resolves once the adapter has stopped, with the reason, so the daemon
    /// can restart it.
    fn start(
        self: Box<Self>,
        ctx: AdapterContext,
        cmds: mpsc::Receiver<Command>,
    ) -> oneshot::Receiver<Result<()>>;
}

pub struct AdapterHandle {
    pub network: Network,
    pub cmds: mpsc::Sender<Command>,
    /// The supervisor's own inbox: pause and resume around `schnattr login`.
    pub control: mpsc::Sender<Control>,
}

/// Requests to an account's supervisor rather than to its adapter; each is answered once done.
#[derive(Debug)]
pub enum Control {
    /// Stop the adapter and hold it stopped, so a login can use its store or session.
    Pause(oneshot::Sender<()>),
    /// Build and start the adapter again at once, without the restart backoff.
    Resume(oneshot::Sender<()>),
}
