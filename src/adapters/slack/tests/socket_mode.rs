//! Socket Mode: frames, acks, pings, refreshes and reconnects, also over a real websocket.

use super::*;

#[test]
fn socket_mode_frames_are_acknowledged_and_events_handled_once() {
    let mut seen = Dedup::default();
    assert!(matches!(action(HELLO, &mut seen), Action::Hello));
    assert_eq!(ack("e1"), r#"{"envelope_id":"e1"}"#);
    let hi = message_event("D1", "U1", "hi", "1712345900.000100");
    let Action::Envelope {
        ack: answer,
        event: Some(EventJson::Message(m)),
    } = action(&envelope("e1", "Ev1", &hi), &mut seen)
    else {
        panic!("not a message envelope");
    };
    assert_eq!(answer, r#"{"envelope_id":"e1"}"#);
    assert_eq!(
        (
            m.channel.as_str(),
            m.message.user.as_str(),
            m.message.text.as_str()
        ),
        ("D1", "U1", "hi")
    );
    // Slack's retry of an event whose ack came late: acknowledged again, handled once.
    let retry = envelope("e2", "Ev1", &hi).replace("\"retry_attempt\":0", "\"retry_attempt\":1");
    assert!(matches!(
        action(&retry, &mut seen),
        Action::Envelope { ack, event: None } if ack == r#"{"envelope_id":"e2"}"#
    ));
    // The loop acknowledges envelopes that the app has no use for too. It ignores unsubscribed
    // events.
    let slash = r#"{"type":"slash_commands","envelope_id":"e3","payload":{"command":"/x"}}"#;
    assert!(matches!(
        action(slash, &mut seen),
        Action::Envelope { event: None, .. }
    ));
    let pin = envelope("e4", "Ev4", r#"{"type":"pin_added","channel_id":"C1"}"#);
    assert!(matches!(
        action(&pin, &mut seen),
        Action::Envelope {
            event: Some(EventJson::Other),
            ..
        }
    ));
    for reason in ["warning", "refresh_requested"] {
        let frame = format!(r#"{{"type":"disconnect","reason":"{reason}","debug_info":{{}}}}"#);
        assert!(matches!(action(&frame, &mut seen), Action::Refresh(r) if r == reason));
    }
    let disabled = r#"{"type":"disconnect","reason":"link_disabled"}"#;
    assert!(matches!(action(disabled, &mut seen), Action::Disabled));
    assert!(matches!(action("not json", &mut seen), Action::Ignore));
    assert!(matches!(
        action(r#"{"type":"events_api"}"#, &mut seen),
        Action::Ignore
    ));
}

#[test]
fn every_subscribed_event_is_read() {
    let parsed = [
        r#"{"type":"reaction_added","user":"U1","reaction":"+1","item":{"type":"message",
            "channel":"C1","ts":"1712345800.000200"},"event_ts":"1712345900.000000"}"#,
        r#"{"type":"reaction_removed","user":"U1","reaction":"+1","item":{"type":"file","file":"F1"}}"#,
        r#"{"type":"channel_rename","channel":{"id":"C1","name":"renamed","created":1}}"#,
        r#"{"type":"group_rename","channel":{"id":"G2","name":"renamed"}}"#,
        r#"{"type":"channel_archive","channel":"C1","user":"U1"}"#,
        r#"{"type":"channel_unarchive","channel":"C1","user":"U1"}"#,
        r#"{"type":"group_archive","channel":"G2"}"#,
        r#"{"type":"group_unarchive","channel":"G2"}"#,
        r#"{"type":"member_joined_channel","user":"U0456","channel":"C5","channel_type":"C"}"#,
        r#"{"type":"channel_left","channel":"C1","actor_id":"U0456"}"#,
        r#"{"type":"group_left","channel":"G2"}"#,
        r#"{"type":"channel_deleted","channel":"C1","actor_id":"U1"}"#,
        r#"{"type":"group_deleted","channel":"G2","date_deleted":1712345900}"#,
        r#"{"type":"team_join","user":{"id":"U9","name":"carol","profile":{"display_name":"Carol"}}}"#,
        r#"{"type":"user_change","user":{"id":"U1","name":"alice","profile":{"display_name":"Al"}}}"#,
        r#"{"type":"emoji_changed","subtype":"remove","names":["shipit"]}"#,
    ]
    .map(event);
    assert!(matches!(
        &parsed[..],
        [
            EventJson::ReactionAdded(added),
            EventJson::ReactionRemoved(_),
            EventJson::ChannelRename { channel: renamed },
            EventJson::ChannelRename { .. },
            EventJson::Archive { channel: archived },
            EventJson::Unarchive { .. },
            EventJson::Archive { .. },
            EventJson::Unarchive { channel: group },
            EventJson::MemberJoinedChannel { channel: joined, user },
            EventJson::ChannelLeft { .. },
            EventJson::ChannelLeft { channel: left },
            EventJson::ChannelDeleted { channel: deleted },
            EventJson::ChannelDeleted { channel: deleted_group },
            EventJson::TeamJoin { user: joined_user },
            EventJson::UserChange { .. },
            EventJson::EmojiChanged(emoji),
        ] if added.item.ts == "1712345800.000200"
            && renamed.name == "renamed"
            && archived == "C1"
            && group == "G2"
            && (joined.as_str(), user.as_str()) == ("C5", "U0456")
            && left == "G2"
            && (deleted.as_str(), deleted_group.as_str()) == ("C1", "G2")
            && joined_user.id == "U9"
            && emoji.names == ["shipit"]
    ));
}

#[test]
fn event_ids_are_remembered_up_to_a_bound() {
    let mut seen = Dedup::default();
    assert!(seen.first("Ev0") && !seen.first("Ev0"));
    assert!(
        seen.first("") && seen.first(""),
        "no id, nothing to compare"
    );
    for i in 1..=SEEN_EVENTS.get() {
        assert!(seen.first(&format!("Ev{i}")));
    }
    assert!(seen.first("Ev0"), "the oldest id is forgotten");
    assert!(!seen.first(&format!("Ev{}", SEEN_EVENTS.get())));
}

#[test]
fn failed_connections_wait_five_fifteen_then_sixty_seconds() {
    assert_eq!(
        [1, 2, 3, 10].map(common::reconnect_backoff),
        [5, 15, 60, 60].map(Duration::from_secs)
    );
}

#[tokio::test(start_paused = true)]
async fn a_silent_connection_is_pinged_and_given_up_after_ninety_seconds() {
    let (socket, mut remote) = fake_socket();
    let (queue, _events) = mpsc::channel(8);
    let start = tokio::time::Instant::now();
    let end = serve_socket(&FakeLink::default(), socket, &mut Inbox::default(), &queue).await;
    assert!(
        matches!(&end, SocketEnd::Lost { reason, slept: false } if reason.contains("no frame")),
        "awake: the wall clock did not jump"
    );
    assert_eq!(start.elapsed(), Duration::from_secs(90));
    let pings = remote
        .sent()
        .iter()
        .filter(|f| matches!(f, Frame::Ping(_)))
        .count();
    assert!((2..=3).contains(&pings), "every 30 s: {pings}");

    // Any frame (here a pong after 60 s) restarts the watchdog.
    let (socket, remote) = fake_socket();
    let start = tokio::time::Instant::now();
    let pong = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        remote
            .frames
            .send(Ok(Frame::Pong(reqwest_websocket::Bytes::new())))
            .unwrap();
        remote
    });
    let end = serve_socket(&FakeLink::default(), socket, &mut Inbox::default(), &queue).await;
    assert!(matches!(end, SocketEnd::Lost { .. }));
    assert_eq!(start.elapsed(), Duration::from_secs(150));
    drop(pong.await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn an_event_whose_ack_failed_reaches_the_queue_once() {
    let (queue, mut events) = mpsc::channel(8);
    let link = FakeLink::default();
    let mut inbox = Inbox::default();
    let frame = envelope(
        "e1",
        "Ev1",
        &message_event("C1", "U1", "hi", "1712345900.000100"),
    );
    let (socket, Remote { frames, sent }) = fake_socket();
    frames.send(Ok(Frame::Text(frame.clone()))).unwrap();
    drop(sent);
    let end = serve_socket(&link, socket, &mut inbox, &queue).await;
    assert!(
        matches!(&end, SocketEnd::Lost { reason, .. } if reason.starts_with("ack:")),
        "the ack failed"
    );

    // Slack sends the event again on the next connection. The kept copy goes to the queue, and
    // the dedup drops the second one.
    let (socket, remote) = fake_socket();
    remote.push(&frame);
    let served = tokio::time::timeout(
        Duration::from_secs(1),
        serve_socket(&link, socket, &mut inbox, &queue),
    )
    .await;
    assert!(served.is_err(), "the connection lives on");
    let Ok(EventJson::Message(m)) = events.try_recv() else {
        panic!("the message")
    };
    assert_eq!(m.message.ts, "1712345900.000100");
    assert!(events.try_recv().is_err(), "only once");
    drop(frames);
}

#[tokio::test]
async fn a_closed_connection_or_a_disabled_link_ends_it() {
    let (queue, _events) = mpsc::channel(8);
    let (socket, remote) = fake_socket();
    drop(remote);
    let end = serve_socket(&FakeLink::default(), socket, &mut Inbox::default(), &queue).await;
    assert!(matches!(&end, SocketEnd::Lost { reason, .. } if reason == "closed by Slack"));
    let (socket, remote) = fake_socket();
    remote.push(r#"{"type":"disconnect","reason":"link_disabled"}"#);
    let end = serve_socket(&FakeLink::default(), socket, &mut Inbox::default(), &queue).await;
    assert!(matches!(end, SocketEnd::Disabled));
}

#[tokio::test]
async fn the_live_loop_acknowledges_handles_once_and_refreshes_with_overlap() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = live_state(&routes, &["D1"]);
    let (first, mut first_remote) = fake_socket();
    let (second, mut second_remote) = fake_socket();
    let hi = message_event("D1", "U1", "hi", "1712345900.000100");
    first_remote.push(HELLO);
    first_remote.push(&envelope("e1", "Ev1", &hi));
    first_remote.push(&envelope("e2", "Ev1", &hi));
    first_remote.push(r#"{"type":"disconnect","reason":"refresh_requested"}"#);
    second_remote.push(HELLO);
    let again = message_event("D1", "U0456", "again", "1712345901.000100");
    second_remote.push(&envelope("e3", "Ev3", &again));
    let link = FakeLink::with(vec![Ok(first), Ok(second)]);
    let events = tokio::select! {
        _ = state.live(&link) => panic!("the live loop ended"),
        events = events_until(&mut rx, |e| messages(e).len() == 2) => events,
    };
    let bodies: Vec<(&str, bool)> = messages(&events)
        .iter()
        .map(|m| (m.body.as_str(), m.from_me))
        .collect();
    assert_eq!(bodies, [("hi", false), ("again", true)], "{events:?}");
    assert_eq!(count_connected(&events), 1, "a refresh is no reconnect");
    assert_eq!(link.connects(), 2);
    assert_eq!(
        link.paced(),
        2,
        "every ticket waits for the Tier-1 limit first"
    );
    assert_eq!(
        first_remote.texts(),
        [r#"{"envelope_id":"e1"}"#, r#"{"envelope_id":"e2"}"#]
    );
    assert_eq!(second_remote.texts(), [r#"{"envelope_id":"e3"}"#]);
    assert_eq!(
        state.progress_of("D1").newest,
        "",
        "no start-up page yet: live events leave the cursor alone"
    );
}

#[tokio::test(start_paused = true)]
async fn failed_connections_back_off_and_refused_or_disabled_links_end_the_live_loop() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = live_state(&routes, &[]);
    let (socket, remote) = fake_socket();
    remote.push(HELLO);
    let down = || Err(anyhow::anyhow!("connection refused"));
    let link = FakeLink::with(vec![down(), down(), Ok(socket)]);
    let start = tokio::time::Instant::now();
    tokio::select! {
        _ = state.live(&link) => panic!("the live loop ended"),
        _ = events_until(&mut rx, |e| count_connected(e) == 1) => {}
    }
    assert_eq!(start.elapsed(), Duration::from_secs(5 + 15));
    assert_eq!(link.connects(), 3);

    let refused = FakeLink::with(vec![Err(error_of("invalid_auth", "slack.acme"))]);
    assert!(matches!(state.live(&refused).await, Ended::SignedOut));
    let scope = FakeLink::with(vec![Err(error_of("missing_scope", "slack.acme"))]);
    assert!(matches!(state.live(&scope).await, Ended::Failed(e) if is_permanent(&e)));
    // An access code that a retry cannot fix ends the live loop too, without a reconnect.
    let denied = FakeLink::with(vec![Err(error_of("access_denied", "slack.acme"))]);
    assert!(matches!(state.live(&denied).await, Ended::Failed(e) if is_permanent(&e)));
    assert_eq!(denied.connects(), 1);
    let (socket, remote) = fake_socket();
    remote.push(HELLO);
    remote.push(r#"{"type":"disconnect","reason":"link_disabled"}"#);
    let Ended::Failed(e) = state.live(&FakeLink::with(vec![Ok(socket)])).await else {
        panic!("not a failure");
    };
    assert!(e.to_string().contains("Socket Mode off"), "{e:#}");
}

#[tokio::test]
async fn live_messages_edits_deletes_and_thread_replies_map_like_history() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = live_state(&routes, &["C1"]);
    follow(&state, &["C1"]);
    for json in [
        message_event("C1", "U1", "hello", "1712345900.000100"),
        message_event("C1", "U0456", "mine", "1712345901.000100"),
        r#"{"type":"message","channel":"C1","user":"U1","text":"in the thread",
            "ts":"1712345902.000100","thread_ts":"1712345800.000200"}"#
            .to_owned(),
        r#"{"type":"message","subtype":"thread_broadcast","channel":"C1","user":"U1",
            "text":"for all","ts":"1712345903.000100","thread_ts":"1712345800.000200"}"#
            .to_owned(),
        r#"{"type":"message","subtype":"message_changed","hidden":true,"channel":"C1",
            "ts":"1712345999.000000","message":{"type":"message","user":"U1","text":"hello!",
            "ts":"1712345900.000100","edited":{"user":"U1","ts":"1712345999.000000"}}}"#
            .to_owned(),
        r#"{"type":"message","subtype":"message_deleted","hidden":true,"channel":"C1",
            "ts":"1712346000.000000","deleted_ts":"1712345901.000100",
            "previous_message":{"user":"U0456","text":"mine","ts":"1712345901.000100"}}"#
            .to_owned(),
    ] {
        state.on_event(event(&json)).await;
    }
    let events = drain_events(&mut rx);
    let got: Vec<_> = messages(&events)
        .iter()
        .map(|m| {
            (
                m.id.rsplit(':').next().unwrap().to_owned(),
                m.body.clone(),
                m.from_me,
                m.reply_to.is_some(),
                m.edited_at.is_some(),
                m.kind,
            )
        })
        .collect();
    let row = |ts: &str, body: &str, me, reply, edited, kind| {
        (ts.to_owned(), body.to_owned(), me, reply, edited, kind)
    };
    assert_eq!(
        got,
        [
            row(
                "1712345900.000100",
                "hello",
                false,
                false,
                false,
                MsgKind::Text
            ),
            row(
                "1712345901.000100",
                "mine",
                true,
                false,
                false,
                MsgKind::Text
            ),
            row(
                "1712345902.000100",
                "in the thread",
                false,
                true,
                false,
                MsgKind::Text
            ),
            row(
                "1712345903.000100",
                "for all",
                false,
                true,
                false,
                MsgKind::Text
            ),
            row(
                "1712345900.000100",
                "hello!",
                false,
                false,
                true,
                MsgKind::Text
            ),
            row(
                "1712345901.000100",
                "",
                true,
                false,
                false,
                MsgKind::Deleted
            ),
        ]
    );
    assert_eq!(messages(&events)[1].sender_id, ME);
    let progress = state.progress_of("C1");
    assert_eq!(progress.newest, "1712345903.000100", "edits do not move it");
    assert_eq!(
        progress.active["1712345800.000200"], "1712345903.000100",
        "the thread is active"
    );
}

/// SHA-1, only for the test server's websocket handshake (RFC 6455 wants it for the accept key).
#[expect(
    clippy::many_single_char_names,
    reason = "the names of the SHA-1 specification"
)]
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let mut message = data.to_vec();
    let bits = (data.len() as u64) * 8;
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bits.to_be_bytes());
    for block in message.chunks(64) {
        let mut w = [0u32; 80];
        for (word, bytes) in w.iter_mut().zip(block.chunks(4)) {
            *word = u32::from_be_bytes(bytes.try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (bytes, x) in out.chunks_mut(4).zip(h) {
        bytes.copy_from_slice(&x.to_be_bytes());
    }
    out
}

/// The `Sec-WebSocket-Accept` for a client's key.
fn accept_key(key: &str) -> String {
    use base64::Engine as _;
    let digest = sha1(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes());
    base64::engine::general_purpose::STANDARD.encode(digest)
}

/// Answer a websocket upgrade request on `socket`.
async fn upgrade(socket: &mut TcpStream) {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0u8; 1];
        socket.read_exact(&mut byte).await.unwrap();
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).unwrap();
    let key = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("sec-websocket-key")
                .then(|| value.trim().to_owned())
        })
        .unwrap();
    let answer = format!(
        "HTTP/1.1 101 Switching Protocols\r\nconnection: upgrade\r\nupgrade: websocket\r\n\
         sec-websocket-accept: {}\r\n\r\n",
        accept_key(&key)
    );
    socket.write_all(answer.as_bytes()).await.unwrap();
}

