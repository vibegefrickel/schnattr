//! The terminal UI: a thin client of the daemon. It renders what the daemon pushes and sends
//! requests back. It never computes state of its own (unread counts, delivery, read markers).
//! See AGENTS.md, Layout, for the modules.

mod actions;
mod answers;
mod app;
mod attach;
mod backend;
mod command;
mod compose;
mod drafts;
mod events;
mod find;
mod format;
pub(crate) use tuilibr::frame;
mod images;
mod keys;
mod notify;
mod start;
mod tasks;
mod terminal;
#[cfg(test)]
mod tests;
mod ui;
mod voice;

use std::{
    sync::Arc,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context as _, Result};
use crossterm::event::{Event as CEvent, KeyEventKind};
use ratatui::backend::CrosstermBackend;
use tokio::sync::mpsc;

use crate::{
    config::Config,
    ipc::{Pushed, Request, Response, client::Client},
    paths::Paths,
    pictures::kitty::{
        KittyBackend, Loops, protocol, query,
        screen::{BEGIN_SYNC, END_SYNC},
    },
};

use answers::LateAnswers;
pub use app::{App, ComposerMode, Focus};
use backend::PictureOutput;
use images::ImageCache;
use start::ensure_daemon;
use tasks::Tasks;
use terminal::TerminalAnswers;

/// The loop wakes this often to expire status lines and flush a debounced sidebar open.
const TICK: Duration = Duration::from_millis(100);
/// The kitty keyboard protocol, so that shift+enter differs from enter. A terminal without the
/// protocol ignores the request.
const KEYBOARD_FLAGS: crossterm::event::KeyboardEnhancementFlags =
    crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES;

pub fn run(paths: Paths, cfg: Config) -> Result<()> {
    // This must happen while the process is still single-threaded.
    let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
    let rt = tokio::runtime::Runtime::new()?;
    let (tasks, msg_rx) = Tasks::unconnected();

    install_panic_hook();
    let mut terminal = init_terminal().inspect_err(|_| ratatui::restore())?;
    // The queries read the tty themselves, so they run in raw mode before the reader of the
    // keys starts.
    let answers = TerminalAnswers::query();
    let (backend, probe_late_answers) = probe_transfer(answers.kitty);
    let owed_answers = owed_start_answers(answers.late_answers, probe_late_answers);
    let images = ImageCache::new(answers, backend, tasks.sender());
    let _ = crossterm::execute!(
        std::io::stdout(),
        crossterm::event::EnableBracketedPaste,
        crossterm::event::EnableFocusChange,
        crossterm::event::EnableMouseCapture,
        crossterm::event::PushKeyboardEnhancementFlags(KEYBOARD_FLAGS)
    );

    let connect = connect_first(paths.clone());
    let picker = attach::picker_command(&cfg.attach_picker, |name| {
        crate::macos::binary_on_path(name, std::env::var("PATH").ok())
    });
    let mut app = App::new(paths, cfg, offset, images, tasks);
    app.composer.picker = picker;
    app.notifier = crate::macos::binary_on_path("terminal-notifier", std::env::var("PATH").ok());
    app.focus_on_open = true;
    app.voice.ffmpeg = crate::macos::ffmpeg();
    let result = rt.block_on(event_loop(
        &mut terminal,
        connect,
        msg_rx,
        app,
        move || read_terminal_events(owed_answers),
        run_picker,
    ));
    let _ = crossterm::execute!(
        std::io::stdout(),
        crossterm::event::DisableBracketedPaste,
        crossterm::event::DisableFocusChange,
        crossterm::event::DisableMouseCapture,
        crossterm::event::PopKeyboardEnhancementFlags
    );
    ratatui::restore();
    result
}

/// The variable that fixes the transfer medium of the pictures: `direct`, `png` or `file`.
const TRANSFER_OVERRIDE: &str = "SCHNATTR_KITTY_TRANSFER";

/// The transfer medium of the pictures. The probe asks a terminal with the Kitty graphics
/// protocol whether it reads a temp file, and reads the answers itself. So it runs in raw mode,
/// before the focus reports and the reader of the keys start. Another terminal gets no probe.
/// Also returns the probe answers that can still come late, for the reader.
fn probe_transfer(kitty: bool) -> (KittyBackend, query::LateAnswers) {
    if !kitty {
        return (KittyBackend::default(), query::LateAnswers::default());
    }
    let fixed = std::env::var(TRANSFER_OVERRIDE).ok();
    let mut late_answers = query::LateAnswers::default();
    let backend = protocol::detect_backend(
        fixed.as_deref(),
        Some(Loops::Ticks),
        protocol::is_ssh(),
        |sequence, answers| {
            let start = query::query_cell_size_and_probe(sequence, answers);
            late_answers = start.late_answers;
            start.probe
        },
    );
    if late_answers != query::LateAnswers::default() {
        tracing::debug!(
            ?late_answers,
            "The terminal owes answers of the picture probe."
        );
    }
    tracing::info!(
        "Pictures go to the terminal as {}.",
        protocol::describe(backend.transfer())
    );
    (backend, late_answers)
}

