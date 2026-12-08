//! The daemon the TUI talks to: reuse one of this build, replace a stale one, start one.

use std::{thread::JoinHandle, time::Duration};

use anyhow::{Context as _, Result};

use crate::{
    ipc::{Request, Response, client::Client},
    paths::Paths,
};

/// Connect to the daemon. If needed, start it. The TUI first asks a daemon from an older build
/// of this binary to shut down. Then, after a rebuild, the TUI and the daemon never speak
/// different protocols.
pub(super) async fn ensure_daemon(paths: &Paths) -> Result<Client> {
    ensure_daemon_with(paths, spawn_daemon).await
}

/// `ensure_daemon` with an injectable daemon start. If a daemon does not come up, the TUI waits
/// for it once more before it gives up. The TUI does not spawn it again. The first can be slow
/// (it waits for the old lock or migrates the store), and a second competes with it.
async fn ensure_daemon_with(paths: &Paths, spawn: impl Fn(&Paths) -> Result<()>) -> Result<Client> {
    if let Some(c) = start_daemon(paths, &spawn).await? {
        return Ok(c);
    }
    match wait_for_daemon(paths).await {
        Err(e) => {
            tracing::warn!("{e:#}. Waiting once more.");
            wait_for_daemon(paths).await
        }
        ok => ok,
    }
}

/// A daemon of a newer build answers. It stays, and this TUI cannot talk to it: the user must
/// start the new file.
#[derive(Debug)]
pub(crate) struct NewerDaemon;

impl std::fmt::Display for NewerDaemon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("A newer schnattr runs. Quit and start schnattr again.")
    }
}

impl std::error::Error for NewerDaemon {}

/// Reuse a daemon of this build (`Some`), else stop an older one and start a new one (`None`).
/// A newer daemon is an error ([`NewerDaemon`]). No daemon starts while a process holds the
/// lock: it fails on that lock and only hides the real problem.
async fn start_daemon(
    paths: &Paths,
    spawn: &impl Fn(&Paths) -> Result<()>,
) -> Result<Option<Client>> {
    if let Some((c, greeting)) = greeted_connection(paths).await {
        match greeting {
            Some((build, _)) if build == crate::ipc::build_id() => return Ok(Some(c)),
            Some((build, _)) if is_newer(&build) => return Err(NewerDaemon.into()),
            Some((_, pid)) => stop_old_daemon(paths, &c, pid).await,
            // Twice no greeting: not a daemon we understand. The lock tells whether one runs.
            None => {}
        }
    }
    if let Some(c) = wait_while_locked(paths).await? {
        return Ok(Some(c));
    }
    spawn(paths)?;
    Ok(None)
}

/// What answers on the socket, or that the lock came free.
enum Holder {
    /// A daemon of this build.
    Ours(Client),
    /// A daemon of an older build, with the pid of its greeting.
    Older(Client, u32),
    /// No process holds the lock any more.
    Gone,
}

/// Wait while a process holds the lock: `Some` for a daemon of this build that greets. When the
/// lock comes free, `None`. The TUI stops a greeting daemon of an older build once (an older
/// TUI can start one while this one waits).
async fn wait_while_locked(paths: &Paths) -> Result<Option<Client>> {
    let mut stopped = false;
    while crate::daemon::lock_is_held(paths)? {
        match wait_for_lock_holder(paths).await? {
            Holder::Ours(c) => return Ok(Some(c)),
            Holder::Gone => return Ok(None),
            Holder::Older(c, pid) if !stopped => {
                stop_old_daemon(paths, &c, pid).await;
                stopped = true;
            }
            Holder::Older(_, pid) => {
                anyhow::bail!(
                    "Daemon pid {pid} of an older build does not stop. See {}",
                    paths.log_file().display()
                )
            }
        }
    }
    Ok(None)
}

/// The daemon that holds the lock and does not answer yet, fifteen seconds at most. It can be on
/// its way up (another TUI started it, the store migrates) or on its way out (`schnattr daemon
/// stop`, its adapters stop). A `schnattr login` without a daemon holds the lock too. The first
/// greeting or the free lock ends the wait.
async fn wait_for_lock_holder(paths: &Paths) -> Result<Holder> {
    tracing::info!(
        "A daemon or a `schnattr login` holds the lock and does not answer yet. Waiting for it."
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if let Some(holder) = answering_daemon(paths).await? {
            return Ok(holder);
        }
        if !crate::daemon::lock_is_held(paths)? {
            return Ok(Holder::Gone);
        }
    }
    let holder = locked_pid(paths).map_or_default(|pid| format!(" (pid {pid})"));
    anyhow::bail!(
        "A daemon or a `schnattr login`{holder} holds the lock but does not answer. See {}",
        paths.log_file().display()
    )
}

