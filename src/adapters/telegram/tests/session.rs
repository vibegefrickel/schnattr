//! The session file, the login and the connection loop.

use super::*;

#[tokio::test]
async fn session_persists_and_is_private() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("telegram.json");
    let s = FileSession::open(&path).unwrap();
    s.set_home_dc_id(4).await.unwrap();
    s.set_update_state(UpdateState::Primary {
        pts: 10,
        date: 20,
        seq: 30,
    })
    .await
    .unwrap();
    s.set_update_state(UpdateState::Channel { id: 7, pts: 8 })
        .await
        .unwrap();
    s.flush().unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let again = FileSession::open(&path).unwrap();
    assert_eq!(again.home_dc_id().unwrap(), 4);
    let st = again.updates_state().await.unwrap();
    assert_eq!((st.pts, st.date, st.seq), (10, 20, 30));
    assert_eq!(st.channels.len(), 1);
    assert!(
        again.dc_option(4).unwrap().is_some(),
        "known DC options survive"
    );
    // Nothing changed, so the flush writes nothing.
    again.flush().unwrap();
}

#[test]
fn reconnect_backoff_grows_and_caps() {
    use std::time::Duration;
    assert_eq!(common::reconnect_backoff(1), Duration::from_secs(5));
    assert_eq!(common::reconnect_backoff(2), Duration::from_secs(15));
    assert_eq!(common::reconnect_backoff(3), Duration::from_secs(60));
    assert_eq!(common::reconnect_backoff(99), Duration::from_secs(60));
}

#[tokio::test]
async fn state_needs_our_own_user_from_telegram() {
    let (ctx, _rx, dir) = context();
    let session = Arc::new(FileSession::open(&dir.path().join("telegram.json")).unwrap());
    let client = offline(&session);
    let err = State::new(ctx, session, &client).await.err().unwrap();
    assert!(format!("{err:#}").contains("get_me"), "{err:#}");
}

#[test]
fn login_links_and_answers() {
    assert_eq!(login_url(&[0xfb, 0xff]), "tg://login?token=-_8");
    let user: tl::enums::User = named(1, "Bea").into();
    let ok = tl::types::auth::LoginTokenSuccess {
        authorization: tl::types::auth::Authorization {
            setup_password_required: false,
            otherwise_relogin_days: None,
            tmp_sessions: None,
            future_auth_token: None,
            user,
        }
        .into(),
    };
    signed_in(ok).unwrap();
    let sign_up = tl::types::auth::LoginTokenSuccess {
        authorization: tl::types::auth::AuthorizationSignUpRequired {
            terms_of_service: None,
        }
        .into(),
    };
    let err = signed_in(sign_up).unwrap_err();
    assert!(err.to_string().contains("Sign up"), "{err:#}");
}

#[tokio::test]
async fn login_steps_report_an_unreachable_telegram() {
    let (st, client, _rx, _dir) = harness();
    assert!(
        sign_in_interactive(&client, &st.session, 1, "hash")
            .await
            .is_err()
    );
    let err = sign_in_qr(&client, &st.session, 1, "hash")
        .await
        .unwrap_err();
    assert!(
        err.to_string().starts_with("Telegram refused the login: "),
        "{err:#}"
    );
    let err = check_password(&client).await.unwrap_err();
    assert!(err.to_string().contains("password"), "{err:#}");
}

#[tokio::test]
async fn a_completed_login_remembers_who_we_are() {
    let (st, client, _rx, _dir) = harness();
    let auth = |user: tl::enums::User| tl::types::auth::Authorization {
        setup_password_required: false,
        otherwise_relogin_days: None,
        tmp_sessions: None,
        future_auth_token: None,
        user,
    };
    let empty = tl::types::UserEmpty { id: 1 }.into();
    assert!(
        complete_login(&client, &st.session, auth(empty))
            .await
            .is_err()
    );
    let mut me = named(ME, "Bea");
    me.last_name = Some("Bird".into());
    complete_login(&client, &st.session, auth(me.into()))
        .await
        .unwrap();
    let info = st.session.peer(PeerId::self_user()).await.unwrap().or(st
        .session
        .peer(PeerId::user(ME).unwrap())
        .await
        .unwrap());
    assert!(info.is_some(), "our own user is cached");
}

