//! The start-up import, the member list, the read poll and their failures.

use super::*;

#[test]
fn never_opened_channels_are_polled_only_every_tenth_round() {
    let mut read = ReadState::default();
    read.incoming("C1", "1712345800.000000");
    read.incoming("C2", "1712345800.000000");
    // Slack reports the zero marker for C1: nobody opened it there yet. C2 has a real one.
    assert_eq!(read.read("C1", "0000000000.000000"), None);
    assert_eq!(
        read.read("C2", "1712345000.000000"),
        Some(1_712_345_000_000)
    );
    assert_eq!(read.due(5), ["C1", "C2"], "both asked once");
    for _ in 0..9 {
        assert_eq!(read.due(5), ["C2"], "C1 rests, C2 keeps its cadence");
    }
    assert_eq!(read.due(5), ["C1", "C2"], "C1 again after ten rounds");
    assert_eq!(
        read.read("C1", "0000000000.000000"),
        None,
        "still unchanged"
    );
}

#[tokio::test]
async fn the_import_takes_dms_first_then_channels() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = state(&routes, own_file());
    let chan = |json: &str| serde_json::from_str::<ChannelJson>(json).unwrap();
    let ordered = state.in_import_order(vec![
        chan(r#"{"id":"C2","name":"busy"}"#),
        chan(r#"{"id":"D1","is_im":true,"user":"U1"}"#),
        chan(r#"{"id":"C3","name":"quiet"}"#),
    ]);
    let ids: Vec<&str> = ordered.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["D1", "C2", "C3"], "DMs first");
}

#[test]
fn read_positions_only_move_forward_and_polls_take_turns() {
    let mut read = ReadState::default();
    assert_eq!(
        read.read("D1", "0000000000.000000"),
        None,
        "nothing read yet"
    );
    assert_eq!(
        read.read("D1", "1712345600.000000"),
        Some(1_712_345_600_000)
    );
    assert_eq!(read.read("D1", "1712345600.000000"), None, "unchanged");
    assert_eq!(
        read.read("D1", "1712345500.000000"),
        None,
        "never backwards"
    );
    assert_eq!(
        read.read("D1", "1712345700.000100"),
        Some(1_712_345_700_000)
    );
    read.incoming("D1", "1712345650.000000");
    read.incoming("C1", "1712345800.000000");
    read.incoming("C2", "1712345800.000000");
    read.incoming("C3", "1712345800.000000");
    read.incoming("C3", "1712345000.000000");
    assert_eq!(
        read.due(2),
        ["C1", "C2"],
        "D1 is read past its newest message"
    );
    assert_eq!(read.due(2), ["C3", "C1"], "the one not asked yet first");
    assert_eq!(
        read.read("C1", "1712345800.000000"),
        Some(1_712_345_800_000)
    );
    assert_eq!(read.due(5), ["C2", "C3"]);
}

/// The routes of a start-up import: three users (Bob without a DM), five conversations, their
/// read positions, a group DM's members, a picture and the newest pages.
fn import_routes(routes: &Routes) {
    routes.ok(
        "users.list",
        r#"{"ok":true,"members":[
            {"id":"U0456","name":"me","profile":{"display_name":"Me"}},
            {"id":"U1","name":"alice","profile":{"display_name":"Alice","image_72":"BASEavatars/u1_72.jpg"}},
            {"id":"U2","name":"bob","profile":{"real_name":"Bob Brown"}}],
            "response_metadata":{"next_cursor":""}}"#,
    );
    routes.ok(
        "emoji.list",
        r#"{"ok":true,"emoji":{"shipit":"alias:squirrel"}}"#,
    );
    routes.ok(
        "users.conversations",
        r#"{"ok":true,"channels":[{"id":"C2","name":"random","is_channel":true},
            {"id":"C1","name":"general","is_channel":true}],
            "response_metadata":{"next_cursor":"page2"}}"#,
    );
    routes.ok(
        "users.conversations",
        r#"{"ok":true,"channels":[{"id":"D1","is_im":true,"user":"U1"},
            {"id":"G1","name":"mpdm-me--alice--bob-1","is_mpim":true,"is_private":true},
            {"id":"G2","name":"secret","is_private":true}],
            "response_metadata":{"next_cursor":""}}"#,
    );
    for info in [
        r#"{"id":"D1","is_im":true,"user":"U1","last_read":"1712345650.000000"}"#,
        r#"{"id":"G1","is_mpim":true,"last_read":"0000000000.000000","num_members":3}"#,
        r#"{"id":"G2","is_private":true,"last_read":"1712345000.000000","num_members":5}"#,
        r#"{"id":"C2","last_read":"0000000000.000000","num_members":7}"#,
        r#"{"id":"C1","last_read":"1712345900.000000","num_members":42}"#,
    ] {
        routes.ok(
            "conversations.info",
            &format!(r#"{{"ok":true,"channel":{info}}}"#),
        );
    }
    routes.ok(
        "conversations.members",
        r#"{"ok":true,"members":["U0456","U1","U2"]}"#,
    );
    routes.on("/avatars/u1_72.jpg", typed(200, "image/jpeg", "jpeg"));
    routes.ok(
        "conversations.history",
        r#"{"ok":true,"has_more":true,"messages":[
            {"type":"message","user":"U1","text":"second","ts":"1712345700.000200"},
            {"type":"message","user":"U0456","text":"first","ts":"1712345600.000100",
             "files":[{"id":"F1","name":"cat.png","mimetype":"image/png","size":3,
                       "url_private_download":"BASEfiles/f1/cat.png"}]}]}"#,
    );
    routes.on("/files/f1/cat.png", typed(200, "image/png", "png"));
    for _ in 0..3 {
        routes.ok(
            "conversations.history",
            r#"{"ok":true,"has_more":false,"messages":[]}"#,
        );
    }
    routes.ok(
        "conversations.history",
        r#"{"ok":true,"has_more":false,"messages":[{"user":"U2","text":"question",
            "ts":"1712345800.000300","thread_ts":"1712345800.000300","reply_count":2}]}"#,
    );
}

