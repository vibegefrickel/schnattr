//! Shared fixtures: a local HTTP/1.1 server with canned answers, a signed-in state and a
//! scripted Socket Mode.

mod account;
mod api;
mod backfill;
mod catch_up;
mod commands;
mod convert;
mod events;
mod import;
mod login;
mod media;
mod sleep;
mod socket_mode;
mod write;

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt::Write as _,
    os::unix::fs::PermissionsExt as _,
    path::Path,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::Result;
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest_websocket::Message as Frame;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot},
    task::JoinSet,
};

use super::{
    Ended, Handler, SlackAdapter, State,
    backfill::{Pass, Step, next_conversation},
    common::AbortOnDrop,
    convert::{Convert, MessageJson, to_message, user_ids},
    emoji::{emoji_of, shortcode_of},
    ids::{
        is_newer, ms_to_ts, parse_remote_ref, remote_of_listed, remote_ref, thread_parent, ts_to_ms,
    },
    import::{Coverage, HistoryPage, Media, catch_up_order, people, rank},
    limiter::{Limiter, Priority},
    login::{USER_SCOPES, manifest, missing_scopes, token_with_prefix, validate},
    media::{FileJson, attachments_of, download_timeout},
    names::{ChannelJson, Directory, UserJson, display_name, mpim_title},
    pass_on,
    read_state::ReadState,
    remember, send,
    send::{newest_read, outgoing, target, within},
    session,
    session::{
        API_BASE, AccountFile, Api, AuthTest, ErrorKind, Gap, Progress, Token, error_of, form_body,
        is_auth, is_connection_error, kind_of, retry_after, slack_error,
    },
    socket,
    socket::{
        Action, Dedup, Inbox, Link, SEEN_EVENTS, Socket, SocketEnd, WAITING_MAX, Wake, ack, action,
        open, serve_socket, slept,
    },
    spawn_import, text,
    text::{escape_outgoing, plain_text},
    updates::EventJson,
};
use crate::{
    adapter::{
        AdapterContext, AdapterEvent, Command, Event, MarkRead, React, SendFile, SendText,
        drain_events, is_permanent, messages, test_context,
    },
    adapters::{
        common::{self, Commands as _, Reply, Run as _, message_id},
        contacts::Contacts,
    },
    config::{self, SlackTokens},
    model::{
        Attachment, ConnState, ConvId, ME, Member, Mention, Message, MsgKind, Network, Receipt,
    },
};

/// An HTTP/1.1 answer with a JSON body.
fn answer(status: u16, headers: &[(&str, &str)], body: &str) -> String {
    let mut text = format!(
        "HTTP/1.1 {status} Canned\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         connection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        write!(text, "{name}: {value}\r\n").unwrap();
    }
    text.push_str("\r\n");
    text.push_str(body);
    text
}

/// Serve `answers` in order, one per connection, and pass on every request (lower-cased head
/// plus body) as it arrives. The base URL ends in `/api/` like Slack's.
async fn serve(answers: Vec<String>) -> (String, mpsc::UnboundedReceiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        for answer in answers {
            let (mut socket, _) = listener.accept().await.unwrap();
            tx.send(read_request(&mut socket).await).unwrap();
            socket.write_all(answer.as_bytes()).await.unwrap();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the client can close the connection first, and the test checks the client side only"
            )]
            let _ = socket.shutdown().await;
        }
    });
    (base, rx)
}

/// One request, read up to the end of its body.
async fn read_request(socket: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = socket.read(&mut chunk).await.unwrap();
        buf.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&buf).to_lowercase();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .map_or(0, |v| v.trim().parse::<usize>().unwrap());
            if body.len() >= length || n == 0 {
                return text;
            }
        }
        assert!(n > 0, "connection closed mid-request");
    }
}

fn api(base: &str) -> Api {
    Api::new(base, "slack.acme", "xoxp-user".into(), "xapp-app".into()).unwrap()
}

const AUTH_TEST: &str = r#"{"ok":true,"url":"https://acme.slack.com/","team":"ACME",
    "user":"me","team_id":"T0123","user_id":"U0456"}"#;

fn context() -> (
    AdapterContext,
    mpsc::Receiver<AdapterEvent>,
    tempfile::TempDir,
) {
    test_context("slack.acme", Network::Slack)
}

const BOTH_TOKENS: fn(&str) -> Result<SlackTokens> = |_| {
    Ok(SlackTokens {
        user: Some("xoxp-user".into()),
        app: Some("xapp-app".into()),
    })
};

/// An HTTP/1.1 answer with any content type (files, pictures, login pages).
fn typed(status: u16, content_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status} Canned\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{body}",
        body.len()
    )
}

