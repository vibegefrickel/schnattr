//! The tasks the daemon cannot work without: the event dispatcher, the IPC server, the
//! adapter supervisors, the outbox workers, the debounced row push, the housekeeping and the
//! contacts reload (which catches a panic of one reload itself and goes on). tokio
//! keeps a process running when one of its tasks panics; for these that leaves a daemon
//! that holds the lock and the socket and does nothing. A panic in one of them (or the IPC
//! server failing) ends the daemon instead, and the TUI's reconnect brings up a fresh one.

use std::{
    any::Any,
    panic::AssertUnwindSafe,
    sync::{Arc, OnceLock},
};

use futures::FutureExt as _;
use tokio::{sync::Notify, task::JoinHandle};

/// Why the daemon has to stop, once a core task is gone.
#[derive(Default)]
pub struct Watchdog {
    reason: OnceLock<String>,
    notify: Notify,
}

impl Watchdog {
    /// A core task is gone: the first reason is kept and the daemon's main loop woken.
    pub fn fail(&self, reason: String) {
        tracing::error!("{reason}. The daemon stops so a fresh one can start.");
        let _ = self.reason.set(reason);
        self.notify.notify_one();
    }

    /// The first failure, if any.
    pub fn reason(&self) -> Option<&str> {
        self.reason.get().map(String::as_str)
    }

    /// Resolves once a core task failed (also when that happened before the call).
    pub async fn failed(&self) {
        self.notify.notified().await;
    }

    /// Spawn `fut` as the core task `name`; its output is `None` after a panic.
    pub fn spawn<T: Send + 'static>(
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
pub fn panic_text(payload: &(dyn Any + Send)) -> &str {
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
