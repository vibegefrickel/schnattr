//! The run of an adapter and its command loop. [`Commands`] says what to do with each command.
//! [`run_commands`] owns the loop, the shutdown and the replies.

use std::{path::PathBuf, time::Duration};

use anyhow::{Result, anyhow};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, Interval, MissedTickBehavior},
};

use crate::{
    adapter::{
        Adapter, AdapterContext, BlockMessages, Command, Event, MarkRead, React, SendFile,
        SendText, Vote, permanent,
    },
    model::{Attachment, ConnState, ConvId, Message},
};

/// Run the main future of an adapter on the shared runtime, and report its stop. Adapters that
/// need their own thread (Signal) call [`report_stopped`] themselves.
fn spawn_adapter(
    ctx: AdapterContext,
    fut: impl Future<Output = Result<()>> + Send + 'static,
) -> oneshot::Receiver<Result<()>> {
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let res = fut.await;
        report_stopped(&ctx, &res).await;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the supervisor drops the receiver when it abandons a stuck adapter, and then nobody waits for the result"
        )]
        let _ = tx.send(res);
    });
    rx
}

/// Log and announce an adapter that ended with an error. The daemon restarts it.
pub(crate) async fn report_stopped(ctx: &AdapterContext, res: &Result<()>) {
    if let Err(e) = res {
        tracing::error!("{} adapter stopped: {e:#}", ctx.network.name());
        ctx.emit(Event::State(ConnState::Error(format!("{e:#}"))))
            .await;
    }
}

/// The whole run of an adapter: what [`spawn_adapter`] starts on the shared runtime for every
/// adapter except Signal. Signal needs its own thread.
pub(crate) trait Run: Send + 'static {
    fn run(
        self,
        ctx: AdapterContext,
        cmds: mpsc::Receiver<Command>,
    ) -> impl Future<Output = Result<()>> + Send;
}

impl<T: Run> Adapter for T {
    fn start(
        self: Box<Self>,
        ctx: AdapterContext,
        cmds: mpsc::Receiver<Command>,
    ) -> oneshot::Receiver<Result<()>> {
        spawn_adapter(ctx.clone(), self.run(ctx, cmds))
    }
}

/// What an adapter does with each command. [`run_commands`] owns the loop, the shutdown and
/// the replies.
pub(crate) trait Commands {
    /// The interval of `tick`. `run_commands` reads it once at its start. The ticks keep it
    /// while commands arrive. `None` means that the adapter has nothing periodic.
    fn tick_every(&self) -> Option<Duration> {
        None
    }

    /// One periodic step. An `Err` stops the adapter, so that the daemon restarts it.
    async fn tick(&mut self) -> Result<()> {
        Ok(())
    }

    async fn send_text(&mut self, text: SendText) -> Result<()>;

    /// A [`Reply`]: an upload can finish on a task of its own.
    async fn send_file(&mut self, file: SendFile) -> Reply<()>;

    /// A [`Reply`]: a download can finish on a task of its own.
    async fn download(&mut self, _attachment: Attachment) -> Reply<PathBuf> {
        Reply::Now(Err(anyhow!("downloads are not supported on this network")))
    }

    /// `receipts` became read. The senders hear about it only with `notify_senders`, and our own
    /// other devices always hear about it. Networks without read state have nothing to send and
    /// answer `Ok` at once.
    async fn mark_read(&mut self, _read: MarkRead) -> Result<()> {
        Ok(())
    }

    /// Networks without reactions answer with a permanent error, so that the TUI says so at once.
    async fn react(&mut self, _reaction: React) -> Result<()> {
        Err(permanent(anyhow!(
            "reactions are not supported on this network"
        )))
    }

    /// Networks without polls answer with a permanent error, so that the TUI says so at once.
    async fn vote(&mut self, _vote: Vote) -> Result<()> {
        Err(permanent(anyhow!(CANNOT_VOTE)))
    }

