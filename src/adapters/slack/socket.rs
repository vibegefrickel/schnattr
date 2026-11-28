//! Socket Mode. Each connection gets a fresh `apps.connections.open` URL. The adapter
//! acknowledges every envelope at once, removes duplicate events by id and handles the events
//! in order beside the socket. When Slack announces a refresh, the adapter opens the next
//! connection before the old one goes. The adapter replaces a silent socket. Every fresh
//! connection wakes the catch-up (`import.rs`). Connections that end within a minute back off
//! 5 s / 15 s / 60 s. After a connection that lived a minute, the backoff starts over. A drop
//! or a failed connect after a sleep of the Mac logs at `debug` (see AGENTS.md, Slack).

use std::{
    collections::VecDeque,
    num::NonZeroUsize,
    sync::Arc,
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result, anyhow};
use futures::{SinkExt, StreamExt as _};
use reqwest_websocket::{Bytes, Message as Frame, WebSocket};
use serde::Deserialize;
use serde_json::Value;
use tokio::{sync::mpsc, time::Instant};

use super::{
    Ended, LruCache, State,
    session::{Api, is_auth, is_connection_error},
    updates::EventJson,
};
use crate::{
    adapter::{Event, is_permanent, permanent},
    adapters::common::{self, AbortOnDrop, lock},
    model::ConnState,
};

/// A websocket ping this often keeps the connection and its watchdog going.
const PING_EVERY: Duration = Duration::from_secs(30);
/// If no frame arrives for this long, the connection is dead (laptop sleep, lost network).
const SILENCE: Duration = Duration::from_secs(90);
/// How long the connect and the `hello` of Slack can take.
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);
/// A connection that lived this long was a good one: the backoff starts over after it.
const STABLE: Duration = Duration::from_secs(60);
/// If the wall clock ran this much further than the monotonic clock, the Mac slept.
const ASLEEP: Duration = Duration::from_secs(30);
/// The failed attempts after a lost connection that a wake can explain: the first attempt and
/// its retry.
const WAKE_ATTEMPTS: u32 = 2;
/// The event ids that the adapter remembers against the retries of Slack.
pub(super) const SEEN_EVENTS: NonZeroUsize = NonZeroUsize::new(2000).unwrap();
/// The events that wait for the handler.
const EVENT_QUEUE: usize = 256;
/// The most acknowledged events that wait for room in the full queue. Past this count, frames
/// stay unread until the handler catches up.
pub(super) const WAITING_MAX: usize = 2000;
const LINK_DISABLED: &str = "Slack turned Socket Mode off for the app; turn it on again under \
                             Socket Mode in the app's settings";

/// A Socket Mode frame as Slack sends it.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Envelope {
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "envelope_id")]
    id: String,
    /// `disconnect`: why Slack is about to close the connection.
    reason: String,
    payload: Payload,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Payload {
    /// The same on every retry of an event.
    event_id: String,
    event: Option<Value>,
}

/// What one text frame asks for.
#[derive(Debug)]
pub(super) enum Action {
    /// The connection is up.
    Hello,
    /// Send `ack` back at once. Then handle `event`. `event` is `None` for a retry that the
    /// adapter handled already and for an envelope without an event.
    Envelope {
        ack: String,
        event: Option<EventJson>,
    },
    /// Slack closes this connection soon (`warning`, `refresh_requested`). Open the next one
    /// first.
    Refresh(String),
    /// Socket Mode is off for the app (`link_disabled`).
    Disabled,
    Ignore,
}

/// The answer that tells Slack that an envelope arrived. Without it, Slack sends the event again.
pub(super) fn ack(envelope_id: &str) -> String {
    serde_json::json!({ "envelope_id": envelope_id }).to_string()
}

