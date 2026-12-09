//! Headless render tests (the whole UI drawn into a `TestBackend` at many sizes, plus insta
//! snapshots) and action tests against a fake daemon. This module holds the fixtures and the
//! helpers that the topic modules share.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use jiff::tz::TimeZone;
use ratatui::{Terminal, backend::TestBackend};
use tokio::sync::mpsc::UnboundedReceiver;

use super::{
    App, ComposerMode, Focus, actions,
    app::{Ask, CommandLine, HISTORY_PAGE, SEARCH_LIMIT, Search},
    compose,
    events::{handle_msg, handle_push},
    images::ImageCache,
    keys::handle_key,
    tasks::{Msg, Page, Responder, Tasks, Unsent},
    ui,
};
use crate::{
    config::{Config, Notifications},
    ipc::{AccountPush, NetworkDelete, Push, Pushed, Request, Response},
    model::{
        Account, Attachment, ConnState, ConvKind, Conversation, Delivery, Message, MsgKind,
        Network, Reaction, SearchScope, fixtures, now_ms,
    },
    paths::Paths,
};
use tuilibr::{pictures::kitty::KittyBackend, terminal::start::Start};

use super::frame::{self, CellSize};

/// The cell of the Kitty terminal of the tests: 10 x 20 px.
const TEST_CELL: CellSize = CellSize {
    width: 10,
    height: 20,
};

mod answers;
mod attachments;
mod basics;
mod chat_actions;
mod commands;
mod drafts;
mod event_loop;
mod events;
mod keys;
mod late_answers;
mod layout;
mod mentions;
mod navigation;
mod pictures;
mod record;
mod render;
mod search;
mod tabs;

/// The test side of a fake daemon: what the UI asked, and the channel its answers come back on.
struct Fake {
    sent: Arc<Mutex<Vec<Request>>>,
    rx: UnboundedReceiver<Msg>,
}

impl Fake {
    /// Requests seen so far, oldest first.
    fn requests(&self) -> Vec<Request> {
        self.sent.lock().unwrap().clone()
    }

    /// Collect results until the fake is quiet for a moment, and apply each to `app`.
    async fn settle(&mut self, app: &mut App) -> usize {
        let mut n = 0;
        while let Ok(Some(msg)) =
            tokio::time::timeout(Duration::from_millis(20), self.rx.recv()).await
        {
            handle_msg(app, msg);
            n += 1;
        }
        n
    }

    /// `settle` until `done` holds, for a result that a blocking job sends after the last
    /// answer (the gallery folder): on a busy machine, the job takes longer than the quiet time.
    async fn settle_until(&mut self, app: &mut App, done: impl Fn(&App) -> bool) {
        self.settle(app).await;
        while !done(app) {
            let msg = tokio::time::timeout(Duration::from_secs(5), self.rx.recv())
                .await
                .expect("the awaited result comes within 5 s")
                .unwrap();
            handle_msg(app, msg);
            self.settle(app).await;
        }
    }
}

/// A fake loan of the terminal: `run` says whether the child runs, and the loan then fails with
/// `error`. The event loop tests start no child.
struct FailedLoan {
    run: bool,
    error: &'static str,
}

/// The loan of the event loop tests: no picker and no editor runs.
const NO_LOAN: FailedLoan = FailedLoan {
    run: false,
    error: "no terminal in tests",
};

impl<B: ratatui::backend::Backend> super::Lend<B> for FailedLoan {
    fn lend<T>(
        &mut self,
        _: &mut Terminal<B>,
        run: impl FnOnce() -> T,
    ) -> std::result::Result<T, tuilibr::terminal::LendError<T>> {
        Err(tuilibr::terminal::LendError {
            error: std::io::Error::other(self.error),
            value: self.run.then(run),
        })
    }
}

/// A `Tasks` whose daemon is `answer`, recording every request.
fn fake_tasks(
    answer: impl Fn(&Request) -> Result<Response> + Send + Sync + 'static,
) -> (Tasks, Fake) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&sent);
    let responder: Responder = Arc::new(move |req| {
        let resp = answer(&req);
        log.lock().unwrap().push(req);
        Box::pin(std::future::ready(resp))
    });
    let (tasks, rx) = Tasks::new(responder);
    (tasks, Fake { sent, rx })
}