    async fn edit(
        &mut self,
        _conv: ConvId,
        _message_id: String,
        _body: String,
        _mentions: Vec<crate::model::Mention>,
    ) -> Result<()> {
        Err(permanent(anyhow!(
            "editing messages is not supported on this network"
        )))
    }

    async fn delete(&mut self, _conv: ConvId, _message_id: String) -> Result<()> {
        Err(permanent(anyhow!(
            "deleting messages is not supported on this network"
        )))
    }

    /// Networks that cannot block answer `false`: the daemon then hides the chat locally.
    async fn block(&mut self, _conv: ConvId, _messages: BlockMessages) -> Result<bool> {
        Ok(false)
    }

    /// The lift of a block, where the network had one. The default has nothing to lift.
    async fn unblock(&mut self, _conv: ConvId) -> Result<bool> {
        Ok(false)
    }

    /// The delete of a chat for us on the network. Networks without a way answer `false`, and
    /// the chat is then gone in schnattr only.
    async fn delete_conversation(&mut self, _conv: ConvId, _newest: Vec<Message>) -> Result<bool> {
        Ok(false)
    }

    /// Networks without a mute of their own refuse. The refusal points to what silences a chat
    /// there.
    async fn set_muted(&mut self, _conv: ConvId, _muted: bool) -> Result<()> {
        Err(permanent(anyhow!(CANNOT_MUTE)))
    }

    /// Pairing through the daemon. Other networks link in `schnattr login` itself.
    async fn login(&mut self) -> Result<()> {
        Err(permanent(anyhow!(
            "this network does not pair through the daemon"
        )))
    }

    /// Revoke our device or token on the network for `schnattr logout`. Networks without a way
    /// (or an account that is not linked) have nothing to revoke.
    async fn logout(&mut self) -> Result<String> {
        Ok(NOTHING_TO_REVOKE.to_owned())
    }
}

/// The answer to a command. It is there at once, or it still comes from a task of the adapter.
/// The task keeps a slow transfer from holding up the command loop.
pub(crate) enum Reply<T> {
    Now(Result<T>),
    /// A task that ends without answering leaves the command unanswered.
    Later(oneshot::Receiver<Result<T>>),
}

impl<T: Send + 'static> Reply<T> {
    /// The answer of `task`, run on a task of its own.
    pub(crate) fn spawn(task: impl Future<Output = Result<T>> + Send + 'static) -> Self {
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it"
            )]
            let _ = tx.send(task.await);
        });
        Self::Later(rx)
    }

    /// Pass the answer on to `reply`. Pass a later answer on after it arrives.
    fn answer(self, reply: oneshot::Sender<Result<T>>) {
        match self {
            Self::Now(res) => {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it"
                )]
                let _ = reply.send(res);
            }
            Self::Later(rx) => {
                tokio::spawn(async move {
                    if let Ok(res) = rx.await {
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it"
                        )]
                        let _ = reply.send(res);
                    }
                });
            }
        }
    }
}

#[cfg(test)]
impl<T> Reply<T> {
    /// The answer, after a wait for a later one. If none comes, this panics.
    pub(crate) async fn answered(self) -> Result<T> {
        match self {
            Self::Now(res) => res,
            Self::Later(rx) => rx.await.expect("the task answers"),
        }
    }
}

/// The answer of a network that cannot mute, short enough for the status line. `:delete` in the
/// chat list deletes the chat instead.
pub(crate) const CANNOT_MUTE: &str = "This network has no mute. `:delete` deletes the chat.";
/// What a vote answers where the network has no polls.
pub(super) const CANNOT_VOTE: &str = "This network has no polls.";

/// The logout answer of a network (or an unlinked account) with nothing to revoke.
const NOTHING_TO_REVOKE: &str = "nothing to revoke";