/// The pid in `daemon.lock` while a process holds the lock. A daemon of a build before the pid
/// in the lock writes nothing, so the file can name an older daemon that exited.
fn locked_pid(paths: &Paths) -> Option<u32> {
    crate::daemon::lock_is_held(paths)
        .unwrap_or(false)
        .then(|| crate::daemon::lock_holder(paths))
        .flatten()
}

/// Whether a daemon of `build` is newer than this TUI.
fn is_newer(build: &str) -> bool {
    crate::ipc::is_newer_build(build, &crate::ipc::build_id())
}

/// When the first hello got no answer, the second hello waits this long. A busy daemon greets
/// late, and a new daemon next to it only refuses to start, because the old one holds the lock.
const LATE_HELLO: Duration = Duration::from_secs(10);

/// How long the first hello waits for its answer.
const HELLO: Duration = Duration::from_secs(2);

/// The `(build, pid)` that a daemon greets with. If it does not answer a hello in time, `None`.
async fn hello(c: &Client) -> Option<(String, u32)> {
    hello_within(c, HELLO).await.ok().flatten()
}

/// A connection to the socket and the greeting on it. When the first hello runs out, the TUI
/// asks a second time: it never stops a daemon that it takes for a stranger. Another answer or a
/// close counts at once. The second hello goes on a new connection, so no part of the first
/// request stays on the stream. When nothing listens, `None`.
async fn greeted_connection(paths: &Paths) -> Option<(Client, Option<(String, u32)>)> {
    let c = Client::connect(&paths.socket()).await.ok()?;
    if let Ok(greeting) = hello_within(&c, HELLO).await {
        return Some((c, greeting));
    }
    tracing::debug!("no greeting from the daemon in time, asking once more");
    drop(c);
    let c = Client::connect(&paths.socket()).await.ok()?;
    let greeting = hello_within(&c, LATE_HELLO).await.ok().flatten();
    Some((c, greeting))
}

/// The greeting within `limit`, so the caller can tell an answer that is no greeting (`None`)
/// from no answer at all (`Err`).
async fn hello_within(
    c: &Client,
    limit: Duration,
) -> Result<Option<(String, u32)>, tokio::time::error::Elapsed> {
    let answer = tokio::time::timeout(limit, c.request(Request::Hello)).await?;
    if let Ok(Response::Hello { build, pid, .. }) = answer {
        return Ok(Some((build, pid)));
    }
    Ok(None)
}

/// Connect to a daemon of this build within fifteen seconds. A dying old daemon can still hold
/// the socket: it answers with another build (or closes on us), so only a matching hello counts.
/// A newer daemon (the file changed since this TUI started) is an error ([`NewerDaemon`]).
async fn wait_for_daemon(paths: &Paths) -> Result<Client> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if let Some(Holder::Ours(c)) = answering_daemon(paths).await? {
            return Ok(c);
        }
    }
    anyhow::bail!(
        "The daemon did not come up. See {}",
        paths.log_file().display()
    )
}

/// The daemon that greets on the socket, `None` while nothing greets. A newer daemon is an
/// error ([`NewerDaemon`]).
async fn answering_daemon(paths: &Paths) -> Result<Option<Holder>> {
    let Ok(c) = Client::connect(&paths.socket()).await else {
        return Ok(None);
    };
    match hello(&c).await {
        Some((build, _)) if build == crate::ipc::build_id() => Ok(Some(Holder::Ours(c))),
        Some((build, _)) if is_newer(&build) => Err(NewerDaemon.into()),
        Some((_, pid)) => Ok(Some(Holder::Older(c, pid))),
        None => Ok(None),
    }
}

/// Start `schnattr daemon` detached, in its own session, with its log in the daemon log. The
/// `RUST_LOG` of the shell stays with the TUI. The daemon runs for days, and only a `RUST_LOG`
/// on the command line of `schnattr daemon` sets its filter.
fn spawn_daemon(paths: &Paths) -> Result<()> {
    // Under test, the current executable is the test binary. Never start that as a daemon.
    if cfg!(test) {
        anyhow::bail!("no daemon is started from tests");
    }
    let exe = std::env::current_exe()?;
    let log = tuilibr::log_file::open_append(&paths.log_file())?;
    let mut command = std::process::Command::new(exe);
    command
        .arg("daemon")
        .env_remove("RUST_LOG")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log.try_clone()?))
        .stderr(std::process::Stdio::from(log));
    detach(&mut command);
    let child = command.spawn().context("spawn daemon")?;
    reap(child, "daemon");
    Ok(())
}

/// Start `command` in a session of its own. The daemon has no controlling terminal, so the
/// hangup of the terminal of the TUI does not stop it.
#[expect(unsafe_code, reason = "pre_exec runs in the forked child")]
fn detach(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt as _;
    let new_session = || {
        // SAFETY: setsid(2) only changes the session of the calling process.
        if unsafe { libc::setsid() } == -1 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    };
    // SAFETY: the closure runs between fork and exec. It calls only setsid(2), which is
    // async-signal-safe, and it allocates nothing and takes no lock.
    unsafe { command.pre_exec(new_session) };
}

