//! The one-time move of the data and the cache folder from the macOS folders to the XDG folders
//! (the maintainer, 2026-11-20). Each command runs it first, before anything opens a file in
//! either folder.
//!
//! The steps, in this order:
//! 1. When no old folder and no marker of an unfinished rewrite exist, nothing happens. Most
//!    starts end here.
//! 2. The move lock next to the new data folder. A second schnattr waits there, and then finds
//!    the work done.
//! 3. The data folder: stop a daemon in the old folder (also when both folders exist), hold its
//!    `daemon.lock`, copy the store to `backups/before-xdg-move.db`, move the folder.
//! 4. The cache folder, only when the data folder moved or has no old copy: write the marker with the old path, move the folder, put a link at the
//!    old path to the new one.
//! 5. The stored paths: change the old cache paths in one transaction of the store, then delete
//!    the marker and the link.
//!
//! When the old and the new data folder both exist, both stay with the old cache, and the log
//! gets one warning. When only the two cache folders exist, both stay with a warning. A folder
//! leaves its old place only after a rename, or after a copy that the compare found equal.

#[cfg(test)]
mod tests;

use std::{
    ffi::OsString,
    fs,
    io::{self, IsTerminal as _},
    os::unix::ffi::{OsStrExt as _, OsStringExt as _},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow};
use tuilibr::dirs;

use crate::{
    paths::{OldFolders, Paths},
    store::{MovedPaths, Store},
};

/// The file in the new cache folder that names the old one while stored paths can name it.
const MOVED_FROM: &str = ".moved-from";

/// The copy of the store before the move of the data folder, in its `backups` folder.
const STORE_BACKUP: &str = "before-xdg-move.db";

/// The lock file of the move, next to the new data folder.
const MOVE_LOCK: &str = ".schnattr-move.lock";

/// What the user does when an old daemon blocks the move.
const QUIT_ADVICE: &str = "Nothing moved. Quit each schnattr that runs, then start schnattr again.";

/// The rename of a folder. A test replaces it to act as two volumes.
type Rename = fn(&Path, &Path) -> io::Result<()>;

/// Move the folder `from` to `to` with the shared core, and log what it did. A failed copy
/// leaves `from` as it was.
fn move_tree(from: &Path, to: &Path, rename: Rename, notes: &mut Notes) -> Result<()> {
    let other_volume = dirs::OtherVolume::Copy { remove_old: true };
    let moved = dirs::move_once_with(from, to, other_volume, rename)
        .with_context(|| format!("move {} to {}", from.display(), to.display()))?;
    match moved {
        dirs::Moved::Renamed => {
            notes.info(format!("Moved {} to {}.", from.display(), to.display()));
        }
        dirs::Moved::Copied => {
            notes.info(format!(
                "{} is on another volume than {}. Copied it.",
                from.display(),
                to.display()
            ));
            notes.info(format!("Deleted {} after the copy.", from.display()));
        }
        dirs::Moved::CopiedOldStays(e) => notes.warn(format!(
            "The copy in {} is complete, but schnattr cannot delete {}: {e}. Delete it by hand.",
            to.display(),
            from.display()
        )),
        other @ (dirs::Moved::NoOld | dirs::Moved::NewExists | dirs::Moved::LeftOnOtherVolume) => {
            return Err(anyhow!(
                "nothing moved ({other:?}), a folder changed during the move"
            ));
        }
    }
    Ok(())
}

/// The parts of the move that a test replaces.
#[derive(Debug, Clone, Copy)]
struct Seams {
    rename: Rename,
    /// How long the move waits for a daemon in the old data folder to stop.
    stop_wait: Duration,
}

/// The real file system and the real wait.
const REAL: Seams = Seams {
    rename: |from, to| fs::rename(from, to),
    stop_wait: Duration::from_secs(30),
};

/// Move the old folders of `old` to the folders of `paths`, one time. An error stops the
/// command. Then each folder that did not move is whole at its old place, and the next start
/// tries again.
pub(crate) fn run(paths: &Paths, old: &OldFolders) -> Result<()> {
    let mut notes = Notes::default();
    let moved = run_with(paths, old, REAL, &mut notes);
    notes.publish();
    moved
}