/// A server's text frame (unmasked).
async fn write_text(socket: &mut TcpStream, text: &str) {
    let mut frame = vec![0x81];
    match u8::try_from(text.len()) {
        Ok(n) if n < 126 => frame.push(n),
        _ => {
            frame.push(126);
            frame.extend_from_slice(&u16::try_from(text.len()).unwrap().to_be_bytes());
        }
    }
    frame.extend_from_slice(text.as_bytes());
    socket.write_all(&frame).await.unwrap();
}

/// The client's next text frame (clients mask theirs). The function skips other frames.
async fn read_text(socket: &mut TcpStream) -> String {
    loop {
        let mut head = [0u8; 2];
        socket.read_exact(&mut head).await.unwrap();
        let length = match head[1] & 0x7f {
            126 => usize::from(socket.read_u16().await.unwrap()),
            127 => usize::try_from(socket.read_u64().await.unwrap()).unwrap(),
            n => usize::from(n),
        };
        let mut mask = [0u8; 4];
        socket.read_exact(&mut mask).await.unwrap();
        let mut payload = vec![0u8; length];
        socket.read_exact(&mut payload).await.unwrap();
        for (byte, key) in payload.iter_mut().zip(mask.iter().cycle()) {
            *byte ^= key;
        }
        if head[0] & 0x0f == 1 {
            return String::from_utf8(payload).unwrap();
        }
    }
}