/// Wait for `child` on a thread of its own, so that it does not stay a zombie after it exits.
fn reap(mut child: std::process::Child, what: &str) -> Option<JoinHandle<()>> {
    let name = what.to_owned();
    std::thread::Builder::new()
        .name(format!("wait for {what}"))
        .spawn(move || match child.wait() {
            Ok(status) if !status.success() => tracing::debug!("{name} exited with {status}"),
            Ok(_) => {}
            Err(e) => tracing::debug!("waiting for {name} failed: {e}"),
        })
        .inspect_err(|e| tracing::debug!("no thread waits for {what}: {e}"))
        .ok()
}

/// How long an old daemon gets for the shutdown request before it gets SIGTERM. An old build
/// can read a new `Request::Shutdown` as another request (postcard numbers the variants), and
/// SIGTERM stops it as cleanly.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Ask a daemon from an older build to exit, and wait (thirty seconds at most) until it is
/// really gone. Gone means that its process exited and no daemon of another build answers on
/// the socket. It holds the lock of the data directory until its adapters stop (five seconds
/// each, plus the network disconnects). The new daemon waits for that lock only for a limited
/// time.
async fn stop_old_daemon(paths: &Paths, c: &Client, greeted: u32) {
    let pid = pid_to_stop(greeted, locked_pid(paths));
    let asked = tokio::time::Instant::now();
    tracing::info!("Daemon pid {greeted} is from an older build. Restarting it.");
    ask_to_shut_down(c, asked + SHUTDOWN_GRACE).await;
    if let Some(pid) = pid {
        terminate_after_grace(pid, asked + SHUTDOWN_GRACE).await;
    }
    wait_for_exit(paths, pid, asked + Duration::from_secs(30)).await;
}

