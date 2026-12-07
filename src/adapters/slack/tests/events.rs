//! Live events: messages, reactions, and changes to conversations, people and emoji.

use super::*;

#[tokio::test]
async fn thread_replies_seen_live_or_imported_need_no_lookup() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = live_state(&routes, &["C1"]);
    let live = r#"{"type":"message","channel":"C1","user":"U1","text":"live reply",
        "ts":"1712345901.000000","thread_ts":"1712345800.000000"}"#;
    state.on_event(event(live)).await;
    let imported: MessageJson = serde_json::from_str(
        r#"{"user":"U2","text":"old reply","ts":"1712345850.000000","thread_ts":"1712345700.000000"}"#,
    )
    .unwrap();
    state
        .emit_page("C1", &[imported], Priority::Background, Media::Later)
        .await;
    for (reply, root) in [
        ("1712345901.000000", "1712345800.000000"),
        ("1712345850.000000", "1712345700.000000"),
    ] {
        let id = format!("slack.acme:C1:{reply}");
        assert_eq!(state.thread_root(&c1(), &id).await.unwrap(), root);
    }
    assert!(requests_to(&routes, "/api/conversations.replies").is_empty());
}

#[tokio::test]
async fn live_reactions_carry_their_author_and_skin_tone() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = live_state(&routes, &["C1"]);
    for json in [
        r#"{"type":"reaction_added","user":"U1","reaction":"+1::skin-tone-2","item_user":"U0456",
            "item":{"type":"message","channel":"C1","ts":"1712345800.000200"},
            "event_ts":"1712345900.000000"}"#,
        r#"{"type":"reaction_removed","user":"U0456","reaction":"heart",
            "item":{"type":"message","channel":"C1","ts":"1712345800.000200"},
            "event_ts":"1712345901.000000"}"#,
        r#"{"type":"reaction_added","user":"U1","reaction":"heart",
            "item":{"type":"file","file":"F1"},"event_ts":"1712345902.000000"}"#,
    ] {
        state.on_event(event(json)).await;
    }
    let reactions: Vec<_> = drain_events(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            Event::Reaction {
                conv,
                message_id,
                reaction,
                removed,
            } => Some((conv, message_id, reaction, removed)),
            _ => None,
        })
        .collect();
    assert_eq!(reactions.len(), 2, "{reactions:?}");
    let (conv, id, reaction, removed) = &reactions[0];
    assert_eq!(
        (conv, id.as_str(), reaction.emoji.as_str(), *removed),
        (&c1(), "slack.acme:C1:1712345800.000200", "👍🏻", false)
    );
    assert_eq!(
        (reaction.sender_id.as_str(), reaction.ts),
        ("U1", 1_712_345_900_000)
    );
    let (_, _, reaction, removed) = &reactions[1];
    assert_eq!(
        (reaction.sender.as_str(), reaction.emoji.as_str(), *removed),
        (ME, "❤️", true)
    );
}