#[tokio::test]
async fn the_import_lists_names_reads_and_pages_in_order_then_the_backfill_resumes() {
    let routes = Routes::start().await;
    import_routes(&routes);
    let (state, mut rx, dir) = state(&routes, own_file());
    state.import().await.unwrap();
    assert_eq!(routes.unanswered(), 0, "{:?}", routes.lines());
    let lines = routes.lines();
    // The conversation list comes first, so it shows before the member pages are in.
    assert!(
        routes.requests()[1].contains("cursor=page2"),
        "the second list page"
    );
    assert!(
        routes.requests()[2].starts_with("post /api/users.list")
            && routes.requests()[2].ends_with("limit=1000"),
        "{}",
        routes.requests()[2]
    );
    assert!(
        routes.requests()[0].ends_with("exclude_archived=true&limit=200"),
        "archived ones are left out, like in the Slack sidebar: {}",
        routes.requests()[0]
    );
    let histories: Vec<String> = routes
        .requests()
        .iter()
        .filter(|r| r.starts_with("post /api/conversations.history"))
        .map(|r| r.rsplit("channel=").next().unwrap().to_owned())
        .collect();
    assert_eq!(
        histories,
        [
            "d1&limit=200",
            "g1&limit=200",
            "g2&limit=200",
            "c2&limit=200",
            "c1&limit=200"
        ],
        "DMs, group DMs, private, public: {lines:?}"
    );
    let events = drain_events(&mut rx);
    let convs = conversations(&events);
    assert_eq!(
        convs[2..5]
            .iter()
            .map(|(t, _, _)| t.as_str())
            .collect::<Vec<_>>(),
        ["#secret", "#random", "#general"],
        "the first announce, before the members: {convs:?}"
    );
    assert_eq!(
        convs[5..],
        [
            ("Alice".to_owned(), None, false),
            ("alice, bob".to_owned(), None, false),
            ("#secret".to_owned(), None, false),
            ("#random".to_owned(), None, false),
            ("#general".to_owned(), None, false),
            ("Bob Brown".to_owned(), None, false),
            ("Alice".to_owned(), None, true),
            ("Alice, Bob Brown".to_owned(), Some(3), false),
            ("#secret".to_owned(), Some(5), false),
            ("#random".to_owned(), Some(7), false),
            ("#general".to_owned(), Some(42), false),
        ],
        "every channel again with names, then the people without a DM, then each described"
    );

    let complete = events.iter().find_map(|e| match e {
        Event::ConversationsComplete { ids } => Some(ids.clone()),
        _ => None,
    });
    let expected: Vec<ConvId> = ["U1", "G1", "G2", "C2", "C1", "U2"]
        .iter()
        .map(|c| ConvId::new("slack.acme", *c))
        .collect();
    assert_eq!(complete, Some(expected));
    let messages: Vec<&Message> = events
        .iter()
        .filter_map(|e| match e {
            Event::Message(m) => Some(m),
            _ => None,
        })
        .collect();
    let bodies: Vec<&str> = messages.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(bodies, ["first", "second", "question"], "oldest first");
    assert_eq!(
        messages[0].id, "slack.acme:U1:1712345600.000100",
        "a DM's messages under its person"
    );
    let picture = messages[0].attachments[0].local_path.as_ref().unwrap();
    assert_eq!(
        std::fs::read(picture).unwrap(),
        b"png",
        "small pictures come along"
    );
    let reads: Vec<(String, i64)> = events
        .iter()
        .filter_map(|e| match e {
            Event::Read { conv, upto_ts } => Some((conv.remote.clone(), *upto_ts)),
            _ => None,
        })
        .collect();
    assert_eq!(
        reads,
        [
            ("U1".to_owned(), 1_712_345_650_000),
            ("G2".to_owned(), 1_712_345_000_000),
            ("C1".to_owned(), 1_712_345_900_000),
        ]
    );
    assert!(matches!(events.last(), Some(Event::Log(_))));

    state.flush().await;
    let saved = AccountFile::load(&dir.path().join("slack.json"))
        .unwrap()
        .unwrap();
    let d1 = &saved.conversations["D1"];
    assert_eq!(
        (d1.newest.as_str(), d1.oldest.as_str(), d1.complete),
        ("1712345700.000200", "1712345600.000100", false)
    );
    assert!(saved.conversations["G1"].complete && saved.conversations["G2"].complete);
    assert_eq!(saved.conversations["C1"].threads, ["1712345800.000300"]);
    assert!(saved.conversations["C2"].complete);
    assert_eq!(
        saved.ims,
        BTreeMap::from([("U1".to_owned(), "D1".to_owned())])
    );

    backfill_after_import(&routes, &state, &mut rx, dir.path()).await;
}

