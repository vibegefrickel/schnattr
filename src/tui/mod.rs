//! The terminal UI: a thin client of the daemon. It renders what the daemon pushes and sends
//! requests back. It never computes state of its own (unread counts, delivery, read markers).
//! See AGENTS.md, Layout, for the modules.

mod actions;
mod app;
mod attach;
mod backend;
mod command;
mod compose;
mod drafts;
mod editor;
mod events;
mod find;
mod format;
pub(crate) use tuilibr::frame;
mod images;
mod keys;
mod mention;
mod notify;
mod start;
mod tasks;
#[cfg(test)]
mod tests;
mod ui;
mod voice;

use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context as _, Result};
use crossterm::event::{Event as CEvent, KeyEventKind};
use ratatui::backend::CrosstermBackend;
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::mpsc,
};

use crate::{
    config::Config,
    ipc::{Pushed, Request, Response, client::Client},
    paths::Paths,
};
use tuilibr::{
    pictures::kitty::{Loops, protocol, query::LateAnswers},
    terminal::{
        LendError, Modes, ReaderPause, Session,
        answers::Filtered,
        spawn_filtered_reader,
        start::{Start, StartOptions, query as query_terminal},
        synchronized,
    },
    time::MinuteClock,
};

pub(crate) use app::{App, ComposerMode, Focus};
use backend::PictureOutput;
use images::{ImageCache, Motion};
use start::ensure_daemon;
pub(crate) use start::{NewerDaemon, restart_for_cli, start_for_cli, stop_for_move};
use tasks::Tasks;

/// What a loan of the terminal to the picker gives back. The result of the picker stays also after
/// a failed take-back of the terminal (`LendError::value`), so the picked files stay.
type Lent = std::result::Result<Picked, LendError<Picked>>;

/// The paths that the picker gave, or why it gave none.
type Picked = std::result::Result<Vec<std::path::PathBuf>, tuilibr::programs::picker::PickError>;

/// A loan of the terminal to a child program: the picker or the editor. One method for each
/// result type, so that the picker and the editor share one loan.
trait Lend<B: ratatui::backend::Backend> {
    /// Runs `run` while the child owns the terminal, and keeps its result after a failed take-back.
    fn lend<T>(
        &mut self,
        terminal: &mut ratatui::Terminal<B>,
        run: impl FnOnce() -> T,
    ) -> std::result::Result<T, LendError<T>>;
}

/// The loan in the run: the session lets go of the terminal and the reader pauses.
struct SessionLend<'a> {
    session: &'a mut Session,
    pause: &'a ReaderPause,
}

impl<B: ratatui::backend::Backend> Lend<B> for SessionLend<'_> {
    fn lend<T>(
        &mut self,
        terminal: &mut ratatui::Terminal<B>,
        run: impl FnOnce() -> T,
    ) -> std::result::Result<T, LendError<T>> {
        self.session.lend_keeping(terminal, Some(self.pause), run)
    }
}

/// The loop wakes this often to expire status lines and flush a debounced sidebar open.
const TICK: Duration = Duration::from_millis(100);
/// The kitty keyboard protocol, so that shift+enter differs from enter. A terminal without the
/// protocol ignores the request.
const KEYBOARD_FLAGS: crossterm::event::KeyboardEnhancementFlags =
    crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES;
/// The modes of the terminal for the run: the mouse, the focus reports, a paste as one event
/// and the keyboard protocol. The panic hook and the picker use the same value.
const MODES: Modes = Modes {
    mouse: true,
    focus_reports: true,
    bracketed_paste: true,
    keyboard_enhancement: Some(KEYBOARD_FLAGS),
};