/// Read one text frame. The adapter acknowledges every envelope and handles an event only the
/// first time.
pub(super) fn action(text: &str, seen: &mut Dedup) -> Action {
    let Ok(envelope) = serde_json::from_str::<Envelope>(text) else {
        tracing::debug!("slack: not a Socket Mode frame ({} bytes)", text.len());

        return Action::Ignore;
    };
    match envelope.kind.as_str() {
        "hello" => Action::Hello,
        "disconnect" if envelope.reason == "link_disabled" => Action::Disabled,
        "disconnect" => Action::Refresh(envelope.reason),
        _ if envelope.id.is_empty() => Action::Ignore,
        kind => {
            let event = envelope
                .payload
                .event
                .filter(|_| kind == "events_api" && seen.first(&envelope.payload.event_id))
                .and_then(|event| {
                    serde_json::from_value(event)
                        .inspect_err(|e| tracing::debug!("slack: unreadable event: {e}"))
                        .ok()
                });
            Action::Envelope {
                ack: ack(&envelope.id),
                event,
            }
        }
    }
}

/// The event ids that the adapter handled lately. When the ack came late, Slack sends an event
/// again (with `retry_attempt`) under the same id.
#[derive(Debug)]
pub(super) struct Dedup(LruCache<String, ()>);

impl Default for Dedup {
    fn default() -> Self {
        Self(LruCache::new(SEEN_EVENTS))
    }
}

impl Dedup {
    /// Whether `id` is new. An event without an id always counts as new.
    pub(super) fn first(&mut self, id: &str) -> bool {
        if id.is_empty() {
            return true;
        }
        if self.0.contains(id) {
            return false;
        }
        self.0.put(id.to_owned(), ());
        true
    }
}

/// What the connections of the live side share: the event ids seen, and the acknowledged events
/// that wait for room in the handler queue. Both outlive a connection, so a refresh loses
/// no event that Slack counts as delivered.
#[derive(Debug, Default)]
pub(super) struct Inbox {
    seen: Dedup,
    waiting: VecDeque<EventJson>,
}

/// One Socket Mode connection as frames: the websocket, or a script in tests.
pub(super) trait Socket: Send {
    /// The next frame. It is `None` after the connection closed.
    async fn recv(&mut self) -> Option<Result<Frame>>;
    async fn send(&mut self, frame: Frame) -> Result<()>;
}

impl Socket for WebSocket {
    async fn recv(&mut self) -> Option<Result<Frame>> {
        self.next().await.map(|frame| frame.map_err(Into::into))
    }

    async fn send(&mut self, frame: Frame) -> Result<()> {
        SinkExt::send(self, frame).await.map_err(Into::into)
    }
}

/// Where connections come from.
pub(super) trait Link {
    type Socket: Socket;
    /// Wait until the adapter can open the next connection. This wait comes before
    /// [`Link::connect`] and its timeout.
    async fn pace(&self) {}
    async fn connect(&self) -> Result<Self::Socket>;
    /// The wall clock. Tests move it forward to stand for a sleep of the Mac.
    fn wall_clock(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// The link of Slack: a single-use URL from `apps.connections.open` (app token), then the
/// websocket.
pub(super) struct Slack<'a>(pub(super) &'a Api);

impl Link for Slack<'_> {
    type Socket = WebSocket;

    async fn pace(&self) {
        self.0.pace_connection().await;
    }

    /// The URL carries a single-use ticket: errors leave it out, so it never reaches a log.
    async fn connect(&self) -> Result<WebSocket> {
        let url = self.0.open_connection().await?;
        reqwest_websocket::websocket(url)
            .await
            .map_err(|e| match e {
                reqwest_websocket::Error::Reqwest(e) => anyhow::Error::new(e.without_url()),
                e => anyhow::Error::new(e),
            })
            .context("Socket Mode websocket")
    }
}

/// A new connection after Slack said `hello` on it. The adapter leaves frames before the
/// `hello` to the retries of Slack. The wait of the rate limit comes first, outside the timeout.
pub(super) async fn open<L: Link>(link: &L) -> Result<L::Socket> {
    link.pace().await;
    let opening = async {
        let mut socket = link.connect().await?;
        loop {
            let frame = socket
                .recv()
                .await
                .context("Socket Mode closed before hello")??;
            let Frame::Text(text) = frame else {
                continue;
            };
            match action(&text, &mut Dedup::default()) {
                Action::Hello => return Ok(socket),
                Action::Disabled => return Err(permanent(anyhow!(LINK_DISABLED))),
                _ => {}
            }
        }
    };
    tokio::time::timeout(OPEN_TIMEOUT, opening)
        .await
        .context("Socket Mode: no hello in time")?
}

