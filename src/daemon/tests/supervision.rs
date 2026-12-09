//! Adapter supervision: restarts, pause and resume, and stops.

use super::*;
use crate::{
    adapter::is_permanent,
    daemon::supervisor::{BUSY, NOT_RUNNING},
};

fn supervised(build: Builder) -> Supervised {
    let paths = Paths {
        config_dir: "/nonexistent/config".into(),
        data_dir: "/nonexistent/data".into(),
        cache_dir: "/nonexistent/cache".into(),
        downloads_dir: "/nonexistent/downloads".into(),
    };
    Supervised {
        account: "signal".into(),
        cfg: AccountConfig::Signal { label: None },
        ctx: AdapterContext {
            account: "signal".into(),
            network: Network::Signal,
            media_dir: paths.media_dir("signal"),
            events: mpsc::channel(1).0,
            contacts: Arc::default(),
            stored_chats: Arc::default(),
        },
        paths,
        build,
    }
}

/// A control inbox nobody sends to.
fn no_control() -> mpsc::Receiver<Control> {
    mpsc::channel(1).1
}

#[test]
fn restart_backoff_grows_and_caps() {
    let secs: Vec<u64> = (1..=5).map(|n| restart_backoff(n).as_secs()).collect();
    assert_eq!(secs, [5, 15, 60, 300, 300]);
}

#[tokio::test(start_paused = true)]
async fn restarts_wait_five_then_fifteen_seconds_and_reset_after_a_long_run() {
    let (log, mut seen) = mpsc::unbounded_channel();
    let build = builder(
        &[
            Behaviour::Fail(Duration::ZERO),
            Behaviour::Fail(Duration::from_secs(601)),
            Behaviour::Stop,
        ],
        &log,
    );
    let (_cmds, rx) = mpsc::channel(8);
    supervised(build)
        .run(
            fake(Behaviour::Fail(Duration::ZERO), &log),
            rx,
            no_control(),
        )
        .await;
    let starts: Vec<Instant> = drain(&mut seen).into_iter().map(|e| e.1).collect();
    let gaps: Vec<u64> = starts.windows(2).map(|w| (w[1] - w[0]).as_secs()).collect();
    // 5 s, 15 s, then 601 s of running and a fresh 5 s backoff. The clean stop ends it.
    assert_eq!(gaps, [5, 15, 606]);
}

#[tokio::test(start_paused = true)]
async fn commands_reach_the_restarted_adapter() {
    let (log, mut seen) = mpsc::unbounded_channel();
    let (cmds, rx) = mpsc::channel(8);
    let run = tokio::spawn(supervised(builder(&[Behaviour::Serve], &log)).run(
        fake(Behaviour::Fail(Duration::ZERO), &log),
        rx,
        no_control(),
    ));
    tokio::time::sleep(Duration::from_secs(6)).await;
    let read = MarkRead {
        conv: "signal:+49".parse().unwrap(),
        receipts: Vec::new(),
        notify_senders: false,
    };
    cmds.send(Command::MarkRead(read, oneshot::channel().0))
        .await
        .unwrap();
    drop(cmds);
    run.await.unwrap();
    assert_eq!(names(&mut seen), ["start", "start", "command", "shutdown"]);
}

#[tokio::test(start_paused = true)]
async fn supervision_ends_on_a_clean_stop_or_when_the_adapter_cannot_be_rebuilt() {
    let (log, mut seen) = mpsc::unbounded_channel();
    let (_cmds, rx) = mpsc::channel(8);
    supervised(builder(&[Behaviour::Serve], &log))
        .run(fake(Behaviour::Stop, &log), rx, no_control())
        .await;
    assert_eq!(names(&mut seen), ["start"], "a clean stop is not restarted");

    let (_cmds, rx) = mpsc::channel(8);
    supervised(builder(&[], &log))
        .run(
            fake(Behaviour::Fail(Duration::ZERO), &log),
            rx,
            no_control(),
        )
        .await;
    assert_eq!(names(&mut seen), ["start"], "nothing to rebuild");
}

#[tokio::test(start_paused = true)]
async fn an_adapter_ignoring_shutdown_is_abandoned_after_four_seconds() {
    let (log, _seen) = mpsc::unbounded_channel();
    let (cmds, rx) = mpsc::channel(8);
    let started = Instant::now();
    let run = tokio::spawn(supervised(builder(&[], &log)).run(
        fake(Behaviour::Hang, &log),
        rx,
        no_control(),
    ));
    cmds.send(Command::Shutdown).await.unwrap();
    run.await.unwrap();
    assert_eq!(started.elapsed().as_secs(), 4);
}