pub(crate) fn run(paths: Paths, cfg: Config) -> Result<()> {
    let zone = jiff::tz::TimeZone::system();
    let rt = tokio::runtime::Runtime::new()?;
    let (tasks, msg_rx) = Tasks::unconnected();

    // A panic of the UI thread gives the terminal back before its message. A worker that panics
    // (a picture decode) goes to the log, so nothing prints onto the screen while the UI goes on.
    tuilibr::terminal::install_panic_hook_with(MODES, |info| {
        tracing::error!(%info, "A worker thread panicked.");
    });
    let mut session = Session::enter(MODES)?;
    // The wrapped backend writes the trailing cells of a wide emoji first (see `backend`).
    let mut terminal =
        ratatui::Terminal::new(backend::WideCells(CrosstermBackend::new(std::io::stdout())))?;
    // The start query reads the tty itself, so it runs before the reader of the keys starts.
    let start = query_start();
    let owed_answers = start.owed;
    let images = ImageCache::new(start, tasks.sender());

    let connect = connect_first(paths.clone());
    let picker = attach::picker_command(&cfg.attach_picker);
    let mut app = App::new(paths, cfg, zone, images, tasks);
    app.composer.picker = picker;
    app.notifier =
        crate::macos::binary_on_path("terminal-notifier", std::env::var_os("PATH").as_deref());
    app.focus_on_open = true;
    app.voice.ffmpeg = crate::macos::ffmpeg();
    let motion = Motion::find(app.voice.ffmpeg.clone(), app.paths.loops_dir());
    if motion.tools.is_none() {
        tracing::info!(
            "No ffmpeg or ffprobe on the PATH, so videos show as cards and only stickers loop."
        );
    }
    app.images.set_motion(Some(motion));
    // The picker and the editor hold the reader while they own the terminal.
    let pause = Arc::new(ReaderPause::default());
    let reader_pause = Arc::clone(&pause);
    let result = rt.block_on(event_loop(
        &mut terminal,
        connect,
        msg_rx,
        app,
        move || read_terminal_events(owed_answers, reader_pause),
        SessionLend {
            session: &mut session,
            pause: &pause,
        },
    ));
    // The event loop deleted the pictures at its end, so the terminal can go back.
    if let Err(e) = session.restore() {
        tracing::debug!("terminal restore: {e:#}");
    }
    result
}

/// The variable that fixes the transfer medium of the pictures: `direct`, `png` or `file`.
const TRANSFER_OVERRIDE: &str = "SCHNATTR_KITTY_TRANSFER";

/// The answers of the terminal at the start: the cell size, whether it shows the pictures, and
/// the transfer medium that the probe picked. The query reads the tty itself, in raw mode. A
/// terminal without the Kitty graphics protocol gets its notice from `ImageCache::new`.
fn query_start() -> Start {
    let fixed = std::env::var(TRANSFER_OVERRIDE).ok();
    let start = query_terminal(StartOptions {
        transfer_override: fixed.as_deref(),
        loops: Some(Loops::Ticks),
        ssh: protocol::is_ssh(),
    });
    if start.owed != LateAnswers::default() {
        tracing::debug!(owed = ?start.owed, "The terminal owes answers of the start query.");
    }
    if start.shows_pictures() {
        tracing::info!(
            "Pictures go to the terminal as {}.",
            protocol::describe(start.backend.transfer())
        );
    }
    start
}

/// Everything the UI shows comes from the daemon. The answers come back as task results, so the
/// first frame draws at once, also while the daemon starts or migrates its store.
fn start_load(app: &mut App) {
    show_connecting(app);
    actions::reload_accounts(app);
    app.reopen_after_reload = true;
    actions::reload_conversations(app);
}

/// The start-up state until the first conversation list: no notifications, the connecting line.
fn show_connecting(app: &mut App) {
    app.loading = true;
    app.status.notice(events::CONNECTING);
}

/// A quit or a failure while the first connect runs waits for it. A connect that already asked
/// an older daemon to stop then also starts the new one. `start.rs` limits each of its waits.
/// A terminal that fails a read or a write (a closed tab) ends the loop, but the connect ends
/// first and the typed drafts still reach the daemon, as after `q`.
async fn fail_saving(
    app: &mut App,
    link: &Link,
    first: tokio::task::JoinHandle<Result<Connection>>,
    e: anyhow::Error,
) -> anyhow::Error {
    if link.client.is_none() {
        finish_connect(first).await;
    }
    drafts::save_before_quit(app).await;
    e
}

async fn finish_connect(first: tokio::task::JoinHandle<Result<Connection>>) {
    match first.await {
        // The connection goes. The daemon runs on, as after each quit.
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::info!("The connect after the quit failed: {e:#}"),
        Err(e) => tracing::warn!("The connect task failed: {e}"),
    }
}