/// How one connection ended.
pub(super) enum SocketEnd<S> {
    /// Closed, broken or silent: the next one is a fresh connection. `slept` tells that the Mac
    /// slept since the last frame.
    Lost { reason: String, slept: bool },
    /// The refresh of Slack. The next connection is up already, and the adapter missed nothing.
    Refreshed(S),
    /// Socket Mode is off now.
    Disabled,
}

impl<S> SocketEnd<S> {
    /// The connection is gone at `now`. `alive` is the time of its last frame.
    fn lost(reason: String, alive: Clocks, now: Clocks) -> Self {
        Self::Lost {
            reason,
            slept: alive.slept_until(now),
        }
    }
}

/// Both clocks at one moment. On macOS, the monotonic clock stops while the Mac sleeps, and
/// the wall clock does not.
#[derive(Clone, Copy)]
struct Clocks {
    monotonic: Instant,
    wall: SystemTime,
}

impl Clocks {
    fn now(wall: SystemTime) -> Self {
        Self {
            monotonic: Instant::now(),
            wall,
        }
    }

    /// Whether the Mac slept between this moment and `now`.
    fn slept_until(self, now: Self) -> bool {
        let wall = now.wall.duration_since(self.wall).unwrap_or_default();
        slept(
            wall,
            now.monotonic.saturating_duration_since(self.monotonic),
        )
    }
}

/// Whether the Mac slept in an interval: the wall clock ran more than [`ASLEEP`] further than
/// the monotonic clock.
pub(super) fn slept(wall: Duration, monotonic: Duration) -> bool {
    wall.saturating_sub(monotonic) > ASLEEP
}

/// Finds the failed attempts to connect that a wake of the Mac explains. A failure without a
/// new sleep before it, and each failure after [`WAKE_ATTEMPTS`], stays a real failure.
pub(super) struct Wake {
    /// The lost connection showed a sleep before the first attempt.
    slept: bool,
    /// The last failure, or the start of the attempts.
    since: Clocks,
    /// The failed attempts so far.
    failed: u32,
}

impl Wake {
    /// The attempts start at `wall`. `slept` tells that the Mac slept before them.
    pub(super) fn new(slept: bool, wall: SystemTime) -> Self {
        Self {
            slept,
            since: Clocks::now(wall),
            failed: 0,
        }
    }

    /// Whether the wake explains the failure `e` at `wall`. The Mac slept since the last
    /// failure, `e` is a connection error or the hello timeout, and the failure is one of the
    /// first [`WAKE_ATTEMPTS`].
    pub(super) fn explains(&mut self, e: &anyhow::Error, wall: SystemTime) -> bool {
        let now = Clocks::now(wall);
        let slept = std::mem::take(&mut self.slept) || self.since.slept_until(now);
        self.since = now;
        self.failed += 1;
        slept && self.failed <= WAKE_ATTEMPTS && (is_connection_error(e) || is_hello_timeout(e))
    }
}

/// Whether Slack sent no `hello` before [`OPEN_TIMEOUT`].
fn is_hello_timeout(e: &anyhow::Error) -> bool {
    e.chain()
        .any(<dyn std::error::Error>::is::<tokio::time::error::Elapsed>)
}

/// What a frame means for its connection.
enum Flow {
    Go,
    Refresh,
    Lost(String),
    Disabled,
}