/// The backfill after the import above: the thread of #general (most recent) first, then the
/// DM's older page, its media left for later. A second pass has nothing left to do.
async fn backfill_after_import(
    routes: &Routes,
    state: &Arc<State>,
    rx: &mut mpsc::Receiver<AdapterEvent>,
    dir: &Path,
) {
    routes.ok(
        "conversations.replies",
        r#"{"ok":true,"has_more":false,"response_metadata":{"next_cursor":""},"messages":[
            {"user":"U2","text":"question","ts":"1712345800.000300","thread_ts":"1712345800.000300",
             "reply_count":2},
            {"user":"U1","text":"answer","ts":"1712345810.000400","thread_ts":"1712345800.000300"},
            {"subtype":"thread_broadcast","user":"U0456","text":"for all","ts":"1712345820.000500",
             "thread_ts":"1712345800.000300"}]}"#,
    );
    routes.ok(
        "conversations.history",
        r#"{"ok":true,"has_more":false,"messages":[{"user":"U1","text":"zeroth",
            "ts":"1712345500.000000","files":[{"id":"F2","name":"old.png","mimetype":"image/png",
            "size":3,"url_private_download":"BASEfiles/f2/old.png"}]}]}"#,
    );
    let before = routes.requests().len();
    let pass = state.backfill_pass().await;
    assert_eq!((pass.steps, pass.messages), (2, 3), "{:?}", routes.lines());
    let lines = routes.lines();
    assert_eq!(
        &lines[before..],
        [
            "post /api/conversations.replies",
            "post /api/conversations.history"
        ]
    );
    assert!(routes.requests()[before + 1].contains("latest=1712345600.000100"));
    let messages: Vec<Message> = drain_events(rx)
        .into_iter()
        .filter_map(|e| match e {
            Event::Message(m) => Some(m),
            _ => None,
        })
        .collect();
    let thread = "slack.acme:C1:1712345800.000300";
    assert_eq!(messages[0].reply_to.as_deref(), Some(thread));
    assert!(messages[1].from_me && messages[1].reply_to.as_deref() == Some(thread));
    assert_eq!(messages[2].body, "zeroth");
    assert!(
        messages[2].attachments[0].local_path.is_none(),
        "backfilled media on demand"
    );
    state.flush().await;
    let saved = AccountFile::load(&dir.join("slack.json")).unwrap().unwrap();
    assert!(saved.conversations["D1"].complete);
    assert!(saved.conversations["C1"].threads.is_empty());
    let again = state.backfill_pass().await;
    assert_eq!(again.steps, 0);
    assert_eq!(routes.requests().len(), before + 2);
}

#[tokio::test]
async fn the_read_poll_asks_only_where_incoming_messages_wait() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = state(&routes, own_file());
    state
        .read
        .lock()
        .unwrap()
        .incoming("C1", "1712345800.000000");
    routes.ok(
        "conversations.info",
        r#"{"ok":true,"channel":{"id":"C1","last_read":"1712345800.000000"}}"#,
    );
    state.poll_read().await;
    let events = drain_events(&mut rx);
    assert!(
        matches!(&events[..], [Event::Read { conv, upto_ts: 1_712_345_800_000 }] if conv.remote == "C1"),
        "{events:?}"
    );
    state.poll_read().await;
    assert_eq!(routes.requests().len(), 1, "read up to its newest message");
    assert!(drain_events(&mut rx).is_empty());
}

