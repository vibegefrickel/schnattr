//! Adapter supervision. One task per account forwards commands to its adapter. When the
//! adapter dies, the task restarts it with backoff. While the adapter is paused, the task holds
//! it stopped.

use std::{sync::Arc, time::Duration};

use anyhow::{Result, anyhow};
use tokio::sync::{
    mpsc::{self, error::TrySendError},
    oneshot,
};

use super::Daemon;
use crate::{
    adapter::{Adapter, AdapterContext, Command, Control},
    config::AccountConfig,
    paths::Paths,
};

/// Builds an account's adapter from its config. Outside of tests, this is `adapters::build`.
pub(super) type Builder =
    Arc<dyn Fn(&str, &AccountConfig, &Paths) -> Option<Box<dyn Adapter>> + Send + Sync>;

/// All that the supervisor needs to build one account's adapter again after it stopped.
pub(super) struct Supervised {
    pub(super) account: String,
    pub(super) cfg: AccountConfig,
    pub(super) paths: Paths,
    pub(super) build: Builder,
    pub(super) ctx: AdapterContext,
}

/// How an adapter reports that it stopped.
type Stopped = oneshot::Receiver<Result<()>>;

/// How one run of an adapter ended.
enum Ended {
    Shutdown,
    Died,
    /// Stopped for a `Control::Pause`. The supervisor answers the pause after it holds.
    /// `stuck` is an adapter that ignored the shutdown. Nothing starts again and no pause gets
    /// its answer before it is gone.
    Paused {
        ack: oneshot::Sender<()>,
        stuck: Option<Stopped>,
    },
}

/// What a stopped adapter waits for.
enum Hold {
    Shutdown,
    /// Build and start it again. The supervisor answers a `Control::Resume` after the start.
    Start(Option<oneshot::Sender<()>>),
}

