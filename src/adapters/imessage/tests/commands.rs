//! Sends through Messages.app, the command handler and the adapter run loop.

use std::time::Duration;

use super::*;

#[test]
fn script_quotes_body_for_applescript() {
    let body = "say \"hi\" to C:\\dir\nsecond line";
    let lines = script("+4912345", "iMessage", &applescript_string(body));
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "tell application \"Messages\"");
    assert_eq!(lines[2], "end tell");
    let send = &lines[1];
    assert!(send.contains(r#"\"hi\""#), "{send}");
    assert!(send.contains(r"C:\\dir"), "{send}");
    assert!(
        send.contains(
            "to participant \"+4912345\" of (1st account whose service type is iMessage)"
        )
    );
    // Inside the payload literal, every quote carries an escape.
    let payload = send
        .strip_prefix("send ")
        .and_then(|s| s.split(" to participant").next())
        .unwrap();
    let inner = payload
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap();
    assert!(
        !inner.replace("\\\\", "").replace("\\\"", "").contains('"'),
        "{inner}"
    );
}

#[tokio::test]
async fn send_rejects_unknown_chats_sms_groups_and_missing_files_without_messages_app() {
    let chats = vec![
        chat_row(ALICE, 45, Some("iMessage"), 5),
        chat_row("chat123", 43, Some("SMS"), 5),
    ];
    let unknown = send(
        &chats,
        &crate::model::ConvId::new("imessage", BOB),
        Payload::Text("x".into()),
    )
    .await
    .unwrap_err();
    assert!(is_permanent(&unknown));
    assert!(
        unknown.to_string().ends_with(&crate::model::redact(BOB)),
        "redacted: {unknown:#}"
    );
    assert!(!unknown.to_string().contains(BOB), "{unknown:#}");
    let group = send(
        &chats,
        &crate::model::ConvId::new("imessage", "chat123"),
        Payload::Text("x".into()),
    )
    .await
    .unwrap_err();
    assert!(is_permanent(&group));
    assert!(group.to_string().contains("SMS/MMS/RCS group"), "{group:#}");
    // The adapter resolves the file before osascript runs, so a missing file never reaches
    // Messages.app.
    let missing = send(
        &chats,
        &crate::model::ConvId::new("imessage", ALICE),
        Payload::File("/nonexistent/dir/file.png".into()),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{missing:#}").contains("/nonexistent/dir/file.png"),
        "{missing:#}"
    );
}

#[tokio::test]
async fn commands_answer_sends_and_downloads_and_tolerate_failed_polls() {
    let mut f = Fixture::new().await;
    f.seed(now_ms()).await;
    let mut state = f.imported().await;
    let conv = crate::model::ConvId::new("imessage", BOB);

    let rx = state.send_text(SendText::new(conv.clone(), "x")).await;
    assert!(is_permanent(&rx.unwrap_err()));
    let rx = state
        .send_file(SendFile::new(conv, "/nope"))
        .await
        .answered()
        .await;
    assert!(rx.is_err());
    let rx = state
        .download(crate::model::Attachment::new(
            "imessage:+4917000000002:D1:a0".into(),
            "application/pdf",
        ))
        .await
        .answered()
        .await;
    let missing = rx.unwrap_err();
    assert!(is_permanent(&missing));
    assert!(missing.to_string().contains("no longer in"), "{missing:#}");
    assert!(state.tick_every().is_some());

    // chat.db is a live WAL file. The adapter tolerates a locked read now and then, but not a
    // dead one.
    state.pool.close().await;
    for n in 1..MAX_POLL_FAILURES {
        state.tick().await.unwrap();
        assert_eq!(state.failures, n);
    }
    let err = state.tick().await.unwrap_err();
    assert!(err.to_string().contains("kept failing"), "{err:#}");
}

#[tokio::test]
async fn adapter_runs_until_shutdown() {
    let mut f = Fixture::new().await;
    f.seed(now_ms()).await;
    let (cmds_tx, cmds_rx) = mpsc::channel(4);
    let stopped = Box::new(ImessageAdapter {
        db_path: Some(f.path.clone()),
    })
    .start(f.ctx.clone(), cmds_rx);
    loop {
        let ev = f.rx.recv().await.unwrap().event;
        if matches!(ev, Event::ConversationsComplete { .. }) {
            break;
        }
    }
    cmds_tx.send(Command::Shutdown).await.unwrap();
    stopped.await.unwrap().unwrap();
    let events = f.drain();
    assert!(
        matches!(events.last(), Some(Event::State(ConnState::Disconnected))),
        "{events:?}"
    );
}

#[tokio::test]
async fn adapter_reports_an_unreadable_database() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, mut rx) = mpsc::channel(16);
    let ctx = AdapterContext {
        account: "imessage".into(),
        network: Network::Imessage,
        media_dir: dir.path().join("media"),
        events: tx,
        contacts: Arc::new(Contacts::default()),
        stored_chats: Arc::default(),
    };
    let (_cmds_tx, cmds_rx) = mpsc::channel(1);
    let stopped = Box::new(ImessageAdapter {
        db_path: Some(dir.path().join("missing/chat.db")),
    })
    .start(ctx, cmds_rx);
    let err = stopped.await.unwrap().unwrap_err();
    assert!(err.to_string().contains("Full Disk Access"), "{err:#}");
    let mut states = Vec::new();
    while let Ok(e) = rx.try_recv() {
        if let Event::State(s) = e.event {
            states.push(s);
        }
    }
    assert!(
        matches!(&states[..], [ConnState::Connecting, ConnState::Error(_)]),
        "{states:?}"
    );
}