#[tokio::test]
async fn a_dm_with_someone_not_listed_asks_for_their_name() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = state(&routes, own_file());
    routes.ok(
        "conversations.info",
        r#"{"ok":true,"channel":{"id":"D7","is_im":true,"user":"U7"}}"#,
    );
    routes.ok(
        "users.info",
        r#"{"ok":true,"user":{"id":"U7","name":"zoe","profile":{"display_name":"Zoe"}}}"#,
    );
    let ch: ChannelJson = serde_json::from_str(r#"{"id":"D7","is_im":true,"user":"U7"}"#).unwrap();
    assert_eq!(state.conversation(&ch).title, "U7", "before the lookup");
    let (conv, _) = state.describe(&ch).await;
    assert_eq!(conv.title, "Zoe");
}

/// A state that knows Alice and Bob, with `#team` (`C5`) described by `conversations.info`.
fn with_team_channel(
    routes: &Routes,
    num_members: u32,
) -> (Arc<State>, mpsc::Receiver<AdapterEvent>, tempfile::TempDir) {
    let (state, rx, dir) = state(routes, own_file());
    for json in [
        r#"{"id":"U1","name":"alice","profile":{"display_name":"Alice"}}"#,
        r#"{"id":"U2","name":"bob","profile":{"display_name":"Bob"}}"#,
    ] {
        state
            .names
            .remember_user(&serde_json::from_str(json).unwrap(), &Contacts::default());
    }
    routes.ok(
        "conversations.info",
        &format!(r#"{{"ok":true,"channel":{{"id":"C5","num_members":{num_members}}}}}"#),
    );
    (state, rx, dir)
}

fn team_channel() -> ChannelJson {
    serde_json::from_str(r#"{"id":"C5","name":"team","is_channel":true}"#).unwrap()
}

#[tokio::test]
async fn a_channel_lists_its_members_over_two_pages_with_ids_and_names() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = with_team_channel(&routes, 4);
    routes.ok(
        "conversations.members",
        r#"{"ok":true,"members":["U0456","U1"],"response_metadata":{"next_cursor":"p2"}}"#,
    );
    routes.ok(
        "conversations.members",
        r#"{"ok":true,"members":["U2","U9"],"response_metadata":{"next_cursor":""}}"#,
    );
    let (conv, _) = state.describe(&team_channel()).await;
    assert_eq!(
        conv.participants,
        [
            Member::new("U1", "Alice"),
            Member::new("U2", "Bob"),
            Member::new("U9", "U9"),
        ],
        "without us, and an unknown member under its id"
    );
    assert_eq!(conv.participants_count, Some(4));
    let pages = requests_to(&routes, "/api/conversations.members");
    assert!(pages[1].contains("cursor=p2"), "{pages:?}");
}

#[tokio::test]
async fn a_failed_or_unreadable_member_page_keeps_the_stored_members() {
    let routes = Routes::start().await;
    // Page one comes, page two does not (no answer).
    let (state, _rx, _dir) = with_team_channel(&routes, 4);
    routes.ok(
        "conversations.members",
        r#"{"ok":true,"members":["U1"],"response_metadata":{"next_cursor":"p2"}}"#,
    );
    let (conv, _) = state.describe(&team_channel()).await;
    assert!(conv.participants.is_empty(), "{:?}", conv.participants);

    let (state, _rx, _dir) = with_team_channel(&routes, 2);
    routes.ok(
        "conversations.members",
        r#"{"ok":true,"members":["U1",7],"response_metadata":{"next_cursor":""}}"#,
    );
    let (conv, _) = state.describe(&team_channel()).await;
    assert!(conv.participants.is_empty(), "{:?}", conv.participants);
    assert_eq!(routes.unanswered(), 0);
}

#[tokio::test]
async fn a_channel_above_the_member_cap_lists_no_members() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = with_team_channel(&routes, 5000);
    let (conv, _) = state.describe(&team_channel()).await;
    assert!(conv.participants.is_empty());
    assert_eq!(conv.participants_count, Some(5000));
    assert!(requests_to(&routes, "/api/conversations.members").is_empty());
}