/// Send `make` to a supervisor's control inbox and wait for the answer.
async fn control(tx: &mpsc::Sender<Control>, make: fn(oneshot::Sender<()>) -> Control) {
    let (ack, done) = oneshot::channel();
    tx.send(make(ack)).await.unwrap();
    done.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_paused_adapter_stays_stopped_until_resumed_with_a_fresh_build() {
    let (log, mut seen) = mpsc::unbounded_channel();
    let (cmds, rx) = mpsc::channel(8);
    let (ctl, ctl_rx) = mpsc::channel(4);
    let run = tokio::spawn(supervised(builder(&[Behaviour::Serve], &log)).run(
        fake(Behaviour::Serve, &log),
        rx,
        ctl_rx,
    ));
    control(&ctl, Control::Pause).await;
    assert_eq!(
        names(&mut seen),
        ["start", "shutdown"],
        "answered once stopped"
    );

    let (reply, answer) = oneshot::channel();
    let text = SendText::new("signal:+49".parse().unwrap(), "hi");
    cmds.send(Command::SendText(text, reply)).await.unwrap();
    let err = answer.await.unwrap().unwrap_err();
    assert_eq!(
        err.to_string(),
        NOT_RUNNING,
        "refused while paused: the outbox retries it"
    );
    tokio::time::sleep(Duration::from_secs(600)).await;
    control(&ctl, Control::Pause).await;
    assert!(
        names(&mut seen).is_empty(),
        "no backoff restart while paused"
    );

    control(&ctl, Control::Resume).await;
    assert_eq!(names(&mut seen), ["start"], "answered after the new start");
    control(&ctl, Control::Resume).await;
    assert!(
        names(&mut seen).is_empty(),
        "resuming a running adapter changes nothing"
    );
    cmds.send(Command::Shutdown).await.unwrap();
    run.await.unwrap();
    assert_eq!(names(&mut seen), ["shutdown"]);
}

#[tokio::test(start_paused = true)]
async fn a_resume_skips_the_restart_backoff_and_a_pause_cancels_it() {
    let (log, mut seen) = mpsc::unbounded_channel();
    let (cmds, rx) = mpsc::channel(8);
    let (ctl, ctl_rx) = mpsc::channel(4);
    let start = Instant::now();
    let run = tokio::spawn(
        supervised(builder(
            &[Behaviour::Fail(Duration::ZERO), Behaviour::Serve],
            &log,
        ))
        .run(fake(Behaviour::Fail(Duration::ZERO), &log), rx, ctl_rx),
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    control(&ctl, Control::Resume).await;
    let starts = drain(&mut seen);
    assert_eq!(starts.len(), 2);
    assert_eq!((starts[1].1 - start).as_secs(), 1, "no five second wait");

    tokio::time::sleep(Duration::from_secs(1)).await;
    control(&ctl, Control::Pause).await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(
        drain(&mut seen).is_empty(),
        "the pending backoff restart is cancelled"
    );
    control(&ctl, Control::Resume).await;
    assert_eq!(names(&mut seen), ["start"]);
    drop(cmds);
    run.await.unwrap();
}

#[tokio::test]
async fn pause_and_resume_requests_wait_for_the_supervisor() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("t.db")).await.unwrap();
    let (control, mut supervisor) = mpsc::channel(4);
    let handle = AdapterHandle {
        network: Network::Whatsapp,
        cmds: mpsc::channel(1).0,
        control,
    };
    let adapters = BTreeMap::from([("whatsapp".to_owned(), handle)]);
    let daemon = Daemon::for_test(
        store,
        Paths::temp(dir.path()),
        adapters,
        ReadReceipts::OnOpen,
    );
    let answering = tokio::spawn(async move {
        let mut seen = Vec::new();
        while let Some(c) = supervisor.recv().await {
            let (name, ack) = match c {
                Control::Pause(ack) => ("pause", ack),
                Control::Resume(ack) => ("resume", ack),
            };
            seen.push(name);
            ack.send(()).unwrap();
        }
        seen
    });
    for req in [
        Request::PauseAccount {
            account: "whatsapp".into(),
        },
        Request::ResumeAccount {
            account: "whatsapp".into(),
        },
    ] {
        let r = daemon.handle(req).await;
        assert!(matches!(r, Response::Ok), "{r:?}");
    }
    drop(daemon);
    assert_eq!(answering.await.unwrap(), ["pause", "resume"]);
}

