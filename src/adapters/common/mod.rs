//! Helpers that the network adapters share. The topics are in submodules, and this module
//! re-exports them, so callers write `common::x`. The small helpers without a topic of their own
//! follow.

mod commands;
mod ids;
mod media;
mod reactions;
mod unavailable;
mod voice;

use std::{path::Path, time::Duration};

use anyhow::{Context as _, Result, anyhow};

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

/// The members of a group as an announce carries them: ids and names without ourselves, and the
/// full count with ourselves. A Telegram channel or megagroup has the count only.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Members {
    pub members: Vec<crate::model::Member>,
    pub count: Option<u32>,
}

/// The most mentions that one received message names. A forged message can carry thousands,
/// and each one costs a name lookup.
pub(crate) const MAX_MENTIONS: usize = 100;

/// The text between the end of the mention before (`done`) and `mention`, and the end of
/// `mention`. `None` when the mention overlaps the one before, leaves `body` or does not read
/// "@" and the name, so a send keeps it as plain text.
pub(crate) fn mention_span<'a>(
    body: &'a str,
    done: usize,
    mention: &crate::model::Mention,
) -> Option<(&'a str, usize)> {
    let end = mention.at + 1 + mention.member.name.len();
    let named = body.get(mention.at..end)?.strip_prefix('@')? == mention.member.name;
    named.then_some((body.get(done..mention.at)?, end))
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

/// Replace `path` atomically with an owner-only file: session and account files hold keys or
/// tokens from the first byte on. The function first removes the stale temp files beside `path`.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent().filter(|parent| parent.is_dir()) {
        remove_stale_temporaries(parent);
    }
    Ok(tuilibr::files::write_atomic(path, bytes, Some(0o600))?)
}

/// Whether `file_name` is a temp file name, so a cache scan never counts or keeps it.
pub(crate) fn is_temporary_name(file_name: &str) -> bool {
    tuilibr::files::temp_target(file_name).is_some()
}

/// Remove the temp files in `dir` that are older than an hour. A crash between create and rename
/// left them. A younger one can belong to a stalled download of another schnattr process.
fn remove_stale_temporaries(dir: &Path) {
    const STALE: Duration = Duration::from_secs(3600);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a folder that the sweep cannot list keeps its stale files for the next sweep"
    )]
    let _ = tuilibr::files::remove_stale_temps(dir, STALE);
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
/// aws-lc-rs that default, because it has post-quantum key exchange and ring has none. The call is
/// idempotent. libsignal-service tries to install ring and keeps an existing provider.
pub(crate) fn install_tls_provider() {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "an error means that a provider is the process default already, and that is the goal"
    )]
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// A file send ends within this time, before the outbox stops waiting for it (180 s). Else
/// each retry starts one more upload of the same file next to the one that still runs.
pub(crate) const SEND_FILE_BUDGET: Duration = Duration::from_secs(170);

/// Cuts a file send of `network` at [`SEND_FILE_BUDGET`] with a transient error, so the outbox
/// retry never runs next to it.
pub(crate) async fn within_send_budget(
    network: &str,
    send: impl Future<Output = Result<()>>,
) -> Result<()> {
    tokio::time::timeout(SEND_FILE_BUDGET, send)
        .await
        .unwrap_or_else(|_| {
            Err(anyhow!(
                "{network} file send took longer than {SEND_FILE_BUDGET:?}"
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mention_span_must_read_the_name_after_the_mention_before() {
        use crate::model::{Member, Mention};
        let mention = |at, name: &str| Mention {
            at,
            member: Member::new("U1", name),
        };
        let body = "hi @Ann Lee and @Bo";
        assert_eq!(
            mention_span(body, 0, &mention(3, "Ann Lee")),
            Some(("hi ", 11))
        );
        assert_eq!(
            mention_span(body, 11, &mention(16, "Bo")),
            Some((" and ", 19))
        );
        assert_eq!(
            mention_span(body, 0, &mention(16, "Bob")),
            None,
            "leaves the body"
        );
        assert_eq!(
            mention_span(body, 0, &mention(3, "Ann Lea")),
            None,
            "other text"
        );
        assert_eq!(mention_span(body, 11, &mention(3, "Ann")), None, "overlaps");
    }

    #[tokio::test(start_paused = true)]
    async fn a_file_send_past_the_budget_ends_with_a_transient_error() {
        let error = within_send_budget("test", std::future::pending())
            .await
            .unwrap_err();
        assert!(!crate::adapter::is_permanent(&error), "{error:#}");
        assert!(error.to_string().contains("170s"), "{error:#}");
    }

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
        let stale = file(".state.json.123.0.tmp", 7200);
        let busy = file(".state.json.456.0.tmp", 120);
        let odd = file(".state.json.x.0.tmp", 7200);
        write_private(&dir.path().join("state.json"), b"{}").unwrap();
        assert!(!stale.exists(), "a crash left it");
        assert!(busy.exists(), "another writer is at work");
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