pub(super) fn fixture() -> (tempfile::TempDir, App) {
    fixture_with(Tasks::detached())
}

/// The fixture wired to a fake daemon (`fake_tasks`).
fn fixture_with_fake(
    answer: impl Fn(&Request) -> Result<Response> + Send + Sync + 'static,
) -> (tempfile::TempDir, App, Fake) {
    let (tasks, fake) = fake_tasks(answer);
    let (dir, app) = fixture_with(tasks);
    (dir, app, fake)
}

fn fixture_with(tasks: Tasks) -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths {
        config_dir: dir.path().join("config"),
        data_dir: dir.path().join("data"),
        cache_dir: dir.path().join("cache"),
        downloads_dir: dir.path().join("downloads"),
    };
    let images = ImageCache::new(Start::for_kitty(TEST_CELL), tasks.sender());
    // Never a real notification from a test: `notify::show` is not compiled in tests, and
    // `events::on_message` records the notification in `Notified::shown` instead.
    // The minimal layout keeps the snapshots short. `layout.rs` tests the maximal one.
    let cfg = Config {
        layout: frame::Layout::Minimal,
        ..Config::default()
    };
    let mut app = App::new(paths, cfg, TimeZone::UTC, images, tasks);
    app.now = || timestamp("2023-11-16T22:13:00Z");
    app.daemon_linked = true;
    app.accounts = vec![
        Account {
            id: "signal".into(),
            network: Network::Signal,
            label: "signal".into(),
            state: ConnState::Connected,
        },
        Account {
            id: "imessage".into(),
            network: Network::Imessage,
            label: "imessage".into(),
            state: ConnState::Error("boom".into()),
        },
    ];
    let conv = |id: &str, net, kind, title: &str, unread| Conversation {
        participants: fixtures::members(&["a", "b"]),
        last_activity: 1_700_000_000_000,
        unread,
        can_send: kind == ConvKind::Dm,
        ..Conversation::new(id.parse().unwrap(), net, kind, title)
    };
    app.convs = vec![
        conv(
            "signal:alice",
            Network::Signal,
            ConvKind::Dm,
            "Alice Example",
            3,
        ),
        conv(
            "imessage:chat1",
            Network::Imessage,
            ConvKind::Group,
            "Family",
            0,
        ),
        conv(
            "signal:g:abcd",
            Network::Signal,
            ConvKind::Group,
            "Very long group name that does not fit anywhere at all",
            12,
        ),
    ];
    app.open = Some("signal:alice".parse().unwrap());
    let base = 1_700_000_000_000i64;
    let m = |id: &str, ts: i64, from_me: bool, body: &str| {
        let mut m = fixtures::message(id, "signal:alice", ts, from_me, body);
        if from_me {
            m.delivery = Delivery::Read;
        }
        m
    };
    let mut long = m(
        "m1",
        base,
        false,
        "hello there, this is a rather long line of text that must wrap around the timeline width several times to exercise the wrapping code path properly",
    );
    long.reactions.push(Reaction {
        emoji: "❤️".into(),
        sender: "me".into(),
        sender_id: "me".into(),
        ts: base,
    });
    let mut reply = m("m2", base + 86_400_000, true, "reply with\nmultiple\nlines");
    reply.reply_to = Some("m1".into());
    reply.edited_at = Some(base + 1);
    let mut file = m("m3", base + 86_400_000 + 1000, false, "");
    file.kind = MsgKind::Media;
    file.attachments.push(Attachment {
        size: Some(123_456),
        filename: Some("invoice.pdf".into()),
        remote_ref: Some("x".into()),
        ..Attachment::new("m3:a0".into(), "application/pdf")
    });
    let mut img = m("m4", base + 86_400_000 + 2000, false, "look");
    img.attachments.push(Attachment {
        size: Some(10),
        filename: Some("missing.png".into()),
        width: Some(100),
        height: Some(50),
        local_path: Some(dir.path().join("does-not-exist.png")),
        ..Attachment::new("m4:a0".into(), "image/png")
    });
    let mut sys = m("m5", base + 2 * 86_400_000, false, "renamed the group");
    sys.kind = MsgKind::System;
    let mut del = m("m6", base + 2 * 86_400_000 + 5, true, "");
    del.kind = MsgKind::Deleted;
    del.delivery = Delivery::Failed("nope".into());
    app.timeline.messages = vec![long, reply, file, img, sys, del];
    app.timeline.cursor = 5;
    (dir, app)
}

