//! Tests of the command loop. Fixtures: the handlers `Recorder` (records each call) and
//! `Minimal` (only the required methods, so the defaults answer).

use std::future::ready;

use anyhow::bail;

use super::*;
use crate::{
    adapter::{drain_events, is_permanent, test_context},
    adapters::common::unavailable::Unavailable,
    model::Network,
};

/// Records what the loop asks of it. The default `download` stays in place.
#[derive(Default)]
struct Recorder {
    calls: Vec<String>,
    ticks: u32,
    fail_tick_at: Option<u32>,
    every: Option<Duration>,
    /// How long each tick takes. `None` only yields.
    tick_takes: Option<Duration>,
}

impl Commands for Recorder {
    fn tick_every(&self) -> Option<Duration> {
        self.every
    }

    async fn tick(&mut self) -> Result<()> {
        self.ticks += 1;
        // Yield like a real poll, so the select of the loop sees a pending future.
        match self.tick_takes {
            Some(takes) => tokio::time::sleep(takes).await,
            None => tokio::task::yield_now().await,
        }
        if self.fail_tick_at == Some(self.ticks) {
            bail!("tick broke");
        }
        Ok(())
    }

    fn send_text(&mut self, text: SendText) -> impl Future<Output = Result<()>> {
        let SendText {
            conv,
            body,
            reply_to,
            ..
        } = text;
        self.calls.push(format!("text {conv} {body} {reply_to:?}"));
        ready(Ok(()))
    }

    fn send_file(&mut self, file: SendFile) -> impl Future<Output = Reply<()>> {
        let (conv, path, caption) = (file.conv, file.path.display(), file.caption);
        self.calls.push(format!("file {conv} {path} {caption:?}"));
        ready(Reply::spawn(async { Ok(()) }))
    }

    fn mark_read(&mut self, read: MarkRead) -> impl Future<Output = Result<()>> {
        let (conv, count) = (read.conv, read.receipts.len());
        self.calls
            .push(format!("read {conv} {count} {}", read.notify_senders));
        ready(Err(anyhow!("offline")))
    }
}

#[tokio::test]
async fn run_commands_dispatches_and_stops_on_shutdown() {
    let (tx, rx) = mpsc::channel(8);
    let conv = ConvId::new("signal", "alice");
    let (text_tx, text_rx) = oneshot::channel();
    let text = SendText {
        reply_to: Some("signal:alice:1".into()),
        ..SendText::new(conv.clone(), "hi")
    };
    tx.send(Command::SendText(text, text_tx)).await.unwrap();
    let (file_tx, file_rx) = oneshot::channel();
    tx.send(Command::SendFile(
        SendFile::new(conv.clone(), "/tmp/a.png"),
        file_tx,
    ))
    .await
    .unwrap();
    let (download_tx, download_rx) = oneshot::channel();
    tx.send(Command::Download {
        attachment: Attachment::new("signal:alice:1:a0".into(), "image/png"),
        reply: download_tx,
    })
    .await
    .unwrap();
    let (read_tx, read_rx) = oneshot::channel();
    let read = MarkRead {
        conv,
        receipts: vec![
            crate::model::fixtures::receipt("alice", 1),
            crate::model::fixtures::receipt("alice", 2),
        ],
        notify_senders: true,
    };
    tx.send(Command::MarkRead(read, read_tx)).await.unwrap();
    tx.send(Command::Shutdown).await.unwrap();

    let mut recorder = Recorder::default();
    run_commands(rx, &mut recorder).await.unwrap();
    assert_eq!(
        recorder.calls,
        vec![
            "text signal:alice hi Some(\"signal:alice:1\")",
            "file signal:alice /tmp/a.png None",
            "read signal:alice 2 true",
        ]
    );
    text_rx.await.unwrap().unwrap();
    file_rx.await.unwrap().unwrap();
    let err = download_rx.await.unwrap().unwrap_err();
    assert!(err.to_string().contains("not supported"), "{err:#}");
    let err = read_rx.await.unwrap().unwrap_err();
    assert_eq!(
        err.to_string(),
        "offline",
        "the handler's answer reaches the daemon"
    );
    assert_eq!(recorder.ticks, 0, "no interval, no ticks");
}

