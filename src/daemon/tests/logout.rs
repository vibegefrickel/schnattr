//! Login, logout and the logged-out state of an account.

use super::*;

#[tokio::test]
async fn a_login_request_reaches_the_adapter_and_pairing_events_pass_through() {
    let mut h = harness().await;
    let mut commands = std::mem::replace(&mut h.commands, mpsc::channel(1).1);
    let adapter = tokio::spawn(async move {
        let Some(Command::Login { reply }) = commands.recv().await else {
            panic!("expected a login");
        };
        reply.send(Ok(())).unwrap();
    });
    let r = h
        .daemon
        .handle(Request::Login {
            account: "signal".into(),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    adapter.await.unwrap();

    let code = Event::LoginCode {
        code: "2@abc".into(),
        valid_secs: 20,
    };
    for event in [code, Event::Linked, Event::LoginFailed("refused".into())] {
        h.daemon.event("signal", event).await;
    }
    expect_push(
        &mut h.pushes,
        |e| matches!(e, Push::LoginCode { code, valid_secs: 20 } if code == "2@abc"),
    );
    expect_push(&mut h.pushes, |e| matches!(e, Push::Linked));
    expect_push(
        &mut h.pushes,
        |e| matches!(e, Push::LoginFailed(r) if r == "refused"),
    );
}

/// A fake Signal adapter answering one `Command::Logout` with `network` and then one pause.
fn answer_logout(
    h: &mut Harness,
    network: anyhow::Result<&'static str>,
) -> tokio::task::JoinHandle<()> {
    let mut commands = std::mem::replace(&mut h.commands, mpsc::channel(1).1);
    let mut control = std::mem::replace(&mut h.control, mpsc::channel(1).1);
    tokio::spawn(async move {
        let Some(Command::Logout { reply }) = commands.recv().await else {
            panic!("expected a logout");
        };
        reply.send(network.map(str::to_owned)).unwrap();
        let Some(Control::Pause(ack)) = control.recv().await else {
            panic!("expected a pause");
        };
        ack.send(()).unwrap();
        assert!(
            commands.try_recv().is_err(),
            "nothing else reaches the adapter"
        );
    })
}

#[tokio::test]
async fn logout_revokes_pauses_and_removes_everything_of_the_account() {
    use std::os::unix::fs::MetadataExt as _;
    let mut h = harness_with(ReadReceipts::OnOpen, &[("telegram", Network::Telegram)]).await;
    let thread = seed_thread(&h).await;
    let other: ConvId = "telegram:42".parse().unwrap();
    h.daemon
        .event("telegram", Event::Conversation(conv("telegram:42")))
        .await;
    h.daemon
        .event(
            "telegram",
            Event::Message(incoming("telegram:42:1", "telegram:42", 10, "stays")),
        )
        .await;
    let paths = h.daemon.paths.clone();
    let dirs = [
        paths.account_dir("signal"),
        paths.media_dir("signal"),
        paths.loops_dir(),
    ];
    for dir in dirs {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("file"), b"x").unwrap();
    }
    std::fs::create_dir_all(paths.account_dir("telegram")).unwrap();
    // Two copies of the store from before: they hold the account's history.
    h.daemon.back_up().await;
    let backup_dir = crate::store::backup_dir(&paths.store_db());
    let backups = || {
        std::fs::read_dir(&backup_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<Vec<_>>()
    };
    let [before] = &backups()[..] else {
        panic!("one copy: {:?}", backups());
    };
    let before = before.clone();
    std::fs::copy(&before, backup_dir.join("schnattr-2020-01-01.db")).unwrap();
    let before_inode = std::fs::metadata(&before).unwrap().ino();

    let r = h
        .daemon
        .handle(Request::AccountCounts {
            account: "signal".into(),
        })
        .await;
    assert!(
        matches!(
            r,
            Response::AccountCounts {
                conversations: 1,
                messages: 4
            }
        ),
        "{r:?}"
    );
    let adapter = answer_logout(&mut h, Ok("unlinked this device"));
    let r = h
        .daemon
        .handle(Request::Logout {
            account: "signal".into(),
        })
        .await;
    let Response::LoggedOut { network } = r else {
        panic!("{r:?}");
    };
    assert_eq!(network.as_deref(), Ok("unlinked this device"));
    adapter.await.unwrap();

    assert!(
        h.daemon
            .store
            .conversation(&thread)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        h.daemon.store.account_counts("signal").await.unwrap(),
        (0, 0)
    );
    assert!(h.daemon.store.conversation(&other).await.unwrap().is_some());
    assert!(!paths.account_dir("signal").exists());
    assert!(!paths.media_dir("signal").exists());
    assert!(
        !paths.loops_dir().exists(),
        "the loop files hold frames of received videos"
    );
    assert!(paths.account_dir("telegram").exists());
    // A background task makes today's copy again, without the account. It replaces both.
    let after = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let [copy] = &backups()[..]
                && std::fs::metadata(copy).is_ok_and(|m| m.ino() != before_inode)
            {
                break copy.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the background backup made no copy within 10 s");
    assert_eq!(after, before, "under today's name");
    let copy = Store::open(&after).await.unwrap();
    assert_eq!(copy.account_counts("signal").await.unwrap(), (0, 0));
    let Response::Accounts(accounts) = h.daemon.handle(Request::Accounts).await else {
        panic!("accounts");
    };
    let signal = accounts.iter().find(|a| a.id == "signal").unwrap();
    assert_eq!(
        signal.state,
        ConnState::LoggedOut,
        "listed until the config changes"
    );
    expect_push(&mut h.pushes, |e| {
        matches!(e, Push::State(ConnState::LoggedOut))
    });
    assert!(
        std::iter::from_fn(|| h.pushes.try_recv().ok()).any(|p| matches!(p, Pushed::Resync)),
        "the removal ends in a resync"
    );
}

#[tokio::test]
async fn logout_removes_the_account_even_when_the_network_refuses_the_revoke() {
    let mut h = harness().await;
    let conv = seed_thread(&h).await;
    let adapter = answer_logout(&mut h, Err(anyhow::anyhow!("unauthorized")));
    let r = h
        .daemon
        .handle(Request::Logout {
            account: "signal".into(),
        })
        .await;
    let Response::LoggedOut { network } = r else {
        panic!("{r:?}");
    };
    assert_eq!(network.unwrap_err(), "unauthorized");
    adapter.await.unwrap();
    assert!(h.daemon.store.conversation(&conv).await.unwrap().is_none());
}

#[tokio::test]
async fn logout_refuses_unknown_accounts_and_removes_one_whose_adapter_stopped_for_good() {
    let mut h = harness().await;
    let conv = seed_thread(&h).await;
    for request in [
        Request::Logout {
            account: "whatsapp".into(),
        },
        Request::AccountCounts {
            account: "whatsapp".into(),
        },
    ] {
        assert_eq!(error(h.daemon.handle(request).await), "no account whatsapp");
    }
    // A supervisor that ended took both channels with it. The adapter stopped cleanly (as
    // WhatsApp does once the phone logs it out), so nothing holds its files any more.
    drop(std::mem::replace(&mut h.commands, mpsc::channel(1).1));
    drop(std::mem::replace(&mut h.control, mpsc::channel(1).1));
    let r = h
        .daemon
        .handle(Request::Logout {
            account: "signal".into(),
        })
        .await;
    let Response::LoggedOut { network } = r else {
        panic!("{r:?}");
    };
    assert!(
        network.as_ref().is_err_and(|e| e.contains("gone")),
        "nothing to ask: {network:?}"
    );
    assert!(h.daemon.store.conversation(&conv).await.unwrap().is_none());
}

#[tokio::test]
async fn a_disconnect_after_a_logout_keeps_the_account_logged_out() {
    let mut h = harness().await;
    for state in [ConnState::LoggedOut, ConnState::Disconnected] {
        h.daemon.event("signal", Event::State(state)).await;
    }
    let state = |h: &Harness| {
        h.daemon
            .accounts
            .try_read()
            .unwrap()
            .get("signal")
            .map(|a| a.state.clone())
    };
    assert_eq!(state(&h), Some(ConnState::LoggedOut));
    let broadcast: Vec<_> = std::iter::from_fn(|| h.pushes.try_recv().ok()).collect();
    assert!(
        matches!(
            &broadcast[..],
            [
                Pushed::Account(AccountPush {
                    push: Push::State(ConnState::LoggedOut),
                    ..
                }),
                Pushed::Account(AccountPush {
                    push: Push::State(ConnState::LoggedOut),
                    ..
                })
            ]
        ),
        "{broadcast:?}"
    );
    // A new login brings the adapter back: anything but a disconnect counts again.
    h.daemon
        .event("signal", Event::State(ConnState::Connecting))
        .await;
    assert_eq!(state(&h), Some(ConnState::Connecting));
}

#[tokio::test]
async fn events_queued_before_a_logout_are_dropped_until_a_resume() {
    let mut h = harness().await;
    let mut commands = std::mem::replace(&mut h.commands, mpsc::channel(1).1);
    let mut control = std::mem::replace(&mut h.control, mpsc::channel(1).1);
    let adapter = tokio::spawn(async move {
        let Some(Command::Logout { reply }) = commands.recv().await else {
            panic!("expected a logout");
        };
        reply.send(Ok("unlinked".into())).unwrap();
        for _ in 0..2 {
            match control.recv().await {
                Some(Control::Pause(ack) | Control::Resume(ack)) => ack.send(()).unwrap(),
                None => panic!("expected a pause and a resume"),
            }
        }
    });
    let r = h
        .daemon
        .handle(Request::Logout {
            account: "signal".into(),
        })
        .await;
    assert!(matches!(r, Response::LoggedOut { .. }), "{r:?}");
    // What the adapter queued before it stopped reaches the dispatcher only now.
    h.daemon
        .event("signal", Event::Conversation(conv("signal:+49")))
        .await;
    let late = incoming("signal:+49:1", "signal:+49", 10, "late");
    h.daemon.event("signal", Event::Message(late.clone())).await;
    assert_eq!(
        h.daemon.store.account_counts("signal").await.unwrap(),
        (0, 0)
    );
    let r = h
        .daemon
        .handle(Request::ResumeAccount {
            account: "signal".into(),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    adapter.await.unwrap();
    h.daemon.event("signal", Event::Message(late)).await;
    assert_eq!(
        h.daemon.store.account_counts("signal").await.unwrap(),
        (1, 1),
        "a fresh start counts again"
    );
}
