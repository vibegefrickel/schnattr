//! Answers with one reason to all commands while an account cannot serve them (not linked, no
//! access). The daemon then gets a clear error instead of a hanging request.

use std::{
    future::{Ready, ready},
    path::PathBuf,
    time::Duration,
};

use anyhow::{Result, anyhow};
use tokio::sync::{mpsc, oneshot};

use super::{Commands, Reply, run_commands};
use crate::{
    adapter::{
        AdapterContext, BlockMessages, Command, Event, MarkRead, React, SendFile, SendText, Vote,
        permanent,
    },
    model::{Attachment, ConnState, ConvId, Message},
};

/// Answers every command with one reason while an account is not linked. The outbox of the
/// daemon then gets a clear, permanent error instead of a hanging request.
pub(super) struct Unavailable<'a>(pub(super) &'a str);

impl Unavailable<'_> {
    /// The reason as a permanent error: a retry cannot help until the user links the account.
    fn reason<T>(&self) -> Result<T> {
        Err(permanent(self.transient()))
    }

    /// [`Self::reason`] as the answer of a method.
    fn refused<T>(&self) -> Ready<Result<T>> {
        ready(self.reason())
    }

    /// The reason as a retryable error.
    fn transient(&self) -> anyhow::Error {
        anyhow!("{}", self.0)
    }
}

impl Commands for Unavailable<'_> {
    fn send_text(&mut self, _: SendText) -> impl Future<Output = Result<()>> {
        self.refused()
    }

    fn send_file(&mut self, _: SendFile) -> impl Future<Output = Reply<()>> {
        ready(Reply::Now(self.reason()))
    }

    /// Transient: the user retries a download, not the outbox.
    fn download(&mut self, _: Attachment) -> impl Future<Output = Reply<PathBuf>> {
        ready(Reply::Now(Err(self.transient())))
    }

    /// Transient, not "nothing to send": the receipts wait until the user links the account.
    fn mark_read(&mut self, _: MarkRead) -> impl Future<Output = Result<()>> {
        ready(Err(self.transient()))
    }

    /// Not "unsupported": the network can have reactions after the user links the account.
    fn react(&mut self, _: React) -> impl Future<Output = Result<()>> {
        self.refused()
    }

    /// Not "unsupported": the network can have polls after the user links the account.
    fn vote(&mut self, _: Vote) -> impl Future<Output = Result<()>> {
        self.refused()
    }

    /// Not "unsupported": the network can have edits after the user links the account.
    fn edit(
        &mut self,
        _: ConvId,
        _: String,
        _: String,
        _: Vec<crate::model::Mention>,
    ) -> impl Future<Output = Result<()>> {
        self.refused()
    }

    /// Not "unsupported": the network can have deletes after the user links the account.
    fn delete(&mut self, _: ConvId, _: String) -> impl Future<Output = Result<()>> {
        self.refused()
    }

    /// Not "unsupported": a local hide of the chat leaves it unblocked on the network.
    fn block(&mut self, _: ConvId, _: BlockMessages) -> impl Future<Output = Result<bool>> {
        self.refused()
    }

    /// Not "nothing to lift": the daemon keeps the stored block while the network keeps its own.
    fn unblock(&mut self, _: ConvId) -> impl Future<Output = Result<bool>> {
        self.refused()
    }

    /// Not "no such delete": the chat stays on the network, and the user learns why.
    fn delete_conversation(
        &mut self,
        _: ConvId,
        _: Vec<Message>,
    ) -> impl Future<Output = Result<bool>> {
        self.refused()
    }

    /// Not "cannot mute": the network can have a mute after the user links the account.
    fn set_muted(&mut self, _: ConvId, _: bool) -> impl Future<Output = Result<()>> {
        self.refused()
    }
}

/// Answer every command with `reason` until shutdown.
pub(crate) async fn drain(cmds: mpsc::Receiver<Command>, reason: &str) -> Result<()> {
    run_commands(cmds, &mut Unavailable(reason)).await
}