impl Supervised {
    /// Forward commands to the live adapter. When it dies, restart it with backoff. An adapter
    /// that stops cleanly (shutdown) ends supervision. A pause holds it stopped until a resume.
    pub(super) async fn run(
        self,
        mut adapter: Box<dyn Adapter>,
        mut cmds: mpsc::Receiver<Command>,
        mut control: mpsc::Receiver<Control>,
    ) {
        let mut restarts = 0u32;
        let mut resumed: Option<oneshot::Sender<()>> = None;
        loop {
            let (inner_tx, inner_rx) = mpsc::channel::<Command>(64);
            let started = tokio::time::Instant::now();
            let stopped = adapter.start(self.ctx.clone(), inner_rx);
            if let Some(ack) = resumed.take() {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the caller of a pause or a resume can stop waiting (a timeout), and then nobody reads the ack"
                )]
                let _ = ack.send(());
            }
            let ended = self
                .forward_until_stopped(&mut cmds, &mut control, inner_tx, stopped)
                .await;
            let hold = match ended {
                Ended::Shutdown => return,
                Ended::Died => {
                    if started.elapsed() > Duration::from_secs(600) {
                        restarts = 0;
                    }
                    restarts += 1;
                    let wait = restart_backoff(restarts);
                    tracing::warn!(
                        "{} adapter restarting in {wait:?} (restart {restarts})",
                        self.account
                    );
                    self.hold(&mut cmds, &mut control, Some(wait), None, Vec::new())
                        .await
                }
                Ended::Paused { ack, stuck } => {
                    tracing::info!("{} adapter paused", self.account);
                    restarts = 0;
                    self.hold(&mut cmds, &mut control, None, stuck, vec![ack])
                        .await
                }
            };
            let Hold::Start(ack) = hold else {
                return;
            };
            resumed = ack;
            let Some(next) = (self.build)(&self.account, &self.cfg, &self.paths) else {
                return;
            };
            adapter = next;
        }
    }

    /// Forward commands until the adapter stops. It can die, shut down (also a clean stop), or
    /// pause.
    async fn forward_until_stopped(
        &self,
        cmds: &mut mpsc::Receiver<Command>,
        control: &mut mpsc::Receiver<Control>,
        inner_tx: mpsc::Sender<Command>,
        mut stopped: Stopped,
    ) -> Ended {
        loop {
            tokio::select! {
                cmd = cmds.recv() => match cmd {
                    Some(Command::Shutdown) | None => {
                        self.stop(&inner_tx, &mut stopped).await;
                        return Ended::Shutdown;
                    }
                    // Never wait on a full queue (an adapter busy with its import blocks
                    // this loop and the shutdown). A dropped command comes back as a transient
                    // outbox error, and the outbox retries it. Owed receipts go out again anyway.
                    Some(cmd) => {
                        match inner_tx.try_send(cmd) {
                            Ok(()) => {}
                            Err(TrySendError::Full(cmd)) => refuse(&self.account, cmd, BUSY),
                            // The adapter stopped, and `stopped` tells it on the next turn.
                            Err(TrySendError::Closed(cmd)) => {
                                refuse(&self.account, cmd, NOT_RUNNING);
                            }
                        }
                    }
                },
                Some(c) = control.recv() => match c {
                    Control::Pause(ack) => {
                        let stuck = (!self.stop(&inner_tx, &mut stopped).await).then_some(stopped);
                        return Ended::Paused { ack, stuck };
                    }
                    Control::Resume(ack) => {
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "the caller of a pause or a resume can stop waiting (a timeout), and then nobody reads the ack"
                        )]
                        let _ = ack.send(());
                    }
                },
                res = &mut stopped => {
                    return if matches!(res, Ok(Ok(()))) { Ended::Shutdown } else { Ended::Died };
                }
            }
        }
    }

    /// Ask the adapter to stop and give it four seconds to release its stores. The result tells
    /// whether it did.
    async fn stop(&self, inner_tx: &mpsc::Sender<Command>, stopped: &mut Stopped) -> bool {
        // A full queue (an adapter busy with its import) must not block the stop. The
        // timeout below abandons an adapter that never reads it.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the timeout below covers a full queue and an adapter that stopped already"
        )]
        let _ = inner_tx.try_send(Command::Shutdown);
        let in_time = tokio::time::timeout(Duration::from_secs(4), stopped)
            .await
            .is_ok();
        if !in_time {
            tracing::warn!("{} adapter did not stop within 4s", self.account);
        }
        in_time
    }

    /// Wait while no adapter runs: until `backoff` ends (`None`: until a resume), a resume, or
    /// shutdown. Commands in the meantime get `NOT_RUNNING`, which the outbox retries as
    /// transient. A pause or a resume while the `stuck` adapter still runs waits until it is
    /// gone, because two instances (or a login) share the stores. `paused` are the pauses to
    /// answer.
    async fn hold(
        &self,
        cmds: &mut mpsc::Receiver<Command>,
        control: &mut mpsc::Receiver<Control>,
        backoff: Option<Duration>,
        mut stuck: Option<Stopped>,
        mut paused: Vec<oneshot::Sender<()>>,
    ) -> Hold {
        let mut until = backoff.map(|d| tokio::time::Instant::now() + d);
        let mut postponed: Option<oneshot::Sender<()>> = None;
        loop {
            if stuck.is_none() {
                answer(paused.drain(..));
            }
            tokio::select! {
                cmd = cmds.recv() => match cmd {
                    Some(Command::Shutdown) | None => return shut_down(stuck).await,
                    Some(cmd) => refuse(&self.account, cmd, NOT_RUNNING),
                },
                Some(c) = control.recv() => match c {
                    Control::Pause(ack) => {
                        until = None;
                        postponed = None;
                        paused.push(ack);
                    }
                    Control::Resume(ack) if stuck.is_some() => {
                        tracing::info!("{} resume waits for the old adapter to stop", self.account);
                        postponed = Some(ack);
                    }
                    Control::Resume(ack) => return Hold::Start(Some(ack)),
                },
                () = sleep_until(until), if stuck.is_none() => return Hold::Start(None),
                () = gone(stuck.as_mut()) => {
                    tracing::info!("{} adapter stopped late", self.account);
                    stuck = None;
                    if let Some(ack) = postponed.take() {
                        return Hold::Start(Some(ack));
                    }
                }
            }
        }
    }
}

/// The answer to a command that meets a full adapter queue.
pub(super) const BUSY: &str = "The adapter is busy. Try again.";
/// The answer to a command while the adapter is stopped (restart backoff, pause, or a stop
/// that the supervisor did not see yet).
pub(super) const NOT_RUNNING: &str = "The adapter is not running. Try again later.";