/// A local server that answers by path: each canned answer once, in the order given for its
/// path. A request without one gets a Slack error. The server keeps the requests (lower-cased)
/// for the asserts.
struct Routes {
    base: String,
    answers: Arc<StdMutex<Vec<(String, String)>>>,
    requests: Arc<StdMutex<Vec<String>>>,
}

impl Routes {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let answers = Arc::new(StdMutex::new(Vec::<(String, String)>::new()));
        let requests = Arc::new(StdMutex::new(Vec::new()));
        let (canned, seen) = (Arc::clone(&answers), Arc::clone(&requests));
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let request = read_request(&mut socket).await;
                let path = request.split_whitespace().nth(1).unwrap().to_owned();
                let found = {
                    let mut canned = canned.lock().unwrap();
                    let index = canned.iter().position(|(p, _)| *p == path);
                    index.map(|i| canned.remove(i).1)
                };
                let reply = found.unwrap_or_else(|| {
                    answer(200, &[], r#"{"ok":false,"error":"no_canned_answer"}"#)
                });
                seen.lock().unwrap().push(request);
                socket.write_all(reply.as_bytes()).await.unwrap();
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the client can close the connection first, and the test checks the client side only"
                )]
                let _ = socket.shutdown().await;
            }
        });
        Self {
            base,
            answers,
            requests,
        }
    }

    /// Answer the next request for `path` (`/api/<method>` or a file path) with `reply`.
    fn on(&self, path: &str, reply: String) {
        self.answers
            .lock()
            .unwrap()
            .push((path.to_lowercase(), reply));
    }

    /// An `ok` Web API answer for `method`. `BASE` in `body` becomes the server's URL.
    fn ok(&self, method: &str, body: &str) {
        self.on(
            &format!("/api/{method}"),
            answer(200, &[], &body.replace("BASE", &self.base)),
        );
    }

    fn api(&self) -> Api {
        api(&format!("{}api/", self.base))
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    /// The request lines so far (`post /api/users.list`).
    fn lines(&self) -> Vec<String> {
        self.requests()
            .iter()
            .map(|r| r.split(" http/1.1").next().unwrap().to_owned())
            .collect()
    }

    fn unanswered(&self) -> usize {
        self.answers.lock().unwrap().len()
    }
}

/// A signed-in state against `routes`.
fn state(
    routes: &Routes,
    file: AccountFile,
) -> (Arc<State>, mpsc::Receiver<AdapterEvent>, tempfile::TempDir) {
    let (ctx, rx, dir) = context();
    let adapter = SlackAdapter {
        account_file: dir.path().join("slack.json"),
        api_base: String::new(),
        credentials: BOTH_TOKENS,
    };
    let state = State::new(ctx, routes.api(), adapter, file);
    (Arc::new(state), rx, dir)
}

fn own_file() -> AccountFile {
    AccountFile {
        team_id: "T0123".into(),
        user_id: "U0456".into(),
        user: "me".into(),
        ..AccountFile::default()
    }
}

/// Alice and Bob, the channel #random, a custom emoji and an alias of a standard one.
fn directory() -> Directory {
    let names = Directory::default();
    let contacts = Contacts::default();
    for json in [
        r#"{"id":"U1","name":"alice","profile":{"display_name":"Alice","real_name":"Alice Anders"}}"#,
        r#"{"id":"U2","name":"bob","real_name":"Bob Brown","profile":{"display_name":""}}"#,
    ] {
        names.remember_user(&serde_json::from_str(json).unwrap(), &contacts);
    }
    names.remember_channel("C9", "random");
    names.remember_emoji(BTreeMap::from([
        ("shipit".to_owned(), "alias:squirrel".to_owned()),
        (
            "partyparrot".to_owned(),
            "https://emoji.slack-edge.com/T0/partyparrot/1.gif".to_owned(),
        ),
    ]));
    names
}

/// `json` as a message of `slack.acme:C1`, seen by us (`U0456`).
fn convert(names: &Directory, json: &str) -> Option<Message> {
    let m: MessageJson = serde_json::from_str(json).unwrap();
    let cx = Convert {
        account: "slack.acme",
        remote: "C1",
        me: "U0456",
        names,
    };
    to_message(&cx, &m)
}

/// A history page of plain messages at `ts` (in the order given).
fn history(ts: &[&str], has_more: bool) -> HistoryPage {
    HistoryPage {
        listed_ts: ts.iter().map(|ts| (*ts).to_owned()).collect(),
        messages: ts
            .iter()
            .map(|ts| MessageJson {
                ts: (*ts).to_owned(),
                ..MessageJson::default()
            })
            .collect(),
        has_more,
        ..HistoryPage::default()
    }
}