/// Stop each daemon in the data folder of `paths`, of any build, for the move of the folders
/// (`cli::folder_move`). The steps are those of [`stop_old_daemon`]. Then the function waits
/// until no process holds the lock, `wait` at most. A lock that stays held is an error with the
/// pid of the holder.
pub(crate) async fn stop_for_move(paths: &Paths, wait: Duration) -> Result<()> {
    stop_answering(paths).await;
    let deadline = tokio::time::Instant::now() + wait;
    while crate::daemon::lock_is_held(paths)? {
        if tokio::time::Instant::now() >= deadline {
            let holder = locked_pid(paths).map_or_default(|pid| format!(" (pid {pid})"));
            anyhow::bail!(
                "The daemon or the `schnattr login`{holder} in {} does not stop",
                paths.data_dir.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Ok(())
}

/// Stop the daemon of any build that answers on the socket, with the steps of
/// [`stop_old_daemon`]. The result is the pid of its greeting (0 without one), or `None` when
/// nothing answers.
async fn stop_answering(paths: &Paths) -> Option<u32> {
    let (c, greeting) = greeted_connection(paths).await?;
    let pid = greeting.map_or(0, |(_, pid)| pid);
    stop_old_daemon(paths, &c, pid).await;
    Some(pid)
}

/// `schnattr daemon start`: the pid of the daemon of this build, and whether it ran before.
pub(crate) async fn start_for_cli(paths: &Paths) -> Result<(u32, bool)> {
    start_with(paths, spawn_daemon).await
}

/// `start_for_cli` with an injectable daemon start.
async fn start_with(paths: &Paths, spawn: impl Fn(&Paths) -> Result<()>) -> Result<(u32, bool)> {
    if let Some(Holder::Ours(c)) = answering_daemon(paths).await? {
        return Ok((pid_of(&c).await?, true));
    }
    Ok((
        pid_of(&ensure_daemon_with(paths, spawn).await?).await?,
        false,
    ))
}

/// `schnattr daemon restart`: stop the daemon of any build, then start this build. The result
/// is the new pid, and whether a daemon ran before.
pub(crate) async fn restart_for_cli(paths: &Paths) -> Result<(u32, bool)> {
    restart_with(paths, spawn_daemon).await
}

/// `restart_for_cli` with an injectable daemon start. If the old pid greets again, the old
/// daemon did not stop, and the restart fails.
async fn restart_with(paths: &Paths, spawn: impl Fn(&Paths) -> Result<()>) -> Result<(u32, bool)> {
    let old = stop_answering(paths).await;
    let pid = pid_of(&ensure_daemon_with(paths, spawn).await?).await?;
    anyhow::ensure!(
        old != Some(pid),
        "Daemon pid {pid} does not stop. See {}",
        paths.log_file().display()
    );
    Ok((pid, old.is_some()))
}

/// The pid in the greeting of the daemon behind `c`.
async fn pid_of(c: &Client) -> Result<u32> {
    hello(c)
        .await
        .map(|(_, pid)| pid)
        .context("the daemon does not answer the greeting")
}

/// Send `Request::Shutdown`. The daemon can close the connection before it writes the reply,
/// and it stops either way. A daemon that does not answer gets SIGTERM at `grace`, not after
/// the 60 s of a request. A daemon that refuses a binary at another path (`ipc::peer`) gets it
/// too.
async fn ask_to_shut_down(c: &Client, grace: tokio::time::Instant) {
    match tokio::time::timeout_at(grace, c.request(Request::Shutdown)).await {
        Ok(Err(e)) => tracing::debug!("the shutdown request failed: {e:#}"),
        Err(_) => tracing::debug!("no reply to the shutdown request in time"),
        Ok(Ok(_)) => {}
    }
}

/// If `pid` still runs at `grace` ([`SHUTDOWN_GRACE`] after the shutdown request), send it
/// SIGTERM.
async fn terminate_after_grace(pid: u32, grace: tokio::time::Instant) {
    if exited_by(pid, grace).await {
        return;
    }
    tracing::warn!("Daemon pid {pid} still runs after the shutdown request. Sending SIGTERM.");
    terminate(pid);
}

/// The process that the TUI stops: the pid of the greeting, else the pid in `daemon.lock`. Pid 0
/// and pid 1 are never a daemon: `kill(0, ..)` reaches the process group of the TUI.
fn pid_to_stop(greeted: u32, locked: Option<u32>) -> Option<u32> {
    Some(greeted)
        .filter(|&pid| pid > 1)
        .or(locked)
        .filter(|&pid| pid > 1 && pid != std::process::id())
}

/// Whether process `pid` exited by `deadline`.
async fn exited_by(pid: u32, deadline: tokio::time::Instant) -> bool {
    loop {
        if !process_alive(pid) {
            return true;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return false;
        }
        tokio::time::sleep_until(deadline.min(now + Duration::from_millis(250))).await;
    }
}

/// Poll until process `pid` is gone and the socket answers no stale daemon, until `deadline`.
/// After that, only the log can tell why.
async fn wait_for_exit(paths: &Paths, pid: Option<u32>, deadline: tokio::time::Instant) {
    while tokio::time::Instant::now() < deadline {
        if !pid.is_some_and(process_alive) && !stale_daemon_answers(paths).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    tracing::warn!(
        "Daemon pid {} is still running. See {}",
        pid.map_or_else(|| "unknown".to_owned(), |pid| pid.to_string()),
        paths.log_file().display()
    );
}

/// Whether a daemon of an older build still greets on the socket. The single-instance check of
/// the new daemon takes it for a running one, whatever the state of the process that we knew.
/// A newer daemon is no reason to wait: the next hello finds it.
async fn stale_daemon_answers(paths: &Paths) -> bool {
    let Ok(c) = Client::connect(&paths.socket()).await else {
        return false;
    };
    hello(&c)
        .await
        .is_some_and(|(build, _)| build != crate::ipc::build_id() && !is_newer(&build))
}

/// Whether a process with `pid` exists. Signal 0 delivers nothing.
fn process_alive(pid: u32) -> bool {
    signal(pid, 0)
}

/// Send SIGTERM to `pid`: the daemon stops its adapters on it as on a shutdown request.
fn terminate(pid: u32) {
    if !signal(pid, libc::SIGTERM) {
        tracing::debug!(
            "SIGTERM to pid {pid} failed: {}",
            std::io::Error::last_os_error()
        );
    }
}

/// Send `signal` to the one process `pid`. If that fails, `false`. The function refuses pid 0,
/// because `kill(2)` takes it for the process group of the caller.
#[expect(unsafe_code, reason = "kill(2) has no safe std wrapper")]
pub(super) fn signal(pid: u32, signal: libc::c_int) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid == 0 {
        return false;
    }
    // SAFETY: kill(2) touches no memory of this process. A positive pid names one process.
    unsafe { libc::kill(pid, signal) == 0 }
}

#[cfg(test)]
mod tests {
    use std::{
        pin::Pin,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
    };

    use tokio::sync::{broadcast, watch};

    use super::*;
    use crate::ipc::{self, Pushed, server::Handler};

    /// The error of a start that found no daemon to connect to.
    fn start_error(res: Result<Client>) -> String {
        match res {
            Ok(_) => panic!("connected to nothing"),
            Err(e) => format!("{e:#}"),
        }
    }

    /// What a fake daemon does with `Request::Shutdown`.
    #[derive(Clone, Copy)]
    enum OnShutdown {
        /// It stops its server after `linger`.
        Stop,
        /// An old build reads the request as another one and answers it.
        Answer,
        /// It never answers.
        Silent,
    }

    /// A daemon: `Hello` names `build` and `pid` (the first one after `late`), `Shutdown` does
    /// what `on_shutdown` says.
    struct Stale {
        build: String,
        pid: u32,
        linger: Duration,
        late: Duration,
        on_shutdown: OnShutdown,
        greeted: AtomicBool,
        shutdown: Arc<watch::Sender<bool>>,
        bcast: broadcast::Sender<Pushed>,
    }

    impl Handler for Stale {
        fn handle(&self, req: Request) -> Pin<Box<dyn Future<Output = Response> + Send + '_>> {
            Box::pin(async move {
                match req {
                    Request::Hello => {
                        if !self.greeted.swap(true, Ordering::SeqCst) {
                            tokio::time::sleep(self.late).await;
                        }
                        Response::Hello {
                            protocol: ipc::PROTOCOL_VERSION,
                            version: "old".into(),
                            build: self.build.clone(),
                            pid: self.pid,
                        }
                    }
                    Request::Shutdown => match self.on_shutdown {
                        OnShutdown::Stop => self.stop_after_linger(),
                        OnShutdown::Answer => Response::Ok,
                        OnShutdown::Silent => {
                            tokio::time::sleep(Duration::from_secs(3600)).await;
                            Response::Ok
                        }
                    },
                    _ => Response::Ok,
                }
            })
        }

        fn subscribe(&self) -> broadcast::Receiver<Pushed> {
            self.bcast.subscribe()
        }
    }

    impl Stale {
        /// Acknowledge the shutdown request and stop the server `linger` later.
        fn stop_after_linger(&self) -> Response {
            // Acknowledged at once. The server keeps greeting for `linger`.
            let (shutdown, linger) = (Arc::clone(&self.shutdown), self.linger);
            tokio::spawn(async move {
                tokio::time::sleep(linger).await;
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the fake server can end first and drop its receiver"
                )]
                let _ = shutdown.send(true);
            });
            Response::Ok
        }
    }

    /// The pid of a process that exited (the test reaped it).
    fn gone_pid() -> u32 {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    /// The pid of a process that lives for `linger`. The test reaps it then.
    fn dying_pid(linger: Duration) -> u32 {
        if linger.is_zero() {
            return gone_pid();
        }
        let mut child = std::process::Command::new("sleep")
            .arg(linger.as_secs_f32().to_string())
            .spawn()
            .unwrap();
        let pid = child.id();
        tokio::task::spawn_blocking(move || child.wait());
        pid
    }

    /// A stale daemon on the socket of `paths`. When a request asks it to shut down, the task
    /// ends.
    fn stale_daemon(paths: &Paths) -> tokio::task::JoinHandle<Result<()>> {
        daemon(paths, "stale".into(), Duration::ZERO)
    }

    /// A daemon of `build` on the socket of `paths`. After a shutdown request, it takes `linger`
    /// to stop.
    fn daemon(
        paths: &Paths,
        build: String,
        linger: Duration,
    ) -> tokio::task::JoinHandle<Result<()>> {
        late_daemon(paths, build, linger, Duration::ZERO)
    }

    /// `daemon`, with its first greeting `late`: the TUI asks while it is busy.
    fn late_daemon(
        paths: &Paths,
        build: String,
        linger: Duration,
        late: Duration,
    ) -> tokio::task::JoinHandle<Result<()>> {
        let (shutdown, rx) = watch::channel(false);
        serve_stale(
            paths,
            Stale {
                build,
                linger,
                late,
                on_shutdown: OnShutdown::Stop,
                greeted: AtomicBool::new(false),
                pid: dying_pid(linger),
                shutdown: Arc::new(shutdown),
                bcast: broadcast::channel(4).0,
            },
            rx,
        )
    }

    /// An old daemon that ignores the shutdown request (`on_shutdown`) and stops on SIGTERM. Its
    /// pid is a `sleep`. When that process is gone, its server stops.
    fn deaf_daemon(paths: &Paths, on_shutdown: OnShutdown) -> tokio::task::JoinHandle<Result<()>> {
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let pid = child.id();
        let (shutdown, rx) = watch::channel(false);
        let shutdown = Arc::new(shutdown);
        let stop = Arc::clone(&shutdown);
        tokio::task::spawn_blocking(move || {
            child.wait().unwrap();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the fake server can end first and drop its receiver"
            )]
            let _ = stop.send(true);
        });
        serve_stale(
            paths,
            Stale {
                build: "stale".into(),
                linger: Duration::ZERO,
                late: Duration::ZERO,
                on_shutdown,
                greeted: AtomicBool::new(false),
                pid,
                shutdown,
                bcast: broadcast::channel(4).0,
            },
            rx,
        )
    }

    /// `stale` on the socket of `paths` until `stop` turns true.
    fn serve_stale(
        paths: &Paths,
        stale: Stale,
        stop: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<Result<()>> {
        let listener = ipc::server::bind(&paths.socket()).unwrap();
        let handler: Arc<dyn Handler> = Arc::new(stale);
        tokio::spawn(ipc::server::serve(listener, handler, stop))
    }

    #[test]
    fn a_reaped_process_is_gone_and_this_one_is_not() {
        assert!(process_alive(std::process::id()));
        assert!(!process_alive(gone_pid()));
        assert!(!process_alive(u32::MAX));
        assert!(
            !process_alive(0),
            "pid 0 is the process group, not a process"
        );
    }

    #[test]
    fn the_greeted_pid_is_stopped_else_the_one_in_the_lock() {
        assert_eq!(pid_to_stop(4242, Some(7)), Some(4242));
        assert_eq!(pid_to_stop(0, Some(7)), Some(7));
        assert_eq!(pid_to_stop(0, None), None);
        assert_eq!(pid_to_stop(1, Some(0)), None, "never init, never the group");
        assert_eq!(
            pid_to_stop(0, Some(std::process::id())),
            None,
            "never the TUI"
        );
    }

    #[tokio::test]
    async fn an_old_daemon_that_ignores_the_shutdown_request_gets_sigterm() {
        sigterm_after_the_grace(OnShutdown::Answer).await;
    }

    #[tokio::test]
    async fn an_old_daemon_that_does_not_answer_the_shutdown_request_gets_sigterm_at_the_grace() {
        sigterm_after_the_grace(OnShutdown::Silent).await;
    }

    /// An old daemon that does `on_shutdown` gets SIGTERM [`SHUTDOWN_GRACE`] after the
    /// request. This happens also while the request waits for its answer until then. A new
    /// daemon replaces it.
    async fn sigterm_after_the_grace(on_shutdown: OnShutdown) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let old = deaf_daemon(&paths, on_shutdown);
        let asked = std::time::Instant::now();
        let started = Mutex::new(None);
        let client = ensure_daemon_with(&paths, |paths| {
            *started.lock().unwrap() = Some(daemon(paths, ipc::build_id(), Duration::ZERO));
            Ok(())
        })
        .await
        .unwrap();
        let waited = asked.elapsed();
        assert!(
            waited >= SHUTDOWN_GRACE,
            "SIGTERM after the grace: {waited:?}"
        );
        assert!(
            waited < SHUTDOWN_GRACE * 3 / 2,
            "one grace from the request, not two: {waited:?}"
        );
        assert!(old.is_finished(), "the old daemon stopped on SIGTERM");
        let (build, _) = hello(&client).await.unwrap();
        assert_eq!(
            build,
            ipc::build_id(),
            "the new daemon is the one connected"
        );
    }

    /// Hold `daemon.lock` as a daemon that wrote `pid` into it.
    fn hold_lock(paths: &Paths, pid: u32) -> std::fs::File {
        use std::io::Write as _;
        let mut file = std::fs::File::create(paths.lock_file()).unwrap();
        file.try_lock().unwrap();
        writeln!(file, "{pid}").unwrap();
        file
    }

    #[tokio::test(start_paused = true)]
    async fn a_held_lock_without_a_daemon_is_reported_and_nothing_starts() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let pid = gone_pid();
        let _held = hold_lock(&paths, pid);
        let err = start_error(ensure_daemon_with(&paths, |_| panic!("not started")).await);
        assert!(
            err.starts_with(&format!(
                "A daemon or a `schnattr login` (pid {pid}) holds the lock but does not answer. See "
            )),
            "{err}"
        );
        assert!(err.contains("daemon.log"), "{err}");
    }

    #[tokio::test(start_paused = true)]
    async fn an_old_daemon_that_greets_while_the_lock_is_waited_for_is_stopped_and_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let held = hold_lock(&paths, gone_pid());
        let older = {
            let paths = paths.clone();
            tokio::spawn(async move {
                // An older TUI starts it while this one waits for the holder of the lock.
                tokio::time::sleep(Duration::from_secs(3)).await;
                let old = stale_daemon(&paths);
                old.await.unwrap().unwrap();
                drop(held);
            })
        };
        let started = Mutex::new(None);
        let client = ensure_daemon_with(&paths, |paths| {
            assert!(
                !crate::daemon::lock_is_held(paths).unwrap(),
                "started after the lock"
            );
            *started.lock().unwrap() = Some(daemon(paths, ipc::build_id(), Duration::ZERO));
            Ok(())
        })
        .await
        .unwrap();
        assert!(older.is_finished(), "the old daemon was asked to stop");
        let (build, _) = hello(&client).await.unwrap();
        assert_eq!(
            build,
            ipc::build_id(),
            "the new daemon is the one connected"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_daemon_that_lets_go_of_the_lock_is_followed_by_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let held = hold_lock(&paths, gone_pid());
        tokio::spawn(async move {
            // `schnattr daemon stop`: the socket is gone, and the adapters stop for two seconds
            // more.
            tokio::time::sleep(Duration::from_secs(2)).await;
            drop(held);
        });
        let started = Mutex::new(None);
        let client = ensure_daemon_with(&paths, |paths| {
            assert!(
                !crate::daemon::lock_is_held(paths).unwrap(),
                "started after the lock"
            );
            *started.lock().unwrap() = Some(daemon(paths, ipc::build_id(), Duration::ZERO));
            Ok(())
        })
        .await
        .unwrap();
        assert!(started.lock().unwrap().is_some());
        assert!(hello(&client).await.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_daemon_that_holds_the_lock_and_comes_up_late_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let held = hold_lock(&paths, gone_pid());
        let starting = {
            let paths = paths.clone();
            tokio::spawn(async move {
                // Another TUI started it, and its store migrates before it listens.
                tokio::time::sleep(Duration::from_secs(3)).await;
                let current = daemon(&paths, ipc::build_id(), Duration::ZERO);
                (held, current)
            })
        };
        let client = ensure_daemon_with(&paths, |_| panic!("not started"))
            .await
            .unwrap();
        assert!(hello(&client).await.is_some());
        assert!(starting.is_finished());
    }

    #[test]
    fn a_reaped_child_leaves_no_zombie() {
        for program in ["true", "false"] {
            let child = std::process::Command::new(program).spawn().unwrap();
            let pid = child.id();
            reap(child, program).unwrap().join().unwrap();
            assert!(!process_alive(pid), "{program} is waited for, not a zombie");
        }
    }

    #[tokio::test]
    async fn the_tui_starts_the_daemon_itself() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let err = start_error(ensure_daemon(&paths).await);
        assert!(err.contains("no daemon is started from tests"), "{err}");
    }

    #[tokio::test]
    async fn a_stale_daemon_is_stopped_before_a_new_one_starts() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let old = stale_daemon(&paths);
        let err = start_error(ensure_daemon(&paths).await);
        assert!(err.contains("no daemon is started from tests"), "{err}");
        assert!(old.is_finished(), "the old daemon was asked to stop");
    }

    #[tokio::test]
    async fn a_slowly_stopping_old_daemon_is_waited_for_and_the_new_one_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        // The old daemon keeps answering hellos for a while after the shutdown request.
        let _old = daemon(&paths, "stale".into(), Duration::from_millis(1500));
        let started = Arc::new(Mutex::new(None));
        let client = ensure_daemon_with(&paths, |paths| {
            let answering = std::os::unix::net::UnixStream::connect(paths.socket()).is_ok();
            assert!(!answering, "started only once the old socket is silent");
            *started.lock().unwrap() = Some(daemon(paths, ipc::build_id(), Duration::ZERO));
            Ok(())
        })
        .await
        .unwrap();
        assert!(started.lock().unwrap().is_some());
        let (build, _) = hello(&client).await.unwrap();
        assert_eq!(
            build,
            ipc::build_id(),
            "the new daemon is the one connected"
        );
    }

    #[tokio::test]
    async fn the_cli_start_keeps_a_daemon_of_this_build() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let _current = daemon(&paths, ipc::build_id(), Duration::ZERO);
        let (_, ran) = start_with(&paths, |_| panic!("not started")).await.unwrap();
        assert!(ran);
    }

    #[tokio::test]
    async fn the_cli_restart_stops_the_old_daemon_and_starts_this_build() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let old = stale_daemon(&paths);
        let started = Arc::new(Mutex::new(None));
        let (pid, ran) = restart_with(&paths, |paths| {
            *started.lock().unwrap() = Some(daemon(paths, ipc::build_id(), Duration::ZERO));
            Ok(())
        })
        .await
        .unwrap();
        assert!(ran);
        assert!(old.is_finished(), "the old daemon was asked to stop");
        let client = Client::connect(&paths.socket()).await.unwrap();
        assert_eq!(
            pid_of(&client).await.unwrap(),
            pid,
            "the new daemon answers"
        );
    }

    #[tokio::test]
    async fn the_cli_restart_fails_when_the_old_daemon_of_this_build_keeps_serving() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        // It answers the shutdown request and keeps serving. Its pid is gone, so the SIGTERM and
        // the wait for the exit end at once, and the start finds the same daemon again.
        let (shutdown, rx) = watch::channel(false);
        let _old = serve_stale(
            &paths,
            Stale {
                build: ipc::build_id(),
                linger: Duration::ZERO,
                late: Duration::ZERO,
                on_shutdown: OnShutdown::Answer,
                greeted: AtomicBool::new(false),
                pid: gone_pid(),
                shutdown: Arc::new(shutdown),
                bcast: broadcast::channel(4).0,
            },
            rx,
        );
        let err = restart_with(&paths, |_| panic!("not started"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("does not stop"), "{err:#}");
    }

    #[tokio::test]
    async fn the_cli_restart_without_a_daemon_starts_one() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let started = Arc::new(Mutex::new(None));
        let (_, ran) = restart_with(&paths, |paths| {
            *started.lock().unwrap() = Some(daemon(paths, ipc::build_id(), Duration::ZERO));
            Ok(())
        })
        .await
        .unwrap();
        assert!(!ran);
        assert!(started.lock().unwrap().is_some());
    }

    /// A build id newer than any real one.
    fn newer_build() -> String {
        format!("1-{}", u64::MAX)
    }

    #[tokio::test]
    async fn a_newer_daemon_stays_and_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let newer = daemon(&paths, newer_build(), Duration::ZERO);
        let err = ensure_daemon_with(&paths, |_| panic!("not started"))
            .await
            .err()
            .unwrap();
        assert!(err.is::<NewerDaemon>(), "{err:#}");
        assert_eq!(
            err.to_string(),
            "A newer schnattr runs. Quit and start schnattr again."
        );
        assert!(!newer.is_finished(), "not asked to stop");
    }

    #[tokio::test]
    async fn a_newer_daemon_that_comes_up_after_the_start_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let started = Mutex::new(None);
        let err = ensure_daemon_with(&paths, |paths| {
            // The file on disk changed since this TUI started: the start runs the newer build.
            *started.lock().unwrap() = Some(daemon(paths, newer_build(), Duration::ZERO));
            Ok(())
        })
        .await
        .err()
        .unwrap();
        assert!(err.is::<NewerDaemon>(), "{err:#}");
        assert!(started.lock().unwrap().is_some());
    }

    #[tokio::test]
    async fn a_daemon_of_this_build_is_reused_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let _current = daemon(&paths, ipc::build_id(), Duration::ZERO);
        let client = ensure_daemon_with(&paths, |_| panic!("not started"))
            .await
            .unwrap();
        assert!(hello(&client).await.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_daemon_that_never_comes_up_is_waited_for_twice_and_started_once() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let spawned = AtomicUsize::new(0);
        let started = tokio::time::Instant::now();
        let err = start_error(
            ensure_daemon_with(&paths, |_| {
                spawned.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await,
        );
        assert!(err.contains("did not come up"), "{err}");
        assert!(err.contains("daemon.log"), "{err}");
        assert_eq!(
            spawned.load(Ordering::SeqCst),
            1,
            "the second wait does not spawn"
        );
        assert!(
            started.elapsed() >= Duration::from_secs(30),
            "two waits of 15 s"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_old_daemon_that_greets_late_is_stopped_and_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let old = late_daemon(
            &paths,
            "stale".into(),
            Duration::ZERO,
            Duration::from_secs(3),
        );
        let started = Mutex::new(None);
        let client = ensure_daemon_with(&paths, |paths| {
            *started.lock().unwrap() = Some(daemon(paths, ipc::build_id(), Duration::ZERO));
            Ok(())
        })
        .await
        .unwrap();
        assert!(old.is_finished(), "the old daemon was asked to stop");
        assert!(
            started.lock().unwrap().is_some(),
            "a new daemon was started"
        );
        let (build, _) = hello(&client).await.unwrap();
        assert_eq!(
            build,
            ipc::build_id(),
            "the new daemon is the one connected"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_daemon_of_this_build_that_greets_late_is_reused() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let current = late_daemon(
            &paths,
            ipc::build_id(),
            Duration::ZERO,
            Duration::from_secs(3),
        );
        let started = tokio::time::Instant::now();
        let client = ensure_daemon_with(&paths, |_| panic!("not started"))
            .await
            .unwrap();
        // The first hello runs out, and the second one gets the answer.
        let waited = started.elapsed();
        assert!(
            waited >= HELLO && waited < HELLO + LATE_HELLO,
            "the second hello got the late answer: {waited:?}"
        );
        assert!(hello(&client).await.is_some());
        assert!(!current.is_finished(), "not asked to stop");
    }

    #[tokio::test]
    async fn a_failing_start_is_reported_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let err = start_error(ensure_daemon_with(&paths, |_| anyhow::bail!("no exe")).await);
        assert_eq!(err, "no exe");
    }

    /// A server on the socket that answers every request with `Ok`, a greeting included.
    struct Mute(broadcast::Sender<Pushed>);

    impl Handler for Mute {
        fn handle(&self, _: Request) -> Pin<Box<dyn Future<Output = Response> + Send + '_>> {
            Box::pin(std::future::ready(Response::Ok))
        }

        fn subscribe(&self) -> broadcast::Receiver<Pushed> {
            self.0.subscribe()
        }
    }

    #[tokio::test]
    async fn a_server_that_does_not_greet_is_no_daemon_and_a_new_one_is_started() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        paths.ensure_dirs().unwrap();
        let listener = ipc::server::bind(&paths.socket()).unwrap();
        let handler: Arc<dyn Handler> = Arc::new(Mute(broadcast::channel(4).0));
        let (_stop, rx) = watch::channel(false);
        tokio::spawn(ipc::server::serve(listener, handler, rx));
        let client = Client::connect(&paths.socket()).await.unwrap();
        assert!(hello(&client).await.is_none());

        let started = AtomicBool::new(false);
        let err = start_error(
            ensure_daemon_with(&paths, |_| {
                started.store(true, Ordering::SeqCst);
                anyhow::bail!("start refused")
            })
            .await,
        );
        assert_eq!(err, "start refused");
        assert!(
            started.load(Ordering::SeqCst),
            "not reused, not asked to stop"
        );
    }
}