/// Serve commands (and the handler's periodic tick) until `Shutdown` or a closed channel.
pub(crate) async fn run_commands(
    mut cmds: mpsc::Receiver<Command>,
    handler: &mut impl Commands,
) -> Result<()> {
    let mut ticks = handler.tick_every().map(|every| {
        let mut ticks = tokio::time::interval_at(Instant::now() + every, every);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        ticks
    });
    loop {
        match next_command(&mut cmds, handler, ticks.as_mut()).await? {
            Some(cmd) if gave_up(&cmd) => {
                tracing::debug!("skipping a command the daemon gave up waiting for");
            }
            Some(Command::Shutdown) | None => return Ok(()),
            Some(cmd) => dispatch(handler, cmd).await,
        }
    }
}

/// Run one command on `handler` and send its answer.
async fn dispatch(handler: &mut impl Commands, cmd: Command) {
    match cmd {
        Command::SendText(text, reply) => {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it"
            )]
            let _ = reply.send(handler.send_text(text).await);
        }
        Command::SendFile(file, reply) => handler.send_file(file).await.answer(reply),
        Command::Download { attachment, reply } => handler.download(attachment).await.answer(reply),
        Command::MarkRead(read, reply) => {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it"
            )]
            let _ = reply.send(handler.mark_read(read).await);
        }
        Command::React(reaction, reply) => {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it"
            )]
            let _ = reply.send(handler.react(reaction).await);
        }
        Command::Vote(vote, reply) => {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it"
            )]
            let _ = reply.send(handler.vote(vote).await);
        }
        Command::Edit {
            conv,
            message_id,
            body,
            mentions,
            reply,
        } => {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it"
            )]
            let _ = reply.send(handler.edit(conv, message_id, body, mentions).await);
        }
        Command::Delete {
            conv,
            message_id,
            reply,
        } => {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it"
            )]
            let _ = reply.send(handler.delete(conv, message_id).await);
        }
        Command::Block {
            conv,
            messages,
            reply,
        } => {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it"
            )]
            let _ = reply.send(handler.block(conv, *messages).await);
        }
        Command::Unblock { conv, reply } => {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it"
            )]
            let _ = reply.send(handler.unblock(conv).await);
        }
        Command::DeleteConversation {
            conv,
            newest,
            reply,
        } => {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it"
            )]
            let _ = reply.send(handler.delete_conversation(conv, newest).await);
        }
        Command::SetMuted { conv, muted, reply } => {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it"
            )]
            let _ = reply.send(handler.set_muted(conv, muted).await);
        }
        Command::Login { reply } => {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it"
            )]
            let _ = reply.send(handler.login().await);
        }
        Command::Logout { reply } => {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it"
            )]
            let _ = reply.send(handler.logout().await);
        }
        // `run_commands` stops before.
        Command::Shutdown => {}
    }
}

/// The next command. When `ticks` is due, this ticks the handler. See AGENTS.md, Adapters, the
/// command loop: `select!` picks at random, so neither side holds the other back.
async fn next_command(
    cmds: &mut mpsc::Receiver<Command>,
    handler: &mut impl Commands,
    ticks: Option<&mut Interval>,
) -> Result<Option<Command>> {
    let Some(ticks) = ticks else {
        return Ok(cmds.recv().await);
    };
    loop {
        tokio::select! {
            _ = ticks.tick() => handler.tick().await?,
            cmd = cmds.recv() => return Ok(cmd),
        }
    }
}

/// The daemon stopped its wait for this send or action (timeout) and will queue the item again.
/// If the adapter does it now too, the message goes on the network twice.
fn gave_up(cmd: &Command) -> bool {
    match cmd {
        Command::SendText(_, reply)
        | Command::SendFile(_, reply)
        | Command::React(_, reply)
        | Command::Vote(_, reply)
        | Command::Edit { reply, .. }
        | Command::Delete { reply, .. }
        | Command::SetMuted { reply, .. } => reply.is_closed(),
        _ => false,
    }
}

#[cfg(test)]
mod tests;