/// The `(title, member count, has a picture)` of every `Conversation` event, in order.
fn conversations(events: &[Event]) -> Vec<(String, Option<u32>, bool)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Conversation(c) => {
                Some((c.title.clone(), c.participants_count, c.avatar.is_some()))
            }
            _ => None,
        })
        .collect()
}

/// An attachment of `slack.acme:C1` as the store keeps it.
fn file_attachment(id: &str, mime: &str, name: &str, remote: &str) -> Attachment {
    let mut att = Attachment::new(id.into(), mime);
    att.filename = Some(name.into());
    att.remote_ref = Some(remote.into());
    att
}

/// `slack.acme:C1`, where the write tests send.
fn c1() -> ConvId {
    ConvId::new("slack.acme", "C1")
}

/// One form component decoded (`+` and `%XX`).
fn form_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                out.push(u8::from_str_radix(text.get(i + 1..i + 3).unwrap(), 16).unwrap());
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8(out).unwrap()
}

/// The form parameters of a (lower-cased) request.
fn form_of(request: &str) -> BTreeMap<String, String> {
    let body = request.split_once("\r\n\r\n").map_or("", |(_, body)| body);
    body.split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (form_decode(key), form_decode(value)))
        .collect()
}

/// The requests to `path` so far, oldest first.
fn requests_to(routes: &Routes, path: &str) -> Vec<String> {
    let line = format!("post {} ", path.to_lowercase());
    routes
        .requests()
        .into_iter()
        .filter(|r| r.starts_with(&line))
        .collect()
}

/// The form of the only request to the Web API method `method`, with the user token checked.
fn only_call(routes: &Routes, method: &str) -> BTreeMap<String, String> {
    let requests = requests_to(routes, &format!("/api/{method}"));
    assert_eq!(requests.len(), 1, "{method}: {:?}", routes.lines());
    assert!(
        requests[0].contains("authorization: bearer xoxp-user"),
        "{}",
        requests[0]
    );
    form_of(&requests[0])
}

fn failed(routes: &Routes, method: &str, code: &str) {
    routes.on(
        &format!("/api/{method}"),
        answer(200, &[], &format!(r#"{{"ok":false,"error":"{code}"}}"#)),
    );
}

const HELLO: &str = r#"{"type":"hello","num_connections":1,"debug_info":{"host":"applink-1"}}"#;

/// A scripted Socket Mode connection: the test pushes frames, and the socket keeps what the
/// loop sends.
struct FakeSocket {
    frames: mpsc::UnboundedReceiver<Result<Frame>>,
    sent: mpsc::UnboundedSender<Frame>,
}

impl Socket for FakeSocket {
    async fn recv(&mut self) -> Option<Result<Frame>> {
        self.frames.recv().await
    }

    fn send(&mut self, frame: Frame) -> impl Future<Output = Result<()>> {
        let sent = self.sent.send(frame);
        std::future::ready(sent.map_err(|_gone| anyhow::anyhow!("socket gone")))
    }
}

/// The test's end of a [`FakeSocket`]. A drop closes the connection.
struct Remote {
    frames: mpsc::UnboundedSender<Result<Frame>>,
    sent: mpsc::UnboundedReceiver<Frame>,
}

impl Remote {
    fn push(&self, text: &str) {
        self.frames.send(Ok(Frame::Text(text.to_owned()))).unwrap();
    }

    /// Everything sent so far.
    fn sent(&mut self) -> Vec<Frame> {
        std::iter::from_fn(|| self.sent.try_recv().ok()).collect()
    }

    /// The text frames sent so far: the acks.
    fn texts(&mut self) -> Vec<String> {
        self.sent()
            .into_iter()
            .filter_map(|f| match f {
                Frame::Text(text) => Some(text),
                _ => None,
            })
            .collect()
    }
}

fn fake_socket() -> (FakeSocket, Remote) {
    let (frames_tx, frames) = mpsc::unbounded_channel();
    let (sent, sent_rx) = mpsc::unbounded_channel();
    (
        FakeSocket { frames, sent },
        Remote {
            frames: frames_tx,
            sent: sent_rx,
        },
    )
}

/// Hands out its connections (or failures) in order. With none left, the network is down.
#[derive(Default)]
struct FakeLink {
    sockets: StdMutex<VecDeque<Result<FakeSocket>>>,
    connects: AtomicUsize,
    paced: AtomicUsize,
    /// How far the wall clock runs ahead of the real one: a sleep of the Mac.
    asleep: StdMutex<Duration>,
}

impl FakeLink {
    fn with(sockets: Vec<Result<FakeSocket>>) -> Self {
        Self {
            sockets: StdMutex::new(sockets.into()),
            ..Self::default()
        }
    }

    /// The Mac sleeps for `span`: the wall clock jumps, the monotonic clock does not.
    fn sleep(&self, span: Duration) {
        *self.asleep.lock().unwrap() += span;
    }

    fn connects(&self) -> usize {
        self.connects.load(Ordering::SeqCst)
    }

    /// How often the loop waited for the rate limit before connecting.
    fn paced(&self) -> usize {
        self.paced.load(Ordering::SeqCst)
    }
}

impl Link for FakeLink {
    type Socket = FakeSocket;

    fn pace(&self) -> impl Future<Output = ()> {
        self.paced.fetch_add(1, Ordering::SeqCst);
        std::future::ready(())
    }

    fn connect(&self) -> impl Future<Output = Result<FakeSocket>> {
        self.connects.fetch_add(1, Ordering::SeqCst);
        let next = self.sockets.lock().unwrap().pop_front();
        std::future::ready(next.unwrap_or_else(|| Err(anyhow::anyhow!("network down"))))
    }

    fn wall_clock(&self) -> std::time::SystemTime {
        std::time::SystemTime::now() + *self.asleep.lock().unwrap()
    }
}

/// An `events_api` envelope around `event`.
fn envelope(id: &str, event_id: &str, event: &str) -> String {
    format!(
        r#"{{"envelope_id":"{id}","type":"events_api","accepts_response_payload":false,
            "retry_attempt":0,"retry_reason":"","payload":{{"type":"event_callback",
            "team_id":"T0123","event_id":"{event_id}","event_time":1712345900,"event":{event}}}}}"#
    )
}