#[test]
fn the_test_servers_accept_key_follows_rfc_6455() {
    assert_eq!(
        hex::encode(sha1(b"abc")),
        "a9993e364706816aba3e25717850c26c9cd0d89d"
    );
    assert_eq!(
        accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
}

#[tokio::test]
async fn socket_mode_runs_over_a_real_websocket_with_the_app_token() {
    let routes = Routes::start().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/link/?ticket=t1", listener.local_addr().unwrap());
    routes.ok(
        "apps.connections.open",
        &format!(r#"{{"ok":true,"url":"{url}"}}"#),
    );
    let (state, mut rx, _dir) = live_state(&routes, &["D1"]);
    let hi = message_event("D1", "U1", "over the wire", "1712345900.000100");
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        upgrade(&mut socket).await;
        write_text(&mut socket, HELLO).await;
        write_text(&mut socket, &envelope("e1", "Ev1", &hi)).await;
        let ack = read_text(&mut socket).await;
        (socket, ack)
    });
    let link = socket::Slack(&state.api);
    let events = tokio::select! {
        _ = state.live(&link) => panic!("the live loop ended"),
        events = events_until(&mut rx, |e| messages(e).len() == 1) => events,
    };
    let (_socket, ack) = server.await.unwrap();
    assert_eq!(ack, r#"{"envelope_id":"e1"}"#);
    assert_eq!(messages(&events)[0].body, "over the wire");
    assert_eq!(count_connected(&events), 1);
    let open = requests_to(&routes, "/api/apps.connections.open");
    assert!(
        open[0].contains("authorization: bearer xapp-app"),
        "{}",
        open[0]
    );
}

#[tokio::test(start_paused = true)]
async fn a_flapping_connection_backs_off_and_a_lasting_one_starts_over() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = live_state(&routes, &[]);
    let flap = || {
        let (socket, remote) = fake_socket();
        remote.push(HELLO);
        Ok(socket)
    };
    // Silent after hello: it lives until the watchdog gives it up after 90 s.
    let (lasting, lasting_remote) = fake_socket();
    lasting_remote.push(HELLO);
    let link = FakeLink::with(vec![flap(), flap(), flap(), Ok(lasting), flap()]);
    let start = tokio::time::Instant::now();
    let mut connected = Vec::new();
    let mut error = None;
    let watch = async {
        while error.is_none() {
            match rx.recv().await.unwrap().event {
                Event::State(ConnState::Connected) => connected.push(start.elapsed().as_secs()),
                Event::State(ConnState::Error(e)) => error = Some((start.elapsed().as_secs(), e)),
                _ => {}
            }
        }
    };
    tokio::select! {
        _ = state.live(&link) => panic!("the live loop ended"),
        () = watch => {}
    }
    assert_eq!(
        connected,
        [0, 5, 20, 80, 170],
        "5, 15, 60 s, then none after 90 s up"
    );
    let (at, e) = error.unwrap();
    assert_eq!(at, 175);
    assert!(e.contains("Retrying in 15s"), "{e}");
    drop(lasting_remote);
}