#[tokio::test]
async fn a_partial_member_list_still_shows_its_people_and_the_self_dm_is_dropped() {
    let routes = Routes::start().await;
    // Page one comes, page two does not (no answer).
    routes.ok(
        "users.list",
        r#"{"ok":true,"members":[{"id":"U2","name":"bob","profile":{"display_name":"Bob"}}],
            "response_metadata":{"next_cursor":"p2"}}"#,
    );
    routes.ok(
        "users.conversations",
        r#"{"ok":true,"channels":[{"id":"D5","is_im":true,"user":"U0456"},
            {"id":"D1","is_im":true,"user":"U1"}],"response_metadata":{"next_cursor":""}}"#,
    );
    let (state, mut rx, _dir) = state(&routes, own_file());
    state.import().await.unwrap();
    let events = drain_events(&mut rx);
    let remotes: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::Conversation(c) => Some(c.id.remote.as_str()),
            _ => None,
        })
        .collect();
    assert!(remotes.contains(&"U2"), "Bob from page one: {remotes:?}");
    assert!(
        !remotes.contains(&"U0456") && !remotes.contains(&"D5"),
        "no note to self: {remotes:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::ConversationsComplete { .. })),
        "a partial member list drops nobody"
    );
    assert!(
        requests_to(&routes, "/api/conversations.history")
            .iter()
            .all(|r| !r.contains("channel=d5")),
        "no history for the self DM"
    );
    assert!(!state.known.lock().unwrap().contains("D5"));
    assert_eq!(state.file.lock().unwrap().im_with("U0456"), None);

    // Live, the adapter asks about the self DM and drops it.
    routes.ok(
        "conversations.info",
        r#"{"ok":true,"channel":{"id":"D5","is_im":true,"user":"U0456"}}"#,
    );
    state
        .on_event(event(&message_event(
            "D5",
            "U0456",
            "note",
            "1712345900.000100",
        )))
        .await;
    assert!(messages(&drain_events(&mut rx)).is_empty());
    assert!(!state.known.lock().unwrap().contains("D5"));
}

#[tokio::test]
async fn the_member_list_comes_in_pages_of_a_thousand_at_user_pace() {
    let routes = Routes::start().await;
    for (i, next) in ["p2", "p3", "p4", ""].iter().enumerate() {
        routes.ok(
            "users.list",
            &format!(
                r#"{{"ok":true,"members":[{{"id":"U{i}1","name":"u{i}","profile":{{"display_name":"P{i}"}}}}],
                    "response_metadata":{{"next_cursor":"{next}"}}}}"#
            ),
        );
    }
    routes.ok(
        "users.conversations",
        r#"{"ok":true,"channels":[],"response_metadata":{"next_cursor":""}}"#,
    );
    let (state, mut rx, _dir) = state(&routes, own_file());
    let start = std::time::Instant::now();
    state.import().await.unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "four pages fit the burst; at background pace they take 9 s"
    );
    let pages: Vec<String> = requests_to(&routes, "/api/users.list")
        .iter()
        .map(|r| r.rsplit("\r\n\r\n").next().unwrap().to_owned())
        .collect();
    assert_eq!(
        pages,
        [
            "limit=1000",
            "limit=1000&cursor=p2",
            "limit=1000&cursor=p3",
            "limit=1000&cursor=p4"
        ]
    );
    let events = drain_events(&mut rx);
    let people: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::Conversation(c) => Some(c.id.remote.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(people, ["U01", "U11", "U21", "U31"]);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ConversationsComplete { ids } if ids.len() == 4)),
        "the whole list came: {events:?}"
    );
}

#[tokio::test]
async fn a_refused_token_during_the_import_asks_for_a_login() {
    let routes = Routes::start().await;
    let scopes = USER_SCOPES.join(",");
    routes.on(
        "/api/auth.test",
        answer(200, &[("x-oauth-scopes", &scopes)], AUTH_TEST),
    );
    failed(&routes, "users.conversations", "token_revoked");
    let (ctx, mut rx, dir) = context();
    let adapter = SlackAdapter {
        account_file: dir.path().join("slack.json"),
        api_base: format!("{}api/", routes.base),
        credentials: BOTH_TOKENS,
    };
    let (tx, cmds) = mpsc::channel(8);
    let running = tokio::spawn(adapter.run(ctx, cmds));
    let events = events_until(&mut rx, |e| {
        e.iter()
            .any(|e| matches!(e, Event::State(ConnState::LoggedOut)))
    })
    .await;
    assert!(
        matches!(
            &events[events.len() - 2..],
            [Event::LoginRequired, Event::State(ConnState::LoggedOut)]
        ),
        "{events:?}"
    );
    let (reply, answer_rx) = oneshot::channel();
    tx.send(Command::SendText(SendText::new(c1(), "hi"), reply))
        .await
        .unwrap();
    let err = answer_rx.await.unwrap().unwrap_err();
    assert!(
        is_permanent(&err) && err.to_string().contains("not linked"),
        "{err:#}"
    );
    tx.send(Command::Shutdown).await.unwrap();
    running.await.unwrap().unwrap();
}