#[tokio::test]
async fn pause_and_resume_requests_need_a_known_account_with_a_supervisor() {
    let mut h = harness().await;
    // Nobody answers on the inbox of the Signal supervisor, as after the end of the supervisor.
    drop(std::mem::replace(&mut h.control, mpsc::channel(1).1));
    let unknown = h
        .daemon
        .handle(Request::PauseAccount {
            account: "telegram".into(),
        })
        .await;
    assert_eq!(error(unknown), "no adapter for account telegram");
    // The harness keeps no supervisor behind the Signal account.
    let gone = h
        .daemon
        .handle(Request::ResumeAccount {
            account: "signal".into(),
        })
        .await;
    assert!(error(gone).starts_with("supervisor of signal is gone"));
}

#[tokio::test]
async fn build_accounts_supervises_built_adapters_and_lists_the_rest_as_errors() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = crate::config::parse("[accounts.signal]\nlabel = \"Phone\"\n[accounts.slack.acme]\n")
        .unwrap();
    let (log, mut seen) = mpsc::unbounded_channel();
    let slot = std::sync::Mutex::new(Some(fake(Behaviour::Serve, &log)));
    let build: Builder = Arc::new(move |_: &str, cfg: &AccountConfig, _: &Paths| {
        (cfg.network() == Network::Signal)
            .then(|| slot.lock().unwrap().take())
            .flatten()
    });
    let (ev_tx, _ev_rx) = mpsc::channel(8);
    let shared = Shared {
        events: &ev_tx,
        contacts: &Arc::default(),
        stored: &HashMap::new(),
    };
    let wired = build_accounts(
        &cfg,
        &Paths::temp(dir.path()),
        &shared,
        &build,
        &Arc::default(),
    );
    assert_eq!(wired.adapters.keys().collect::<Vec<_>>(), ["signal"]);
    assert_eq!(wired.outbox_wake.len(), 1);
    let signal = &wired.accounts["signal"];
    assert_eq!(signal.label, "Phone");
    assert_eq!(signal.state, ConnState::Connecting);
    let unbuilt = &wired.accounts["slack.acme"];
    assert_eq!(unbuilt.label, "slack.acme");
    assert_eq!(
        unbuilt.state,
        ConnState::Error("adapter not implemented yet".into())
    );
    wired.adapters["signal"]
        .cmds
        .send(Command::Shutdown)
        .await
        .unwrap();
    for s in wired.supervisors {
        s.await.unwrap();
    }
    assert_eq!(names(&mut seen), ["start", "shutdown"]);
}

#[tokio::test(start_paused = true)]
async fn a_resume_waits_until_a_stuck_adapter_has_stopped() {
    let (log, mut seen) = mpsc::unbounded_channel();
    let (cmds, rx) = mpsc::channel(8);
    let (ctl, ctl_rx) = mpsc::channel(4);
    let started = Instant::now();
    let run = tokio::spawn(supervised(builder(&[Behaviour::Serve], &log)).run(
        fake(Behaviour::HangFor(Duration::from_secs(30)), &log),
        rx,
        ctl_rx,
    ));
    // A pause whose caller stopped waiting: the resume comes while the old adapter runs.
    ctl.send(Control::Pause(oneshot::channel().0))
        .await
        .unwrap();
    control(&ctl, Control::Resume).await;
    assert_eq!(
        started.elapsed().as_secs(),
        30,
        "answered once the old adapter is gone and the new one runs"
    );
    assert_eq!(names(&mut seen), ["start", "start"], "never two at once");
    cmds.send(Command::Shutdown).await.unwrap();
    run.await.unwrap();
    assert_eq!(names(&mut seen), ["shutdown"]);
}

