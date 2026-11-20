//! Helpers that the network adapters share. The topics are in submodules, and this module
//! re-exports them, so callers write `common::x`. The small helpers without a topic of their own
//! follow.

mod commands;
mod ids;
mod media;
mod reactions;
mod unavailable;
mod voice;

use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use anyhow::{Context as _, Result};

/// The default mute refusal. The daemon and TUI tests compare against it.
#[cfg(test)]
pub(crate) use commands::CANNOT_MUTE;
pub(crate) use commands::{Commands, Reply, Run, report_stopped, run_commands};
pub(crate) use ids::{
    attachment_id, attachment_parts, is_phone_number, is_placeholder, message_id, network_id,
    network_id_of, short_id,
};
/// Reads the quarantine attribute in the fetch tests of each network.
#[cfg(test)]
pub(crate) use media::quarantine_of;
pub(crate) use media::{
    EXPLICIT_DOWNLOAD_LIMIT, PartFile, attach_fetched, avatar_path, cache_picture, cached_file,
    check_explicit, check_fetched, fetch_limit, media_path, mime_of_path, save_attachment,
    should_fetch, write_media,
};
pub(crate) use reactions::{lower_unlisted, unlisted_reactors};
pub(crate) use unavailable::{drain, not_linked, unavailable_until, wait_for_login};
pub(crate) use voice::{Container, VoiceInfo, voice_send, waveform_64, waveform_telegram};

/// Lock a std mutex, and accept a poisoned one (the data is a plain cache).
pub(crate) fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A background task that ends with its owner, however the owner returns.
pub(crate) struct AbortOnDrop(pub tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Display names remembered per network key, shared by the update stream and the command loop.
#[derive(Default)]
pub(crate) struct NameCache(std::sync::Mutex<std::collections::HashMap<String, String>>);

impl NameCache {
    pub(crate) fn get(&self, key: &str) -> Option<String> {
        lock(&self.0).get(key).cloned()
    }

    pub(crate) fn contains(&self, key: &str) -> bool {
        lock(&self.0).contains_key(key)
    }

    /// Remember a non-empty name.
    pub(crate) fn remember(&self, key: &str, name: &str) {
        let name = name.trim();
        if !name.is_empty() {
            lock(&self.0).insert(key.to_owned(), name.to_owned());
        }
    }

    /// Remove one entry, so that the next lookup resolves it again (a placeholder got a real
    /// name).
    pub(crate) fn forget(&self, key: &str) {
        lock(&self.0).remove(key);
    }

    /// Remove everything (a contacts sync replaced the source of names).
    pub(crate) fn clear(&self) {
        lock(&self.0).clear();
    }
}

/// The members of a group as an announce carries them: names without ourselves, and the full
/// count with ourselves. A Telegram channel or megagroup has the count only.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Members {
    pub names: Vec<String>,
    pub count: Option<u32>,
}

/// A sender-chosen timestamp, clamped to a day into the future. Signal names messages by the
/// clock of the sender. A far-future value pins a chat to the top and hides the unread count
/// for good.
pub(crate) fn clamp_future(ts_ms: i64) -> i64 {
    const DAY: i64 = 24 * 60 * 60 * 1000;
    ts_ms.min(crate::model::now_ms() + DAY)
}

/// Run a blocking write off the runtime threads. The function logs a failure under `what` and
/// otherwise ignores it (the next write carries the same state).
pub(crate) async fn blocking_or_warn(
    what: impl std::fmt::Display,
    f: impl FnOnce() -> Result<()> + Send + 'static,
) {
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!("{what}: {e:#}"),
        Err(e) => tracing::warn!("{what}: {e}"),
    }
}

/// The pause after the n-th failed connection in a row.
pub(crate) const fn reconnect_backoff(failures: u32) -> Duration {
    Duration::from_secs(match failures {
        0 | 1 => 5,
        2 => 15,
        _ => 60,
    })
}

/// Replace `path` atomically (temporary file, fsync, rename) with an owner-only file: session
/// and account files hold keys or tokens from the first byte on. Each write has a temporary
/// name of its own ([`temporary_path`]), so two writers of one path cannot clash. The function
/// first removes stale temporary files next to `path`.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::{io::Write as _, os::unix::fs::OpenOptionsExt as _};
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        let name = path.file_name().map(|n| n.to_string_lossy());
        remove_stale_temporaries(parent, |of| Some(of) == name.as_deref());
    }
    let tmp = temporary_path(path);
    let written = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the caller gets the error of the write, and the sweep of stale temporary files deletes a file that stays"
        )]
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(written?)
}

/// The suffix of every temporary file. A cached file cannot end with it, because an extension
/// of the media cache is plain ASCII letters and digits.
const TEMPORARY_SUFFIX: &str = ".schnattr-part";

/// A name of its own beside `path` (`.<name>.<pid>.<counter>.schnattr-part`). Two writers of
/// one path then never write into each other, and each one renames a whole file into place. The
/// leading dot and the fixed suffix keep the name apart from every cached or state file.
fn temporary_path(path: &Path) -> PathBuf {
    static TEMPORARIES: AtomicU64 = AtomicU64::new(0);
    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(
        ".{}.{}{TEMPORARY_SUFFIX}",
        std::process::id(),
        TEMPORARIES.fetch_add(1, Ordering::Relaxed)
    ));
    path.with_file_name(name)
}

