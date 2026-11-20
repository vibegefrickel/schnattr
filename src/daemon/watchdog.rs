//! The tasks that the daemon cannot work without: the event dispatcher, the IPC server, the
//! adapter supervisors and the outbox workers. The debounced row push, the housekeeping and
//! the contacts reload are core tasks too. The contacts reload catches a panic of one reload
//! itself and goes on. When one of its tasks panics, tokio keeps the process running. For
//! these tasks, that leaves a daemon that holds the lock and the socket and does nothing. So a
//! panic in one of them (or a failure of the IPC server) ends the daemon. The TUI's reconnect
//! then brings up a fresh one.

use std::{
    any::Any,
    panic::AssertUnwindSafe,
    sync::{Arc, OnceLock},
};

use futures::FutureExt as _;
use tokio::{sync::Notify, task::JoinHandle};

/// Why the daemon has to stop after a core task is gone.
#[derive(Default)]
pub(super) struct Watchdog {
    reason: OnceLock<String>,
    notify: Notify,
}

impl Watchdog {
    /// A core task is gone. Keep the first reason and wake the daemon's main loop.
    pub(super) fn fail(&self, reason: String) {
        tracing::error!("{reason}. The daemon stops so a fresh one can start.");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "only the first reason counts, and the log line above has every later one"
        )]
        let _ = self.reason.set(reason);
        self.notify.notify_one();
    }

    /// The first failure, or `None`.
    pub(super) fn reason(&self) -> Option<&str> {
        self.reason.get().map(String::as_str)
    }

    /// Resolves after a core task failed (also for a failure before the call).
    pub(super) async fn failed(&self) {
        self.notify.notified().await;
    }

    /// Spawn `fut` as the core task `name`. After a panic, its output is `None`.
    pub(super) fn spawn<T: Send + 'static>(
        self: &Arc<Self>,
        name: impl Into<String>,
        fut: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<Option<T>> {
        let watchdog = Arc::clone(self);
        let name = name.into();
        tokio::spawn(async move {
            let out = AssertUnwindSafe(fut).catch_unwind().await;
            if let Err(panic) = &out {
                watchdog.fail(format!("{name} panicked: {}", panic_text(panic.as_ref())));
            }
            out.ok()
        })
    }
}

/// The message of a panic payload (`panic!` with a literal or a formatted string).
pub(super) fn panic_text(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("(no message)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_panicking_core_task_wakes_the_daemon_with_its_message() {
        let watchdog = Arc::new(Watchdog::default());
        let fine = watchdog.spawn("fine", async { 7 });
        assert_eq!(fine.await.unwrap(), Some(7));
        assert!(watchdog.reason().is_none());
        let broken = watchdog.spawn("dispatcher", async { panic!("boom") });
        assert_eq!(broken.await.unwrap(), None::<()>);
        tokio::time::timeout(std::time::Duration::from_secs(1), watchdog.failed())
            .await
            .unwrap();
        assert_eq!(watchdog.reason(), Some("dispatcher panicked: boom"));
    }
}