#[tokio::test]
async fn socket_mode_connect_errors_leave_the_ticket_out() {
    let routes = Routes::start().await;
    routes.ok(
        "apps.connections.open",
        r#"{"ok":true,"url":"ws://127.0.0.1:9/link/?ticket=secret-ticket"}"#,
    );
    let api = routes.api();
    let Err(e) = socket::Slack(&api).connect().await else {
        panic!("connected to the discard port");
    };
    assert!(!format!("{e:#} {e:?}").contains("secret-ticket"), "{e:#}");
}

#[tokio::test]
async fn a_new_connection_waits_for_hello_and_ignores_what_comes_before() {
    let (socket, remote) = fake_socket();
    remote
        .frames
        .send(Ok(Frame::Pong(reqwest_websocket::Bytes::new())))
        .unwrap();
    remote.push(&envelope("e1", "Ev1", r#"{"type":"user_change"}"#));
    remote.push(HELLO);
    let link = FakeLink::with(vec![Ok(socket)]);
    let mut socket = open(&link).await.unwrap();
    assert_eq!(link.paced(), 1, "the rate limit comes first");
    remote.frames.send(Ok(Frame::Text("x".into()))).unwrap();
    assert!(matches!(socket.recv().await, Some(Ok(Frame::Text(text))) if text == "x"));

    let (socket, remote) = fake_socket();
    remote.push(r#"{"type":"disconnect","reason":"link_disabled"}"#);
    let link = FakeLink::with(vec![Ok(socket)]);
    let err = open(&link)
        .await
        .err()
        .expect("a disabled link has no hello");
    assert!(is_permanent(&err), "{err:#}");

    let (socket, remote) = fake_socket();
    drop(remote);
    let link = FakeLink::with(vec![Ok(socket)]);
    let err = open(&link).await.err().expect("closed before hello");
    assert!(err.to_string().contains("closed before hello"), "{err:#}");
}

#[tokio::test]
async fn frames_that_mean_nothing_are_passed_over_and_a_broken_one_ends_the_connection() {
    let (queue, mut events) = mpsc::channel(8);
    let (socket, remote) = fake_socket();
    remote.push(HELLO);
    remote.push("not json at all");
    remote
        .frames
        .send(Ok(Frame::Pong(reqwest_websocket::Bytes::new())))
        .unwrap();
    remote.frames.send(Err(anyhow::anyhow!("boom"))).unwrap();
    let end = serve_socket(&FakeLink::default(), socket, &mut Inbox::default(), &queue).await;
    assert!(
        matches!(&end, SocketEnd::Lost { reason, .. } if reason.contains("boom")),
        "the frames before the error are passed over"
    );
    assert!(events.try_recv().is_err(), "nothing was queued");
}

#[tokio::test]
async fn an_ack_that_cannot_be_sent_ends_the_connection() {
    let (queue, mut events) = mpsc::channel(8);
    let (socket, remote) = fake_socket();
    let Remote { frames, sent } = remote;
    drop(sent);
    frames
        .send(Ok(Frame::Text(envelope(
            "e1",
            "Ev1",
            &message_event("C1", "U1", "hi", "1712345900.000100"),
        ))))
        .unwrap();
    let end = serve_socket(&FakeLink::default(), socket, &mut Inbox::default(), &queue).await;
    assert!(
        matches!(&end, SocketEnd::Lost { reason, .. } if reason.starts_with("ack:")),
        "the connection that cannot ack is no connection"
    );
    assert!(
        events.try_recv().is_err(),
        "an unacknowledged event is left to Slack's retry"
    );
}

#[tokio::test(start_paused = true)]
async fn a_ping_that_cannot_be_sent_ends_the_connection() {
    let (queue, _events) = mpsc::channel(8);
    let (socket, remote) = fake_socket();
    let Remote { frames, sent } = remote;
    drop(sent);
    let start = tokio::time::Instant::now();
    let end = serve_socket(&FakeLink::default(), socket, &mut Inbox::default(), &queue).await;
    assert!(matches!(&end, SocketEnd::Lost { reason, .. } if reason.starts_with("ping:")));
    assert_eq!(
        start.elapsed(),
        Duration::from_secs(30),
        "at the first ping"
    );
    drop(frames);
}

#[tokio::test(start_paused = true)]
async fn a_refresh_that_fails_leaves_the_old_connection_in_place() {
    let (queue, _events) = mpsc::channel(8);
    let (socket, remote) = fake_socket();
    remote.push(r#"{"type":"disconnect","reason":"refresh_requested"}"#);
    let link = FakeLink::default();
    let end = serve_socket(&link, socket, &mut Inbox::default(), &queue).await;
    assert_eq!(link.connects(), 1, "the next connection was tried");
    assert!(
        matches!(&end, SocketEnd::Lost { reason, .. } if reason.contains("no frame")),
        "the old one served until it fell silent"
    );
    drop(remote);
}

#[tokio::test]
async fn events_of_public_channels_that_we_are_not_in_announce_nothing() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = live_state(&routes, &["C1"]);
    routes.ok(
        "conversations.info",
        r#"{"ok":true,"channel":{"id":"C9","name":"updates","is_channel":true,"is_member":false}}"#,
    );
    routes.ok(
        "conversations.info",
        r#"{"ok":true,"channel":{"id":"C10","name":"team","is_channel":true,"is_member":true}}"#,
    );
    assert!(!state.admit("C9").await);
    assert!(!state.known.lock().unwrap().contains("C9"));
    assert!(
        drain_events(&mut rx).is_empty(),
        "no chat for a channel we are not in"
    );
    assert!(state.admit("C10").await, "a channel we joined comes in");
    assert!(
        drain_events(&mut rx)
            .iter()
            .any(|e| matches!(e, Event::Conversation(c) if c.id.remote == "C10")),
    );
}

#[tokio::test(start_paused = true)]
async fn a_worker_that_falls_far_behind_pauses_the_reading_but_keeps_the_connection() {
    let (queue, mut events) = mpsc::channel(1);
    let (socket, mut remote) = fake_socket();
    // One event for the queue, the most that can wait, and one frame more.
    for i in 0..WAITING_MAX + 2 {
        let ts = format!("1712345900.{i:06}");
        remote.push(&envelope(
            &format!("e{i}"),
            &format!("Ev{i}"),
            &message_event("C1", "U1", "hi", &ts),
        ));
    }
    let acks = |remote: &mut Remote| {
        remote
            .sent()
            .iter()
            .filter(|f| matches!(f, Frame::Text(_)))
            .count()
    };
    let link = FakeLink::default();
    let mut inbox = Inbox::default();
    let start = tokio::time::Instant::now();
    // The worker takes one event at 60 s and one at 100 s, then no more.
    let slow_worker = async {
        tokio::time::sleep(Duration::from_secs(30)).await;
        assert_eq!(acks(&mut remote), WAITING_MAX + 1, "the last frame waits");
        tokio::time::sleep(Duration::from_secs(30)).await;
        assert!(events.recv().await.is_some());
        tokio::time::sleep(Duration::from_secs(40)).await;
        assert!(events.recv().await.is_some());
        std::future::pending::<()>().await;
    };
    let end = tokio::select! {
        end = serve_socket(&link, socket, &mut inbox, &queue) => end,
        () = slow_worker => unreachable!(),
    };
    assert_eq!(
        acks(&mut remote),
        1,
        "the last frame is read once there is room"
    );
    assert!(matches!(&end, SocketEnd::Lost { reason, .. } if reason.contains("no frame")));
    assert_eq!(
        start.elapsed(),
        Duration::from_secs(190),
        "the watchdog counts from the room the worker made at 100 s, not from the last frame \
         at 60 s"
    );
}

#[tokio::test]
async fn a_message_full_of_mentions_looks_up_twenty_new_users() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = live_state(&routes, &["C1"]);
    follow(&state, &["C1"]);
    let text = (0..100).fold(String::new(), |mut text, i| {
        write!(text, "<@U9{i:04}> ").unwrap();
        text
    });
    state
        .on_event(event(&message_event(
            "C1",
            "U1",
            &text,
            "1712345900.000100",
        )))
        .await;
    let asked = requests_to(&routes, "/api/users.info");
    assert_eq!(asked.len(), 20, "at most 20 lookups for one message");
    // The test server lower-cases what it receives.
    assert_eq!(form_of(&asked[0])["user"], "u1", "the author first");
    assert!(
        drain_events(&mut rx)
            .iter()
            .any(|e| matches!(e, Event::Message(_))),
        "the message still comes"
    );

    // The ids nobody is found under stay bounded.
    let names = Directory::default();
    for i in 0..5001 {
        names.not_found(&format!("U{i}"));
    }
    assert!(!names.knows_user("U0"), "the oldest goes first");
    assert!(names.knows_user("U1") && names.knows_user("U5000"));
}