/// A daemon connection that receives pushes.
struct Connection {
    client: Client,
    pushes: mpsc::Receiver<Pushed>,
}

/// A new daemon connection with the accounts and the conversations.
struct Reconnected {
    connection: Connection,
    accounts: Response,
    convs: Response,
}

/// A connection that receives pushes: the daemon sends them only after `Subscribe`.
async fn subscribed(mut client: Client) -> Result<Connection> {
    let pushes = client.take_pushes().context("push channel")?;
    client.request(Request::Subscribe).await?;
    Ok(Connection { client, pushes })
}

/// The first connection of the TUI. It runs in a task of the event loop, so the first frame
/// draws while a daemon starts or migrates its store.
async fn connect_first(paths: Paths) -> Result<Connection> {
    subscribed(connect_at_start(&paths).await?).await
}

/// Connect to the daemon again (start one if needed), subscribe and fetch the state. It runs in
/// a task, because the connect can wait for a daemon that starts slowly.
async fn reconnect(paths: &Paths) -> Result<Reconnected> {
    let connection = subscribed(ensure_daemon(paths).await?).await?;
    let accounts = connection.client.request(Request::Accounts).await?;
    let convs = connection.client.request(Request::Conversations).await?;
    Ok(Reconnected {
        connection,
        accounts,
        convs,
    })
}

/// The daemon side of the event loop. The push reader lives as long as its client, so the loop
/// keeps the client next to the responder of `App::tasks`.
struct Link {
    /// `None` until the first connect answers.
    client: Option<Arc<Client>>,
    pushes: mpsc::Receiver<Pushed>,
    /// The pushes ended: the tick reconnects.
    disconnected: bool,
}

impl Link {
    /// No connection yet. Nothing reads the closed placeholder channel without a client.
    fn connecting() -> Self {
        let (_, pushes) = mpsc::channel(1);
        Self {
            client: None,
            pushes,
            disconnected: false,
        }
    }

    /// Whether pushes can come: a client exists and its pushes did not end.
    const fn receives(&self) -> bool {
        self.client.is_some() && !self.disconnected
    }

    /// Requests go to `connection` from now on. The old client goes after its replacement.
    fn install(&mut self, app: &mut App, connection: Connection) {
        let client = Arc::new(connection.client);
        app.tasks
            .set_responder(tasks::client_responder(Arc::clone(&client)));
        self.pushes = connection.pushes;
        self.client = Some(client);
        self.disconnected = false;
        app.daemon_linked = true;
    }
}

/// A reconnect that failed: the next tick tries again, unless a newer daemon runs. That one
/// stays, and an alert asks for a restart of the TUI. Each failed request shows it again.
fn reconnect_failed(app: &mut App, e: &anyhow::Error) {
    if e.is::<NewerDaemon>() {
        app.tasks.mark_newer_daemon();
        app.status.alert(e.to_string());
        return;
    }
    app.status.text = format!("The daemon is unreachable. {e:#}");
}

/// The first connection of `run`. A newer daemon at start-up means that this binary is the old
/// one. A restart of the same file finds the same daemon, so the text names the way out.
async fn connect_at_start(paths: &Paths) -> Result<Client> {
    ensure_daemon(paths).await.map_err(|e| {
        if e.is::<NewerDaemon>() {
            anyhow::anyhow!(
                "This schnattr is older than the daemon that runs. Start the newer schnattr, or \
                 run `schnattr daemon restart` to use this one."
            )
        } else {
            e
        }
    })
}

/// Apply the answers of a reconnect: replace the accounts and the conversations. Then fetch the
/// open chat again (or open the first one).
fn apply_load(app: &mut App, accounts: Response, convs: Response) {
    if let Response::Accounts(a) = accounts {
        // An account that failed before this TUI connected (no Full Disk Access) still says why.
        // The states that the old daemon pushed must not go over the list of the new one.
        app.states_during_reload = None;
        events::apply_accounts(app, a);
    }
    if let Response::Conversations(c) = convs {
        app.loading = false;
        app.update_convs(|old| *old = c);
    }
    actions::after_reload(app, true);
}

