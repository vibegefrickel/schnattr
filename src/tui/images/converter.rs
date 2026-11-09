//! The time limit of the macOS converter. `sips` can hang on a file that it cannot read, and a
//! hanging decode holds one of the `MAX_DECODES` workers for the rest of the run. So a decode
//! through `sips` runs on a thread of its own, and the cache gives it up after
//! `CONVERTER_TIMEOUT`. The picture module has no time limit of its own yet.

use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, PoisonError, mpsc},
    time::Duration,
};

use crate::pictures::decode::Decoded;

/// The time of one decode through `sips`, as the old decode gave `qlmanage` and `sips`.
const CONVERTER_TIMEOUT: Duration = Duration::from_secs(10);

/// The files whose decode ran out of time in this run. A retry starts one more `sips` that
/// hangs, so these files fail at once.
static GIVEN_UP: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);

/// `work` on `path` within `CONVERTER_TIMEOUT`. `None` for a failed decode, for a decode that
/// ran out of time, and at once for a file that ran out of time before.
pub(super) fn within_limit(path: &Path, work: fn(&Path) -> io::Result<Decoded>) -> Option<Decoded> {
    let given_up = || GIVEN_UP.lock().unwrap_or_else(PoisonError::into_inner);
    if given_up().contains(path) {
        return None;
    }
    let owned = path.to_owned();
    let Some(decoded) = within(CONVERTER_TIMEOUT, move || work(&owned).ok()) else {
        tracing::warn!(
            "A picture decode through sips ran out of time after {} s. The picture counts as \
             failed until the next start.",
            CONVERTER_TIMEOUT.as_secs()
        );
        given_up().insert(path.to_owned());
        return None;
    };
    decoded
}

/// The result of `work`, or `None` when it takes longer than `limit` or panics. A late `work`
/// goes on alone on its thread, and nobody waits for its result.
pub(super) fn within<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("schnattr-converter".into())
        .spawn(move || {
            let _ = tx.send(work());
        })
        .ok()?;
    rx.recv_timeout(limit).ok()
}