#[tokio::test]
async fn without_full_disk_access_the_adapter_says_so_once_and_waits() {
    let dir = tempfile::tempdir().unwrap();
    let Some(path) = crate::macos::unreadable_file(dir.path(), "chat.db") else {
        return;
    };
    let (tx, mut rx) = mpsc::channel(16);
    let ctx = AdapterContext {
        account: "imessage".into(),
        network: Network::Imessage,
        media_dir: dir.path().join("media"),
        events: tx,
        contacts: Arc::new(Contacts::default()),
        stored_chats: Arc::default(),
    };
    let (cmds_tx, cmds_rx) = mpsc::channel(4);
    let stopped = Box::new(ImessageAdapter {
        db_path: Some(path),
    })
    .start(ctx, cmds_rx);
    let (reply, answer) = oneshot::channel();
    let text = SendText::new(crate::model::ConvId::new("imessage", ALICE), "hi");
    cmds_tx.send(Command::SendText(text, reply)).await.unwrap();
    let err = answer.await.unwrap().unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    assert!(
        err.to_string()
            .starts_with("no access to Messages data: give ")
    );
    cmds_tx.send(Command::Shutdown).await.unwrap();
    stopped.await.unwrap().unwrap();
    let mut events = Vec::new();
    while let Ok(e) = rx.try_recv() {
        events.push(e.event);
    }
    assert!(
        matches!(
            &events[..],
            [
                Event::State(ConnState::Connecting),
                Event::Log(log),
                Event::State(ConnState::Error(state)),
            ] if log == state && state.contains("Full Disk Access (System Settings → Privacy & Security → Full Disk Access;")
        ),
        "{events:?}"
    );
}

#[test]
fn a_refused_automation_permission_is_a_permanent_send_error() {
    let refused = osascript_error(
        "exit status: 1",
        "execution error: Not authorized to send Apple events to Messages. (-1743)",
        None,
    );
    assert!(is_permanent(&refused));
    assert!(
        refused
            .to_string()
            .starts_with("Messages refused control by "),
        "{refused:#}"
    );
    assert!(
        refused
            .to_string()
            .contains("Privacy & Security → Automation")
    );
    let busy = osascript_error(
        "exit status: 1",
        "execution error: Messages got an error. (-1728)",
        None,
    );
    assert!(!is_permanent(&busy));
    assert_eq!(
        busy.to_string(),
        "osascript failed (exit status: 1): execution error: Messages got an error. (-1728)"
    );
}

#[test]
fn an_osascript_error_redacts_the_participant_identifier() {
    let stderr = format!(
        "execution error: Messages got an error: Can't get participant \"{ALICE}\". (-1728)"
    );
    let err = osascript_error("exit status: 1", &stderr, Some(ALICE));
    let text = err.to_string();
    assert!(!text.contains(ALICE), "{text}");
    assert!(text.contains(&crate::model::redact(ALICE)), "{text}");
}