/// Serve one connection: frames in, pings out, the silence watchdog, and the next connection
/// as soon as Slack announces a refresh. Only frames from Slack show that the connection lived
/// on: a ping that we send after a wake does not. Events go to the queue while it has room, so
/// a slow handler never stops the pings.
pub(super) async fn serve_socket<L: Link>(
    link: &L,
    mut socket: L::Socket,
    inbox: &mut Inbox,
    queue: &mpsc::Sender<EventJson>,
) -> SocketEnd<L::Socket> {
    let mut ping = tokio::time::interval_at(Instant::now() + PING_EVERY, PING_EVERY);
    let silence = tokio::time::sleep(SILENCE);
    tokio::pin!(silence);
    let mut next = None;
    let clocks = || Clocks::now(link.wall_clock());
    let mut alive = clocks();
    loop {
        tokio::select! {
            frame = socket.recv(), if inbox.waiting.len() < WAITING_MAX => {
                let now = clocks();
                silence.as_mut().reset(now.monotonic + SILENCE);
                match on_frame(&mut socket, frame, inbox).await {
                    Flow::Go => {}
                    Flow::Refresh => {
                        if next.is_none() {
                            next = Some(Box::pin(open(link)));
                        }
                    }
                    Flow::Lost(reason) => return SocketEnd::lost(reason, alive, now),
                    Flow::Disabled => return SocketEnd::Disabled,
                }
                alive = now;
            }
            room = queue.reserve(), if !inbox.waiting.is_empty() => match room {
                Ok(room) => {
                    // While the reading pauses, the frames of Slack wait unread: the handler
                    // that makes room shows that the connection is in use.
                    if inbox.waiting.len() >= WAITING_MAX {
                        silence.as_mut().reset(clocks().monotonic + SILENCE);
                    }
                    if let Some(event) = inbox.waiting.pop_front() {
                        room.send(event);
                    }
                }
                // This fails only while the adapter stops.
                Err(_closed) => inbox.waiting.clear(),
            },
            _ = ping.tick() => {
                if let Err(e) = socket.send(Frame::Ping(Bytes::new())).await {
                    return SocketEnd::lost(format!("ping: {e:#}"), alive, clocks());
                }
            }
            () = &mut silence => {
                return SocketEnd::lost(format!("no frame for {SILENCE:?}"), alive, clocks());
            }
            opened = upcoming(&mut next) => match opened {
                Ok(new) => return SocketEnd::Refreshed(new),
                // This one goes on until Slack closes it. Then a fresh one follows.
                Err(e) => {
                    tracing::warn!("slack: Socket Mode refresh: {e:#}");
                    next = None;
                }
            }
        }
    }
}

/// The next connection after it is up. The future stays pending while no connection opens.
async fn upcoming<F: Future + Unpin>(next: &mut Option<F>) -> F::Output {
    match next {
        Some(opening) => opening.await,
        None => std::future::pending().await,
    }
}

/// Acknowledge an envelope at once and keep its event for the queue. Return what the frame
/// means for the connection.
async fn on_frame<S: Socket>(
    socket: &mut S,
    frame: Option<Result<Frame>>,
    inbox: &mut Inbox,
) -> Flow {
    let text = match frame {
        Some(Ok(Frame::Text(text))) => text,
        Some(Ok(Frame::Close { .. })) | None => return Flow::Lost("closed by Slack".to_owned()),
        Some(Ok(_)) => return Flow::Go,
        Some(Err(e)) => return Flow::Lost(format!("{e:#}")),
    };
    match action(&text, &mut inbox.seen) {
        Action::Envelope { ack, event } => {
            // The event counts as seen already, so a failed ack must not lose it: Slack sends
            // it again on the next connection, and the dedup drops that copy.
            inbox.waiting.extend(event);
            if let Err(e) = socket.send(Frame::Text(ack)).await {
                return Flow::Lost(format!("ack: {e:#}"));
            }
            Flow::Go
        }
        Action::Refresh(reason) => {
            tracing::debug!("slack: Socket Mode refresh ({reason})");
            Flow::Refresh
        }
        Action::Disabled => Flow::Disabled,
        Action::Hello | Action::Ignore => Flow::Go,
    }
}