#[tokio::test]
async fn every_channel_but_archived_ones_comes_and_a_failed_first_page_is_backfilled() {
    let routes = Routes::start().await;
    routes.ok(
        "users.conversations",
        r#"{"ok":true,"channels":[
            {"id":"C1","name":"general-old","is_channel":true,"is_archived":true},
            {"id":"C2","name":"Dev","is_channel":true},
            {"id":"C3","name":"random","is_channel":true}],
            "response_metadata":{"next_cursor":""}}"#,
    );
    let (state, mut rx, _dir) = state(&routes, own_file());
    state.import().await.unwrap();
    assert_eq!(
        only_call(&routes, "users.conversations")["exclude_archived"],
        "true"
    );
    let events = drain_events(&mut rx);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::ConversationsComplete { .. })),
        "without the whole member list nobody is dropped"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::Conversation(c) if c.id.remote == "C1")),
        "an archived channel that Slack lists anyway is left out"
    );
    // The import can fetch no history page: the backfill starts from the newest one.
    for channel in ["C2", "C3"] {
        assert!(
            state
                .file
                .lock()
                .unwrap()
                .conversations
                .contains_key(channel)
        );
        assert_eq!(
            state.progress_of(channel).next_step(),
            Some(Step::Older(String::new()))
        );
    }
}

#[tokio::test]
async fn one_unreadable_channel_is_skipped_and_a_listing_without_a_readable_one_fails() {
    let routes = Routes::start().await;
    routes.ok(
        "users.conversations",
        r#"{"ok":true,"channels":[
            {"id":"C1","name":"odd","is_private":"yes"},
            {"id":"C2","name":"dev","is_channel":true},
            {"id":"C3","name":"random","is_channel":true}],
            "response_metadata":{"next_cursor":""}}"#,
    );
    let (state, _rx, _dir) = state(&routes, own_file());
    state.import().await.unwrap();
    let listed = |id: &str| state.file.lock().unwrap().conversations.contains_key(id);
    assert!(
        listed("C2") && listed("C3") && !listed("C1"),
        "the odd one is dropped, not the import"
    );

    routes.ok(
        "users.conversations",
        r#"{"ok":true,"channels":[{"id":"C1","name":"odd","is_private":"yes"}],
            "response_metadata":{"next_cursor":""}}"#,
    );
    let err = state.import().await.unwrap_err();
    assert!(
        err.to_string().contains("none of the 1 listed chats"),
        "{err:#}"
    );
    assert!(!is_permanent(&err), "the next start tries again");
}

#[tokio::test]
async fn the_start_up_import_asks_an_unreadable_chat_once_and_a_page_clears_the_mark() {
    let routes = Routes::start().await;
    let listing = r#"{"ok":true,"channels":[{"id":"C1","name":"dev","is_channel":true}],
        "response_metadata":{"next_cursor":""}}"#;
    let (state, _rx, _dir) = state(&routes, own_file());
    routes.ok("users.conversations", listing);
    failed(&routes, "conversations.history", "channel_not_found");
    state.import().await.unwrap();
    assert!(state.progress_of("C1").unreadable);
    assert_eq!(state.progress_of("C1").next_step(), None);
    // The next start asks again, and a page makes the chat readable.
    routes.ok("users.conversations", listing);
    routes.ok(
        "conversations.history",
        r#"{"ok":true,"has_more":true,"messages":[{"user":"U1","text":"hi","ts":"1712345900.000000"}]}"#,
    );
    state.import().await.unwrap();
    assert_eq!(requests_to(&routes, "/api/conversations.history").len(), 2);
    let c1 = state.progress_of("C1");
    assert!(!c1.unreadable);
    assert_eq!(
        c1.next_step(),
        Some(Step::Older("1712345900.000000".into()))
    );
}

#[tokio::test]
async fn a_chat_that_was_unreadable_before_logs_its_channel_not_found_at_debug() {
    let routes = Routes::start().await;
    let listing = r#"{"ok":true,"channels":[{"id":"C1","name":"dev","is_channel":true}],
        "response_metadata":{"next_cursor":""}}"#;
    let (state, _rx, _dir) = state(&routes, own_file());
    let (_guard, logs) = capture_logs();
    for start in ["first", "second"] {
        routes.ok("users.conversations", listing);
        failed(&routes, "conversations.history", "channel_not_found");
        state.import().await.unwrap();
        let lines = logs.take("history of C1");
        let level = if start == "first" { "WARN" } else { "DEBUG" };
        assert!(
            lines.len() == 1 && lines[0].contains(level),
            "the {start} start logs at {level}: {lines:?}"
        );
    }
}

#[tokio::test]
async fn a_failed_import_is_tried_again_before_the_backfill() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = state(&routes, own_file());
    let _import = spawn_import(Arc::clone(&state));
    // The first listing fails (no answer). Then the 5 s backoff passes at once.
    while requests_to(&routes, "/api/users.conversations").is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    routes.ok(
        "users.list",
        r#"{"ok":true,"members":[{"id":"U1","name":"alice"}],"response_metadata":{}}"#,
    );
    routes.ok(
        "users.conversations",
        r#"{"ok":true,"channels":[{"id":"D1","is_im":true,"user":"U1"}],
            "response_metadata":{"next_cursor":""}}"#,
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        drain_events(&mut rx)
            .iter()
            .all(|e| !matches!(e, Event::ConversationsComplete { .. }))
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(5)).await;
    tokio::time::resume();
    events_until(&mut rx, |events| {
        events
            .iter()
            .any(|e| matches!(e, Event::ConversationsComplete { .. }))
    })
    .await;
    assert_eq!(requests_to(&routes, "/api/users.conversations").len(), 2);
}

