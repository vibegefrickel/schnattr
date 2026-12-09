//! The command side as the command loop drives it.

use super::*;

#[tokio::test]
async fn a_download_runs_beside_the_command_loop_and_stops_with_it() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/", listener.local_addr().unwrap());
    let hold = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
        drop(socket);
    });
    let (ctx, _rx, dir) = context();
    let adapter = SlackAdapter {
        account_file: dir.path().join("slack.json"),
        api_base: String::new(),
        credentials: BOTH_TOKENS,
    };
    let state = State::new(ctx, api(&format!("{base}api/")), adapter, own_file());
    let mut handler = Handler {
        state: Arc::new(state),
        poll: None,
        transfers: JoinSet::new(),
    };
    let att = file_attachment(
        "slack.acme:C1:1712345600.000100:a0",
        "video/mp4",
        "big.mp4",
        &format!("F1 {base}files/f1/big.mp4"),
    );
    let reply = tokio::time::timeout(Duration::from_secs(1), handler.download(att))
        .await
        .expect("the command loop goes on");
    let Reply::Later(mut answer_rx) = reply else {
        panic!("answered at once");
    };
    assert!(
        matches!(
            answer_rx.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ),
        "still on its way"
    );
    drop(handler);
    assert!(answer_rx.await.is_err(), "stopped with the command loop");
    hold.abort();
}