impl State {
    /// Socket Mode until Slack refuses the app token or turns Socket Mode off. The adapter
    /// retries failed connections with backoff, refreshes overlap, and every fresh connection
    /// wakes the catch-up of what the socket missed. `Connected` stands for a socket that said
    /// hello, because the Web API alone does not bring live updates.
    pub(super) async fn live<L: Link>(self: &Arc<Self>, link: &L) -> Ended {
        let (queue, events) = mpsc::channel(EVENT_QUEUE);
        let _worker = AbortOnDrop(tokio::spawn(Arc::clone(self).work(events)));
        let _catch_up = AbortOnDrop(tokio::spawn(Arc::clone(self).catching_up()));
        let mut inbox = Inbox::default();
        let mut carried = None;
        let mut failures = 0;
        let mut after_sleep = false;
        let mut up_since = Instant::now();
        loop {
            let socket = match carried.take() {
                Some(socket) => socket,
                None => match self.connect(link, &mut failures, after_sleep).await {
                    Ok(socket) => {
                        // The adapter takes this mark before any event of the new connection
                        // can move a cursor.
                        lock(&self.coverage).connected();
                        self.reconnected.notify_one();
                        self.ctx.emit(Event::State(ConnState::Connected)).await;
                        up_since = Instant::now();
                        socket
                    }
                    Err(ended) => return ended,
                },
            };
            match serve_socket(link, socket, &mut inbox, &queue).await {
                SocketEnd::Refreshed(next) => carried = Some(next),
                SocketEnd::Lost { reason, slept } => {
                    lock(&self.coverage).disconnected();
                    self.ctx.emit(Event::State(ConnState::Connecting)).await;
                    let lived = up_since.elapsed();
                    self.after_lost(&reason, slept, lived, &mut failures).await;
                    after_sleep = slept;
                }
                SocketEnd::Disabled => return Ended::Failed(permanent(anyhow!(LINK_DISABLED))),
            }
        }
    }

    /// After a lost connection that lived [`STABLE`], the next connection follows at once, and
    /// the backoff starts over. A connection that ended before [`STABLE`] counts as a failure,
    /// so the adapter does not flood a flapping link with attempts. A drop after a sleep comes
    /// at each wake of the Mac. It is no failure, and its log line is `debug`. `lived` is
    /// monotonic, so it does not count the sleep.
    pub(super) async fn after_lost(
        &self,
        reason: &str,
        slept: bool,
        lived: Duration,
        failures: &mut u32,
    ) {
        let account = &self.ctx.account;
        let (line, wait) = if slept || lived >= STABLE {
            *failures = 0;
            let line = format!("{account}: Socket Mode: {reason}; reconnecting");
            (line, Duration::ZERO)
        } else {
            *failures += 1;
            let wait = common::reconnect_backoff(*failures);
            let line = format!(
                "{account}: Socket Mode: {reason} after {lived:?}; reconnecting in {wait:?}"
            );
            (line, wait)
        };
        if slept {
            tracing::debug!("{line} (the Mac slept)");
        } else {
            tracing::info!("{line}");
        }
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }

    /// A fresh connection. The adapter retries with backoff while the failures are transient
    /// (`failures` runs on across connections). When a failure is not transient, the result is
    /// how the live side ends. `after_sleep` tells that the Mac slept before the first attempt.
    async fn connect<L: Link>(
        &self,
        link: &L,
        failures: &mut u32,
        after_sleep: bool,
    ) -> Result<L::Socket, Ended> {
        let mut wake = Wake::new(after_sleep, link.wall_clock());
        loop {
            match open(link).await {
                Ok(socket) => return Ok(socket),
                Err(e) if is_auth(&e) => {
                    tracing::warn!("{}: Socket Mode: {e:#}", self.ctx.account);
                    return Err(Ended::SignedOut);
                }
                Err(e) if is_permanent(&e) => return Err(Ended::Failed(e)),
                Err(e) => {
                    let woke = wake.explains(&e, link.wall_clock());
                    self.connect_failed(&e, woke, failures).await;
                }
            }
        }
    }

    /// Log a failed attempt to connect and wait for the backoff. When the wake of the Mac
    /// explains the failure (`woke`), the line is `debug`, because the next attempt connects.
    async fn connect_failed(&self, e: &anyhow::Error, woke: bool, failures: &mut u32) {
        *failures += 1;
        let wait = common::reconnect_backoff(*failures);
        let error = format!("Socket Mode: {e:#}. Retrying in {}s", wait.as_secs());
        if woke {
            tracing::debug!("{}: {error} (the Mac woke)", self.ctx.account);
        } else {
            tracing::warn!("{}: {error}", self.ctx.account);
        }
        self.ctx.emit(Event::State(ConnState::Error(error))).await;
        tokio::time::sleep(wait).await;
    }

    /// Handle the queued events one after the other, in Slack's order.
    async fn work(self: Arc<Self>, mut events: mpsc::Receiver<EventJson>) {
        while let Some(event) = events.recv().await {
            self.on_event(event).await;
        }
    }
}