#[tokio::test]
async fn only_users_slack_does_not_know_are_left_unnamed() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = state(&routes, own_file());
    let ids = || BTreeSet::from(["U7".to_owned(), "U8".to_owned()]);
    // U7 is unknown to Slack. U8's lookup fails on the way (no answer).
    failed(&routes, "users.info", "user_not_found");
    state.ensure_users(ids(), Priority::User).await;
    assert!(state.names.knows_user("U7") && !state.names.knows_user("U8"));
    routes.ok(
        "users.info",
        r#"{"ok":true,"user":{"id":"U8","name":"zed","profile":{"display_name":"Zed"}}}"#,
    );
    state.ensure_users(ids(), Priority::User).await;
    assert_eq!(state.names.user_name("U8"), "Zed");
    assert_eq!(
        requests_to(&routes, "/api/users.info").len(),
        3,
        "U7 is not asked again"
    );
}

#[tokio::test]
async fn a_user_that_slack_hides_is_left_unnamed_and_not_asked_again() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = state(&routes, own_file());
    let ids = || BTreeSet::from(["U7".to_owned()]);
    failed(&routes, "users.info", "user_not_visible");
    state.ensure_users(ids(), Priority::User).await;
    state.ensure_users(ids(), Priority::User).await;
    assert!(state.names.knows_user("U7"));
    assert_eq!(requests_to(&routes, "/api/users.info").len(), 1);
}

#[tokio::test]
async fn the_conversation_list_shows_before_the_member_pages_and_dm_titles_follow() {
    let routes = Routes::start().await;
    routes.ok(
        "users.conversations",
        r#"{"ok":true,"channels":[
            {"id":"C1","name":"general","is_channel":true,"is_member":true},
            {"id":"D2","is_im":true,"user":"U2"}],
            "response_metadata":{"next_cursor":""}}"#,
    );
    routes.ok(
        "users.list",
        r#"{"ok":true,"members":[{"id":"U2","name":"bob","profile":{"display_name":"Bob"}}],
            "response_metadata":{"next_cursor":""}}"#,
    );
    routes.ok("emoji.list", r#"{"ok":true,"emoji":{}}"#);
    for method in ["conversations.info", "conversations.history"] {
        routes.ok(method, r#"{"ok":true,"channel":{"id":"C1"},"messages":[]}"#);
    }
    let (state, mut rx, _dir) = state(&routes, own_file());
    state.import().await.unwrap();
    let lines = routes.lines();
    let first_list = lines
        .iter()
        .position(|l| l.ends_with("users.list"))
        .unwrap();
    let first_conversations = lines
        .iter()
        .position(|l| l.ends_with("users.conversations"))
        .unwrap();
    assert!(first_conversations < first_list, "{lines:?}");
    let titles: Vec<(String, String)> = drain_events(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            Event::Conversation(c) => Some((c.id.remote, c.title)),
            _ => None,
        })
        .collect();
    let dm: Vec<&str> = titles
        .iter()
        .filter(|(remote, _)| remote == "U2")
        .map(|(_, title)| title.as_str())
        .collect();
    assert_eq!(
        dm,
        ["U2", "Bob", "Bob"],
        "the id until the members are in, then the name (and the person once more)"
    );
    assert!(
        titles.iter().filter(|(r, _)| r == "C1").count() >= 2,
        "the channel is announced before and after the members, same row: {titles:?}"
    );
}

#[tokio::test]
async fn a_conversation_met_live_during_the_import_stays_in_the_complete_list() {
    let routes = Routes::start().await;
    import_routes(&routes);
    let (state, mut rx, _dir) = state(&routes, own_file());
    state.known.lock().unwrap().insert("C77".to_owned());
    state.import().await.unwrap();
    let events = drain_events(&mut rx);
    let ids = events
        .iter()
        .find_map(|e| match e {
            Event::ConversationsComplete { ids } => Some(ids),
            _ => None,
        })
        .expect("the import ends with the complete list");
    assert!(
        ids.contains(&ConvId::new("slack.acme", "C77")),
        "its row must not be pruned: {ids:?}"
    );
    assert!(state.known.lock().unwrap().contains("C77"));
}