#[tokio::test(start_paused = true)]
async fn a_pause_answers_once_a_stuck_adapter_has_stopped() {
    let (log, mut seen) = mpsc::unbounded_channel();
    let (cmds, rx) = mpsc::channel(8);
    let (ctl, ctl_rx) = mpsc::channel(4);
    let started = Instant::now();
    let run = tokio::spawn(supervised(builder(&[Behaviour::Serve], &log)).run(
        fake(Behaviour::HangFor(Duration::from_secs(30)), &log),
        rx,
        ctl_rx,
    ));
    control(&ctl, Control::Pause).await;
    assert_eq!(
        started.elapsed().as_secs(),
        30,
        "a login writes the stores only after the old adapter is gone"
    );
    control(&ctl, Control::Pause).await;
    assert_eq!(
        started.elapsed().as_secs(),
        30,
        "a held pause answers at once"
    );
    assert_eq!(names(&mut seen), ["start"], "still paused");
    drop(ctl);
    drop(cmds);
    run.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_refuses_a_waiting_pause_only_after_the_stuck_adapter_is_gone() {
    let (log, _seen) = mpsc::unbounded_channel();
    let (cmds, rx) = mpsc::channel(8);
    let (ctl, ctl_rx) = mpsc::channel(4);
    let started = Instant::now();
    let run = tokio::spawn(supervised(builder(&[], &log)).run(
        fake(Behaviour::HangFor(Duration::from_secs(30)), &log),
        rx,
        ctl_rx,
    ));
    let (ack, paused) = oneshot::channel();
    ctl.send(Control::Pause(ack)).await.unwrap();
    tokio::time::sleep(Duration::from_secs(5)).await;
    cmds.send(Command::Shutdown).await.unwrap();
    assert!(paused.await.is_err(), "the pause never held");
    assert_eq!(
        started.elapsed().as_secs(),
        30,
        "a refusal before that lets a login write next to the old adapter"
    );
    run.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_pause_while_a_resume_waits_cancels_the_resume() {
    let (log, mut seen) = mpsc::unbounded_channel();
    let (cmds, rx) = mpsc::channel(8);
    let (ctl, ctl_rx) = mpsc::channel(4);
    let run = tokio::spawn(supervised(builder(&[Behaviour::Serve], &log)).run(
        fake(Behaviour::HangFor(Duration::from_secs(30)), &log),
        rx,
        ctl_rx,
    ));
    let (ack, paused) = oneshot::channel();
    ctl.send(Control::Pause(ack)).await.unwrap();
    let (ack, resumed) = oneshot::channel();
    ctl.send(Control::Resume(ack)).await.unwrap();
    control(&ctl, Control::Pause).await;
    paused.await.unwrap();
    assert!(resumed.await.is_err(), "the later pause wins");
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(names(&mut seen), ["start"], "still paused");
    drop(ctl);
    drop(cmds);
    run.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_stop_does_not_wait_on_a_full_adapter_queue() {
    let (log, _seen) = mpsc::unbounded_channel();
    let (cmds, rx) = mpsc::channel(8);
    let started = Instant::now();
    let run = tokio::spawn(supervised(builder(&[], &log)).run(
        fake(Behaviour::Hang, &log),
        rx,
        no_control(),
    ));
    // The adapter reads nothing: its queue of 64 fills up.
    for _ in 0..64 {
        let read = MarkRead {
            conv: "signal:+49".parse().unwrap(),
            receipts: Vec::new(),
            notify_senders: false,
        };
        cmds.send(Command::MarkRead(read, oneshot::channel().0))
            .await
            .unwrap();
    }
    cmds.send(Command::Shutdown).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .expect("the supervisor stopped")
        .unwrap();
    assert_eq!(started.elapsed().as_secs(), 4);
}

/// A read for the chat that the supervision tests use.
fn read() -> MarkRead {
    MarkRead {
        conv: "signal:+49".parse().unwrap(),
        receipts: Vec::new(),
        notify_senders: false,
    }
}

#[tokio::test(start_paused = true)]
async fn a_command_that_meets_a_full_queue_is_answered_busy_at_once() {
    let (log, _seen) = mpsc::unbounded_channel();
    let (cmds, rx) = mpsc::channel(8);
    let run = tokio::spawn(supervised(builder(&[], &log)).run(
        fake(Behaviour::Hang, &log),
        rx,
        no_control(),
    ));
    for _ in 0..64 {
        cmds.send(Command::MarkRead(read(), oneshot::channel().0))
            .await
            .unwrap();
    }
    let (reply, answer) = oneshot::channel();
    cmds.send(Command::MarkRead(read(), reply)).await.unwrap();
    let err = tokio::time::timeout(Duration::from_secs(1), answer)
        .await
        .expect("answered at once")
        .unwrap()
        .unwrap_err();
    assert_eq!(err.to_string(), BUSY);
    assert!(!is_permanent(&err), "the outbox retries it");
    drop(cmds);
    run.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_command_during_the_restart_backoff_is_answered_not_running() {
    let (log, mut seen) = mpsc::unbounded_channel();
    let (cmds, rx) = mpsc::channel(8);
    let run = tokio::spawn(supervised(builder(&[Behaviour::Serve], &log)).run(
        fake(Behaviour::Fail(Duration::ZERO), &log),
        rx,
        no_control(),
    ));
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (reply, answer) = oneshot::channel();
    cmds.send(Command::MarkRead(read(), reply)).await.unwrap();
    let err = answer.await.unwrap().unwrap_err();
    assert_eq!(err.to_string(), NOT_RUNNING);
    drop(cmds);
    run.await.unwrap();
    assert_eq!(
        names(&mut seen),
        ["start"],
        "the backoff ends with the shutdown"
    );
}