#[tokio::test]
async fn renames_archives_joins_and_leaves_change_the_conversation_list() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = live_state(&routes, &["C1"]);
    let info = |json: &str| {
        routes.ok(
            "conversations.info",
            &format!(r#"{{"ok":true,"channel":{json}}}"#),
        );
    };
    info(r#"{"id":"C1","name":"renamed","num_members":3}"#);
    // Joining #dev: one answer decides and describes.
    info(r#"{"id":"C5","name":"dev","num_members":7,"last_read":"1712345000.000000"}"#);
    for json in [
        r#"{"type":"channel_rename","channel":{"id":"C1","name":"renamed","created":1}}"#,
        r#"{"type":"channel_archive","channel":"C1","user":"U1"}"#,
        r#"{"type":"channel_archive","channel":"C8","user":"U1"}"#,
        r#"{"type":"member_joined_channel","user":"U0456","channel":"C5","channel_type":"C"}"#,
        r#"{"type":"member_joined_channel","user":"U1","channel":"C6","channel_type":"C"}"#,
        r#"{"type":"channel_left","channel":"C1","actor_id":"U0456"}"#,
    ] {
        state.on_event(event(json)).await;
    }
    let events = drain_events(&mut rx);
    assert_eq!(
        conversations(&events),
        [
            ("#renamed".to_owned(), Some(3), false),
            ("#dev".to_owned(), Some(7), false),
        ]
    );
    let can_send: Vec<bool> = events
        .iter()
        .filter_map(|e| match e {
            Event::Conversation(c) => Some(c.can_send),
            _ => None,
        })
        .collect();
    assert_eq!(can_send, [true, true]);
    let removed: Vec<&ConvId> = events
        .iter()
        .filter_map(|e| match e {
            Event::ConversationRemoved { conv } => Some(conv),
            _ => None,
        })
        .collect();
    assert_eq!(
        removed,
        [&c1()],
        "archived: gone once, the later leave finds nothing"
    );
    assert_eq!(
        *state.known.lock().unwrap(),
        BTreeSet::from(["C5".to_owned()])
    );
    let file = state.file.lock().unwrap();
    assert!(file.conversations.contains_key("C5") && !file.conversations.contains_key("C1"));
    drop(file);
    assert_eq!(state.names.channel_name("C5").as_deref(), Some("dev"));
    assert_eq!(routes.unanswered(), 0, "{:?}", routes.lines());
    assert_eq!(
        requests_to(&routes, "/api/conversations.info").len(),
        2,
        "C8 and C6 unasked, the archived C1 too"
    );
}

#[tokio::test]
async fn deleted_conversations_go_and_new_members_become_chats() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = live_state(&routes, &["C1", "G2"]);
    state
        .file
        .lock()
        .unwrap()
        .ims
        .insert("U1".into(), "D1".into());
    for json in [
        r#"{"type":"channel_deleted","channel":"C1","actor_id":"U1"}"#,
        r#"{"type":"group_deleted","channel":"G2","date_deleted":1712345900}"#,
        r#"{"type":"channel_deleted","channel":"C8"}"#,
        r#"{"type":"team_join","user":{"id":"U9","name":"carol","profile":{"display_name":"Carol"}}}"#,
        r#"{"type":"team_join","user":{"id":"B9","name":"bot","is_bot":true}}"#,
        r#"{"type":"team_join","user":{"id":"U1","name":"alice","profile":{"display_name":"Alice"}}}"#,
    ] {
        state.on_event(event(json)).await;
    }
    let events = drain_events(&mut rx);
    let removed: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::ConversationRemoved { conv } => Some(conv.remote.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        removed,
        ["C1", "G2"],
        "unknown channels go unmentioned: {events:?}"
    );
    assert!(state.known.lock().unwrap().is_empty());
    assert!(state.file.lock().unwrap().conversations.is_empty());
    let people: Vec<(&str, &str)> = events
        .iter()
        .filter_map(|e| match e {
            Event::Conversation(c) => Some((c.id.remote.as_str(), c.title.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        people,
        [("U9", "Carol")],
        "a person without a DM yet, no bots: {events:?}"
    );
    assert_eq!(state.names.user_name("U1"), "Alice", "named anyway");
    assert_eq!(routes.unanswered(), 0, "no request needed");
}

#[tokio::test]
async fn channels_and_dms_met_live_are_announced_and_followed() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = live_state(&routes, &[]);
    follow(&state, &[]);
    routes.ok(
        "conversations.info",
        r#"{"ok":true,"channel":{"id":"C9","name":"random","num_members":7}}"#,
    );
    routes.ok(
        "conversations.info",
        r#"{"ok":true,"channel":{"id":"D7","is_im":true,"user":"U1","last_read":"0000000000.000000"}}"#,
    );
    for json in [
        message_event("C9", "U1", "hello", "1712345900.000100"),
        message_event("C9", "U1", "again", "1712345901.000100"),
        message_event("D7", "U1", "new dm", "1712345902.000100"),
    ] {
        state.on_event(event(&json)).await;
    }
    let events = drain_events(&mut rx);
    let bodies: Vec<&str> = messages(&events).iter().map(|m| m.body.as_str()).collect();
    assert_eq!(bodies, ["hello", "again", "new dm"]);
    let remotes: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::Conversation(c) => Some(c.id.remote.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(remotes, ["C9", "U1"], "a DM under its person");
    let c9 = events.iter().find_map(|e| match e {
        Event::Conversation(c) if c.id.remote == "C9" => Some(c),
        _ => None,
    });
    assert_eq!(
        c9.unwrap().participants_count,
        Some(7),
        "from the one answer"
    );
    assert_eq!(messages(&events)[2].conv, ConvId::new("slack.acme", "U1"));
    assert_eq!(
        requests_to(&routes, "/api/conversations.info").len(),
        2,
        "each asked once, to decide and to describe"
    );
    assert!(state.known.lock().unwrap().contains("C9"));
    assert_eq!(state.file.lock().unwrap().im_with("U1"), Some("D7"));
    assert!(state.coverage.lock().unwrap().is_current("D7"));
    assert_eq!(
        state.progress_of("D7").newest,
        "1712345902.000100",
        "the backfill brings what came before"
    );
}

#[tokio::test]
async fn user_and_emoji_changes_update_the_names() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = live_state(&routes, &[]);
    for json in [
        r#"{"type":"user_change","user":{"id":"U1","name":"alice","profile":{"display_name":"Ali"}}}"#,
        r#"{"type":"emoji_changed","subtype":"add","name":"shipit","value":"alias:squirrel"}"#,
        r#"{"type":"emoji_changed","subtype":"rename","old_name":"shipit","new_name":"ship",
            "value":"alias:squirrel"}"#,
    ] {
        state.on_event(event(json)).await;
    }
    assert_eq!(state.names.user_name("U1"), "Ali");
    assert_eq!(emoji_of(&state.names, "ship"), "🐿️");
    assert_eq!(emoji_of(&state.names, "shipit"), ":shipit:");
    state
        .on_event(event(
            r#"{"type":"emoji_changed","subtype":"remove","names":["ship"]}"#,
        ))
        .await;
    assert_eq!(emoji_of(&state.names, "ship"), ":ship:");
}

#[tokio::test]
async fn deactivated_and_active_again_members_are_announced_like_the_import() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = live_state(&routes, &[]);
    state
        .file
        .lock()
        .unwrap()
        .ims
        .insert("U1".into(), "D1".into());
    let alice = r#""id":"U1","name":"alice","profile":{"display_name":"Alice"}"#;
    let carol = r#""id":"U9","name":"carol","profile":{"display_name":"Carol"}"#;
    for user in [alice, carol] {
        state
            .on_event(event(&format!(
                r#"{{"type":"team_join","user":{{{user}}}}}"#
            )))
            .await;
    }
    drain_events(&mut rx);
    let changed = |user: &str, deleted: bool| {
        event(&format!(
            r#"{{"type":"user_change","user":{{{user},"deleted":{deleted}}}}}"#
        ))
    };
    let mut seen = Vec::new();
    for (user, deleted) in [
        (alice, true),
        (carol, true),
        (carol, true),
        (alice, false),
        (carol, false),
        (carol, false),
    ] {
        state.on_event(changed(user, deleted)).await;
        seen.extend(drain_events(&mut rx).into_iter().map(|e| match e {
            Event::Conversation(c) => format!("{} can_send={}", c.id.remote, c.can_send),
            Event::ConversationRemoved { conv } => format!("{} removed", conv.remote),
            e => format!("{e:?}"),
        }));
    }
    assert_eq!(
        seen,
        [
            "U1 can_send=false",
            "U9 removed",
            "U1 can_send=true",
            "U9 can_send=true",
        ],
        "a DM stays read-only, a person without one goes; no repeats"
    );
    state
        .on_event(changed(r#""id":"B9","name":"bot","is_bot":true"#, true))
        .await;
    assert!(drain_events(&mut rx).is_empty(), "bots are no chats");
    state
        .on_event(changed(r#""id":"U7","name":"dave""#, false))
        .await;
    assert!(
        drain_events(&mut rx).is_empty(),
        "a user that we did not know is left to the import"
    );
    assert_eq!(routes.unanswered(), 0, "no request needed");
}

#[tokio::test]
async fn slack_connect_users_of_other_workspaces_get_no_chat_on_a_change() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = live_state(&routes, &[]);
    // `users.info` adds message authors to the directory, also users of other workspaces.
    let erin = r#""id":"U5","team_id":"T9999","name":"erin","profile":{"display_name":"Erin"}"#;
    let alice = r#""id":"U1","team_id":"T0123","name":"alice","profile":{"display_name":"Alice"}"#;
    for user in [erin, alice] {
        let json = format!("{{{user}}}");
        let user = serde_json::from_str(&json).unwrap();
        state.names.remember_user(&user, &Contacts::default());
    }
    let changed = |user: &str, deleted: bool| {
        event(&format!(
            r#"{{"type":"user_change","user":{{{user},"deleted":{deleted}}}}}"#
        ))
    };
    for deleted in [true, false] {
        state.on_event(changed(erin, deleted)).await;
        assert!(
            drain_events(&mut rx).is_empty(),
            "a user of another workspace is no chat"
        );
    }
    assert_eq!(state.names.is_deactivated("U5"), Some(false), "still known");
    let mut seen = Vec::new();
    for deleted in [true, false] {
        state.on_event(changed(alice, deleted)).await;
        seen.extend(drain_events(&mut rx).into_iter().map(|e| match e {
            Event::Conversation(c) => format!("{} can_send={}", c.id.remote, c.can_send),
            Event::ConversationRemoved { conv } => format!("{} removed", conv.remote),
            e => format!("{e:?}"),
        }));
    }
    assert_eq!(
        seen,
        ["U1 removed", "U1 can_send=true"],
        "a member of our workspace changes like the import shows it"
    );
    assert_eq!(routes.unanswered(), 0, "no request needed");
}

#[test]
fn coverage_turns_stale_on_a_fresh_connection_until_caught_up() {
    let set = |items: &[&str]| {
        items
            .iter()
            .map(|s| (*s).to_owned())
            .collect::<BTreeSet<_>>()
    };
    let mut coverage = Coverage::default();
    // A page fetched before the socket is up leaves a gap up to the first connection.
    assert!(!coverage.covered("D1", coverage.link()));
    assert_eq!(coverage.connected(), set(&["D1"]));
    let link = coverage.link();
    assert!(coverage.covered("D1", link) && coverage.covered("C1", link));
    assert!(coverage.is_current("D1"));
    // A page that set out before the connection went is not current.
    coverage.disconnected();
    assert!(!coverage.covered("G1", link));
    assert!(coverage.is_current("D1"), "until the next connection");
    assert_eq!(coverage.connected(), set(&["C1", "D1", "G1"]));
    assert!(
        !coverage.is_current("D1"),
        "live events wait for the catch-up"
    );
    let link = coverage.link();
    coverage.covered("D1", link);
    assert!(coverage.is_current("D1"));
    // Lost again before the catch-up got to C1: all stale, C1 still from its old cursor.
    coverage.disconnected();
    assert_eq!(coverage.connected(), set(&["C1", "D1", "G1"]));
    coverage.forget("C1");
    coverage.forget("G1");
    assert_eq!(coverage.connected(), set(&["D1"]));

    let progress = BTreeMap::from([
        (
            "C1".to_owned(),
            Progress {
                last_activity: 5,
                ..Progress::default()
            },
        ),
        (
            "D1".to_owned(),
            Progress {
                last_activity: 9,
                ..Progress::default()
            },
        ),
        (
            "G1".to_owned(),
            Progress {
                last_activity: 7,
                ..Progress::default()
            },
        ),
    ]);
    assert_eq!(
        catch_up_order(&progress, &set(&["C1", "D1", "C7"])),
        ["D1", "C1", "C7"],
        "most recent first"
    );
}

#[tokio::test]
async fn events_of_conversations_that_cannot_be_described_change_nothing() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = live_state(&routes, &["C1"]);
    // The adapter never looks up an event without a channel.
    assert!(!state.admit("").await);
    assert!(routes.requests().is_empty());
    // Slack refuses to describe a stranger: the adapter does not take its events.
    failed(&routes, "conversations.info", "channel_not_found");
    assert!(!state.admit("C7").await);
    assert!(!state.known.lock().unwrap().contains("C7"));
    // A rename of a chat that was never imported is no news.
    state
        .on_event(event(
            r#"{"type":"channel_rename","channel":{"id":"C8","name":"x","created":1}}"#,
        ))
        .await;
    assert_eq!(routes.requests().len(), 1);
    // A known chat that cannot be described keeps its row.
    failed(&routes, "conversations.info", "internal_error");
    state
        .on_event(event(
            r#"{"type":"channel_rename","channel":{"id":"C1","name":"x","created":1}}"#,
        ))
        .await;
    assert_eq!(routes.requests().len(), 2);
    assert!(drain_events(&mut rx).is_empty());
}

#[tokio::test]
async fn an_unarchived_chat_is_announced_again_or_met_for_the_first_time() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = live_state(&routes, &["C1"]);
    routes.ok(
        "conversations.info",
        r#"{"ok":true,"channel":{"id":"C1","name":"back","num_members":2}}"#,
    );
    state
        .on_event(event(
            r#"{"type":"channel_unarchive","channel":"C1","user":"U1"}"#,
        ))
        .await;
    let events = drain_events(&mut rx);
    let [Event::Conversation(conv)] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!(
        (conv.id.remote.as_str(), conv.title.as_str()),
        ("C1", "#back")
    );

    // Not imported yet: the adapter asks once to decide, once to describe.
    for _ in 0..2 {
        routes.ok(
            "conversations.info",
            r#"{"ok":true,"channel":{"id":"C2","name":"new","num_members":2}}"#,
        );
    }
    state
        .on_event(event(
            r#"{"type":"channel_unarchive","channel":"C2","user":"U1"}"#,
        ))
        .await;
    assert!(state.known.lock().unwrap().contains("C2"));
    let events = drain_events(&mut rx);
    assert!(
        matches!(&events[..], [Event::Conversation(conv)] if conv.id.remote == "C2"),
        "{events:?}"
    );
}

#[tokio::test]
async fn an_emoji_change_of_an_unknown_kind_is_left_alone() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = live_state(&routes, &[]);
    state
        .on_event(event(
            r#"{"type":"emoji_changed","subtype":"add","name":"keep","value":"alias:squirrel"}"#,
        ))
        .await;
    state
        .on_event(event(
            r#"{"type":"emoji_changed","subtype":"bogus","name":"keep","names":["keep"]}"#,
        ))
        .await;
    assert_eq!(emoji_of(&state.names, "keep"), "🐿️");
}

#[tokio::test]
async fn a_refused_channel_is_asked_about_once_until_we_join_it() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = live_state(&routes, &["C1"]);
    let asked = || requests_to(&routes, "/api/conversations.info").len();
    routes.ok(
        "conversations.info",
        r#"{"ok":true,"channel":{"id":"C9","name":"updates","is_channel":true,"is_member":false}}"#,
    );
    failed(&routes, "conversations.info", "channel_not_found");
    for ts in ["1712345900.000100", "1712345900.000200"] {
        for channel in ["C9", "C7"] {
            state
                .on_event(event(&message_event(channel, "U1", "hi", ts)))
                .await;
        }
    }
    assert_eq!(asked(), 2, "one question for each refused channel");

    // An hour later, the adapter asks Slack again.
    let past = crate::model::now_ms() - 60 * 60 * 1000 - 1;
    state.refused.lock().unwrap().put("C7".into(), past);
    failed(&routes, "conversations.info", "channel_not_found");
    assert!(!state.admit("C7").await);
    assert!(!state.admit("C7").await);
    assert_eq!(asked(), 3, "asked again once");

    // We join: the adapter asks Slack again, and the channel comes in.
    let before = asked();
    routes.ok(
        "conversations.info",
        r#"{"ok":true,"channel":{"id":"C9","name":"updates","is_channel":true,"is_member":true}}"#,
    );
    state
        .on_event(event(
            r#"{"type":"member_joined_channel","channel":"C9","user":"U0456"}"#,
        ))
        .await;
    assert!(asked() > before);
    assert!(state.known.lock().unwrap().contains("C9"));
}

