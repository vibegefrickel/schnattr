//! Background IPC requests. The UI thread never awaits the daemon. The TUI spawns a request, and
//! its result comes back as a `Msg` through one channel that the event loop drains.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::Result;
use futures::future::{BoxFuture, FutureExt, Shared};
use image::DynamicImage;
use tokio::sync::mpsc;

use super::{images::LoopResult, start::NewerDaemon};
use crate::{
    ipc::{Request, Response, client::Client},
    model::{Account, ConvId, Conversation, Message},
};

/// Results of background work, applied to the `App` by `events::handle_msg`.
pub(crate) enum Msg {
    Status(String),
    /// A failed request. It stays on the status line until the user dismisses it.
    Error(String),
    Conversations(Vec<Conversation>),
    /// The conversation list did not come: the alert text. The next reload can ask again.
    ConversationsFailed(String),
    /// Every account with its state, fetched again after a resync.
    Accounts(Vec<Account>),
    /// The account list did not come: the alert text.
    AccountsFailed(String),
    /// The daemon queued a send or refused it. A refused send gives `unsent` back.
    Sent {
        result: Result<()>,
        unsent: Unsent,
    },
    /// The daemon took an edit or refused it. A refusal restores the edit while its chat stays.
    Edited {
        result: Result<()>,
        conv: ConvId,
        message_id: String,
        /// The restored draft after the edit. Another text means that the user typed since.
        left: String,
        body: String,
    },
    History {
        conv: ConvId,
        /// `TimelineView::open_generation` at the time of the request. The TUI drops stale pages.
        generation: u64,
        page: Page,
        messages: Vec<Message>,
        /// The daemon has rows beyond the page in its direction (older for `Older` and the
        /// pages of a chat that just opened, newer for `Newer`).
        more: bool,
    },
    Search {
        /// `App::search_generation` of the request. The TUI applies only `Search::asked`.
        generation: u64,
        results: Vec<Message>,
    },
    /// The newer page of a detached view failed to load: `j` can ask again.
    NewerFailed {
        generation: u64,
    },
    /// The older page failed to load: `k` at the top can ask again.
    OlderFailed {
        generation: u64,
    },
    /// A picture decoded off the render thread. If the file cannot be read, `None`.
    ImageReady {
        key: String,
        /// The number of the decode (`ImageCache::ready` drops results that nobody waits for any
        /// more).
        decode: u64,
        image: Option<DynamicImage>,
    },
    /// The frames of a loop, decoded off the render thread (`ImageCache::loop_ready`).
    LoopReady(LoopResult),
    /// The opened picture or video is on disk: open the gallery of its chat
    /// (`actions::show_gallery`).
    Gallery {
        conv: ConvId,
        item: crate::model::MediaItem,
        cmd: String,
    },
    /// The daemon took the save of a draft (`drafts::confirmed`).
    DraftSaved {
        conv: ConvId,
        draft: crate::model::Draft,
    },
    /// ffmpeg finished a recording after enter or the limit: the chat and the whole file, or
    /// why there is none (`actions::recording_stopped`).
    RecordingStopped(std::result::Result<(ConvId, std::path::PathBuf), String>),
}

/// What a send took out of the composer, kept until the daemon answers.
pub(crate) struct Unsent {
    pub conv: ConvId,
    /// The composer text right after the send. Another text means that the user typed since.
    pub left: String,
    /// The composer text that a refused send gives back.
    pub body: String,
    pub reply_to: Option<String>,
}

/// Which history page a `Msg::History` carries, which decides where it goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Page {
    /// The newest page of a chat that just opened.
    Newest,
    /// The page before the oldest loaded message.
    Older,
    /// The page after the newest loaded message, while the view does not reach the newest.
    Newer,
    /// The page that ends at the search hit of a jump.
    Around,
}

/// Answers a request: the daemon client in production, a closure in tests.
pub(super) type Responder =
    Arc<dyn Fn(Request) -> BoxFuture<'static, Result<Response>> + Send + Sync>;

type ChatTail = Shared<BoxFuture<'static, ()>>;

/// The handle of the UI for background work: where requests go and where their results come back.
pub(crate) struct Tasks {
    tx: mpsc::UnboundedSender<Msg>,
    /// `None` in headless renders and before the first connection: the TUI drops requests and
    /// does not spawn them.
    responder: Option<Responder>,
    /// A newer daemon runs, so every request fails: each failure shows why again.
    newer_daemon: Arc<AtomicBool>,
    /// The last ordered batch of each chat. A completed tail holds only its unit result.
    ordered: Arc<Mutex<HashMap<ConvId, ChatTail>>>,
}

impl Tasks {
    /// A handle that answers through `responder`. The event loop drains the receiver.
    #[cfg(test)]
    pub(crate) fn new(responder: Responder) -> (Self, mpsc::UnboundedReceiver<Msg>) {
        let (mut tasks, rx) = Self::unconnected();
        tasks.set_responder(responder);
        (tasks, rx)
    }