/// Only the required methods and an interval: everything else is the trait's default.
struct Minimal;

impl Commands for Minimal {
    fn tick_every(&self) -> Option<Duration> {
        Some(Duration::from_millis(1))
    }

    fn send_text(&mut self, _: SendText) -> impl Future<Output = Result<()>> {
        ready(Ok(()))
    }

    /// An upload task that ends without an answer.
    fn send_file(&mut self, _: SendFile) -> impl Future<Output = Reply<()>> {
        ready(Reply::Later(oneshot::channel().1))
    }
}

#[tokio::test]
async fn default_actions_refuse_permanently_and_default_ticks_do_nothing() {
    let (tx, rx) = mpsc::channel(8);
    let conv = ConvId::new("signal", "alice");
    let (react_tx, react_rx) = oneshot::channel();
    let reaction = React {
        conv: conv.clone(),
        message_id: "m".into(),
        sender_id: "alice".into(),
        emoji: "👍".into(),
        remove: false,
    };
    tx.send(Command::React(reaction, react_tx)).await.unwrap();
    let (edit_tx, edit_rx) = oneshot::channel();
    tx.send(Command::Edit {
        conv: conv.clone(),
        message_id: "m".into(),
        body: "b".into(),
        mentions: Vec::new(),
        reply: edit_tx,
    })
    .await
    .unwrap();
    let (delete_tx, delete_rx) = oneshot::channel();
    tx.send(Command::Delete {
        conv: conv.clone(),
        message_id: "m".into(),
        reply: delete_tx,
    })
    .await
    .unwrap();
    let (read_tx, read_rx) = oneshot::channel();
    let read = MarkRead {
        conv: conv.clone(),
        receipts: Vec::new(),
        notify_senders: false,
    };
    tx.send(Command::MarkRead(read, read_tx)).await.unwrap();
    let (text_tx, text_rx) = oneshot::channel();
    tx.send(Command::SendText(
        SendText::new(conv.clone(), "hi"),
        text_tx,
    ))
    .await
    .unwrap();
    let (file_tx, file_rx) = oneshot::channel();
    tx.send(Command::SendFile(
        SendFile::new(conv, "/tmp/a.png"),
        file_tx,
    ))
    .await
    .unwrap();
    let (logout_tx, logout_rx) = oneshot::channel();
    tx.send(Command::Logout { reply: logout_tx }).await.unwrap();
    let run = tokio::spawn(async move { run_commands(rx, &mut Minimal).await });
    assert!(text_rx.await.unwrap().is_ok(), "the handler's own answer");
    assert!(file_rx.await.is_err(), "a later answer that never came");
    for (rx, what) in [
        (react_rx, "reactions"),
        (edit_rx, "editing"),
        (delete_rx, "deleting"),
    ] {
        let err = rx.await.unwrap().unwrap_err();
        assert!(is_permanent(&err), "{what}");
        assert!(err.to_string().starts_with(what), "{err}");
    }
    read_rx.await.unwrap().unwrap();
    assert_eq!(
        logout_rx.await.unwrap().unwrap(),
        NOTHING_TO_REVOKE,
        "no network side to revoke by default"
    );
    tokio::time::sleep(Duration::from_millis(5)).await;
    drop(tx);
    run.await.unwrap().unwrap();
}

/// The answer to one `Command::Block` from `handler`.
async fn block_answer(handler: &mut impl Commands) -> Result<bool> {
    let (tx, rx) = mpsc::channel(1);
    let (reply, answer) = oneshot::channel();
    tx.send(Command::Block {
        conv: ConvId::new("signal", "spam"),
        messages: Box::default(),
        reply,
    })
    .await
    .unwrap();
    drop(tx);
    run_commands(rx, handler).await.unwrap();
    answer.await.unwrap()
}