#[tokio::test(start_paused = true)]
async fn a_full_queue_holds_back_neither_the_acks_nor_the_pings() {
    let (queue, mut events) = mpsc::channel(1);
    let (socket, mut remote) = fake_socket();
    for i in 0..3 {
        let ts = format!("1712345900.00010{i}");
        remote.push(&envelope(
            &format!("e{i}"),
            &format!("Ev{i}"),
            &message_event("C1", "U1", "hi", &ts),
        ));
    }
    let link = FakeLink::default();
    let mut inbox = Inbox::default();
    // Nobody takes from the queue for 45 s.
    let served = tokio::time::timeout(
        Duration::from_secs(45),
        serve_socket(&link, socket, &mut inbox, &queue),
    )
    .await;
    assert!(served.is_err(), "the connection lives on");
    let sent = remote.sent();
    let acks = sent.iter().filter(|f| matches!(f, Frame::Text(_))).count();
    let pings = sent.iter().filter(|f| matches!(f, Frame::Ping(_))).count();
    assert_eq!((acks, pings), (3, 1), "{sent:?}");
    events.try_recv().unwrap();
    assert!(events.try_recv().is_err(), "the queue holds one");

    // The acknowledged events wait for the next connection, in order.
    let (socket, _remote) = fake_socket();
    let taken = async {
        let mut taken = Vec::new();
        for _ in 0..2 {
            let Some(EventJson::Message(m)) = events.recv().await else {
                panic!("a message")
            };
            taken.push(m.message.ts.clone());
        }
        taken
    };
    let (_, taken) = tokio::join!(
        tokio::time::timeout(
            Duration::from_secs(1),
            serve_socket(&link, socket, &mut inbox, &queue)
        ),
        taken
    );
    assert_eq!(taken, ["1712345900.000101", "1712345900.000102"]);
}

#[tokio::test]
async fn two_fetches_of_one_file_each_write_their_own_part() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/", listener.local_addr().unwrap());
    // Both requests get the first part of the answer, then both the rest: the fetches overlap.
    let server = AbortOnDrop(tokio::spawn(async move {
        let mut sockets = Vec::new();
        for _ in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            sockets.push(socket);
        }
        let whole = typed(200, "text/plain", "hello world");
        let (first, rest) = whole.split_at(whole.len() - 5);
        for socket in &mut sockets {
            socket.write_all(first.as_bytes()).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        for socket in &mut sockets {
            socket.write_all(rest.as_bytes()).await.unwrap();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the client can close the connection first, and the test checks the client side only"
            )]
            let _ = socket.shutdown().await;
        }
    }));
    let api = api(&format!("{base}api/"));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    let url = format!("{base}files/f1/a.txt");
    let wait = Duration::from_secs(5);
    let (a, b) = tokio::join!(
        api.download(&url, &path, wait),
        api.download(&url, &path, wait)
    );
    a.unwrap();
    b.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"hello world");
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["a.txt"], "no part file stays");
    drop(server);
}