    /// A handle without a daemon yet: the first frame draws before the connect. When the
    /// connection comes, the event loop installs the responder (`set_responder`).
    pub(crate) fn unconnected() -> (Self, mpsc::UnboundedReceiver<Msg>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                tx,
                responder: None,
                newer_daemon: Arc::default(),
                ordered: Arc::default(),
            },
            rx,
        )
    }

    /// No daemon at all (headless renders): results have nowhere to go, so the TUI drops requests.
    #[cfg(test)]
    pub(crate) fn detached() -> Self {
        let (tx, _) = mpsc::unbounded_channel();
        Self {
            tx,
            responder: None,
            newer_daemon: Arc::default(),
            ordered: Arc::default(),
        }
    }

    /// Point in-flight-free requests at a new daemon connection: the first one or a reconnect.
    pub(crate) fn set_responder(&mut self, responder: Responder) {
        self.responder = Some(responder);
    }

    /// A newer daemon runs: from now on, each failed request also shows the alert that says so.
    pub(crate) fn mark_newer_daemon(&self) {
        self.newer_daemon.store(true, Ordering::SeqCst);
    }

    /// Whether a newer daemon runs, so that no reconnect can reach a daemon of this build.
    pub(crate) fn newer_daemon(&self) -> bool {
        self.newer_daemon.load(Ordering::SeqCst)
    }

    /// For workers that report back without a request (picture decoding).
    pub(crate) fn sender(&self) -> mpsc::UnboundedSender<Msg> {
        self.tx.clone()
    }

    /// Send `req` to the daemon in the background. `then` turns the answer into zero or more
    /// messages for the UI (`None`, `Some(msg)` or an array all work).
    pub(crate) fn request<I>(
        &self,
        req: Request,
        then: impl FnOnce(Result<Response>) -> I + Send + 'static,
    ) where
        I: IntoIterator<Item = Msg>,
    {
        let Some(responder) = self.responder.as_ref() else {
            tracing::debug!("No daemon client is installed. The request is dropped.");

            return;
        };
        let fut = responder(req);
        let tx = self.tx.clone();
        let newer_daemon = Arc::clone(&self.newer_daemon);
        tokio::spawn(async move { deliver(&tx, &newer_daemon, fut.await, then) });
    }

    /// `request` for batches of one chat whose order counts. A batch waits for the earlier batch
    /// of that chat, and each request waits for the answer to the one before it. A refused request
    /// does not stop the requests after it, and each answer goes through its own `then`.
    pub(crate) fn request_in_order<F, I>(&self, conv: ConvId, requests: Vec<(Request, F)>)
    where
        F: FnOnce(Result<Response>) -> I + Send + 'static,
        I: IntoIterator<Item = Msg>,
    {
        let Some(responder) = self.responder.clone() else {
            tracing::debug!("No daemon client is installed. The requests are dropped.");

            return;
        };
        let tx = self.tx.clone();
        let newer_daemon = Arc::clone(&self.newer_daemon);
        let mut ordered = self
            .ordered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = ordered.get(&conv).cloned();
        let next = async move {
            if let Some(previous) = previous {
                previous.await;
            }
            for (req, then) in requests {
                deliver(&tx, &newer_daemon, responder(req).await, then);
            }
        }
        .boxed()
        .shared();
        ordered.insert(conv, next.clone());
        drop(ordered);
        tokio::spawn(next);
    }

    /// Wait for the ordered batches of `convs`, for the last requests before the runtime ends
    /// (quitting). At that time, the runtime cancels a spawned request.
    pub(crate) async fn ordered_done(&self, convs: &[ConvId]) {
        let tails: Vec<ChatTail> = {
            let ordered = self
                .ordered
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            convs
                .iter()
                .filter_map(|c| ordered.get(c).cloned())
                .collect()
        };
        futures::future::join_all(tails).await;
    }

    /// `request` for the usual case. A failed request becomes a status line, and the TUI drops a
    /// reply of an unexpected shape. `then` only sees the expected one.
    pub(crate) fn request_or_report(
        &self,
        req: Request,
        what: &'static str,
        then: impl FnOnce(Response) -> Option<Msg> + Send + 'static,
    ) {
        self.request(req, move |res| match res {
            Ok(resp) => then(resp),
            Err(e) => Some(failed(what, &e)),
        });
    }
}

/// The messages of `then` for one answer go to the UI.
fn deliver<I>(
    tx: &mpsc::UnboundedSender<Msg>,
    newer_daemon: &AtomicBool,
    res: Result<Response>,
    then: impl FnOnce(Result<Response>) -> I,
) where
    I: IntoIterator<Item = Msg>,
{
    let failed = res.is_err();
    for msg in then(res) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the event loop drops the receiver only when the TUI quits, and then nobody reads the message"
        )]
        let _ = tx.send(msg);
    }
    // Esc can remove the alert. Without it, nothing says why the requests fail.
    if failed && newer_daemon.load(Ordering::SeqCst) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the event loop drops the receiver only when the TUI quits, and then nobody reads the message"
        )]
        let _ = tx.send(Msg::Error(NewerDaemon.to_string()));
    }
}

/// The production responder: every request goes over the daemon socket.
pub(super) fn client_responder(client: Arc<Client>) -> Responder {
    Arc::new(move |req| {
        let client = Arc::clone(&client);
        Box::pin(async move { client.request(req).await })
    })
}

/// A status line for a failed request.
pub(super) fn failed(what: &str, e: &anyhow::Error) -> Msg {
    Msg::Error(failure_text(what, e))
}

/// The alert text for a failed request: "What failed: why".
pub(super) fn failure_text(what: &str, e: &anyhow::Error) -> String {
    let mut what = what.to_owned();
    if let Some(first) = what.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    format!("{what} failed: {e:#}")
}