#[tokio::test]
async fn blocking_is_hiding_by_default_but_refused_while_unavailable() {
    assert!(!block_answer(&mut Minimal).await.unwrap(), "hide locally");
    let err = block_answer(&mut Unavailable("not linked"))
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    assert_eq!(err.to_string(), "not linked");
}

#[tokio::test]
async fn unblocking_has_nothing_to_lift_by_default() {
    let (tx, rx) = mpsc::channel(1);
    let (reply, answer) = oneshot::channel();
    tx.send(Command::Unblock {
        conv: ConvId::new("signal", "spam"),
        reply,
    })
    .await
    .unwrap();
    drop(tx);
    run_commands(rx, &mut Minimal).await.unwrap();
    assert!(!answer.await.unwrap().unwrap(), "the chat was only hidden");
}

/// The answer to one `Command::DeleteConversation` from `handler`.
async fn delete_conversation_answer(handler: &mut impl Commands) -> Result<bool> {
    let (tx, rx) = mpsc::channel(1);
    let (reply, answer) = oneshot::channel();
    tx.send(Command::DeleteConversation {
        conv: ConvId::new("signal", "old"),
        newest: Vec::new(),
        reply,
    })
    .await
    .unwrap();
    drop(tx);
    run_commands(rx, handler).await.unwrap();
    answer.await.unwrap()
}

/// The answer to one `Command::SetMuted` from `handler`.
async fn mute_answer(handler: &mut impl Commands) -> Result<()> {
    let (tx, rx) = mpsc::channel(1);
    let (reply, answer) = oneshot::channel();
    tx.send(Command::SetMuted {
        conv: ConvId::new("signal", "alice"),
        muted: true,
        reply,
    })
    .await
    .unwrap();
    drop(tx);
    run_commands(rx, handler).await.unwrap();
    answer.await.unwrap()
}

#[tokio::test]
async fn deleting_a_chat_is_local_by_default_but_refused_while_unavailable() {
    assert!(
        !delete_conversation_answer(&mut Minimal).await.unwrap(),
        "local"
    );
    let err = delete_conversation_answer(&mut Unavailable("not linked"))
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    assert_eq!(err.to_string(), "not linked");
}

#[tokio::test]
async fn muting_is_refused_by_default_and_points_to_deleting() {
    let err = mute_answer(&mut Minimal).await.unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    assert_eq!(err.to_string(), CANNOT_MUTE);
    assert!(CANNOT_MUTE.contains(":delete"), "names the delete command");
    let err = mute_answer(&mut Unavailable("not linked"))
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    assert_eq!(
        err.to_string(),
        "not linked",
        "not linked is not unsupported"
    );
}

#[tokio::test]
async fn sends_the_daemon_gave_up_on_are_skipped() {
    let (tx, rx) = mpsc::channel::<Command>(4);
    let conv = ConvId::new("signal", "+49");
    let (stale, stale_rx) = oneshot::channel();
    drop(stale_rx);
    let (reply, reply_rx) = oneshot::channel();
    for (reply, body) in [(stale, "old"), (reply, "fresh")] {
        tx.send(Command::SendText(SendText::new(conv.clone(), body), reply))
            .await
            .unwrap();
    }
    drop(tx);
    let mut handler = Recorder::default();
    run_commands(rx, &mut handler).await.unwrap();
    assert_eq!(handler.calls, ["text signal:+49 fresh None"]);
    reply_rx.await.unwrap().unwrap();
}

#[tokio::test]
async fn run_commands_ends_when_the_sender_is_dropped() {
    let (tx, rx) = mpsc::channel::<Command>(1);
    drop(tx);
    run_commands(rx, &mut Recorder::default()).await.unwrap();
}

