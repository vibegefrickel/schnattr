//! The end of the daemon: the signals and requests that stop it, and the order in which its
//! tasks stop.

use std::time::Duration;

use tokio::{signal::unix::SignalKind, sync::watch};

use super::{Daemon, startup::BackgroundTasks};
use crate::adapter::Command;

pub(super) async fn wait_for_shutdown(daemon: &Daemon) {
    let reason = tokio::select! {
        _ = tokio::signal::ctrl_c() => "ctrl-c",
        () = signalled(SignalKind::terminate()) => "sigterm",
        // The daemon has its own session, so a hangup comes only from a sender who means it.
        () = signalled(SignalKind::hangup()) => "sighup",
        () = daemon.shutdown.notified() => "shutdown requested over ipc",
        () = daemon.watchdog.failed() => "a core task is gone",
    };
    tracing::info!("{reason}");
}

/// Resolves on the signal `kind` (SIGTERM from the TUI, launchctl bootout or kickstart -k,
/// SIGHUP), so adapters still stop cleanly.
async fn signalled(kind: SignalKind) {
    match tokio::signal::unix::signal(kind) {
        Ok(mut received) => {
            received.recv().await;
        }
        Err(_) => std::future::pending().await,
    }
}

/// Stop adapters first, so presage and `WhatsApp` finish their store writes before the process
/// exits. Abandon a stuck adapter after five seconds, so it does not block the shutdown.
pub(super) async fn shutdown(daemon: &Daemon, sd_tx: watch::Sender<bool>, tasks: BackgroundTasks) {
    for a in daemon.adapters.values() {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "an adapter that stopped already dropped its receiver and needs no shutdown"
        )]
        let _ = a.cmds.send(Command::Shutdown).await;
    }
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the background tasks can end first and drop their receivers"
    )]
    let _ = sd_tx.send(true);
    let all_stopped = tokio::time::timeout(Duration::from_secs(5), async {
        for s in tasks.supervisors {
            if let Err(e) = s.await {
                tracing::warn!("adapter supervisor panicked: {e}");
            }
        }
        // The watchdog reported a panic or an error already.
        if let Err(e) = tasks.server.await {
            tracing::warn!("ipc server: {e}");
        }
        if let Err(e) = tasks.dispatcher.await {
            tracing::debug!("event dispatcher: {e}");
        }
    })
    .await;
    if all_stopped.is_err() {
        tracing::warn!("shutdown timed out. Some adapter did not stop in time.");
    }
    daemon.store.close().await;
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the next daemon deletes a socket file that stays before it binds (`ipc::server::bind`)"
    )]
    let _ = std::fs::remove_file(daemon.paths.socket());
}