#[tokio::test]
async fn the_handler_hands_every_command_to_the_write_path() {
    let routes = Routes::start().await;
    let (state, mut rx, dir) = state(&routes, own_file());
    let mut handler = handler_of(&state);
    let id = "slack.acme:C1:1712345800.000200";

    routes.ok("reactions.add", r#"{"ok":true}"#);
    let reaction = React {
        conv: c1(),
        message_id: id.into(),
        sender_id: "U1".into(),
        emoji: "🎉".into(),
        remove: false,
    };
    handler.react(reaction).await.unwrap();
    assert_eq!(only_call(&routes, "reactions.add")["name"], "tada");

    routes.ok(
        "chat.update",
        r#"{"ok":true,"channel":"C1","ts":"1712345800.000200","text":"fixed"}"#,
    );
    handler
        .edit(c1(), id.into(), "fixed".into(), Vec::new())
        .await
        .unwrap();
    assert_eq!(only_call(&routes, "chat.update")["text"], "fixed");

    routes.ok(
        "chat.delete",
        r#"{"ok":true,"channel":"C1","ts":"1712345800.000200"}"#,
    );
    handler.delete(c1(), id.into()).await.unwrap();
    assert_eq!(only_call(&routes, "chat.delete")["ts"], "1712345800.000200");
    assert_eq!(drain_events(&mut rx).len(), 3, "reaction, edit, tombstone");

    let path = dir.path().join("note.txt");
    std::fs::write(&path, "hello").unwrap();
    routes.ok(
        "files.getUploadURLExternal",
        r#"{"ok":true,"upload_url":"BASEupload/v1/note","file_id":"F5"}"#,
    );
    routes.on("/upload/v1/note", typed(200, "text/plain", "OK"));
    routes.ok("files.completeUploadExternal", r#"{"ok":true,"files":[]}"#);
    let file = SendFile {
        caption: Some("a note".into()),
        ..SendFile::new(c1(), path.to_str().unwrap())
    };
    let Reply::Later(answer) = handler.send_file(file).await else {
        panic!("an upload runs beside the command loop");
    };
    tokio::time::timeout(Duration::from_secs(5), answer)
        .await
        .expect("the upload finishes")
        .unwrap()
        .unwrap();
    let done = only_call(&routes, "files.completeUploadExternal");
    assert_eq!(done["initial_comment"], "a note");
    assert!(!done.contains_key("thread_ts"));
}

#[tokio::test]
async fn a_slow_upload_does_not_hold_the_commands_behind_it() {
    let routes = Routes::start().await;
    let (state, _rx, dir) = state(&routes, own_file());
    let mut handler = handler_of(&state);
    // An upload host that takes the request and never answers.
    let slow = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upload_url = format!("http://{}/upload/v1/slow", slow.local_addr().unwrap());
    let _hold = AbortOnDrop(tokio::spawn(async move {
        let (_socket, _) = slow.accept().await.unwrap();
        std::future::pending::<()>().await;
    }));
    routes.ok(
        "files.getUploadURLExternal",
        &format!(r#"{{"ok":true,"upload_url":"{upload_url}","file_id":"F5"}}"#),
    );
    routes.ok("reactions.add", r#"{"ok":true}"#);
    let path = dir.path().join("big.bin");
    std::fs::write(&path, "hello").unwrap();

    let (tx, cmds) = mpsc::channel(8);
    let (uploaded, mut upload) = oneshot::channel();
    let file = SendFile::new(c1(), path.to_str().unwrap());
    tx.send(Command::SendFile(file, uploaded)).await.unwrap();
    let (reacted, reaction) = oneshot::channel();
    let react = React {
        conv: c1(),
        message_id: "slack.acme:C1:1712345800.000200".into(),
        sender_id: "U1".into(),
        emoji: "🎉".into(),
        remove: false,
    };
    tx.send(Command::React(react, reacted)).await.unwrap();
    let serve = tokio::spawn(async move { common::run_commands(cmds, &mut handler).await });
    tokio::time::timeout(Duration::from_secs(5), reaction)
        .await
        .expect("the reaction does not wait for the upload")
        .unwrap()
        .unwrap();
    assert!(upload.try_recv().is_err(), "the upload still runs");
    drop(tx);
    serve.await.unwrap().unwrap();
    assert!(
        upload.await.is_err(),
        "the upload stops with the command loop"
    );
}

#[tokio::test]
async fn logging_out_revokes_the_user_token_and_reports_a_refusal() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = state(&routes, own_file());
    let mut handler = handler_of(&state);
    routes.ok("auth.revoke", r#"{"ok":true,"revoked":true}"#);
    let note = handler.logout().await.unwrap();
    assert!(note.contains("revoked the user token"), "{note}");
    assert!(note.contains("app token stays"), "{note}");
    routes.ok("auth.revoke", r#"{"ok":true,"revoked":false}"#);
    let err = handler.logout().await.unwrap_err();
    assert_eq!(err.to_string(), "Slack did not revoke the user token");
    assert_eq!(requests_to(&routes, "/api/auth.revoke").len(), 2);
}

#[tokio::test]
async fn a_download_answers_later_with_the_cached_file() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = state(&routes, own_file());
    let mut handler = handler_of(&state);
    routes.on("/files/f1/a.txt", typed(200, "text/plain", "hello"));
    let att = file_attachment(
        "slack.acme:C1:1712345678.123456:a0",
        "text/plain",
        "a.txt",
        &format!("F1 {}files/f1/a.txt", routes.base),
    );
    let Reply::Later(answer) = handler.download(att).await else {
        panic!("a download runs beside the command loop");
    };
    let path = tokio::time::timeout(Duration::from_secs(5), answer)
        .await
        .expect("the download finishes")
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"hello");
}

#[tokio::test]
async fn the_tick_starts_one_read_poll_beside_the_command_loop() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = state(&routes, own_file());
    let mut handler = handler_of(&state);
    assert_eq!(handler.tick_every(), Some(Duration::from_secs(60)));
    state
        .read
        .lock()
        .unwrap()
        .incoming("C1", "1712345800.000000");
    routes.ok(
        "conversations.info",
        r#"{"ok":true,"channel":{"id":"C1","last_read":"1712345800.000000"}}"#,
    );
    handler.tick().await.unwrap();
    let events = events_until(&mut rx, |events| {
        events.iter().any(|e| matches!(e, Event::Read { .. }))
    })
    .await;
    assert!(
        matches!(&events[..], [Event::Read { conv, .. }] if conv.remote == "C1"),
        "{events:?}"
    );
}

#[tokio::test]
async fn a_poll_skips_a_refused_chat_but_stops_the_round_on_a_transient_failure() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = state(&routes, own_file());
    for channel in ["C1", "C2"] {
        state
            .read
            .lock()
            .unwrap()
            .incoming(channel, "1712345800.000000");
    }
    failed(&routes, "conversations.info", "channel_not_found");
    routes.ok(
        "conversations.info",
        r#"{"ok":true,"channel":{"id":"C2","last_read":"1712345800.000000"}}"#,
    );
    state.poll_read().await;
    assert_eq!(routes.requests().len(), 2, "a permanent refusal goes on");
    assert_eq!(drain_events(&mut rx).len(), 1, "the other chat is read");

    for channel in ["C3", "C4"] {
        state
            .read
            .lock()
            .unwrap()
            .incoming(channel, "1712345800.000000");
    }
    failed(&routes, "conversations.info", "internal_error");
    state.poll_read().await;
    assert_eq!(
        routes.requests().len(),
        3,
        "a transient failure ends the round"
    );
    assert!(drain_events(&mut rx).is_empty());
}

#[tokio::test]
async fn the_command_queue_stops_passing_on_when_the_command_loop_is_gone() {
    let (tx, mut cmds) = mpsc::channel(4);
    let (forward, inner) = mpsc::channel(4);
    drop(inner);
    let (reply, _answer) = oneshot::channel();
    tx.send(Command::Logout { reply }).await.unwrap();
    // The first command finds the loop closed: the pass-on ends with commands left.
    let (reply, _answer) = oneshot::channel();
    tx.send(Command::Logout { reply }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(1), pass_on(&mut cmds, forward))
        .await
        .expect("pass_on returns");
    assert!(cmds.try_recv().is_ok(), "the second command was not taken");
}