/// `run` with the parts that a test replaces.
fn run_with(paths: &Paths, old: &OldFolders, seams: Seams, notes: &mut Notes) -> Result<()> {
    if !work_left(paths, old) {
        return Ok(());
    }
    let _lock = move_lock(paths)?;
    let data =
        move_data(paths, old, seams, notes).context("schnattr cannot move its data folder")?;
    // The data and the cache move as a pair: the store that the rewrite changes is always the
    // store that moved, and an old store that stays keeps its cache.
    if data != DataFolder::Stayed {
        move_cache(paths, old, seams, notes).context("schnattr cannot move its cache folder")?;
    }
    finish_cache(paths, old, notes);
    Ok(())
}

/// What `move_data` found and did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DataFolder {
    /// No old data folder exists.
    NoOldCopy,
    /// The old data folder is the new one now.
    Moved,
    /// The old and the new data folder both exist, and both stay.
    Stayed,
}

/// Whether an old folder, the link of the cache move or the marker of an unfinished rewrite
/// exists. Without them, no step has work.
fn work_left(paths: &Paths, old: &OldFolders) -> bool {
    old_present(&old.data_dir, &paths.data_dir)
        || old_present(&old.cache_dir, &paths.cache_dir)
        || links_to(&old.cache_dir, &paths.cache_dir)
        || present(&marker(paths))
}

/// The marker of the rewrite in the new cache folder.
fn marker(paths: &Paths) -> PathBuf {
    paths.cache_dir.join(MOVED_FROM)
}

/// The move lock, after a wait for another schnattr that moves. It is outside both old folders,
/// because a rename moves those.
fn move_lock(paths: &Paths) -> Result<fs::File> {
    let path = paths.data_dir.with_file_name(MOVE_LOCK);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    file.lock()
        .with_context(|| format!("lock {}", path.display()))?;
    Ok(file)
}

/// Move the old data folder, when the new one does not exist. First a daemon in the old folder
/// stops, also when both folders exist: this build never uses the old folder, so a daemon there
/// is always a second daemon on the same accounts. Before the move, the store gets a copy.
fn move_data(
    paths: &Paths,
    old: &OldFolders,
    seams: Seams,
    notes: &mut Notes,
) -> Result<DataFolder> {
    let (from, to) = (&old.data_dir, &paths.data_dir);
    if !old_present(from, to) {
        return Ok(DataFolder::NoOldCopy);
    }
    let old_paths = Paths {
        data_dir: from.clone(),
        ..paths.clone()
    };
    stop_daemon(&old_paths, seams.stop_wait, notes)?;
    if present(to) {
        notes.both_data(old, paths);
        return Ok(DataFolder::Stayed);
    }
    let _held = hold_daemon_lock(&old_paths)?;
    let backed_up = back_up_store(&old_paths)?;
    move_tree(from, to, seams.rename, notes)
        .with_context(|| format!("{} stays as it was", from.display()))?;
    if backed_up {
        let backup = crate::store::backup_dir(&paths.store_db()).join(STORE_BACKUP);
        notes.info(format!(
            "The copy of the store from before the move is {}. Delete it when schnattr runs well.",
            backup.display()
        ));
    }
    Ok(DataFolder::Moved)
}

/// Stop a daemon that serves in the old data folder. A daemon that does not stop is an error,
/// because a second daemon on the same accounts must never start. Each daemon holds its lock
/// while it serves, so a free lock means that no daemon runs there.
fn stop_daemon(old: &Paths, wait: Duration, notes: &mut Notes) -> Result<()> {
    if !crate::daemon::lock_is_held(old)? {
        return Ok(());
    }
    notes.info(format!(
        "A daemon or a `schnattr login` holds the lock of {}. Stopping the daemon, or waiting for the login.",
        old.data_dir.display()
    ));
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(crate::tui::stop_for_move(old, wait))
        .map_err(|e| anyhow!("{e:#}. {QUIT_ADVICE}"))?;
    notes.info(format!("The lock of {} is free.", old.data_dir.display()));
    Ok(())
}