/// The final name of a [`temporary_path`] file name: exactly
/// `.<name>.<pid>.<counter>.schnattr-part`, so `.state.json.old.1.0.schnattr-part` belongs to
/// `state.json.old` and not to `state.json`.
fn temporary_of(file_name: &str) -> Option<&str> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let rest = file_name
        .strip_prefix('.')?
        .strip_suffix(TEMPORARY_SUFFIX)?;
    let (rest, counter) = rest.rsplit_once('.')?;
    let (name, pid) = rest.rsplit_once('.')?;
    (!name.is_empty() && digits(pid) && digits(counter)).then_some(name)
}

/// Whether `file_name` is a [`temporary_path`] name, so a cache scan never counts or keeps it.
pub(crate) fn is_temporary_name(file_name: &str) -> bool {
    temporary_of(file_name).is_some()
}

/// Remove the temporary files in `dir` whose final name `of` accepts and that are older than a
/// minute. A crash between create and rename left them. A younger one belongs to a writer that
/// is still at work.
fn remove_stale_temporaries(dir: &Path, of: impl Fn(&str) -> bool) {
    const STALE: Duration = Duration::from_secs(60);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let ours = temporary_of(&file_name.to_string_lossy()).is_some_and(&of);
        let stale = || {
            entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > STALE))
        };
        if ours && stale() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a stale file that stays goes in the next sweep"
            )]
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The JSON state file at `path`. It is `None` while there is no file yet.
pub(crate) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("parse {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Save `value` as compact JSON through [`write_private`].
pub(crate) fn write_json(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    write_private(path, &serde_json::to_vec(value)?)
}

/// The build of reqwest has no TLS crypto provider of its own (`rustls-no-provider`, the
/// feature set that libsignal-service locks). Without a process default, reqwest panics. Make
/// ring that default. The call is idempotent. libsignal-service installs the same provider and
/// ignores an existing one.
pub(crate) fn install_tls_provider() {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "an error means that a provider is the process default already, and that is the goal"
    )]
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_private_refuses_a_parent_that_is_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("plain");
        std::fs::write(&file, b"x").unwrap();
        assert!(write_private(&file.join("sub/state.json"), b"{}").is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"x", "nothing replaced");
    }

    #[test]
    fn writers_of_one_path_do_not_clash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        std::thread::scope(|s| {
            for body in [b"first", b"other"] {
                s.spawn(|| {
                    for _ in 0..50 {
                        write_private(&path, body).unwrap();
                    }
                });
            }
        });
        let kept = std::fs::read(&path).unwrap();
        assert!(kept == b"first" || kept == b"other", "{kept:?}");
        let files = std::fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(files, 1, "no temporary file is left");
    }

    #[test]
    fn stale_temporary_files_are_removed_and_fresh_ones_kept() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, age: u64| {
            let path = dir.path().join(name);
            let f = std::fs::File::create(&path).unwrap();
            let at = std::time::SystemTime::now() - Duration::from_secs(age);
            f.set_modified(at).unwrap();
            path
        };
        let stale = file(".state.json.123.0.schnattr-part", 120);
        let busy = file(".state.json.456.0.schnattr-part", 1);
        let other = file(".other.json.123.0.schnattr-part", 120);
        let longer = file(".state.json.old.123.0.schnattr-part", 120);
        let odd = file(".state.json.x.0.schnattr-part", 120);
        write_private(&dir.path().join("state.json"), b"{}").unwrap();
        assert!(!stale.exists(), "a crash left it");
        assert!(busy.exists(), "another writer is at work");
        assert!(other.exists(), "another file");
        assert!(longer.exists(), "a file with a longer name");
        assert!(odd.exists(), "not a pid and a counter");
    }

    #[test]
    fn json_state_files_tell_missing_from_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        assert!(read_json::<Vec<u32>>(&path).unwrap().is_none(), "none yet");
        write_json(&path, &[1u32, 2]).unwrap();
        assert_eq!(read_json::<Vec<u32>>(&path).unwrap(), Some(vec![1, 2]));
        std::fs::write(&path, b"{not json").unwrap();
        let err = read_json::<Vec<u32>>(&path).unwrap_err();
        assert!(err.to_string().starts_with("parse "), "{err:#}");
    }

    #[test]
    fn future_timestamps_are_clamped_to_a_day_ahead() {
        let now = crate::model::now_ms();
        assert_eq!(clamp_future(now - 1000), now - 1000, "the past stays");
        let clamped = clamp_future(i64::MAX);
        let day = 24 * 60 * 60 * 1000;
        assert!(
            (now + day..now + day + 60_000).contains(&clamped),
            "{clamped}"
        );
    }

    #[test]
    fn name_cache_ignores_blank_names_and_forgets_on_request() {
        let cache = NameCache::default();
        cache.remember("k", "  ");
        assert!(!cache.contains("k"));
        cache.remember("k", " Alice ");
        assert_eq!(cache.get("k").as_deref(), Some("Alice"));
        assert!(cache.contains("k"));
        cache.forget("k");
        assert!(cache.get("k").is_none());
        cache.remember("k", "Bob");
        cache.clear();
        assert!(!cache.contains("k"));
    }
}
