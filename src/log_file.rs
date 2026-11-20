//! The daemon log, capped. Past `LOG_CAP` bytes, it moves to `daemon.log.1` (it replaces the
//! one before) and starts over. So a daemon that runs for months cannot fill the disk. Every
//! log line goes through here, panics too (`cli::log_panics`). What the process prints to
//! stdout / stderr still goes where its launcher pointed them.
//!
//! The daemon and each TUI append to the same file. Appends are whole lines. The size comes
//! from the file and not from a count of our own writes. One writer at a time moves the file
//! aside (`flock`), so a second writer follows the move and does not repeat it.

use std::{
    cell::Cell,
    fs::{File, OpenOptions, Permissions},
    io::{self, Write},
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

/// The size at which the log starts over.
pub(crate) const LOG_CAP: u64 = 10 * 1024 * 1024;

pub(crate) struct CappedLog {
    path: PathBuf,
    cap: u64,
    /// The open file. Other processes append to the same path.
    file: Mutex<File>,
}

impl CappedLog {
    /// Open `path` for appending. A log already past `cap` moves aside first.
    pub(crate) fn open(path: PathBuf, cap: u64) -> io::Result<Self> {
        let log = Self {
            file: Mutex::new(open_append(&path)?),
            path,
            cap,
        };
        log.keep_under_cap(&mut log.lock())?;
        Ok(log)
    }

    /// The open file. A panic while a thread held it does not stop the log.
    fn lock(&self) -> std::sync::MutexGuard<'_, File> {
        self.file.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// If the file is at its cap, start over before a write. The size is the size of the file,
    /// so the writes of the other processes count too.
    fn keep_under_cap(&self, file: &mut File) -> io::Result<()> {
        if file.metadata()?.len() < self.cap {
            return Ok(());
        }
        self.start_over(file)
    }

    /// `daemon.log` becomes `daemon.log.1`, and the writer opens a new `daemon.log`. Under the
    /// `flock`, only the first writer moves the file. A writer that comes later finds a new file
    /// at the path and only opens it.
    fn start_over(&self, file: &mut File) -> io::Result<()> {
        file.lock()?;
        let moved = self.move_aside(file);
        let unlocked = file.unlock();
        moved?;
        unlocked?;
        *file = open_append(&self.path)?;
        Ok(())
    }

    /// Rename the path to `.1` while it is still the file that `file` writes to.
    fn move_aside(&self, file: &File) -> io::Result<()> {
        let open = file.metadata()?;
        let Ok(current) = std::fs::metadata(&self.path) else {
            return Ok(());
        };
        if (current.dev(), current.ino()) != (open.dev(), open.ino()) {
            return Ok(());
        }
        let mut old = self.path.clone().into_os_string();
        old.push(".1");
        std::fs::rename(&self.path, old)
    }
}

/// Open `path` for appending. If the file is missing, make it. The log names accounts and
/// chats, so it is owner-only, for any umask of the process that made it.
pub(crate) fn open_append(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    file.set_permissions(Permissions::from_mode(0o600))?;
    Ok(file)
}

thread_local! {
    /// True while this thread holds the lock of a `CappedLog`.
    static WRITING: Cell<bool> = const { Cell::new(false) };
}

/// Whether this thread is inside the log writer. A panic there must not log. The thread holds
/// the lock, and a second `lock` on the same thread deadlocks.
pub(crate) fn writing() -> bool {
    WRITING.get()
}

/// Marks this thread as inside the log writer until the guard drops.
pub(crate) struct Writing;

impl Writing {
    pub(crate) fn enter() -> Self {
        WRITING.set(true);
        Self
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        WRITING.set(false);
    }
}

/// tracing writes through `&CappedLog` (its `MakeWriter` for `Arc<W>`).
impl Write for &CappedLog {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _writing = Writing::enter();
        let mut file = self.lock();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a failed move only lets the log grow, and the log must not fail for it"
        )]
        let _ = self.keep_under_cap(&mut file);
        file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let _writing = Writing::enter();
        self.lock().flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_moves_aside_at_its_cap_and_starts_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        let old = dir.path().join("daemon.log.1");
        std::fs::write(&path, vec![b'x'; 120]).unwrap();
        // Over the cap already: the open moves it aside.
        let log = CappedLog::open(path.clone(), 100).unwrap();
        assert_eq!(std::fs::metadata(&old).unwrap().len(), 120);
        let mut w = &log;
        w.write_all(&[b'a'; 60]).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 60);
        // The file keeps the write that reaches the cap, then starts over.
        w.write_all(&[b'b'; 40]).unwrap();
        w.write_all(b"c").unwrap();
        w.flush().unwrap();
        assert_eq!(std::fs::metadata(&old).unwrap().len(), 100);
        assert_eq!(std::fs::read(&path).unwrap(), b"c");
    }

    #[test]
    fn two_writers_share_the_cap_and_move_the_log_aside_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        let old = dir.path().join("daemon.log.1");
        let daemon = CappedLog::open(path.clone(), 100).unwrap();
        let tui = CappedLog::open(path.clone(), 100).unwrap();
        (&daemon).write_all(&[b'd'; 60]).unwrap();
        // The size of the file counts, not the bytes of one writer.
        (&tui).write_all(&[b't'; 40]).unwrap();
        (&daemon).write_all(b"a").unwrap();
        // The second writer follows the move and does not move the new file over the old one.
        (&tui).write_all(b"b").unwrap();
        assert_eq!(std::fs::metadata(&old).unwrap().len(), 100);
        assert_eq!(std::fs::read(&path).unwrap(), b"ab");
    }

    #[test]
    fn the_log_is_owner_only_whatever_the_umask() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        std::fs::write(&path, b"old line\n").unwrap();
        std::fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        let _log = CappedLog::open(path.clone(), LOG_CAP).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