/// The instant of an RFC 3339 `text`, for a pinned clock.
fn timestamp(text: &str) -> jiff::Timestamp {
    text.parse().unwrap()
}

/// The text of one frame of `w` x `h` cells, one line per row.
fn render(app: &mut App, w: u16, h: u16) -> String {
    let buffer = frame::buffer::drawn(w, h, |f| ui::draw(f, app));
    frame::buffer::text(&buffer)
}

/// A chat with a message: the list hides Signal contacts without any (`is_empty_contact`).
fn with_activity(mut c: Conversation) -> Conversation {
    c.last_activity = 1;
    c
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

/// A conversation id from the fixture.
fn conv(id: &str) -> crate::model::ConvId {
    id.parse().unwrap()
}

/// The daemon's reply for a chat without stored messages.
fn empty_page() -> Response {
    Response::Messages {
        messages: Vec::new(),
        more: false,
    }
}

/// A fake that answers history with `page` and everything else with `Ok`.
fn history_fake(page: Vec<Message>) -> impl Fn(&Request) -> Result<Response> {
    move |req| match req {
        Request::History { .. } => Ok(Response::Messages {
            messages: page.clone(),
            more: page.len() >= HISTORY_PAGE as usize,
        }),
        _ => Ok(Response::Ok),
    }
}

fn press(app: &mut App, keys: &str) {
    for c in keys.chars() {
        handle_key(app, key(KeyCode::Char(c)));
    }
}

/// The ids of the loaded messages, oldest first.
fn ids(app: &App) -> Vec<&str> {
    app.timeline
        .messages
        .iter()
        .map(|m| m.id.as_str())
        .collect()
}

/// A loop index as the timestamp of a test row.
fn index_ts(i: usize) -> i64 {
    i64::try_from(i).unwrap()
}

/// A history page for `conv` with `n` messages, oldest first.
fn page_of(conv: &str, n: usize) -> Vec<Message> {
    (0..n)
        .map(|i| fixtures::message(&format!("p{i}"), conv, 100 + index_ts(i), false, "x"))
        .collect()
}

/// One push from the daemon, a batch of one as the event loop applies it.
fn daemon_push(app: &mut App, account: &str, push: Push) {
    handle_push(
        app,
        Pushed::Account(AccountPush {
            account: account.into(),
            push,
        }),
    );
    super::events::after_pushes(app);
}

/// A small picture on disk.
fn png(dir: &std::path::Path, name: &str, w: u32, h: u32) -> std::path::PathBuf {
    let path = dir.join(name);
    image::RgbImage::from_pixel(w, h, image::Rgb(PNG_COLOR.into()))
        .save(&path)
        .unwrap();
    path
}

/// A daemon answering hello with `build`, the fixture's lists, an empty history, `Ok`
/// otherwise. `Shutdown` stops it. It logs every request.
struct SocketDaemon {
    /// `None`: not a daemon at all, every request fails.
    build: Option<String>,
    bcast: tokio::sync::broadcast::Sender<Pushed>,
    seen: Arc<Mutex<Vec<Request>>>,
    stop: Arc<tokio::sync::watch::Sender<bool>>,
}

impl crate::ipc::server::Handler for SocketDaemon {
    fn handle(
        &self,
        req: Request,
    ) -> std::pin::Pin<Box<dyn Future<Output = Response> + Send + '_>> {
        self.seen.lock().unwrap().push(req.clone());
        Box::pin(async move {
            let Some(build) = self.build.clone() else {
                return Response::Error("who are you?".into());
            };
            match req {
                Request::Hello => Response::Hello {
                    protocol: crate::ipc::PROTOCOL_VERSION,
                    version: "test".into(),
                    build,
                    pid: 1,
                },
                Request::Accounts => Response::Accounts(Vec::new()),
                Request::Conversations => {
                    Response::Conversations(vec![with_activity(fixtures::conv("signal:alice"))])
                }
                Request::History { .. } => empty_page(),
                Request::Shutdown => {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the fake daemon can end first, and then nothing needs the stop"
                    )]
                    let _ = self.stop.send(true);
                    Response::Ok
                }
                _ => Response::Ok,
            }
        })
    }

    fn subscribe(&self) -> tokio::sync::broadcast::Receiver<Pushed> {
        self.bcast.subscribe()
    }
}