#[tokio::test]
async fn sessions_track_changes_and_report_write_failures() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("telegram.json");
    let s = FileSession::open(&path).unwrap();
    assert_eq!(FileSessionError.to_string(), "telegram session error");
    let peer = PeerInfo::User {
        id: CHAT,
        auth: Some(PeerAuth::from_hash(1)),
        bot: None,
        is_self: None,
    };
    s.cache_peer(peer.clone()).await.unwrap();
    s.flush().unwrap();
    assert!(path.exists());
    std::fs::remove_file(&path).unwrap();
    s.cache_peer(peer.clone()).await.unwrap();
    s.flush().unwrap();
    assert!(
        !path.exists(),
        "an unchanged peer does not dirty the session"
    );
    let bot = PeerInfo::User {
        id: CHAT,
        auth: None,
        bot: Some(true),
        is_self: None,
    };
    s.cache_peer(bot.clone()).await.unwrap();
    s.set_update_state(UpdateState::Secondary { qts: 5 })
        .await
        .unwrap();
    s.set_update_state(UpdateState::Channel { id: 7, pts: 8 })
        .await
        .unwrap();
    s.set_update_state(UpdateState::Channel { id: 7, pts: 9 })
        .await
        .unwrap();
    let dc = s.dc_option(2).unwrap().unwrap();
    s.set_dc_option(&dc).await.unwrap();
    s.flush().unwrap();
    let again = FileSession::open(&path).unwrap();
    let st = again.updates_state().await.unwrap();
    assert_eq!((st.qts, st.channels.len(), st.channels[0].pts), (5, 1, 9));
    std::fs::remove_file(&path).unwrap();
    s.set_update_state(UpdateState::All(st)).await.unwrap();
    s.set_update_state(UpdateState::Channel { id: 7, pts: 9 })
        .await
        .unwrap();
    s.flush().unwrap();
    assert!(
        !path.exists(),
        "an unchanged update state does not dirty the session"
    );
    s.touch();
    s.flush().unwrap();
    assert!(
        again
            .peer(PeerId::user(CHAT).unwrap())
            .await
            .unwrap()
            .is_some()
    );
    again
        .set_update_state(UpdateState::All(UpdatesState::default()))
        .await
        .unwrap();
    assert!(again.updates_state().await.unwrap().channels.is_empty());

    let blocked = FileSession::open(&path.join("below-a-file.json")).unwrap();
    blocked.set_home_dc_id(1).await.unwrap();
    assert!(blocked.flush().is_err(), "the parent is a file");
    assert!(blocked.flush().is_err(), "the change stays pending");

    std::fs::write(&path, b"{not json").unwrap();
    assert!(FileSession::open(&path).is_err());
}

