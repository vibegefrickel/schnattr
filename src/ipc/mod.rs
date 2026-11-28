//! Daemon <-> TUI protocol over an interprocess local socket.
//! Frame: u32 little-endian length + postcard(serde) payload. Requests carry an id, and the
//! matching response echoes it. Pushes use id 0.

pub(crate) mod client;
mod peer;
pub(crate) mod server;

use std::{path::PathBuf, sync::OnceLock};

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::model::{
    Account, AccountId, ConnState, ConvId, Conversation, MediaItem, Message, SearchScope,
};

/// A reserved part of the wire shape of `Response::Hello`: it never changes, and nothing
/// compares it. The build id is the only compatibility gate (see [`build_id`]).
pub(crate) const PROTOCOL_VERSION: u32 = 10;
/// Above any page that the daemon sends (it cuts them at
/// `daemon::handler::pages::MAX_PAGE_BYTES`). A bigger frame is a bug or a hostile peer. A reply
/// too large to frame becomes `Response::Error`.
pub(crate) const MAX_FRAME: u32 = 64 * 1024 * 1024;

/// The identity of the binary that this process started from (size and mtime of the executable).
/// The daemon and the TUI are one file, so a mismatch means that the daemon predates the last
/// build. The first use pins the value, and `main` makes that the process start. A later read
/// describes the rebuilt file.
pub(crate) fn build_id() -> String {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| executable_id(std::env::current_exe().ok().as_deref()))
        .clone()
}

/// The size and mtime of `exe`. Without a readable executable, the crate version.
fn executable_id(exe: Option<&std::path::Path>) -> String {
    exe.and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| {
            let mtime = m
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_secs();
            Some(format!("{}-{mtime}", m.len()))
        })
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
}