/// The late answers of both start queries. Each query asks for OSC 10 again, so the answer is
/// owed when one of them owes it.
fn owed_start_answers(first: query::LateAnswers, second: query::LateAnswers) -> query::LateAnswers {
    query::LateAnswers {
        kitty: first.kitty + second.kitty,
        foreground: first.foreground || second.foreground,
    }
}

/// A panic of the UI thread gives the terminal back before its message: our modes, raw mode,
/// the screen. A worker that panics (a picture decode) leaves the terminal to the UI, which
/// goes on drawing.
fn install_panic_hook() {
    let ui_thread = std::thread::current().id();
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if restores_terminal(ui_thread) {
            let _ = crossterm::execute!(
                std::io::stdout(),
                crossterm::event::DisableBracketedPaste,
                crossterm::event::DisableFocusChange,
                crossterm::event::DisableMouseCapture,
                crossterm::event::PopKeyboardEnhancementFlags
            );
            ratatui::restore();
        }
        hook(info);
    }));
}

/// Only a panic on the UI thread ends the UI, so only that one takes the terminal back.
fn restores_terminal(ui_thread: std::thread::ThreadId) -> bool {
    std::thread::current().id() == ui_thread
}

/// Raw mode, the alternate screen and a terminal on the wrapped backend (see `backend`), as
/// `ratatui::init` does it for the plain one.
fn init_terminal()
-> std::io::Result<ratatui::Terminal<backend::WideCells<CrosstermBackend<std::io::Stdout>>>> {
    crossterm::terminal::enable_raw_mode()?;
    crossterm::execute!(std::io::stdout(), crossterm::terminal::EnterAlternateScreen)?;
    ratatui::Terminal::new(backend::WideCells(CrosstermBackend::new(std::io::stdout())))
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
    fn receives(&self) -> bool {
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
    if e.is::<start::NewerDaemon>() {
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
        if e.is::<start::NewerDaemon>() {
            anyhow::anyhow!(
                "This schnattr is older than the daemon that runs. Start the newer schnattr, or \
                 stop the daemon with `schnattr daemon stop`."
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
            find::edit(app, |q| {
                q.extend(text.chars().filter(|c| !matches!(c, '\n' | '\r')));
            });
        }
        CEvent::Paste(text) if app.focus == Focus::Composer => compose::paste(app, &text),
        CEvent::Paste(text)
            if app.focus == Focus::Search && app.search.as_ref().is_some_and(|s| s.editing) =>
        {
            actions::edit_search_query(app, |q| {
                q.extend(text.chars().map(|c| if c.is_control() { ' ' } else { c }));
            });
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
    redraw
}

/// The next full minute after a draw, so an idle screen redraws for the clock of the bar. It
/// compares the wall clock, because `Instant` stops while the Mac sleeps.
struct MinuteClock {
    next: SystemTime,
}

impl MinuteClock {
    /// The clock after a draw at `now`: the bar shows the minute of `now`.
    fn drawn_at(now: SystemTime) -> Self {
        Self {
            next: now + frame::until_next_minute(now),
        }
    }

    /// The bar shows an old minute at `now`. A wall clock that went back more than a minute
    /// also counts, so the clock does not stop until the old time comes again.
    fn is_due(&self, now: SystemTime) -> bool {
        self.next.duration_since(now).map_or(true, |left| {
            left.is_zero() || left > Duration::from_secs(60)
        })
    }
}

/// The longest wait of the reader for one terminal event. A pause of the reader takes effect
/// after it.
const READER_POLL: Duration = Duration::from_millis(50);

/// Terminal events, read on a thread of their own: the `read` of crossterm blocks. A read error
/// ends the thread, and the loop quits with it: without the reader, no key can quit.
///
/// Every event passes `LateAnswers` here, so an answer of the terminal that comes after the
/// start queries never reaches the keys. `owed_answers` names such answers.
fn read_terminal_events(
    owed_answers: query::LateAnswers,
) -> mpsc::UnboundedReceiver<std::io::Result<CEvent>> {
    let (key_tx, key_rx) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        let mut answers = LateAnswers::new(owed_answers);
        loop {
            // While a picker owns the terminal, its keystrokes must not land here.
            let reads = if READER_PAUSED.load(Ordering::SeqCst) {
                let held = answers.release();
                if held.is_empty() {
                    READER_IDLE.store(true, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(10));
                }
                held.into_iter().map(Ok).collect()
            } else {
                read_once(&mut answers, poll_terminal)
            };
            let mut failed = false;
            for read in reads {
                failed |= read.is_err();
                if key_tx.send(read).is_err() {
                    return;
                }
            }
            if failed {
                break;
            }
        }
    });
    key_rx
}

/// Waits at most `timeout` for one event of crossterm. `None` when no event came.
fn poll_terminal(timeout: Duration) -> std::io::Result<Option<CEvent>> {
    if crossterm::event::poll(timeout)? {
        crossterm::event::read().map(Some)
    } else {
        Ok(None)
    }
}

/// One pass of the reader: the events of one `poll` for the keys, after `answers` dropped the
/// late answers. The poll waits no longer than a held event may wait, so the held event comes
/// back in time when the input goes quiet.
fn read_once(
    answers: &mut LateAnswers,
    poll: impl FnOnce(Duration) -> std::io::Result<Option<CEvent>>,
) -> Vec<std::io::Result<CEvent>> {
    let timeout = answers
        .wait(Instant::now())
        .map_or(READER_POLL, |wait| wait.min(READER_POLL));
    let events = match poll(timeout) {
        Ok(Some(event)) => answers.read(event, Instant::now()),
        Ok(None) => answers.release_stale(Instant::now()),
        Err(e) => return vec![Err(e)],
    };
    events.into_iter().map(Ok).collect()
}

/// The terminal reader stops reading (`read_terminal_events`).
static READER_PAUSED: AtomicBool = AtomicBool::new(false);
/// The paused reader says that it stopped. Then nothing that it already polled is in flight at
/// the start of a picker.
static READER_IDLE: AtomicBool = AtomicBool::new(false);

/// Hold the terminal reader. It gives up the wait after half a second.
fn pause_reader() {
    READER_IDLE.store(false, Ordering::SeqCst);
    READER_PAUSED.store(true, Ordering::SeqCst);
    for _ in 0..50 {
        if READER_IDLE.load(Ordering::SeqCst) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn resume_reader() {
    READER_PAUSED.store(false, Ordering::SeqCst);
}

/// Run a file picker in the real terminal. The TUI lets go of the terminal (no raw mode, normal
/// screen, no mouse/paste/focus reporting, reader paused), and the picker runs. Then everything
/// comes back, whatever the picker did. The caller redraws in full.
fn run_picker(args: &[String]) -> Result<()> {
    use crossterm::{event as ce, execute, terminal as ct};
    let (program, rest) = args.split_first().context("empty attach_picker command")?;
    pause_reader();
    let mut out = std::io::stdout();
    let _ = execute!(
        out,
        ce::DisableBracketedPaste,
        ce::DisableFocusChange,
        ce::DisableMouseCapture,
        ce::PopKeyboardEnhancementFlags
    );
    ratatui::restore();
    let status = std::process::Command::new(program).args(rest).status();
    let _ = ct::enable_raw_mode();
    let _ = execute!(
        out,
        ct::EnterAlternateScreen,
        ce::EnableBracketedPaste,
        ce::EnableFocusChange,
        ce::EnableMouseCapture,
        ce::PushKeyboardEnhancementFlags(KEYBOARD_FLAGS)
    );
    resume_reader();
    let status = status.with_context(|| format!("start {program}"))?;
    anyhow::ensure!(status.success(), "{program} exited with {status}");
    Ok(())
}

/// One frame: ratatui writes the cells, then the picture engine writes its placements through
/// the same writer, never between the cells. One synchronized update holds both, so the
/// terminal (or a multiplexer) never shows new text under the old placements.
fn draw<B>(terminal: &mut ratatui::Terminal<B>, app: &mut App) -> Result<()>
where
    B: ratatui::backend::Backend + PictureOutput,
    B::Error: Send + Sync + 'static,
{
    terminal.backend_mut().write_pictures(BEGIN_SYNC)?;
    let drawn = draw_cells_and_pictures(terminal, app);
    // The update ends also after a failed draw, so the terminal does not wait for it.
    let ended = terminal.backend_mut().write_pictures(END_SYNC);
    drawn?;
    ended?;
    Ok(())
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
    mut pick: impl FnMut(&[String]) -> Result<()>,
) -> Result<()>
where
    B: ratatui::backend::Backend + PictureOutput,
    B::Error: Send + Sync + 'static,
{
    show_connecting(&mut app);
    let mut first = tokio::spawn(connect);
    let mut link = Link::connecting();

    let mut key_rx = keys();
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
            draw(terminal, &mut app)?;
            clock = MinuteClock::drawn_at(now);
        }
        redraw = true;
        tokio::select! {
            Some(ev) = key_rx.recv() => match ev {
                Ok(ev) if link.client.is_none() => on_terminal_event_while_connecting(&mut app, &ev),
                Ok(ev) => on_terminal_event(&mut app, ev),
                Err(e) => {
                    if link.client.is_none() {
                        finish_connect(first).await;
                    }
                    drafts::save_before_quit(&mut app).await;
                    return Err(e).context("Reading the terminal failed");
                }
            },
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
                        let _ = tx.send(reconnect(&paths).await);
                    });
                }
            }
        }
        attach::run_pending(&mut app, terminal, &mut pick)?;

        if app.quit {
            if link.client.is_none() {
                show_connecting(&mut app);
                draw(terminal, &mut app)?;
                finish_connect(first).await;
            }
            drafts::save_before_quit(&mut app).await;
            delete_pictures(terminal, &mut app);
            return Ok(());
        }
    }
}