#[tokio::test]
async fn commands_are_answered_without_a_connection() {
    let (st, client, mut rx, _dir) = harness();
    know(&st, CHAT).await;
    let mut handler = Handler {
        state: Arc::new(st),
        client,
    };
    let (tx, cmds) = mpsc::channel(16);
    let conv = ConvId::new("telegram", "4711");
    let id = || "telegram:4711:9".to_owned();
    let mut unit_replies = Vec::new();
    let mut reply = || {
        let (tx, rx) = oneshot::channel();
        unit_replies.push(rx);
        tx
    };
    let commands = [
        Command::SendText(SendText::new(conv.clone(), "hi"), reply()),
        Command::SendFile(SendFile::new(conv.clone(), "/nonexistent/a.txt"), reply()),
        Command::React(
            React {
                conv: conv.clone(),
                message_id: id(),
                sender_id: "4711".into(),
                emoji: "👍".into(),
                remove: false,
            },
            reply(),
        ),
        Command::Edit {
            conv: conv.clone(),
            message_id: id(),
            body: "x".into(),
            mentions: Vec::new(),
            reply: reply(),
        },
        Command::Delete {
            conv: conv.clone(),
            message_id: id(),
            reply: reply(),
        },
        Command::MarkRead(
            MarkRead {
                conv: conv.clone(),
                receipts: vec![read_receipt(&id())],
                notify_senders: true,
            },
            reply(),
        ),
        Command::SetMuted {
            conv: conv.clone(),
            muted: true,
            reply: reply(),
        },
    ];
    for cmd in commands {
        tx.send(cmd).await.unwrap();
    }
    let (download, downloaded) = oneshot::channel();
    tx.send(Command::Download {
        attachment: Attachment::new(format!("{}:a0", id()), "image/jpeg"),
        reply: download,
    })
    .await
    .unwrap();
    tx.send(Command::Shutdown).await.unwrap();
    common::run_commands(cmds, &mut handler).await.unwrap();
    for rx in unit_replies {
        assert!(rx.await.unwrap().is_err());
    }
    downloaded.await.unwrap().unwrap_err();
    assert!(drain_events(&mut rx).is_empty());
}

/// A signed-in connection whose sender pool "runs" for `pool` and whose update stream is fed
/// by the returned sender.
async fn connection(st: &State, pool: Duration) -> (Connection, mpsc::Sender<UpdatesLike>) {
    let SenderPool { runner, handle, .. } = SenderPool::new(Arc::clone(&st.session), 1);
    drop(runner);
    let client = Client::new(handle.clone());
    let (tx, updates) = mpsc::channel(64);
    let config = UpdatesConfiguration { catch_up: false };
    let stream = client.stream_updates(updates, config).await.unwrap();
    let pool_task = tokio::spawn(tokio::time::sleep(pool));
    let conn = Connection {
        client,
        handle,
        stream,
        pool_task,
    };
    (conn, tx)
}

#[tokio::test(start_paused = true)]
async fn serving_ends_with_shutdown_and_saves_the_session() {
    let (st, mut rx, dir) = state();
    let st = Arc::new(st);
    let (conn, _updates) = connection(&st, Duration::from_secs(3600)).await;
    let (tx, cmds) = mpsc::channel(4);
    tx.send(Command::Shutdown).await.unwrap();
    // A stream that received nothing has no update state to write (grammers 0.11). When
    // anything else changed the session, the shutdown saves it.
    st.session.touch();
    serve(Arc::clone(&st), conn, cmds).await.unwrap();
    let events = drain_events(&mut rx);
    let me = st.me.to_string();

    assert!(
        matches!(
            &events[..2],
            [Event::Identity { ids }, Event::State(ConnState::Connected)] if *ids == [me]
        ),
        "{events:?}"
    );
    assert!(
        matches!(events.last(), Some(Event::State(ConnState::Disconnected))),
        "{events:?}"
    );
    assert!(dir.path().join("telegram.json").exists());
}

#[tokio::test(start_paused = true)]
async fn serving_fails_when_the_sender_pool_stops() {
    let (st, _rx, _dir) = state();
    let (conn, _updates) = connection(&st, Duration::ZERO).await;
    let (_tx, cmds) = mpsc::channel(4);
    let err = serve(Arc::new(st), conn, cmds).await.unwrap_err();
    assert!(err.to_string().contains("sender pool stopped"), "{err:#}");
}

/// Feed one new message with the update position `pts` into the stream.
async fn new_message_at(client: &Client, updates: &mpsc::Sender<UpdatesLike>, pts: i32) {
    let batch = tl::types::Updates {
        updates: vec![
            tl::types::UpdateNewMessage {
                pts,
                message: text(client, pts, now_s(), "hi").raw,
                pts_count: 1,
            }
            .into(),
        ],
        users: vec![named(CHAT, "Bea").into()],
        chats: Vec::new(),
        date: now_s(),
        seq: 0,
    };
    updates
        .send(UpdatesLike::Updates(batch.into()))
        .await
        .unwrap();
}