/// A terminal event before the first connection: nothing is loaded, so `q` and ctrl+c quit, and
/// every other key shows the connecting line again.
fn on_terminal_event_while_connecting(app: &mut App, ev: &CEvent) {
    use crossterm::event::{KeyCode, KeyModifiers};
    match ev {
        CEvent::Key(key) if key.kind != KeyEventKind::Release => {
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            match key.code {
                KeyCode::Char('q') if !ctrl => app.quit = true,
                KeyCode::Char('c') if ctrl => app.quit = true,
                _ => app.status.notice(events::CONNECTING),
            }
        }
        CEvent::FocusGained => {
            app.terminal_focused = true;
            app.images.focus_gained();
        }
        CEvent::FocusLost => app.terminal_focused = false,
        _ => {}
    }
}

/// One terminal event: keys, pastes into the composer or the finder, focus changes, clicks on
/// the tabs.
fn on_terminal_event(app: &mut App, ev: CEvent) {
    match ev {
        CEvent::Key(key) if key.kind != KeyEventKind::Release => keys::handle_key(app, key),
        CEvent::Mouse(ev) => keys::handle_mouse(app, ev),
        // A recording takes no text.
        CEvent::Paste(_) if app.records() => {}
        CEvent::Paste(text) if app.find.is_some() => {
            let text: String = text.chars().filter(|c| !matches!(c, '\n' | '\r')).collect();
            find::edit(app, |q| q.insert_text(&text));
        }
        CEvent::Paste(text) if app.focus == Focus::Composer => compose::paste(app, &text),
        CEvent::Paste(text)
            if app.focus == Focus::Search && app.search.as_ref().is_some_and(|s| s.editing) =>
        {
            let text: String = text
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            actions::edit_search_query(app, |q| q.insert_text(&text));
        }
        CEvent::FocusGained => {
            app.terminal_focused = true;
            // The terminal or a multiplexer can drop stored pictures while another app has the
            // focus, so the next frame sends every picture again.
            app.images.focus_gained();
            if app.search.is_none() {
                actions::mark_read(app);
            }
        }
        CEvent::FocusLost => app.terminal_focused = false,
        _ => {}
    }
}

/// The periodic tick: count a recording, expire status lines, open a debounced sidebar
/// selection, save a resting draft. When any of it changed what is on screen, it returns true.
fn on_tick(app: &mut App, now: Instant) -> bool {
    let mut redraw = actions::tick_recording(app, now);
    redraw |= actions::flush_pending_open(app, now);
    // A save mirrors the draft into the list: the pencil shows at once.
    redraw |= drafts::flush(app, now);
    redraw |= actions::expire_status(app, now);
    actions::mark_read_when_due(app);
    redraw
}

/// Terminal events, read on a thread of their own (`spawn_filtered_reader`): the `read` of
/// crossterm blocks. A read error ends the thread, and the loop quits with it: without the
/// reader, no key can quit.
///
/// Every event passes `LateAnswerFilter` on that thread, so an answer of the terminal that comes
/// after the start queries never reaches the keys. `owed_answers` names such answers. While a
/// picker or the editor owns the terminal, `pause` holds the reader.
fn read_terminal_events(
    owed_answers: LateAnswers,
    pause: Arc<ReaderPause>,
) -> mpsc::UnboundedReceiver<std::io::Result<CEvent>> {
    let (key_tx, key_rx) = mpsc::unbounded_channel();
    let failed = key_tx.clone();
    if let Err(e) = spawn_filtered_reader(owed_answers, Some(pause), forward_events(key_tx)) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the event loop holds the receiver, which this function returns"
        )]
        let _ = failed.send(Err(e));
    }
    key_rx
}

/// Gives the events of one pass of the reader to the event loop, and a read error too. `false`
/// when the event loop is gone, so that the reader ends. schnattr runs no self check of the
/// placements, so the Kitty answers of a pass go unused.
fn forward_events(
    key_tx: mpsc::UnboundedSender<std::io::Result<CEvent>>,
) -> impl FnMut(std::io::Result<Filtered>) -> bool + Send + 'static {
    move |pass| match pass {
        Ok(filtered) => filtered
            .events
            .into_iter()
            .all(|event| key_tx.send(Ok(event)).is_ok()),
        Err(e) => key_tx.send(Err(e)).is_ok(),
    }
}