fn event(json: &str) -> EventJson {
    serde_json::from_str(json).unwrap()
}

/// A message event of `channel` from `user`.
fn message_event(channel: &str, user: &str, text: &str, ts: &str) -> String {
    format!(
        r#"{{"type":"message","channel":"{channel}","user":"{user}","text":"{text}","ts":"{ts}",
            "event_ts":"{ts}","channel_type":"channel"}}"#
    )
}

/// Events until `done` says enough (a ceiling of a minute, virtual time in paused tests).
async fn events_until(
    rx: &mut mpsc::Receiver<AdapterEvent>,
    done: impl Fn(&[Event]) -> bool,
) -> Vec<Event> {
    let mut events = Vec::new();
    tokio::time::timeout(Duration::from_secs(60), async {
        while !done(&events) {
            events.push(rx.recv().await.unwrap().event);
        }
    })
    .await
    .unwrap_or_else(|_| panic!("too few events: {events:?}"));
    events
}

fn count_connected(events: &[Event]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, Event::State(ConnState::Connected)))
        .count()
}

/// A signed-in state with `channels` imported already.
fn live_state(
    routes: &Routes,
    channels: &[&str],
) -> (Arc<State>, mpsc::Receiver<AdapterEvent>, tempfile::TempDir) {
    let (state, rx, dir) = state(routes, own_file());
    for channel in channels {
        state.known.lock().unwrap().insert((*channel).to_owned());
        state
            .file
            .lock()
            .unwrap()
            .conversations
            .insert((*channel).to_owned(), Progress::default());
    }
    (state, rx, dir)
}

/// `channels` complete up to now with a connection up: live events carry on from there.
fn follow(state: &State, channels: &[&str]) {
    let mut coverage = state.coverage.lock().unwrap();
    if coverage.link().is_none() {
        coverage.connected();
    }
    let link = coverage.link();
    for channel in channels {
        coverage.covered(channel, link);
    }
}

/// A command handler over `state`, as `session` builds it.
fn handler_of(state: &Arc<State>) -> Handler {
    Handler {
        state: Arc::clone(state),
        poll: None,
        transfers: JoinSet::new(),
    }
}

/// The log lines at `debug` and above, for the thread of the test, while the guard lives.
fn capture_logs() -> (tracing::subscriber::DefaultGuard, LogSink) {
    let sink = LogSink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .without_time()
        .finish();
    (tracing::subscriber::set_default(subscriber), sink)
}

#[derive(Clone, Default)]
struct LogSink(Arc<StdMutex<Vec<u8>>>);

impl LogSink {
    /// The lines with `needle` since the last call. The sink is empty after it.
    fn take(&self, needle: &str) -> Vec<String> {
        let bytes = std::mem::take(&mut *self.0.lock().unwrap());
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .filter(|line| line.contains(needle))
            .map(str::to_owned)
            .collect()
    }
}

impl std::io::Write for LogSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