/// Announce that the account needs `schnattr login`. Answer commands with `reason`, and return
/// the reply of the first `Command::Login`. If the adapter shuts down first, the result is
/// `None`.
pub(crate) async fn wait_for_login(
    ctx: &AdapterContext,
    cmds: &mut mpsc::Receiver<Command>,
    reason: &str,
) -> Option<oneshot::Sender<Result<()>>> {
    ctx.emit(Event::LoginRequired).await;
    ctx.emit(Event::State(ConnState::LoggedOut)).await;
    let (tx, inner) = mpsc::channel(1);
    let unavailable = tokio::spawn({
        let reason = reason.to_owned();
        async move { drain(inner, &reason).await }
    });
    let login = loop {
        match cmds.recv().await {
            Some(Command::Login { reply }) => break Some(reply),
            Some(Command::Shutdown) | None => break None,
            Some(cmd) => {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the drain task ends only after `tx` drops, so a send or the join fails only after a panic of that task, and the commands then stay unanswered"
                )]
                let _ = tx.send(cmd).await;
            }
        }
    };
    drop(tx);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the drain task ends only after `tx` drops, so a send or the join fails only after a panic of that task, and the commands then stay unanswered"
    )]
    let _ = unavailable.await;
    login
}

/// Answer commands with `reason` until `ready()` holds. The function asks `ready()` every
/// `every`. This is for a blocker that the user removes outside schnattr (a permission). If the
/// adapter shuts down first, the result is `false`.
pub(crate) async fn unavailable_until(
    cmds: &mut mpsc::Receiver<Command>,
    reason: &str,
    every: Duration,
    mut ready: impl FnMut() -> bool,
) -> bool {
    let (tx, inner) = mpsc::channel(1);
    let unavailable = tokio::spawn({
        let reason = reason.to_owned();
        async move { drain(inner, &reason).await }
    });
    let ready = loop {
        tokio::select! {
            cmd = cmds.recv() => match cmd {
                Some(Command::Shutdown) | None => break false,
                Some(cmd) => {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the drain task ends only after `tx` drops, so a send or the join fails only after a panic of that task, and the commands then stay unanswered"
                    )]
                    let _ = tx.send(cmd).await;
                }
            },
            () = tokio::time::sleep(every) => if ready() { break true },
        }
    };
    drop(tx);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the drain task ends only after `tx` drops, so a send or the join fails only after a panic of that task, and the commands then stay unanswered"
    )]
    let _ = unavailable.await;
    ready
}