/// One frame: ratatui writes the cells, then the picture engine writes its placements through
/// the same writer, never between the cells. One synchronized update holds both, so the
/// terminal (or a multiplexer) never shows new text under the old placements. The update ends
/// also after a failed draw or a panic, so the terminal does not wait for it.
fn draw<B>(terminal: &mut ratatui::Terminal<B>, app: &mut App) -> Result<()>
where
    B: ratatui::backend::Backend + PictureOutput,
    B::Error: Send + Sync + 'static,
{
    synchronized(
        terminal,
        |terminal, bytes| terminal.backend_mut().write_pictures(bytes),
        |terminal| draw_cells_and_pictures(terminal, app),
    )
}

/// The cells of the frame, then the bytes of the picture engine.
fn draw_cells_and_pictures<B>(terminal: &mut ratatui::Terminal<B>, app: &mut App) -> Result<()>
where
    B: ratatui::backend::Backend + PictureOutput,
    B::Error: Send + Sync + 'static,
{
    terminal.draw(|f| ui::draw(f, app))?;
    let mut bytes = Vec::new();
    app.images.flush(&mut bytes)?;
    terminal.backend_mut().write_pictures(&bytes)?;
    Ok(())
}

/// The terminal keeps the pictures until a delete, so the quit deletes them. A failed write
/// changes nothing for the quit.
fn delete_pictures<B: ratatui::backend::Backend + PictureOutput>(
    terminal: &mut ratatui::Terminal<B>,
    app: &mut App,
) {
    let mut bytes = Vec::new();
    let written = app
        .images
        .delete_all(&mut bytes)
        .and_then(|()| terminal.backend_mut().write_pictures(&bytes));
    if let Err(e) = written {
        tracing::debug!("The delete of the pictures at the quit failed: {e}");
    }
}