/// A running `SocketDaemon` at `paths.socket()`.
struct Running {
    bcast: tokio::sync::broadcast::Sender<Pushed>,
    seen: Arc<Mutex<Vec<Request>>>,
    stop: Arc<tokio::sync::watch::Sender<bool>>,
}

impl Running {
    /// A daemon of this very build.
    fn start(paths: &Paths) -> Self {
        Self::start_build(paths, Some(crate::ipc::build_id()))
    }

    fn start_build(paths: &Paths, build: Option<String>) -> Self {
        use interprocess::local_socket::traits::tokio::Listener as _;
        let mut listener = crate::ipc::server::bind(&paths.socket()).unwrap();
        // A stopped daemon leaves its socket file behind: a successor can own it by then.
        listener.do_not_reclaim_name_on_drop();
        let (bcast, _) = tokio::sync::broadcast::channel(16);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (stop, rx) = tokio::sync::watch::channel(false);
        let stop = Arc::new(stop);
        let handler = Arc::new(SocketDaemon {
            build,
            bcast: bcast.clone(),
            seen: Arc::clone(&seen),
            stop: Arc::clone(&stop),
        });
        tokio::spawn(crate::ipc::server::serve(listener, handler, rx));
        Self { bcast, seen, stop }
    }

    fn seen(&self) -> Vec<Request> {
        self.seen.lock().unwrap().clone()
    }

    /// Wait (five seconds at most) until the daemon was asked for the conversation list.
    async fn asked_for_conversations(&self) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !self
                .seen()
                .iter()
                .any(|r| matches!(r, Request::Conversations))
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
}

/// The rendered buffer, for tests that look at colours.
fn render_buffer(app: &mut App, w: u16, h: u16) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    terminal.backend().buffer().clone()
}

/// The colour that `png` paints its pictures with.
const PNG_COLOR: (u8, u8, u8) = (200, 30, 30);

/// The colours of the visible pixels of the pictures that the last render placed on cells in
/// `area`, without repeats. The rest of the UI draws no pictures.
fn picture_colors(app: &App, area: ratatui::layout::Rect) -> Vec<(u8, u8, u8)> {
    let mut colors: Vec<(u8, u8, u8)> = app
        .images
        .placed()
        .iter()
        .filter(|placed| placed.cells.intersects(area))
        .flat_map(|placed| {
            placed
                .pixels
                .pixels()
                .filter(|pixel| pixel.0[3] > 0)
                .map(|pixel| (pixel.0[0], pixel.0[1], pixel.0[2]))
                .collect::<Vec<_>>()
        })
        .collect();
    colors.sort_unstable();
    colors.dedup();
    colors
}

/// `picture_colors` after a render of `w` x `h`.
fn picture_colors_after(
    app: &mut App,
    w: u16,
    h: u16,
    area: ratatui::layout::Rect,
) -> Vec<(u8, u8, u8)> {
    render_buffer(app, w, h);
    picture_colors(app, area)
}

/// Where `tab` was drawn by the last render.
fn tab_rect(app: &App, tab: Option<Network>) -> ratatui::layout::Rect {
    app.hits
        .tabs
        .iter()
        .find(|(_, t)| *t == tab)
        .map(|(r, _)| *r)
        .expect("tab drawn")
}

fn account(id: &str, network: Network, state: ConnState) -> Account {
    Account {
        id: id.into(),
        network,
        label: id.into(),
        state,
    }
}