#[test]
fn groups_send_by_chat_id_and_sms_and_rcs_groups_stay_read_only() {
    let group = Target::Chat("any;+;d2aa5397".into());
    assert_eq!(
        group.script(&applescript_string("hi \"all\"")),
        [
            "tell application \"Messages\"",
            r#"send "hi \"all\"" to chat id "any;+;d2aa5397""#,
            "end tell",
        ]
    );
    let direct = Target::Participant {
        identifier: "+4912345".into(),
        service: "SMS",
    };
    assert!(
        direct.script("x")[1]
            .contains("to participant \"+4912345\" of (1st account whose service type is SMS)")
    );

    assert!(can_send(&chat_row(ALICE, 45, Some("iMessage"), 1)));
    assert!(
        can_send(&chat_row(ALICE, 45, Some("SMS"), 1)),
        "SMS direct chats send"
    );
    assert!(
        can_send(&chat_row(ALICE, 45, Some("RCS"), 1)),
        "RCS direct chats send through SMS"
    );
    assert!(can_send(&chat_row("chat1", 43, Some("iMessage"), 1)));
    assert!(
        can_send(&chat_row("chat1", 43, None, 1)),
        "unknown service: iMessage"
    );
    assert!(
        !can_send(&chat_row("chat1", 43, Some("SMS"), 1)),
        "SMS/MMS groups untested"
    );
    assert!(
        !can_send(&chat_row("chat1", 43, Some("RCS"), 1)),
        "RCS groups untested"
    );
}

#[test]
fn payload_literals_quote_text_and_resolve_files() {
    assert_eq!(
        Payload::Text(r#"say "hi""#.into()).literal().unwrap(),
        r#""say \"hi\"""#
    );
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a b.txt");
    std::fs::write(&file, b"x").unwrap();
    let real = std::fs::canonicalize(&file).unwrap();
    assert_eq!(
        Payload::File(file).literal().unwrap(),
        format!("POSIX file \"{}\"", real.display())
    );
    let err = Payload::File(dir.path().join("gone"))
        .literal()
        .unwrap_err();
    assert!(format!("{err:#}").contains("gone"), "{err:#}");
}

#[test]
fn the_send_target_follows_the_chat_style_and_service() {
    let group = chat_row("chat1", 43, Some("iMessage"), 1);
    assert!(matches!(target_of(&group), Target::Chat(guid) if guid == group.guid));
    for (service, expected) in [
        (Some("SMS"), "SMS"),
        (Some("RCS"), "SMS"),
        (Some("iMessage"), "iMessage"),
        (None, "iMessage"),
    ] {
        let direct = chat_row(ALICE, 45, service, 1);
        assert!(
            matches!(target_of(&direct), Target::Participant { identifier, service }
                if identifier == ALICE && service == expected),
            "{service:?}"
        );
    }
}

#[tokio::test]
async fn a_send_script_that_hangs_is_killed_after_its_limit() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("pid");
    let mut cmd = tokio::process::Command::new("sh");
    cmd.arg("-c")
        .arg(r#"echo $$ > "$0"; exec sleep 60"#)
        .arg(&pid_file);
    let started = std::time::Instant::now();
    let err = run_limited(cmd, Duration::from_millis(500), None)
        .await
        .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(5), "{err:#}");
    assert!(err.to_string().contains("did not finish"), "{err:#}");
    assert!(
        !is_permanent(&err),
        "a hung Messages.app can answer on a retry"
    );

    let pid = std::fs::read_to_string(&pid_file).unwrap();
    let alive = || {
        let ps = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", pid.trim()])
            .output()
            .unwrap();
        // A killed child that is not reaped yet shows as a zombie.
        let stat = String::from_utf8_lossy(&ps.stdout).trim().to_owned();
        !stat.is_empty() && !stat.starts_with('Z')
    };
    for _ in 0..50 {
        if !alive() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the sleep still runs");
}

#[test]
fn a_file_send_gets_longer_than_a_text_send() {
    let text = Payload::Text("hi".into()).limit();
    let file = Payload::File("/tmp/a.png".into()).limit();
    assert_eq!(text, Duration::from_secs(30), "a text send holds the poll");
    assert_eq!(
        file,
        Duration::from_secs(120),
        "the default AppleScript event timeout"
    );
}