/// Draw, then wait for the next terminal event, daemon push, task result or tick, until
/// the user quits. The connect and the first load run as tasks, so the first frame draws at
/// once and keys work before the daemon answers. A first connect that fails ends the loop.
async fn event_loop<B>(
    terminal: &mut ratatui::Terminal<B>,
    connect: impl Future<Output = Result<Connection>> + Send + 'static,
    mut msg_rx: mpsc::UnboundedReceiver<tasks::Msg>,
    mut app: App,
    keys: impl FnOnce() -> mpsc::UnboundedReceiver<std::io::Result<CEvent>>,
    mut lend: impl Lend<B>,
) -> Result<()>
where
    B: ratatui::backend::Backend + PictureOutput,
    B::Error: Send + Sync + 'static,
{
    show_connecting(&mut app);
    let mut first = tokio::spawn(connect);
    let mut link = Link::connecting();

    let mut key_rx = keys();
    // A closed terminal tab sends SIGHUP: quit as after `q`, so the typed drafts reach the daemon.
    let mut hangup = signal(SignalKind::hangup()).context("Listening for SIGHUP failed")?;
    let mut terminate = signal(SignalKind::terminate()).context("Listening for SIGTERM failed")?;
    let mut hung_up = false;
    let mut tick = tokio::time::interval(TICK);
    let mut reconnecting = false;
    let (reconnect_tx, mut reconnect_rx) = mpsc::unbounded_channel::<Result<Reconnected>>();
    let mut redraw = true;
    // The first iteration draws and sets the clock. The compiler needs a value before it.
    let mut clock = MinuteClock::drawn_at(SystemTime::now());

    loop {
        if redraw {
            // The time before the draw: a minute that ends during the draw costs one more draw,
            // not a bar with an old minute.
            let now = SystemTime::now();
            if let Err(e) = draw(terminal, &mut app) {
                return Err(fail_saving(&mut app, &link, first, e).await);
            }
            clock = MinuteClock::drawn_at(now);
        }
        redraw = true;
        // The next frame of a loop on screen: a 12 fps loop draws at 12 fps, not on the tick.
        let loop_wake = app.images.loop_wake(Instant::now());
        tokio::select! {
            Some(ev) = key_rx.recv() => match ev {
                Ok(ev) if link.client.is_none() => on_terminal_event_while_connecting(&mut app, &ev),
                Ok(ev) => on_terminal_event(&mut app, ev),
                Err(e) => {
                    let e = anyhow::Error::from(e).context("Reading the terminal failed");
                    return Err(fail_saving(&mut app, &link, first, e).await);
                }
            },
            _ = hangup.recv() => (app.quit, hung_up) = (true, true),
            // A SIGTERM keeps the terminal, so the quit still deletes the pictures.
            _ = terminate.recv() => app.quit = true,
            joined = &mut first, if link.client.is_none() => {
                // The error of the connect itself stays as it is: `run` prints it as the reason.
                let connection = joined.context("The connect task failed")??;
                link.install(&mut app, connection);
                start_load(&mut app);
            },
            push = link.pushes.recv(), if link.receives() => if let Some(push) = push {
                events::handle_push(&mut app, push);
                // An import brings thousands of pushes: apply what is queued before one draw.
                while let Ok(push) = link.pushes.try_recv() {
                    events::handle_push(&mut app, push);
                }
                events::after_pushes(&mut app);
            } else {
                // The daemon went away (restart after a rebuild, crash): keep showing what we
                // have and reconnect from the tick.
                link.disconnected = true;
                app.daemon_linked = false;
                app.status.text = "The daemon connection is lost. Reconnecting…".into();
            },
            Some(msg) = msg_rx.recv() => events::handle_msg(&mut app, msg),
            () = tokio::time::sleep(loop_wake.unwrap_or_default()), if loop_wake.is_some() => {}
            Some(result) = reconnect_rx.recv() => {
                reconnecting = false;
                match result {
                    Ok(done) => {
                        link.install(&mut app, done.connection);
                        apply_load(&mut app, done.accounts, done.convs);
                        app.status.text = "Reconnected to the daemon.".into();
                    }
                    Err(e) => reconnect_failed(&mut app, &e),
                }
            }
            _ = tick.tick() => {
                // The tick also wakes the loop for the clock: a long sleep stops with the Mac.
                // Pictures that the byte cap of the last pass held back go out with a new draw.
                redraw = on_tick(&mut app, Instant::now())
                    || clock.is_due(SystemTime::now())
                    || app.images.pictures_wait();
                // A newer daemon runs: no reconnect can reach it, and none replaces it.
                if link.disconnected && !reconnecting && !app.tasks.newer_daemon() {
                    reconnecting = true;
                    let paths = app.paths.clone();
                    let tx = reconnect_tx.clone();
                    tokio::spawn(async move {
                        #[expect(clippy::let_underscore_must_use, reason = "the event loop drops the receiver only when the TUI quits, and then nobody reads the message")]
                        let _ = tx.send(reconnect(&paths).await);
                    });
                }
            }
        }
        // The picker and the editor each borrow the terminal through `lend`.
        let mut pick = |terminal: &mut ratatui::Terminal<B>,
                        command: &[String],
                        out: &std::path::Path,
                        dir: &std::path::Path|
         -> Lent {
            lend.lend(terminal, || {
                tuilibr::programs::picker::pick(command, out, dir)
            })
        };
        if let Err(e) = attach::run_pending(&mut app, terminal, &mut pick) {
            return Err(fail_saving(&mut app, &link, first, e).await);
        }
        editor::run_pending(&mut app, terminal, &mut lend);

        if app.quit {
            let connecting = link.client.is_none().then_some(first);
            return quit(terminal, &mut app, connecting, hung_up).await;
        }
    }
}

/// The end of the loop: wait for a connect in flight, save the drafts, delete the pictures.
/// After a hangup the terminal is gone, so nothing more goes to it.
async fn quit<B>(
    terminal: &mut ratatui::Terminal<B>,
    app: &mut App,
    connecting: Option<tokio::task::JoinHandle<Result<Connection>>>,
    hung_up: bool,
) -> Result<()>
where
    B: ratatui::backend::Backend + PictureOutput,
    B::Error: Send + Sync + 'static,
{
    if let Some(first) = connecting {
        show_connecting(app);
        if !hung_up {
            draw(terminal, app)?;
        }
        finish_connect(first).await;
    }
    drafts::save_before_quit(app).await;
    if !hung_up {
        delete_pictures(terminal, app);
    }
    Ok(())
}
