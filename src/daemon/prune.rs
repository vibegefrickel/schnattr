//! Daily housekeeping. The daemon holds the media cache to its size cap, oldest files first.
//! Attachments that pointed at an evicted file become pointer-only again, so the TUI downloads
//! them and does not open a missing path. The daemon never deletes messages, and the TUI can
//! download the files again. Then the daemon copies the store (`BACKUPS_KEPT` daily copies) and
//! optimizes it.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result};

use super::Daemon;
use crate::{
    adapters::common,
    ipc::Push,
    model::Network,
    paths::Paths,
    store::{Backups, Store},
};

/// Adapters connect and finish their start-up imports by then.
const FIRST_RUN_DELAY: Duration = Duration::from_secs(60);
const EVERY: Duration = Duration::from_hours(24);
/// How often the loop reads the wall clock. Tokio timers stop while the Mac sleeps, so a
/// 24 h sleep can last for days.
const TICK: Duration = Duration::from_mins(10);
/// The subdirectory of the cache directory where the TUI keeps converted pictures.
const THUMBS: &str = "thumbs";
/// The recordings of the TUI under the cache directory. A sent voice message stays as the file
/// of our own echo until the cap takes it, and `o` then downloads it again.
const VOICE: &str = "voice";
/// The count of daily store copies that `store::backup_dir` keeps.
pub(super) const BACKUPS_KEPT: usize = 3;

/// The daily run and every logout hold this while they make a store copy.
static BACKUP: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What one run removed, for the log line.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct CacheSummary {
    pub evicted_files: usize,
    pub detached_attachments: usize,
    pub cached_bytes: u64,
}

impl std::fmt::Display for CacheSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "media cache: {} files evicted for the cap, {} attachments detached, {} cached",
            self.evicted_files,
            self.detached_attachments,
            tuilibr::frame::byte_size(self.cached_bytes)
        )
    }
}

struct MediaFile {
    path: PathBuf,
    mtime: SystemTime,
    size: u64,
}

/// The files that [`evict_media`] deleted, and what is left.
#[derive(Debug, Default)]
pub(super) struct Eviction {
    pub evicted: Vec<PathBuf>,
    pub remaining_bytes: u64,
}

/// A temporary file of a download older than this is the leftover of a crash. The writer that
/// made it is gone, so the daily scan removes it and does not count it under the cap.
const STALE_PART: Duration = Duration::from_secs(3600);

/// A gallery folder of the TUI older than this goes. The TUI writes the folder of a chat again
/// on each open, so only the links of chats that nobody opened in a day go.
const GALLERY_AGE: Duration = Duration::from_hours(24);

/// Remove the gallery folders in `dir` that are older than `GALLERY_AGE` by their modification
/// time. A logout or the cap can remove the targets, so old links can dangle. The answer is the
/// count for the log.
fn remove_old_galleries(dir: &Path, now: SystemTime) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age >= GALLERY_AGE))
        })
        .filter(|entry| std::fs::remove_dir_all(entry.path()).is_ok())
        .count()
}

/// Regular files directly inside `dir`. `avatars/` is a subdirectory and stays. This function
/// never counts a temporary file of a download, and a stale one goes.
fn media_files(dir: &Path) -> Vec<MediaFile> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok().filter(std::fs::Metadata::is_file)?;
            if common::is_temporary_name(&e.file_name().to_string_lossy()) {
                let stale = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age > STALE_PART);
                if stale {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "a stale part file that stays goes in the next prune"
                    )]
                    let _ = std::fs::remove_file(e.path());
                }
                return None;
            }
            Some(MediaFile {
                path: e.path(),
                mtime: meta.modified().ok()?,
                size: meta.len(),
            })
        })
        .collect()
}

/// Delete the oldest files until what remains fits `cap_bytes`. Age alone removes nothing.
/// The files in `keep` stay, because the outbox still sends them.
pub(super) fn evict_media(dirs: &[PathBuf], cap_bytes: u64, keep: &HashSet<PathBuf>) -> Eviction {
    let mut files: Vec<MediaFile> = dirs.iter().flat_map(|d| media_files(d)).collect();
    files.sort_by_key(|f| f.mtime);
    let mut out = Eviction {
        remaining_bytes: files.iter().map(|f| f.size).sum(),
        ..Eviction::default()
    };
    for f in files {
        if out.remaining_bytes <= cap_bytes {
            break;
        }
        if keep.contains(&f.path) {
            continue;
        }
        if let Err(e) = std::fs::remove_file(&f.path) {
            tracing::warn!("media cache: remove {}: {e}", f.path.display());
            continue;
        }
        out.remaining_bytes -= f.size;
        out.evicted.push(f.path);
    }
    out
}