/// Answer a command that never reaches the adapter with a transient error at once. So the
/// caller gets a reason, not a closed channel, and the outbox retries it.
fn refuse(account: &str, cmd: Command, why: &str) {
    let kind = answer_refused(cmd, why);
    tracing::debug!("{account}: dropped a {kind} command: {why}");
}

/// Send `why` as the answer of `cmd`. Return the kind of the command, for the log.
fn answer_refused(cmd: Command, why: &str) -> &'static str {
    match cmd {
        Command::SendText(_, reply) => fail(reply, why, "send text"),
        Command::SendFile(_, reply) => fail(reply, why, "send file"),
        Command::Download { reply, .. } => fail(reply, why, "download"),
        Command::MarkRead(_, reply) => fail(reply, why, "mark read"),
        Command::React(_, reply) => fail(reply, why, "react"),
        Command::Vote(_, reply) => fail(reply, why, "vote"),
        Command::Edit { reply, .. } => fail(reply, why, "edit"),
        Command::Delete { reply, .. } => fail(reply, why, "delete"),
        Command::Block { reply, .. } => fail(reply, why, "block"),
        Command::Unblock { reply, .. } => fail(reply, why, "unblock"),
        Command::DeleteConversation { reply, .. } => fail(reply, why, "delete conversation"),
        Command::SetMuted { reply, .. } => fail(reply, why, "set muted"),
        Command::Login { reply } => fail(reply, why, "login"),
        Command::Logout { reply } => fail(reply, why, "logout"),
        Command::Shutdown => "shutdown",
    }
}

/// Answer `reply` with `why`. Pass `kind` through, so each arm of the match stays one line.
fn fail<T>(reply: oneshot::Sender<Result<T>>, why: &str, kind: &'static str) -> &'static str {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the caller can stop waiting for the answer, and then nobody reads the refusal"
    )]
    let _ = reply.send(Err(anyhow!("{why}")));
    kind
}

/// Sleep until `at`, or forever without one.
async fn sleep_until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Answer the pauses that waited, once no adapter holds the stores.
fn answer(paused: impl Iterator<Item = oneshot::Sender<()>>) {
    for ack in paused {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the caller of a pause or a resume can stop waiting (a timeout), and then nobody reads the ack"
        )]
        let _ = ack.send(());
    }
}

/// End the hold after a `stuck` adapter is gone. A waiting pause gets no refusal while the old
/// adapter runs: the daemon shutdown closes its connection first, so the login stops.
async fn shut_down(mut stuck: Option<Stopped>) -> Hold {
    if stuck.is_some() {
        gone(stuck.as_mut()).await;
    }
    Hold::Shutdown
}

/// Resolves after a stuck adapter stops. Without a stuck adapter, it never resolves.
async fn gone(stuck: Option<&mut Stopped>) {
    match stuck {
        Some(rx) => {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "only the stop counts here, because the supervisor abandoned this adapter"
            )]
            let _ = rx.await;
        }
        None => std::future::pending().await,
    }
}

pub(super) const fn restart_backoff(restarts: u32) -> Duration {
    Duration::from_secs(match restarts {
        1 => 5,
        2 => 15,
        3 => 60,
        _ => 300,
    })
}

impl Daemon {
    /// Ask an account's supervisor to pause or resume its adapter. Wait until it did that.
    pub(super) async fn control(
        &self,
        account: &str,
        make: impl FnOnce(oneshot::Sender<()>) -> Control,
    ) -> Result<()> {
        let handle = self
            .adapters
            .get(account)
            .ok_or_else(|| anyhow!("no adapter for account {account}"))?;
        let (tx, rx) = oneshot::channel();
        handle
            .control
            .send(make(tx))
            .await
            .map_err(|e| anyhow!("supervisor of {account} is gone: {e}"))?;
        // A pause waits until the adapter stopped, and an adapter in its import (Signal) stops
        // only after it. The limit stays above the pause limit of the client (5 min), so a login
        // stops on its own timeout and never reads this one as a refusal. A logout waits longer
        // than this limit (15 min), so it reads the real end.
        tokio::time::timeout(Duration::from_mins(10), rx)
            .await
            .map_err(|e| anyhow!("{account} did not answer: {e}"))?
            .map_err(|e| anyhow!("supervisor of {account} stopped: {e}"))
    }
}