/// The update position in the session file on disk.
async fn saved_pts(dir: &tempfile::TempDir) -> i32 {
    let saved = FileSession::open(&dir.path().join("telegram.json")).unwrap();
    saved.updates_state().await.unwrap().pts
}

#[tokio::test(start_paused = true)]
async fn the_flush_tick_and_a_dying_pool_save_the_update_position() {
    let (st, _rx, dir) = state();
    let st = Arc::new(st);
    let (conn, updates) = connection(&st, Duration::from_secs(25)).await;
    let client = conn.client.clone();
    let (_tx, cmds) = mpsc::channel(4);
    let serving = tokio::spawn(serve(Arc::clone(&st), conn, cmds));
    // After the first tick at the start: only a later tick can save this position.
    tokio::time::sleep(Duration::from_secs(1)).await;
    new_message_at(&client, &updates, 7).await;
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(saved_pts(&dir).await, 7, "the tick syncs the stream");
    // After the tick at 20 s and before the pool dies at 25 s: only the error path saves it.
    tokio::time::sleep(Duration::from_secs(10)).await;
    new_message_at(&client, &updates, 8).await;
    serving.await.unwrap().unwrap_err();
    assert_eq!(saved_pts(&dir).await, 8, "a dead pool still saves");
}

#[tokio::test(start_paused = true)]
async fn the_update_stream_backs_off_after_errors() {
    // The session cannot be written (its directory is a file): the periodic flush only logs.
    let (ctx, mut rx, dir) = context();
    std::fs::write(dir.path().join("file"), b"").unwrap();
    let session = FileSession::open(&dir.path().join("file/telegram.json")).unwrap();
    session.touch();
    let st = State::with_me(ctx, Arc::new(session), ME);
    let (mut conn, updates) = connection(&st, Duration::from_secs(7)).await;
    let new = |message: GrammersMessage| tl::types::UpdateNewMessage {
        pts: message.id(),
        message: message.raw,
        pts_count: 1,
    };
    let mut saved = text(&conn.client, 2, now_s(), "note to self");
    raw_mut(&mut saved).peer_id = user_peer(ME);
    let mut me = raw_user(ME);
    me.is_self = true;
    let inline = tl::types::UpdateBotInlineQuery {
        query_id: 1,
        user_id: CHAT,
        query: String::new(),
        geo: None,
        peer_type: None,
        offset: String::new(),
    };
    let batch = tl::types::Updates {
        updates: vec![
            new(text(&conn.client, 1, now_s(), "hi")).into(),
            new(saved).into(),
            inline.into(),
        ],
        users: vec![named(CHAT, "Bea").into(), me.into()],
        chats: Vec::new(),
        date: now_s(),
        seq: 0,
    };
    updates
        .send(UpdatesLike::Updates(batch.into()))
        .await
        .unwrap();
    drop(updates);
    let mut commands = tokio::spawn(std::future::pending());
    let err = stream_loop(
        &st,
        &conn.client,
        &mut conn.stream,
        &mut conn.pool_task,
        &mut commands,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("sender pool stopped"), "{err:#}");
    let events = drain_events(&mut rx);
    assert!(
        matches!(
            &events[..],
            [
                Event::Conversation(c),
                Event::Message(m),
                Event::State(ConnState::Connecting),
                Event::State(ConnState::Connected),
                Event::State(ConnState::Connecting),
            ] if c.title == "Bea" && m.body == "hi"
        ),
        "new chats are announced, Saved Messages dropped: {events:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_during_an_update_still_emits_that_update() {
    let (st, mut rx, _dir) = state();
    let st = Arc::new(st);
    let (conn, updates) = connection(&st, Duration::from_secs(3600)).await;
    // The event channel holds 256: filled to the brim, the update's emit blocks mid-handling.
    for _ in 0..254 {
        st.ctx.emit(Event::Log("filler".into())).await;
    }
    let message = text(&conn.client, 1, now_s(), "hi");
    let batch = tl::types::Updates {
        updates: vec![
            tl::types::UpdateNewMessage {
                pts: 1,
                message: message.raw,
                pts_count: 1,
            }
            .into(),
        ],
        users: vec![named(CHAT, "Bea").into()],
        chats: Vec::new(),
        date: now_s(),
        seq: 0,
    };
    updates
        .send(UpdatesLike::Updates(batch.into()))
        .await
        .unwrap();
    let (tx, cmds) = mpsc::channel(4);
    let serving = tokio::spawn(serve(Arc::clone(&st), conn, cmds));
    // Identity and Connected fill the channel. The new message is now stuck in its emit.
    tokio::time::sleep(Duration::from_millis(10)).await;
    tx.send(Command::Shutdown).await.unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(!serving.is_finished(), "waits for the update in flight");
    let mut events = drain_events(&mut rx);
    serving.await.unwrap().unwrap();
    events.extend(drain_events(&mut rx));
    // The import task's log line comes whenever it comes.
    let tail: Vec<&Event> = events
        .iter()
        .skip(254)
        .filter(|e| !matches!(e, Event::Log(_)))
        .collect();
    assert!(
        matches!(
            &tail[..],
            [
                Event::Identity { .. },
                Event::State(ConnState::Connected),
                Event::Conversation(_),
                Event::Message(_),
                Event::State(ConnState::Disconnected),
            ]
        ),
        "{tail:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn closing_survives_a_failed_save_and_a_dead_pool() {
    let (st, _rx, dir) = state();
    let (conn, _updates) = connection(&st, Duration::from_secs(3600)).await;
    std::fs::write(dir.path().join("file"), b"").unwrap();
    let blocked = Arc::new(FileSession::open(&dir.path().join("file/telegram.json")).unwrap());
    blocked.touch();
    persist(&conn.stream, &blocked).await;
    conn.pool_task.abort();
    // grammers 0.11 writes no update state for a stream that received nothing. The close still
    // writes a dirty session.
    st.session.touch();
    conn.close(&st.session).await;
    assert!(dir.path().join("telegram.json").exists());
}

#[tokio::test]
async fn unlinked_accounts_ask_for_a_login() {
    let (ctx, mut rx, dir) = context();
    let session = Arc::new(FileSession::open(&dir.path().join("telegram.json")).unwrap());
    let client = offline(&session);
    let Err(err) = State::new(ctx.clone(), session, &client).await else {
        panic!("signed in without Telegram");
    };
    assert!(format!("{err:#}").contains("get_me"), "{err:#}");

    std::fs::write(dir.path().join("telegram.json"), b"{}").unwrap();
    for (session_path, api_id) in [
        (dir.path().join("telegram.json"), 0),
        (dir.path().join("missing.json"), 1),
    ] {
        let (tx, cmds) = mpsc::channel(4);
        let adapter = Box::new(TelegramAdapter {
            session_path,
            api_id,
        });
        let done = adapter.start(ctx.clone(), cmds);
        tx.send(Command::Shutdown).await.unwrap();
        done.await.unwrap().unwrap();
        let events = drain_events(&mut rx);
        assert!(
            matches!(
                &events[..],
                [
                    Event::State(ConnState::Connecting),
                    Event::LoginRequired,
                    Event::State(ConnState::LoggedOut),
                ]
            ),
            "{events:?}"
        );
    }

    std::fs::write(dir.path().join("telegram.json"), b"{not json").unwrap();
    let (_tx, cmds) = mpsc::channel(4);
    let adapter = Box::new(TelegramAdapter {
        session_path: dir.path().join("telegram.json"),
        api_id: 1,
    });
    let err = adapter.start(ctx, cmds).await.unwrap().unwrap_err();
    assert!(err.to_string().contains("telegram session"), "{err:#}");
}