/// The directories under the cap: the media of each account, the pictures that the TUI
/// converts for display (`thumbs/`), the voice recordings (`voice/`), and the loop files of the
/// videos and animations in the timeline (`loops/`). The TUI makes a missing picture or loop
/// again. The cap does not count avatars.
/// The iMessage media are APFS clones of files that Messages keeps, so they cost no space and
/// stay outside the cap. An eviction only makes the next start clone them again.
fn cache_dirs<'a>(paths: &Paths, accounts: impl Iterator<Item = &'a String>) -> Vec<PathBuf> {
    accounts
        .filter(|account| account.as_str() != Network::Imessage.name())
        .map(|account| paths.media_dir(account))
        .chain([
            paths.cache_dir.join(THUMBS),
            paths.cache_dir.join(VOICE),
            paths.loops_dir(),
        ])
        .collect()
}

/// Whether a day passed since the last run. A clock that the user set back also counts, so
/// the run never stalls.
fn is_due(last: SystemTime, now: SystemTime) -> bool {
    now.duration_since(last)
        .map_or(true, |elapsed| elapsed >= EVERY)
}

impl Daemon {
    /// Once after start-up, then daily by the wall clock, which also runs while the Mac sleeps.
    #[expect(clippy::infinite_loop, reason = "runs for the daemon's lifetime")]
    pub(super) async fn housekeeping_loop(self: Arc<Self>) {
        tokio::time::sleep(FIRST_RUN_DELAY).await;
        loop {
            let started = SystemTime::now();
            self.trim_and_report().await;
            self.remove_old_galleries().await;
            self.back_up().await;
            self.upkeep().await;
            while !is_due(started, SystemTime::now()) {
                tokio::time::sleep(TICK).await;
            }
        }
    }

    /// Hold the media cache to its cap, and log the outcome.
    pub(super) async fn trim_and_report(&self) {
        match self.trim_media_cache(self.media_cache_mb).await {
            Ok(summary) => tracing::info!("{summary}"),
            Err(e) => tracing::warn!("media cache trim failed: {e:#}"),
        }
    }

    /// The gallery folders that nobody opened in a day. This function logs the count.
    pub(super) async fn remove_old_galleries(&self) {
        let dir = self.paths.gallery_dir();
        match tokio::task::spawn_blocking(move || remove_old_galleries(&dir, SystemTime::now()))
            .await
        {
            Ok(0) => {}
            Ok(removed) => tracing::info!("removed {removed} old gallery folders"),
            Err(e) => tracing::warn!("gallery cleanup failed: {e}"),
        }
    }

    /// `Store::optimize`. This function logs a failure.
    pub(super) async fn upkeep(&self) {
        if let Err(e) = self.store.optimize().await {
            tracing::warn!("store upkeep failed: {e:#}");
        }
    }

    /// Today's copy of the store, unless there is one.
    pub(super) async fn back_up(&self) {
        back_up_store(&self.store, &self.paths).await;
    }

    /// One housekeeping pass. The caller gives the cap, so tests control it.
    pub(super) async fn trim_media_cache(&self, media_cache_mb: u64) -> Result<CacheSummary> {
        let dirs = cache_dirs(&self.paths, self.adapters.keys());
        let cap_bytes = media_cache_mb.saturating_mul(1024 * 1024);
        let keep: HashSet<PathBuf> = self
            .store
            .outbox_paths()
            .await?
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let eviction = tokio::task::spawn_blocking(move || evict_media(&dirs, cap_bytes, &keep))
            .await
            .context("media cache task")?;
        let evicted: HashSet<PathBuf> = eviction.evicted.iter().cloned().collect();
        let detached_attachments = self.detach_attachments(&evicted).await?;
        Ok(CacheSummary {
            evicted_files: eviction.evicted.len(),
            detached_attachments,
            cached_bytes: eviction.remaining_bytes,
        })
    }