/// Announce that the account needs `schnattr login` and answer commands until shutdown, with
/// one text for every network.
pub(crate) async fn not_linked(ctx: &AdapterContext, cmds: mpsc::Receiver<Command>) -> Result<()> {
    ctx.emit(Event::LoginRequired).await;
    ctx.emit(Event::State(ConnState::LoggedOut)).await;
    let reason = format!(
        "The {} account is not linked. Run `schnattr login {}`.",
        ctx.network.title(),
        ctx.account
    );
    drain(cmds, &reason).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        adapter::{drain_events, is_permanent, test_context},
        model::Network,
    };

    /// The probe interval of the tests. The clock is paused, so it costs no time.
    const PROBE_EVERY: Duration = Duration::from_secs(30);

    #[tokio::test]
    async fn read_receipts_stay_owed_while_an_account_is_unavailable() {
        let (tx, rx) = mpsc::channel(1);
        let (reply, answer) = oneshot::channel();
        let read = MarkRead {
            conv: ConvId::new("whatsapp", "alice"),
            receipts: vec![crate::model::fixtures::receipt("alice", 1)],
            notify_senders: true,
        };
        tx.send(Command::MarkRead(read, reply)).await.unwrap();
        drop(tx);
        run_commands(rx, &mut Unavailable("not linked"))
            .await
            .unwrap();
        let err = answer.await.unwrap().unwrap_err();
        assert!(!is_permanent(&err), "retried after the next reconnect");
    }

    #[tokio::test]
    async fn chat_actions_say_not_linked_instead_of_unsupported() {
        let mut handler = Unavailable("not linked");
        let conv = ConvId::new("signal", "alice");
        let id = || "signal:alice:1".to_owned();
        let errors = [
            handler.unblock(conv.clone()).await.unwrap_err(),
            handler
                .edit(conv.clone(), id(), "hi".into(), Vec::new())
                .await
                .unwrap_err(),
            handler.delete(conv.clone(), id()).await.unwrap_err(),
            handler
                .react(React {
                    conv: conv.clone(),
                    message_id: id(),
                    sender_id: "alice".into(),
                    emoji: "👍".into(),
                    remove: false,
                })
                .await
                .unwrap_err(),
            handler
                .vote(Vote {
                    conv: conv.clone(),
                    message_id: id(),
                    sender_id: "alice".into(),
                    options: vec![0],
                    count: 1,
                })
                .await
                .unwrap_err(),
        ];
        for err in errors {
            assert!(
                is_permanent(&err) && err.to_string() == "not linked",
                "{err:#}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn unavailable_until_refuses_commands_until_ready_or_shutdown() {
        let (tx, mut cmds) = mpsc::channel(8);
        let (text_tx, text_rx) = oneshot::channel();
        tx.send(Command::SendText(
            SendText::new(ConvId::new("imessage", "alice"), "hi"),
            text_tx,
        ))
        .await
        .unwrap();
        let mut probes = 0;
        let ready = unavailable_until(&mut cmds, "no access", PROBE_EVERY, || {
            probes += 1;
            probes == 2
        })
        .await;
        assert!(ready && probes == 2);
        let err = text_rx.await.unwrap().unwrap_err();
        assert!(
            is_permanent(&err) && err.to_string() == "no access",
            "{err:#}"
        );
        tx.send(Command::Shutdown).await.unwrap();
        assert!(!unavailable_until(&mut cmds, "no access", PROBE_EVERY, || false).await);
    }

    const NOT_LINKED: &str = "The Signal account is not linked. Run `schnattr login signal`.";

    #[tokio::test]
    async fn not_linked_announces_login_and_refuses_sends_permanently() {
        let (ctx, mut rx, _dir) = test_context("signal", Network::Signal);
        let (tx, cmds) = mpsc::channel(8);
        let (text_tx, text_rx) = oneshot::channel();
        tx.send(Command::SendText(
            SendText::new(ConvId::new("signal", "alice"), "hi"),
            text_tx,
        ))
        .await
        .unwrap();
        let (file_tx, file_rx) = oneshot::channel();
        tx.send(Command::SendFile(
            SendFile::new(ConvId::new("signal", "alice"), "/tmp/a.png"),
            file_tx,
        ))
        .await
        .unwrap();
        let (download_tx, download_rx) = oneshot::channel();
        tx.send(Command::Download {
            attachment: Attachment::new("a".into(), "image/png"),
            reply: download_tx,
        })
        .await
        .unwrap();
        tx.send(Command::Shutdown).await.unwrap();

        not_linked(&ctx, cmds).await.unwrap();
        let events = drain_events(&mut rx);
        assert!(
            matches!(
                &events[..],
                [Event::LoginRequired, Event::State(ConnState::LoggedOut)]
            ),
            "{events:?}"
        );
        let text = text_rx.await.unwrap().unwrap_err();
        assert!(is_permanent(&text));
        assert_eq!(text.to_string(), NOT_LINKED);
        assert!(is_permanent(&file_rx.await.unwrap().unwrap_err()));
        let download = download_rx.await.unwrap().unwrap_err();
        assert!(
            !is_permanent(&download),
            "downloads are retried by the user, not the outbox"
        );
        assert_eq!(download.to_string(), NOT_LINKED);
    }

    #[tokio::test]
    async fn waiting_for_a_login_refuses_commands_until_one_arrives() {
        let (ctx, mut rx, _dir) = test_context("signal", Network::Signal);
        let (tx, mut cmds) = mpsc::channel(8);
        let (text_tx, text_rx) = oneshot::channel();
        tx.send(Command::SendText(
            SendText::new(ConvId::new("whatsapp", "bea"), "hi"),
            text_tx,
        ))
        .await
        .unwrap();
        let (login_tx, login_rx) = oneshot::channel();
        tx.send(Command::Login { reply: login_tx }).await.unwrap();
        let reply = wait_for_login(&ctx, &mut cmds, "not linked").await.unwrap();
        reply.send(Ok(())).unwrap();
        login_rx.await.unwrap().unwrap();
        let text = text_rx.await.unwrap().unwrap_err();
        assert!(is_permanent(&text) && text.to_string() == "not linked");
        assert!(matches!(
            &drain_events(&mut rx)[..],
            [Event::LoginRequired, Event::State(ConnState::LoggedOut)]
        ));

        tx.send(Command::Shutdown).await.unwrap();
        assert!(
            wait_for_login(&ctx, &mut cmds, "not linked")
                .await
                .is_none()
        );
        drop(tx);
        assert!(
            wait_for_login(&ctx, &mut cmds, "not linked")
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn networks_without_daemon_pairing_refuse_a_login() {
        let (tx, cmds) = mpsc::channel(4);
        let (reply, answer) = oneshot::channel();
        tx.send(Command::Login { reply }).await.unwrap();
        drop(tx);
        drain(cmds, "unused").await.unwrap();
        let err = answer.await.unwrap().unwrap_err();
        assert!(is_permanent(&err));
        assert_eq!(
            err.to_string(),
            "this network does not pair through the daemon"
        );
    }
}