/// A mouse event at (column, row), through the event loop's handler.
fn mouse(app: &mut App, kind: MouseEventKind, (column, row): (u16, u16)) {
    super::on_terminal_event(
        app,
        crossterm::event::Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }),
    );
}

const LEFT: MouseEventKind = MouseEventKind::Down(MouseButton::Left);

/// An open search with one hit in the Family chat.
fn searching(app: &mut App) {
    app.focus = Focus::Search;
    app.search = Some(Search {
        query: "x".into(),
        results: vec![
            fixtures::message("signal:alice:m1", "signal:alice", 0, false, "x"),
            fixtures::message("imessage:chat1:9", "imessage:chat1", 0, false, "x"),
        ],
        sel: 0,
        editing: false,
        asked: None,
        scope: SearchScope::All,
    });
}

/// The titles `query` finds among `convs`, best first.
fn found<'a>(convs: &'a [Conversation], query: &str) -> Vec<&'a str> {
    super::find::ranked(convs, query)
        .into_iter()
        .map(|c| c.title.as_str())
        .collect()
}

/// The titles the list shows now.
fn listed(app: &App) -> Vec<&str> {
    app.sidebar_items()
        .iter()
        .map(|c| c.title.as_str())
        .collect()
}

/// The fixture against a fake daemon, the composer's draft belonging to the open chat (Alice).
/// Family and the group hold drafts of their own.
fn drafting() -> (tempfile::TempDir, App, Fake) {
    let (dir, mut app, fake) = fixture_with_fake(history_fake(Vec::new()));
    app.drafts.conv = app.open.clone();
    app.convs[1].draft = Some(crate::model::Draft::of("for the family", Some("m1")));
    app.convs[2].draft = Some(crate::model::Draft::of("for the group", None));
    (dir, app, fake)
}

/// Every `SetDraft` the fake daemon saw, as (chat, body, reply target).
fn saved_drafts(fake: &Fake) -> Vec<(String, String, Option<String>)> {
    fake.requests()
        .into_iter()
        .filter_map(|r| match r {
            Request::SetDraft {
                conv,
                body,
                reply_to,
            } => Some((conv.to_string(), body, reply_to)),
            _ => None,
        })
        .collect()
}

fn composer_state(app: &App) -> (&str, Option<&str>, usize) {
    (
        app.composer.field.text(),
        app.composer.reply_to.as_deref(),
        app.composer.field.cursor(),
    )
}

/// The daemon's pushes for a merge of Alice's chat into `signal:alice-pn`: the merged row
/// (carrying `draft`), then the merge.
fn merge_alice(app: &mut App, draft: Option<crate::model::Draft>) {
    let mut row = app.convs[0].clone();
    row.id = conv("signal:alice-pn");
    row.draft = draft;
    daemon_push(app, "signal", Push::Conversation(row));
    daemon_push(
        app,
        "signal",
        Push::ConversationMerged {
            from: conv("signal:alice"),
            into: conv("signal:alice-pn"),
        },
    );
}

/// `:`, the text and enter.
fn command(app: &mut App, text: &str) {
    press(app, ":");
    press(app, text);
    handle_key(app, key(KeyCode::Enter));
}

/// A poll in the open chat: three options, Anna, Ben and we voted (we picked Tacos).
fn poll_message(id: &str, allow_multiple: bool, closed: bool) -> Message {
    use crate::model::{Author, Poll, PollVote};
    let mut m = fixtures::message(id, "signal:alice", 1_700_000_300_000, false, "Lunch where?");
    m.kind = MsgKind::Poll;
    let mut poll = Poll::new(
        vec!["Pizza".into(), "Sushi".into(), "Tacos".into()],
        allow_multiple,
    );
    let second = if allow_multiple { vec![0, 2] } else { vec![2] };
    poll.record(PollVote::new(
        Author::of(false, "Anna", "anna"),
        vec![0],
        1,
        1,
    ));
    poll.record(PollVote::new(Author::of(false, "Ben", "ben"), second, 1, 2));
    poll.record(PollVote::new(Author::Me, vec![2], 1, 3));
    poll.closed = closed;
    m.poll = Some(poll);
    m
}