/// The lock of the old daemon, held for the move. A daemon that starts now fails on it.
fn hold_daemon_lock(old: &Paths) -> Result<fs::File> {
    let path = old.lock_file();
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => Err(anyhow!(
            "A daemon or a `schnattr login` took the lock of {}. {QUIT_ADVICE}",
            old.data_dir.display()
        )),
        Err(fs::TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("lock {}", path.display()))
        }
    }
}

/// The three files of the store, with the suffixes that SQLite gives them.
const STORE_SUFFIXES: [&str; 3] = ["", "-wal", "-shm"];

/// Copy the store files to `backups/before-xdg-move.db` next to the store. No daemon runs, so
/// the file copies agree. The copies of an earlier, failed run give way first, so that no old
/// `-wal` file meets a newer copy. Without a store, `false`.
fn back_up_store(old: &Paths) -> Result<bool> {
    let store = old.store_db();
    if !store.is_file() {
        return Ok(false);
    }
    let backup = crate::store::backup_dir(&store).join(STORE_BACKUP);
    if let Some(dir) = backup.parent() {
        fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    for suffix in STORE_SUFFIXES {
        let target = with_suffix(&backup, suffix);
        if present(&target) {
            fs::remove_file(&target).with_context(|| format!("delete {}", target.display()))?;
        }
    }
    for suffix in STORE_SUFFIXES {
        let source = with_suffix(&store, suffix);
        if !source.is_file() {
            continue;
        }
        let target = with_suffix(&backup, suffix);
        let part = with_suffix(&target, ".part");
        fs::copy(&source, &part)
            .and_then(|_| fs::rename(&part, &target))
            .with_context(|| format!("copy {} to {}", source.display(), target.display()))?;
    }
    Ok(true)
}

/// `path` with `suffix` added to its file name.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Move the old cache folder, when the new one does not exist. The marker goes along, and a
/// link at the old path keeps the stored paths in reach until the rewrite.
fn move_cache(paths: &Paths, old: &OldFolders, seams: Seams, notes: &mut Notes) -> Result<()> {
    let (from, to) = (&old.cache_dir, &paths.cache_dir);
    if !old_present(from, to) || links_to(from, to) {
        return Ok(());
    }
    if present(to) {
        notes.both(from, to);
        return Ok(());
    }
    let marker = from.join(MOVED_FROM);
    fs::write(&marker, from.as_os_str().as_bytes())
        .with_context(|| format!("write {}", marker.display()))?;
    move_tree(from, to, seams.rename, notes)
        .with_context(|| format!("{} stays as it was", from.display()))?;
    match std::os::unix::fs::symlink(to, from) {
        Ok(()) => notes.info(format!(
            "Put a link at {} to {} until the store names the new folder.",
            from.display(),
            to.display()
        )),
        Err(e) => notes.warn(format!(
            "schnattr cannot put a link at {} to {}: {e}. Until the store names the new folder, \
             it shows no stored pictures.",
            from.display(),
            to.display()
        )),
    }
    Ok(())
}

/// Change the stored paths below the old cache folder, then delete the marker and the link. A
/// failure leaves both, so the next start tries again, and the link keeps the files in reach.
fn finish_cache(paths: &Paths, old: &OldFolders, notes: &mut Notes) {
    let marker = marker(paths);
    if let Ok(text) = fs::read(&marker) {
        let from = PathBuf::from(OsString::from_vec(text));
        match rewrite_store(&paths.store_db(), &from, &paths.cache_dir) {
            Ok(moved) => notes.rewritten(&from, &paths.cache_dir, moved),
            Err(e) => {
                notes.warn(format!(
                    "The store still names {}: {e:#}. The next start tries again.",
                    from.display()
                ));
                return;
            }
        }
        if let Err(e) = fs::remove_file(&marker) {
            notes.warn(format!("schnattr cannot delete {}: {e}.", marker.display()));
            return;
        }
    }
    if links_to(&old.cache_dir, &paths.cache_dir) {
        match fs::remove_file(&old.cache_dir) {
            Ok(()) => notes.info(format!("Deleted the link {}.", old.cache_dir.display())),
            Err(e) => notes.warn(format!(
                "schnattr cannot delete the link {}: {e}.",
                old.cache_dir.display()
            )),
        }
    }
}

/// Point the paths of the store at `store_path` from `from` to `to`. Without a store, `None`.
fn rewrite_store(store_path: &Path, from: &Path, to: &Path) -> Result<Option<MovedPaths>> {
    if !store_path.is_file() {
        return Ok(None);
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let store = Store::open(store_path).await?;
            let moved = store.move_cache_paths(from, to).await;
            store.close().await;
            moved.map(Some)
        })
}