    /// Attachments cached at `path` lose their `local_path`. Clients get the message again.
    async fn detach_attachments(&self, paths: &HashSet<PathBuf>) -> Result<usize> {
        if paths.is_empty() {
            return Ok(0);
        }
        let found = self.store.messages_with_local_paths(paths).await?;
        let n = found.len();
        for found in found {
            let detach = |m: &mut crate::model::Message| {
                for a in &mut m.attachments {
                    if a.local_path.as_ref().is_some_and(|p| paths.contains(p)) {
                        a.local_path = None;
                    }
                }
                true
            };

            if let Some(m) = self.store.update_message(&found.id, detach).await? {
                self.broadcast(m.conv.account.clone(), Push::Message(m));
            }
        }
        Ok(n)
    }
}

/// `Store::backup` into the backup directory. This function logs the outcome.
pub(super) async fn back_up_store(store: &Store, paths: &Paths) {
    // One copy at a time. Two writers share the same partial file.
    let _one_at_a_time = BACKUP.lock().await;
    match store
        .backup(&crate::store::backup_dir(&paths.store_db()), BACKUPS_KEPT)
        .await
    {
        Ok(Some(path)) => tracing::info!("store copied to {}", path.display()),
        Ok(None) => {}
        Err(e) => tracing::warn!("store backup failed: {e:#}"),
    }
}