/// Send a text every millisecond, `count` times. Then, while the loop still runs, send
/// `Shutdown`.
fn send_every_millisecond(count: u32) -> (mpsc::Receiver<Command>, tokio::task::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel::<Command>(1);
    let sender = tokio::spawn(async move {
        let conv = ConvId::new("signal", "alice");
        for n in 0..count {
            tokio::time::sleep(Duration::from_millis(1)).await;
            let (reply, answer) = oneshot::channel();
            let text = SendText::new(conv.clone(), &n.to_string());
            if tx.send(Command::SendText(text, reply)).await.is_err() {
                return;
            }
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the test waits for the answer only, and its content is not under test"
            )]
            let _ = answer.await;
        }
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the command loop can end first, and then the shutdown has no reader"
        )]
        let _ = tx.send(Command::Shutdown).await;
    });
    (rx, sender)
}

#[tokio::test(start_paused = true)]
async fn ticks_fire_on_time_while_commands_keep_arriving() {
    let (rx, sender) = send_every_millisecond(20);
    let mut recorder = Recorder {
        every: Some(Duration::from_millis(2)),
        ..Recorder::default()
    };
    run_commands(rx, &mut recorder).await.unwrap();
    sender.await.unwrap();
    assert_eq!(recorder.calls.len(), 20, "{:?}", recorder.calls);
    assert!(
        (9..=10).contains(&recorder.ticks),
        "one tick each 2 ms of 20 ms: {}",
        recorder.ticks
    );
}

#[tokio::test(start_paused = true)]
async fn a_failing_tick_stops_the_loop_while_commands_keep_arriving() {
    let (rx, sender) = send_every_millisecond(100);
    let mut recorder = Recorder {
        every: Some(Duration::from_millis(2)),
        fail_tick_at: Some(3),
        ..Recorder::default()
    };
    let err = run_commands(rx, &mut recorder).await.unwrap_err();
    assert!(err.to_string().contains("tick broke"), "{err:#}");
    assert_eq!(recorder.ticks, 3);
    assert!(
        (4..=6).contains(&recorder.calls.len()),
        "{:?}",
        recorder.calls
    );
    sender.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn ticks_slower_than_their_interval_do_not_hold_the_commands_back() {
    let (tx, rx) = mpsc::channel::<Command>(1);
    let run = tokio::spawn(async move {
        let mut recorder = Recorder {
            every: Some(Duration::from_millis(2)),
            tick_takes: Some(Duration::from_millis(3)),
            ..Recorder::default()
        };
        run_commands(rx, &mut recorder).await.map(|()| recorder)
    });
    // Each tick ends after the next one is due, so a tick is always ready.
    tokio::time::sleep(Duration::from_millis(10)).await;
    let (reply, answer) = oneshot::channel();
    let text = SendText::new(ConvId::new("signal", "alice"), "hi");
    tx.send(Command::SendText(text, reply)).await.unwrap();
    let within = Duration::from_millis(60);
    tokio::time::timeout(within, answer)
        .await
        .expect("the send is answered between the ticks")
        .unwrap()
        .unwrap();
    tx.send(Command::Shutdown).await.unwrap();
    let recorder = tokio::time::timeout(within, run)
        .await
        .expect("the shutdown is served between the ticks")
        .unwrap()
        .unwrap();
    assert_eq!(recorder.calls, ["text signal:alice hi None"]);
    assert!(recorder.ticks >= 3, "{}", recorder.ticks);
}

#[tokio::test]
async fn spawned_adapters_report_only_failures() {
    let (ctx, mut rx, _dir) = test_context("signal", Network::Signal);
    spawn_adapter(ctx.clone(), async { Ok(()) })
        .await
        .unwrap()
        .unwrap();
    assert!(drain_events(&mut rx).is_empty());
    let err = spawn_adapter(ctx, async { Err(anyhow!("boom")) })
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(err.to_string(), "boom");
    let events = drain_events(&mut rx);
    assert!(
        matches!(&events[..], [Event::State(ConnState::Error(e))] if e == "boom"),
        "{events:?}"
    );
}