/// Whether something (a file, a folder or a link) is at `path`.
fn present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Whether an old folder is at `old` that is not the folder `new` under another name: an XDG
/// variable that names the old folder, or a link between the two. Else the move stops the live
/// daemon and calls its folder old.
fn old_present(old: &Path, new: &Path) -> bool {
    present(old)
        && !matches!((fs::canonicalize(old), fs::canonicalize(new)), (Ok(a), Ok(b)) if a == b)
}

/// Whether `link` is a link to `target`.
fn links_to(link: &Path, target: &Path) -> bool {
    fs::read_link(link).is_ok_and(|to| to == target)
}

/// The lines of the move that wait for the log.
static PENDING: Mutex<Vec<Note>> = Mutex::new(Vec::new());

/// One line of the move.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Note {
    warning: bool,
    text: String,
}

/// The lines of one run of the move. The move runs before the log opens, so the lines wait
/// in [`PENDING`] for [`log_notes`].
#[derive(Debug, Default)]
struct Notes(Vec<Note>);

impl Notes {
    /// A step of the move.
    fn info(&mut self, text: String) {
        self.0.push(Note {
            warning: false,
            text,
        });
    }

    /// A problem that does not stop the command.
    fn warn(&mut self, text: String) {
        self.0.push(Note {
            warning: true,
            text,
        });
    }

    /// The old and the new folder both exist.
    fn both(&mut self, old: &Path, new: &Path) {
        self.warn(format!(
            "{} and {} both exist. schnattr uses {} and leaves {} as it is. Delete {} when it \
             holds nothing that you need.",
            old.display(),
            new.display(),
            new.display(),
            old.display(),
            old.display()
        ));
    }

    /// The old and the new data folder both exist. The old cache stays with the old store, so
    /// one warning names all three folders.
    fn both_data(&mut self, old: &OldFolders, paths: &Paths) {
        let cache = if old_present(&old.cache_dir, &paths.cache_dir) {
            format!(", and its cache {} stays too", old.cache_dir.display())
        } else {
            String::new()
        };
        self.warn(format!(
            "{} and {} both exist. schnattr uses {} and leaves {} as it is{cache}. Delete the old \
             folders when they hold nothing that you need.",
            old.data_dir.display(),
            paths.data_dir.display(),
            paths.data_dir.display(),
            old.data_dir.display(),
        ));
    }

    /// The result of the rewrite of the store.
    fn rewritten(&mut self, from: &Path, to: &Path, moved: Option<MovedPaths>) {
        let Some(moved) = moved else {
            self.info(format!("No store names {}.", from.display()));
            return;
        };
        self.info(format!(
            "The store names {} in place of {} now ({} rows).",
            to.display(),
            from.display(),
            moved.rows
        ));
        if moved.unreadable > 0 {
            self.warn(format!(
                "{} stored messages that name {} do not parse. They keep the old paths.",
                moved.unreadable,
                from.display()
            ));
        }
    }

    /// Print the lines on a terminal, and keep them for the log.
    #[expect(
        clippy::print_stderr,
        reason = "the move runs before the log, and the user must see it"
    )]
    fn publish(self) {
        if io::stderr().is_terminal() {
            for note in &self.0 {
                eprintln!("schnattr: {}", note.text);
            }
        }
        PENDING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(self.0);
    }
}

/// Write the lines of the move into the log, once the log is open.
pub(crate) fn log_notes() {
    let notes = std::mem::take(&mut *PENDING.lock().unwrap_or_else(PoisonError::into_inner));
    for note in notes {
        if note.warning {
            tracing::warn!("{}", note.text);
        } else {
            tracing::info!("{}", note.text);
        }
    }
}