#[tokio::test]
async fn pages_remember_which_threads_were_active_and_how_recently() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = state(&routes, own_file());
    state.known.lock().unwrap().insert("C1".to_owned());
    let page: HistoryPage = serde_json::from_str(
        r#"{"ok":true,"has_more":false,"messages":[
            {"user":"U1","text":"parent","ts":"1712345600.000100","reply_count":2,
             "latest_reply":"1712345690.000000"},
            {"user":"U2","text":"reply","ts":"1712345650.000000","thread_ts":"1712345500.000000"}]}"#,
    )
    .unwrap();
    state
        .emit_page("C1", &page.messages, Priority::Background, Media::Later)
        .await;
    let progress = state.progress_of("C1");
    assert_eq!(
        progress.active.get("1712345600.000100").map(String::as_str),
        Some("1712345690.000000"),
        "a parent that lists replies"
    );
    assert_eq!(
        progress.active.get("1712345500.000000").map(String::as_str),
        Some("1712345650.000000"),
        "a reply names its parent"
    );
    assert_eq!(
        state
            .threads
            .lock()
            .unwrap()
            .root("C1", "1712345650.000000"),
        Some("1712345500.000000")
    );
}

#[tokio::test]
async fn a_tick_while_the_read_poll_is_still_running_starts_no_second_one() {
    // A server that takes connections and never answers: the first poll hangs.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/", listener.local_addr().unwrap());
    let accepted = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&accepted);
    let server = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            counted.fetch_add(1, Ordering::SeqCst);
            // Keep the connection open without an answer.
            tokio::spawn(async move {
                let _socket = socket;
                std::future::pending::<()>().await;
            });
        }
    });
    let (ctx, _rx, dir) = context();
    let adapter = SlackAdapter {
        account_file: dir.path().join("slack.json"),
        api_base: String::new(),
        credentials: BOTH_TOKENS,
    };
    let state = Arc::new(State::new(
        ctx,
        api(&format!("{base}api/")),
        adapter,
        own_file(),
    ));
    state
        .read
        .lock()
        .unwrap()
        .incoming("C1", "1712345800.000000");
    let mut handler = handler_of(&state);
    handler.tick().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while accepted.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the first poll asks Slack");
    handler.tick().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(accepted.load(Ordering::SeqCst), 1, "one poll at a time");
    server.abort();
}

#[tokio::test]
async fn a_listing_with_a_dropped_chat_sends_no_complete_list() {
    let routes = Routes::start().await;
    routes.ok(
        "users.list",
        r#"{"ok":true,"members":[{"id":"U1","name":"alice"}],"response_metadata":{}}"#,
    );
    routes.ok(
        "users.conversations",
        r#"{"ok":true,"channels":[
            {"id":"C1","name":"odd","is_private":"yes"},
            {"id":"C2","name":"dev","is_channel":true}],
            "response_metadata":{"next_cursor":""}}"#,
    );
    let (state, mut rx, _dir) = state(&routes, own_file());
    state.import().await.unwrap();
    assert!(
        !drain_events(&mut rx)
            .iter()
            .any(|e| matches!(e, Event::ConversationsComplete { .. })),
        "the sweep must not see the odd chat as gone"
    );
}

#[tokio::test]
async fn a_failed_start_up_page_leaves_a_gap_up_to_now() {
    let routes = Routes::start().await;
    let mut file = own_file();
    let known = Progress {
        newest: "1712345800.000000".into(),
        ..Progress::default()
    };
    file.conversations.insert("C1".into(), known);
    let (state, _rx, _dir) = state(&routes, file);
    routes.ok(
        "users.conversations",
        r#"{"ok":true,"channels":[{"id":"C1","name":"dev","is_channel":true}],
            "response_metadata":{"next_cursor":""}}"#,
    );
    failed(&routes, "conversations.history", "internal_error");
    state.import().await.unwrap();
    let c1 = state.progress_of("C1");
    let [gap] = &c1.gaps[..] else {
        panic!("{:?}", c1.gaps);
    };
    assert_eq!(gap.after, "1712345800.000000");
    assert!(is_newer(&gap.before, "1712345800.000000"), "{gap:?}");
    assert!(!c1.unreadable);
}

#[tokio::test]
async fn thread_replies_leave_the_read_poll_alone() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = state(&routes, own_file());
    for channel in ["C1", "C2", "C3"] {
        state.known.lock().unwrap().insert(channel.to_owned());
    }
    let reply =
        r#"{"user":"U1","text":"reply","ts":"1712345650.000000","thread_ts":"1712345500.000000"}"#;
    let broadcast = r#"{"subtype":"thread_broadcast","user":"U1","text":"also here",
        "ts":"1712345660.000000","thread_ts":"1712345500.000000"}"#;
    let top = r#"{"user":"U1","text":"hi","ts":"1712345670.000000"}"#;
    for (channel, json) in [("C1", reply), ("C2", broadcast), ("C3", top)] {
        let m: MessageJson = serde_json::from_str(json).unwrap();
        state
            .emit_page(channel, &[m], Priority::Background, Media::Later)
            .await;
    }
    assert_eq!(state.read.lock().unwrap().due(5), ["C2", "C3"]);
}