/// `Store::replace_backups` into the backup directory after a logout. This function logs the
/// outcome and returns it for the CLI, which has no log.
pub(crate) async fn replace_backups(store: &Store, paths: &Paths) -> Backups {
    // The daily copy writes the same partial file, and it must not land in a cleared directory.
    let _one_at_a_time = BACKUP.lock().await;
    let backups = store
        .replace_backups(&crate::store::backup_dir(&paths.store_db()))
        .await;
    if backups.complete() {
        tracing::info!("{backups}");
    } else {
        tracing::warn!("{backups}");
    }
    backups
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: Duration = Duration::from_hours(24);

    /// A file of `size` bytes with its mtime `age` before `now`.
    fn file(dir: &Path, name: &str, size: usize, now: SystemTime, age: Duration) -> PathBuf {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, vec![b'x'; size]).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(now - age)
            .unwrap();
        path
    }

    #[test]
    fn old_files_stay_while_the_cache_fits() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let old = file(dir.path(), "1-0-old.jpg", 10, now, 1000 * DAY);
        let fresh = file(dir.path(), "2-0-fresh.jpg", 10, now, DAY);
        let avatar = file(dir.path(), "avatars/a.img", 10, now, 1000 * DAY);
        let out = evict_media(&[dir.path().to_path_buf()], 20, &HashSet::new());
        assert!(out.evicted.is_empty());
        assert_eq!(out.remaining_bytes, 20, "subdirectories are not counted");
        assert!(old.exists() && fresh.exists() && avatar.exists());
    }

    #[test]
    fn the_cap_evicts_oldest_first_across_accounts_but_not_subdirectories() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let signal = dir.path().join("signal");
        let telegram = dir.path().join("telegram");
        let oldest = file(&telegram, "t1.bin", 40, now, 30 * DAY);
        let middle = file(&signal, "s1.bin", 40, now, 20 * DAY);
        let newest = file(&signal, "s2.bin", 40, now, 10 * DAY);
        let avatar = file(&signal, "avatars/a.img", 40, now, 100 * DAY);
        let out = evict_media(&[signal, telegram], 50, &HashSet::new());
        assert_eq!(out.evicted, vec![oldest.clone(), middle.clone()]);
        assert_eq!(out.remaining_bytes, 40);
        assert!(!oldest.exists() && !middle.exists() && newest.exists() && avatar.exists());
    }

    #[test]
    fn temporary_files_of_downloads_are_never_counted_and_stale_ones_go() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let kept = file(dir.path(), "7-0000-0-a.png", 40, now, 10 * DAY);
        let stale = file(dir.path(), ".7-0000-1-b.png.123.4.tmp", 40, now, 2 * DAY);
        let fresh = file(
            dir.path(),
            ".7-0000-2-c.png.123.5.tmp",
            40,
            now,
            Duration::from_secs(60),
        );
        let out = evict_media(&[dir.path().to_path_buf()], 1000, &HashSet::new());
        assert!(out.evicted.is_empty());
        assert_eq!(
            out.remaining_bytes, 40,
            "a part file never counts under the cap"
        );
        assert!(kept.exists() && fresh.exists());
        assert!(
            !stale.exists(),
            "a part file older than an hour is a leftover"
        );
    }

    #[test]
    fn thumbnails_count_under_the_cap_and_go_oldest_first_with_the_media() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        let accounts = ["signal".to_owned(), "imessage".to_owned()];
        let dirs = cache_dirs(&paths, accounts.iter());
        assert_eq!(
            dirs,
            [
                paths.media_dir("signal"),
                paths.cache_dir.join("thumbs"),
                paths.cache_dir.join("voice"),
                paths.loops_dir()
            ],
            "the iMessage clones stay outside the cap, the recordings and the loops are inside"
        );
        let now = SystemTime::now();
        let media = paths.media_dir("signal");
        let old_thumb = file(&paths.cache_dir, "thumbs/old.png", 40, now, 30 * DAY);
        let media_file = file(&media, "s1.bin", 40, now, 20 * DAY);
        let new_thumb = file(&paths.cache_dir, "thumbs/new.png", 40, now, 10 * DAY);
        let avatar = file(&media, "avatars/a.img", 40, now, 100 * DAY);
        let out = evict_media(&dirs, 50, &HashSet::new());
        assert_eq!(out.evicted, vec![old_thumb, media_file]);
        assert_eq!(out.remaining_bytes, 40);
        assert!(new_thumb.exists() && avatar.exists());
    }

    #[test]
    fn loop_files_go_oldest_first_with_the_media() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        let dirs = cache_dirs(&paths, ["signal".to_owned()].iter());
        let now = SystemTime::now();
        let old_loop = file(&paths.loops_dir(), "a.loop", 40, now, 30 * DAY);
        let media_file = file(&paths.media_dir("signal"), "s1.bin", 40, now, 20 * DAY);
        let new_loop = file(&paths.loops_dir(), "b.loop", 40, now, 10 * DAY);
        let out = evict_media(&dirs, 50, &HashSet::new());
        assert_eq!(out.evicted, vec![old_loop, media_file]);
        assert!(new_loop.exists());
    }

    #[test]
    fn gallery_folders_older_than_a_day_go() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let folder = |name: &str, age: Duration| {
            let path = dir.path().join(name);
            std::fs::create_dir(&path).unwrap();
            std::os::unix::fs::symlink("/nonexistent/schnattr.jpg", path.join("00001.jpg"))
                .unwrap();
            std::fs::File::open(&path)
                .unwrap()
                .set_modified(now - age)
                .unwrap();
            path
        };
        let old = folder("old", Duration::from_hours(25));
        let fresh = folder("fresh", Duration::from_hours(23));
        assert_eq!(remove_old_galleries(dir.path(), now), 1);
        assert!(!old.exists());
        fresh.join("00001.jpg").symlink_metadata().unwrap();
        assert_eq!(
            remove_old_galleries(&dir.path().join("missing"), now),
            0,
            "no gallery folder yet"
        );
    }

    #[test]
    fn a_missing_directory_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let out = evict_media(&[dir.path().join("none")], 0, &HashSet::new());
        assert!(out.evicted.is_empty());
        assert_eq!(out.remaining_bytes, 0);
    }

    #[test]
    fn housekeeping_is_due_a_day_later_by_the_wall_clock() {
        let last = SystemTime::now();
        assert!(!is_due(last, last + DAY - TICK));
        assert!(is_due(last, last + DAY));
        assert!(
            is_due(last, last - TICK),
            "a clock set back must not stall it"
        );
    }

    #[test]
    fn summary_reads_as_one_line() {
        let s = CacheSummary {
            evicted_files: 2,
            detached_attachments: 1,
            cached_bytes: 2048,
        }
        .to_string();
        assert!(
            s.starts_with("media cache: 2 files evicted for the cap"),
            "{s}"
        );
        assert!(s.contains("1 attachments detached"), "{s}");
    }
}
