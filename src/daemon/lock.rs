//! One daemon per data directory: the exclusive lock on `daemon.lock` and the pid in it.

use std::{
    io::{Seek as _, Write as _},
    time::Duration,
};

use anyhow::{Result, anyhow};

use crate::{
    ipc::{self, Request, Response},
    paths::Paths,
};

/// How long a starting daemon waits for the lock of a daemon on its way out. The old process
/// keeps `daemon.lock` while its adapters stop, after its socket is already gone.
const LOCK_WAIT: Duration = Duration::from_secs(10);

/// Refuse to start next to a running daemon: two of them both open the protocol stores
/// and the second silently takes over the socket. The returned file holds an exclusive
/// `flock` for the life of the process.
pub(crate) async fn single_instance(paths: &Paths) -> Result<std::fs::File> {
    if let Ok(c) = ipc::client::Client::connect(&paths.socket()).await
        && let Ok(Response::Hello { pid, .. }) = c.request(Request::Hello).await
    {
        anyhow::bail!("another daemon is already running (pid {pid})");
    }
    lock_within(paths, LOCK_WAIT).await
}

/// The exclusive lock on `daemon.lock`, retried for `wait`: a daemon shutting down holds it a
/// few seconds longer than its socket.
pub(super) async fn lock_within(paths: &Paths, wait: Duration) -> Result<std::fs::File> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if let Some(file) = try_lock(&paths.lock_file())? {
            write_pid(&file)?;
            return Ok(file);
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "a daemon or a `schnattr login` holds {} (a stale socket?)",
            paths.lock_file().display()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Write the pid of this process into the held lock file, so a TUI can stop a holder that
/// does not answer on the socket.
fn write_pid(mut file: &std::fs::File) -> Result<()> {
    file.set_len(0)?;
    file.seek(std::io::SeekFrom::Start(0))?;
    writeln!(file, "{}", std::process::id())?;
    file.flush()?;
    Ok(())
}

/// Whether a process holds `daemon.lock`: a daemon that starts, serves or stops, also while it
/// does not answer on the socket. The probe holds the lock only for this call, and it makes no
/// file: without one, no process holds the lock.
pub(crate) fn lock_is_held(paths: &Paths) -> Result<bool> {
    let path = paths.lock_file();
    match std::fs::File::open(&path) {
        Ok(file) => Ok(lock_file(file, &path)?.is_none()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(anyhow!("open {}: {e}", path.display())),
    }
}

/// The pid that the holder of `daemon.lock` wrote. An empty or unreadable file gives `None`.
/// The pid is current only while [`lock_is_held`]. A daemon of a build before this pid writes
/// nothing. It leaves the pid of an earlier daemon, which can name an unrelated process by now.
pub(crate) fn lock_holder(paths: &Paths) -> Option<u32> {
    std::fs::read_to_string(paths.lock_file())
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// `None` while another process holds the lock.
fn try_lock(path: &std::path::Path) -> Result<Option<std::fs::File>> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    lock_file(file, path)
}

/// `file` with its exclusive lock, `None` while another process holds it.
fn lock_file(file: std::fs::File, path: &std::path::Path) -> Result<Option<std::fs::File>> {
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(anyhow!("lock {}: {e}", path.display())),
    }
}