/// Whether the build `id` is newer than the build `than`, by the mtime of the executable. A
/// TUI leaves a newer daemon alone: an older file must not replace an installed update.
/// An id without an mtime (the crate version fallback, an unknown greeting) counts as older.
pub(crate) fn is_newer_build(id: &str, than: &str) -> bool {
    match (build_mtime(id), build_mtime(than)) {
        (Some(id), Some(than)) => id > than,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// The mtime part of a `<size>-<mtime>` build id.
fn build_mtime(id: &str) -> Option<u64> {
    let (size, mtime) = id.split_once('-')?;
    size.parse::<u64>().ok()?;
    mtime.parse().ok()
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub(crate) struct Frame<T> {
    pub id: u64,
    pub payload: T,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub(crate) enum Request {
    /// This request stays variant 0 without fields, because postcard encodes a variant by its
    /// index. A TUI of one build must greet a daemon of another build to compare the build ids
    /// (`tests::hello_frames_keep_their_bytes`).
    Hello,
    Accounts,
    Conversations,
    /// A chronological page: the newest, or the one that ends before `before_ts`. With
    /// `after_ts`, the page that starts after it (paging forward, and `before_ts` then counts
    /// for nothing).
    History {
        conv: ConvId,
        before_ts: Option<i64>,
        after_ts: Option<i64>,
        limit: u32,
    },
    SendText {
        conv: ConvId,
        body: String,
        reply_to: Option<String>,
    },
    SendFile {
        conv: ConvId,
        path: PathBuf,
        caption: Option<String>,
        /// The message that the file answers (a thread on Slack, a quote on Signal).
        reply_to: Option<String>,
        /// A voice message. The networks that have them show it as one (Signal, `WhatsApp`,
        /// Telegram). The others get the file.
        voice: bool,
    },
    Download {
        message_id: String,
        attachment_id: String,
    },
    MarkRead {
        conv: ConvId,
        upto_ts: i64,
    },
    /// Mute or unmute a conversation on its network (an error where the network cannot mute).
    /// After the network accepts it, the daemon stores and pushes the row.
    SetMuted {
        conv: ConvId,
        muted: bool,
    },
    /// Pin or unpin a conversation at the top of the list (the daemon stores and pushes it).
    SetPinned {
        conv: ConvId,
        pinned: bool,
    },
    /// Keep the composer text that is left in a conversation. Empty text without a reply target
    /// drops it. The daemon stores it and pushes the conversation back.
    SetDraft {
        conv: ConvId,
        body: String,
        reply_to: Option<String>,
    },
    /// React to a message with `emoji`, or take our reaction back.
    React {
        message_id: String,
        emoji: String,
        remove: bool,
    },
    /// Vote on a poll with the indexes of its options. No index takes our vote back.
    Vote {
        message_id: String,
        options: Vec<u32>,
    },
    /// Edit the text of our own message.
    Edit {
        message_id: String,
        body: String,
    },
    /// Delete our own message for everyone.
    Delete {
        message_id: String,
    },
    /// Report the conversation as spam, block it and delete it, where the network can do it.
    /// The daemon forgets it and keeps it out from then on.
    Block {
        conv: ConvId,
    },
    /// Lift a block: the block of the network where it has one, and the daemon stops keeping
    /// the chat out. The chat returns with its next message or listing.
    Unblock {
        conv: ConvId,
    },
    /// The ids of every blocked conversation.
    BlockedConversations,
    /// Delete the conversation for us. It goes here at once, and the network deletes it where
    /// the network can. Older messages and announcements never bring it back. A newer message
    /// brings it back.
    DeleteConversation {
        conv: ConvId,
    },
    /// The messages that match `query` in `scope`, newest first.
    Search {
        query: String,
        limit: u32,
        scope: SearchScope,
    },
    /// Re-queue a message whose send failed permanently.
    Retry {
        message_id: String,
    },
    /// Move every read marker (of one account) to the newest message. The daemon sends no
    /// receipts.
    MarkAllRead {
        account: Option<String>,
    },
    Subscribe,
    /// This request stays variant 23 without fields: `schnattr daemon stop` and the TUI send it
    /// to a daemon of any build (`tests::hello_frames_keep_their_bytes`).
    Shutdown,
    /// Stop one account's adapter until `ResumeAccount` (around `schnattr login`).
    PauseAccount {
        account: String,
    },
    /// Start the adapter of a paused (or waiting) account again. The adapter then reads a fresh
    /// login.
    ResumeAccount {
        account: String,
    },
    /// Pair an account inside its adapter. The codes and the outcome arrive as pushes.
    Login {
        account: String,
    },
    /// How many conversations and messages an account stores (`schnattr logout` asks
    /// before it removes them).
    AccountCounts {
        account: String,
    },
    /// Remove an account: revoke on the network where the network can, stop its adapter and
    /// delete its stored rows, data directory and media cache. The Keychain items and the
    /// config section are the caller's.
    Logout {
        account: String,
    },
    /// Open `conv` in every connected TUI (a click on its notification). The daemon only passes
    /// it on as `Push::OpenChat`.
    OpenChat {
        conv: ConvId,
    },
    /// The pictures and videos of `conv` that the media cache holds, oldest first, over the
    /// full history (`o` opens them as a gallery).
    ChatMedia {
        conv: ConvId,
    },
}

impl Request {
    /// The variant name without the payload, for logs that must not hold message text or ids.
    const fn kind(&self) -> &'static str {
        match self {
            Self::Hello => "Hello",
            Self::Accounts => "Accounts",
            Self::Conversations => "Conversations",
            Self::History { .. } => "History",
            Self::SendText { .. } => "SendText",
            Self::SendFile { .. } => "SendFile",
            Self::Download { .. } => "Download",
            Self::MarkRead { .. } => "MarkRead",
            Self::SetMuted { .. } => "SetMuted",
            Self::SetPinned { .. } => "SetPinned",
            Self::SetDraft { .. } => "SetDraft",
            Self::React { .. } => "React",
            Self::Vote { .. } => "Vote",
            Self::Edit { .. } => "Edit",
            Self::Delete { .. } => "Delete",
            Self::Block { .. } => "Block",
            Self::Unblock { .. } => "Unblock",
            Self::BlockedConversations => "BlockedConversations",
            Self::DeleteConversation { .. } => "DeleteConversation",
            Self::Search { .. } => "Search",
            Self::Retry { .. } => "Retry",
            Self::MarkAllRead { .. } => "MarkAllRead",
            Self::Subscribe => "Subscribe",
            Self::Shutdown => "Shutdown",
            Self::PauseAccount { .. } => "PauseAccount",
            Self::ResumeAccount { .. } => "ResumeAccount",
            Self::Login { .. } => "Login",
            Self::AccountCounts { .. } => "AccountCounts",
            Self::Logout { .. } => "Logout",
            Self::OpenChat { .. } => "OpenChat",
            Self::ChatMedia { .. } => "ChatMedia",
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[expect(
    clippy::large_enum_variant,
    reason = "built once per reply, never stored"
)]
pub(crate) enum Response {
    /// This response stays variant 0 with these fields in this order, because postcard encodes
    /// a variant by its index. A TUI of one build must read the greeting of a daemon of another
    /// build (`tests::hello_frames_keep_their_bytes`).
    Hello {
        /// Always [`PROTOCOL_VERSION`]. It stays, so that the greeting keeps its bytes.
        protocol: u32,
        version: String,
        /// The identity of the running binary, see [`build_id`]. A TUI with a different one
        /// restarts the daemon.
        build: String,
        pid: u32,
    },
    Accounts(Vec<Account>),
    Conversations(Vec<Conversation>),
    /// A page of messages (history or search hits). `more` says whether the store has rows
    /// beyond the page in the paging direction. That direction is older for a `before_ts` page,
    /// newer for an `after_ts` page, and further hits for a search. A page that the daemon cut
    /// to fit the socket always has more rows.
    Messages {
        messages: Vec<Message>,
        more: bool,
    },
    Path(PathBuf),
    Count(u64),
    /// A blocked conversation. `on_network` is false where the network cannot block and the
    /// daemon only hid the chat here.
    Blocked {
        on_network: bool,
    },
    /// A lifted block. `on_network` is false where the network had none.
    Unblocked {
        on_network: bool,
    },
    ConversationIds(Vec<ConvId>),
    /// A deleted conversation, gone here in any case. `network` says what happened there.
    ConversationDeleted {
        network: NetworkDelete,
    },

    Ok,
    Error(String),
    Push(Pushed),
    /// A block that the network does not finish within the action timeout. The chat stays
    /// hidden, and the daemon finishes the block in the background. If the block fails, the
    /// daemon brings the chat back.
    Blocking,
    AccountCounts {
        conversations: u64,
        messages: u64,
    },
    /// The account is gone locally. `network` says what the revoke did there, or why it failed
    /// (the daemon removes the account in both cases).
    LoggedOut {
        network: Result<String, String>,
    },
    /// The answer to `Request::ChatMedia`: each file exists on disk.
    ChatMedia(Vec<MediaItem>),
}

/// What a chat delete did on the network. The chat is gone in schnattr in every case.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub(crate) enum NetworkDelete {
    /// The network deleted it for us too, on every device.
    Done,
    /// The network has no delete that schnattr can send: other devices keep the chat.
    Unsupported,
    /// No answer within the action timeout. The daemon finishes the delete and logs a
    /// failure.
    Pending,
    /// The network refused or failed, with the reason.
    Failed(String),
}

/// What the daemon pushes to clients: stored rows as the store has them now, and the account
/// state and login progress that they follow. Adapter-only facts (reactions, receipts, reads)
/// arrive here as the message or row that they changed.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub(crate) enum Push {
    State(ConnState),
    Conversation(Conversation),
    Message(Message),
    /// A conversation is gone (removed on the network, stale, blocked or logged out).
    ConversationRemoved {
        conv: ConvId,
    },
    /// The network re-keyed a chat (`WhatsApp`: the LID chat of a contact under its phone
    /// number). `from` is gone, and its content is in `into`. The daemon pushed the row of
    /// `into` directly before.
    ConversationMerged {
        from: ConvId,
        into: ConvId,
    },
    /// A message disappeared locally (the real send replaced an optimistic outbox copy).
    MessageRemoved {
        conv: ConvId,
        message_id: String,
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
    /// Open this chat and bring the TUI to the front (`Request::OpenChat`).
    OpenChat {
        conv: ConvId,
    },
}

/// A push and the account it is about.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub(crate) struct AccountPush {
    pub account: AccountId,
    pub push: Push,
}

/// One item of the push stream: a push about an account, or the order to reload everything.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[expect(
    clippy::large_enum_variant,
    reason = "moved by value like Push itself; boxing only adds noise"
)]
pub(crate) enum Pushed {
    Account(AccountPush),
    /// The client missed pushes, or all rows of an account changed: reload everything.
    Resync,
}

pub(crate) async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(
    w: &mut W,
    msg: &T,
) -> Result<()> {
    let frame = encode_frame(msg)?;
    w.write_all(&frame).await?;
    w.flush().await?;
    Ok(())
}

/// The wire bytes of one frame (length prefix included). When the payload exceeds `MAX_FRAME`,
/// the function returns an error and writes nothing.
pub(crate) fn encode_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>> {
    let mut frame = vec![0; 4];
    frame = postcard::to_extend(msg, frame)?;
    let len = u32::try_from(frame.len() - 4).context("frame too large")?;
    ensure!(len <= MAX_FRAME, "frame too large: {len} bytes");
    frame[..4].copy_from_slice(&len.to_le_bytes());
    Ok(frame)
}

/// `Ok(None)` on a clean EOF.
pub(crate) async fn read_frame<R: AsyncRead + Unpin, T: DeserializeOwned>(
    r: &mut R,
) -> Result<Option<T>> {
    let mut len_buf = [0u8; 4];
    match r.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_le_bytes(len_buf);
    ensure!(len <= MAX_FRAME, "frame too large: {len}");
    // Grow with the bytes that arrive instead of trusting the header for the allocation.
    let mut buf = Vec::with_capacity((len as usize).min(1 << 20));
    r.take(u64::from(len)).read_to_end(&mut buf).await?;
    ensure!(buf.len() == len as usize, "truncated frame");
    Ok(Some(postcard::from_bytes(&buf)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_round_trip_and_eof() {
        let (mut a, mut b) = tokio::io::duplex(64 * 1024);
        let req = Frame {
            id: 7,
            payload: Request::History {
                conv: "signal:x".parse().unwrap(),
                before_ts: Some(5),
                after_ts: None,
                limit: 3,
            },
        };
        write_frame(&mut a, &req).await.unwrap();
        write_frame(
            &mut a,
            &Frame {
                id: 0,
                payload: Response::Ok,
            },
        )
        .await
        .unwrap();
        let mut message = crate::model::fixtures::message(
            "signal:alice:1",
            "signal:alice",
            1000,
            false,
            "with picture",
        );
        message.attachments.push(crate::model::Attachment {
            id: "signal:alice:1:a0".into(),
            mime: "image/png".into(),
            size: Some(1234),
            filename: Some("pic.png".into()),
            width: Some(640),
            height: Some(480),
            duration_ms: None,
            local_path: Some("/tmp/pic.png".into()),
            thumbnail: Some("/tmp/pic.jpg".into()),
            remote_ref: Some("cdn:abc".into()),
            animated: true,
            motion: Some("/tmp/pic.mov".into()),
        });
        write_frame(
            &mut a,
            &Frame {
                id: 0,
                payload: Response::Push(Pushed::Account(AccountPush {
                    account: "signal".into(),
                    push: Push::Message(message),
                })),
            },
        )
        .await
        .unwrap();
        write_frame(
            &mut a,
            &Frame {
                id: 8,
                payload: Request::MarkAllRead { account: None },
            },
        )
        .await
        .unwrap();
        drop(a);
        let got: Frame<Request> = read_frame(&mut b).await.unwrap().unwrap();
        assert_eq!(got.id, 7);
        assert!(matches!(
            got.payload,
            Request::History {
                limit: 3,
                before_ts: Some(5),
                after_ts: None,
                ..
            }
        ));
        let got: Frame<Response> = read_frame(&mut b).await.unwrap().unwrap();
        assert_eq!(got.id, 0);
        assert!(matches!(got.payload, Response::Ok));
        let got: Frame<Response> = read_frame(&mut b).await.unwrap().unwrap();
        let Response::Push(Pushed::Account(AccountPush { account, push })) = got.payload else {
            panic!("expected a push, got {:?}", got.payload);
        };
        assert_eq!(account, "signal");
        let Push::Message(m) = push else {
            panic!("expected a message push");
        };
        assert_eq!(m.id, "signal:alice:1");
        assert_eq!(m.attachments.len(), 1);
        assert_eq!(m.attachments[0].width, Some(640));
        assert_eq!(
            m.attachments[0].local_path.as_deref(),
            Some(std::path::Path::new("/tmp/pic.png"))
        );
        // The thumbnail, the GIF mark and the motion of a Live Photo reach the clients.
        assert_eq!(
            m.attachments[0].thumbnail.as_deref(),
            Some(std::path::Path::new("/tmp/pic.jpg"))
        );
        assert!(m.attachments[0].animated);
        assert_eq!(
            m.attachments[0].motion.as_deref(),
            Some(std::path::Path::new("/tmp/pic.mov"))
        );
        let got: Frame<Request> = read_frame(&mut b).await.unwrap().unwrap();
        assert_eq!(got.id, 8);
        assert!(matches!(
            got.payload,
            Request::MarkAllRead { account: None }
        ));
        assert!(
            read_frame::<_, Frame<Response>>(&mut b)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn read_frame_rejects_an_oversized_length_prefix() {
        let (mut a, mut b) = tokio::io::duplex(64);
        a.write_all(&(MAX_FRAME + 1).to_le_bytes()).await.unwrap();
        let err = read_frame::<_, Frame<Response>>(&mut b).await.unwrap_err();
        assert!(err.to_string().contains("frame too large"), "{err:#}");
    }

    #[tokio::test]
    async fn read_frame_passes_on_other_read_errors() {
        struct Broken;
        impl AsyncRead for Broken {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
                _: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Err(std::io::ErrorKind::PermissionDenied.into()))
            }
        }
        let err = read_frame::<_, Frame<Request>>(&mut Broken)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("permission denied"), "{err}");
    }

    #[tokio::test]
    async fn read_frame_reports_a_truncated_payload() {
        let (mut a, mut b) = tokio::io::duplex(64);
        a.write_all(&10u32.to_le_bytes()).await.unwrap();
        a.write_all(&[1, 2, 3]).await.unwrap();
        drop(a);
        let err = read_frame::<_, Frame<Response>>(&mut b).await.unwrap_err();
        assert!(err.to_string().contains("truncated frame"), "{err:#}");
    }

    #[tokio::test]
    async fn read_frame_treats_a_partial_header_as_eof() {
        // A peer that goes away mid-header is indistinguishable from one closing cleanly.
        let (mut a, mut b) = tokio::io::duplex(64);
        a.write_all(&[1, 2]).await.unwrap();
        drop(a);
        assert!(
            read_frame::<_, Frame<Response>>(&mut b)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn write_frame_refuses_payloads_above_the_limit() {
        let (mut a, _b) = tokio::io::duplex(64);
        let huge = Frame {
            id: 1,
            payload: Request::SendText {
                conv: "signal:x".parse().unwrap(),
                body: "x".repeat(MAX_FRAME as usize + 1),
                reply_to: None,
            },
        };
        let err = write_frame(&mut a, &huge).await.unwrap_err();
        assert!(err.to_string().contains("frame too large"), "{err:#}");
    }

    #[tokio::test]
    async fn pins_round_trip() {
        let (mut a, mut b) = tokio::io::duplex(64 * 1024);
        let conv: ConvId = "signal:alice".parse().unwrap();
        let request = Frame {
            id: 3,
            payload: Request::SetPinned {
                conv: conv.clone(),
                pinned: true,
            },
        };
        write_frame(&mut a, &request).await.unwrap();
        let pinned = Conversation {
            pinned: true,
            ..crate::model::fixtures::conv("signal:alice")
        };
        let push = Frame {
            id: 0,
            payload: Response::Conversations(vec![pinned]),
        };
        write_frame(&mut a, &push).await.unwrap();
        let got: Frame<Request> = read_frame(&mut b).await.unwrap().unwrap();
        assert!(matches!(
            got.payload,
            Request::SetPinned { conv: c, pinned: true } if c == conv
        ));
        let got: Frame<Response> = read_frame(&mut b).await.unwrap().unwrap();
        assert!(matches!(&got.payload, Response::Conversations(cs) if cs[0].pinned));
    }

    #[test]
    fn hello_frames_keep_their_bytes() {
        let request = Frame {
            id: 1,
            payload: Request::Hello,
        };
        assert_eq!(encode_frame(&request).unwrap(), [2, 0, 0, 0, 1, 0]);
        let shutdown = Frame {
            id: 1,
            payload: Request::Shutdown,
        };
        assert_eq!(encode_frame(&shutdown).unwrap(), [2, 0, 0, 0, 1, 23]);
        let response = Frame {
            id: 1,
            payload: Response::Hello {
                protocol: 10,
                version: "v".into(),
                build: "b".into(),
                pid: 7,
            },
        };
        assert_eq!(
            encode_frame(&response).unwrap(),
            [8, 0, 0, 0, 1, 0, 10, 1, b'v', 1, b'b', 7]
        );
    }

    #[test]
    fn build_id_is_stable_within_a_process() {
        let id = build_id();
        assert!(!id.is_empty());
        assert_eq!(id, build_id());
    }

    #[test]
    fn executable_id_changes_with_a_rebuild_and_falls_back_to_the_version() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("schnattr");
        std::fs::write(&exe, b"old build").unwrap();
        let before = executable_id(Some(&exe));
        std::fs::write(&exe, b"the new, longer build").unwrap();
        assert_ne!(executable_id(Some(&exe)), before, "a rebuild is a new id");
        assert_eq!(
            executable_id(Some(&dir.path().join("missing"))),
            env!("CARGO_PKG_VERSION")
        );
        assert_eq!(executable_id(None), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn a_build_is_newer_by_its_mtime_and_the_version_fallback_is_older() {
        assert!(is_newer_build("100-2000", "900-1000"));
        assert!(
            !is_newer_build("900-1000", "100-2000"),
            "the size does not count"
        );
        assert!(!is_newer_build("100-1000", "200-1000"), "the same second");
        let version = env!("CARGO_PKG_VERSION");
        assert!(is_newer_build("100-1000", version));
        assert!(!is_newer_build(version, "100-1000"));
        assert!(!is_newer_build(version, version));
        assert!(!is_newer_build("0.1.0-alpha", "100-1000"), "a pre-release");
        assert!(!is_newer_build("stale", "100-1000"));
        assert!(!is_newer_build("", "100-1000"));
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("schnattr");
        std::fs::write(&exe, b"build").unwrap();
        let built = executable_id(Some(&exe));
        assert!(build_mtime(&built).is_some(), "{built}");
        assert!(!is_newer_build(&built, &built));
    }
}
