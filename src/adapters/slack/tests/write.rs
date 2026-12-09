//! The write path: sends, replies, reactions, edits, deletes, uploads and read marks.

use super::*;

#[test]
fn outgoing_text_is_escaped_and_capped() {
    assert_eq!(
        escape_outgoing("a<b> & c &amp; *bold* :wave:"),
        "a&lt;b&gt; &amp; c &amp;amp; *bold* :wave:"
    );
    assert_eq!(outgoing("x > y", &[]).unwrap(), "x &gt; y");
    assert!(
        outgoing(&"é".repeat(40_000), &[]).is_ok(),
        "characters, not bytes"
    );
    let err = outgoing(&"x".repeat(40_001), &[]).unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
}

#[test]
fn emoji_find_their_slack_names_with_skin_tones() {
    let names = directory();
    for (emoji, name) in [
        ("👍", Some("+1")),
        ("👍🏽", Some("+1::skin-tone-4")),
        ("❤️", Some("heart")),
        ("❤", Some("heart")),
        ("🤷🏿‍♂️", Some("man-shrugging::skin-tone-6")),
        (":partyparrot:", Some("partyparrot")),
        (":+1::skin-tone-2:", Some("+1::skin-tone-2")),
        ("🦖", None),
        ("hello", None),
        (":not a name:", None),
    ] {
        assert_eq!(shortcode_of(emoji).as_deref(), name, "{emoji}");
    }
    for tone in 2..=6 {
        let toned = emoji_of(&names, &format!("+1::skin-tone-{tone}"));
        let name = shortcode_of(&toned).unwrap();
        assert_eq!(name, format!("+1::skin-tone-{tone}"));
        assert_eq!(emoji_of(&names, &name), toned, "round trip");
    }
}

#[test]
fn targets_and_read_marks_belong_to_the_conversation() {
    let conv = c1();
    assert_eq!(
        target(&conv, "slack.acme:C1:1712345678.000100").unwrap(),
        "1712345678.000100"
    );
    for bad in [
        "slack.acme:C2:1712345678.000100",
        "slack.other:C1:1712345678.000100",
        "slack.acme:C1:nope",
    ] {
        assert!(is_permanent(&target(&conv, bad).unwrap_err()), "{bad}");
    }
    let receipt = |id: &str| Receipt {
        message_id: id.into(),
        sender_id: "U1".into(),
        ts: 0,
    };
    let receipts = [
        receipt("slack.acme:C1:1712345678.000100"),
        receipt("slack.acme:C1:1712345680.000001"),
        receipt("slack.acme:C2:1712345999.000000"),
        receipt("slack.acme:C1:1712345679.999999"),
    ];
    assert_eq!(newest_read(&conv, &receipts), Some("1712345680.000001"));
    assert_eq!(newest_read(&conv, &[]), None);
}

#[tokio::test]
async fn a_sent_text_turns_its_mentions_into_user_tokens_beside_escaped_text() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = state(&routes, own_file());
    routes.ok(
        "chat.postMessage",
        r#"{"ok":true,"channel":"C1","ts":"1712345900.000100"}"#,
    );
    let body = "@Anna Bauer <b> & @Bea, a@Bea";
    let mention = |at, id, name| Mention {
        at,
        member: Member::new(id, name),
    };
    let mentions = [
        mention(0, "U1", "Anna Bauer"),
        mention(18, "U2", "Bea"),
        // Not at an `@` of the text: it stays plain text.
        mention(24, "U3", "Bea"),
    ];
    state
        .send_text(&c1(), body.into(), None, &mentions)
        .await
        .unwrap();
    let form = only_call(&routes, "chat.postMessage");
    // The fake server lowercases each request.
    assert_eq!(form["text"], "<@u1> &lt;b&gt; &amp; <@u2>, a@bea");
}

#[tokio::test]
async fn an_edit_keeps_its_mentions_as_user_tokens() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = state(&routes, own_file());
    routes.ok(
        "chat.update",
        r#"{"ok":true,"channel":"C1","ts":"1712345800.000200"}"#,
    );
    let mention = Mention {
        at: 0,
        member: Member::new("U1", "Anna"),
    };
    state
        .edit(
            &c1(),
            "slack.acme:C1:1712345800.000200".into(),
            "@Anna fixed".into(),
            &[mention],
        )
        .await
        .unwrap();
    let form = only_call(&routes, "chat.update");
    // The fake server lowercases each request.
    assert_eq!(form["text"], "<@u1> fixed");
}

#[test]
fn a_mention_with_a_forged_id_stays_plain_text() {
    let mention = Mention {
        at: 0,
        member: Member::new("U1> <!channel", "Anna"),
    };
    assert_eq!(outgoing("@Anna", &[mention]).unwrap(), "@Anna");
}

#[tokio::test]
async fn a_sent_text_is_escaped_and_emitted_as_ours_under_the_echo_id() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = state(&routes, own_file());
    routes.ok(
        "chat.postMessage",
        r#"{"ok":true,"channel":"C1","ts":"1712345900.000100",
            "message":{"type":"message","user":"U0456","text":"a &lt;b&gt; &amp; c","ts":"1712345900.000100"}}"#,
    );
    state
        .send_text(&c1(), "a <b> & c".into(), None, &[])
        .await
        .unwrap();
    let form = only_call(&routes, "chat.postMessage");
    assert_eq!(form["channel"], "c1");
    assert_eq!(form["text"], "a &lt;b&gt; &amp; c");
    assert!(!form.contains_key("thread_ts"));
    let events = drain_events(&mut rx);
    let [Event::Message(m)] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!(m.id, "slack.acme:C1:1712345900.000100");
    assert_eq!((m.sender_id.as_str(), m.from_me), (ME, true));
    assert_eq!((m.body.as_str(), m.ts), ("a <b> & c", 1_712_345_900_000));
    assert_eq!((m.kind, m.reply_to.as_deref()), (MsgKind::Text, None));
}

#[tokio::test]
async fn the_first_message_to_a_person_opens_the_dm_once() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = state(&routes, own_file());
    let bob = ConvId::new("slack.acme", "U2");
    let err = state
        .react(
            &bob,
            "slack.acme:U2:1712345900.000100".into(),
            "👍".into(),
            false,
        )
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "no DM, nothing to react to: {err:#}");
    routes.ok("conversations.open", r#"{"ok":true,"channel":{"id":"D9"}}"#);
    routes.ok(
        "chat.postMessage",
        r#"{"ok":true,"ts":"1712345900.000100"}"#,
    );
    routes.ok(
        "chat.postMessage",
        r#"{"ok":true,"ts":"1712345901.000100"}"#,
    );
    state.send_text(&bob, "hi".into(), None, &[]).await.unwrap();
    state
        .send_text(&bob, "again".into(), None, &[])
        .await
        .unwrap();
    assert_eq!(only_call(&routes, "conversations.open")["users"], "u2");
    let posts = requests_to(&routes, "/api/chat.postMessage");
    assert!(posts.iter().all(|p| p.contains("channel=d9")), "{posts:?}");
    let ids: Vec<String> = messages(&drain_events(&mut rx))
        .iter()
        .map(|m| m.id.clone())
        .collect();
    assert_eq!(
        ids,
        [
            "slack.acme:U2:1712345900.000100",
            "slack.acme:U2:1712345901.000100"
        ],
        "the chat keeps its id"
    );
    assert_eq!(state.file.lock().unwrap().im_with("U2"), Some("D9"));
    assert_eq!(
        state.remote_of("D9"),
        "U2",
        "its events land in the same chat"
    );
    assert!(state.known.lock().unwrap().contains("D9"));
}

#[tokio::test]
async fn replies_go_to_the_thread_root_looked_up_once() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = state(&routes, own_file());
    let posted = |ts: &str| format!(r#"{{"ok":true,"channel":"C1","ts":"{ts}"}}"#);
    // A reply in a thread: Slack lists the thread's root first.
    routes.ok(
        "conversations.replies",
        r#"{"ok":true,"messages":[{"ts":"1712345700.000000","thread_ts":"1712345700.000000","reply_count":2}]}"#,
    );
    routes.ok("chat.postMessage", &posted("1712345901.000000"));
    let reply = Some("slack.acme:C1:1712345800.000200".to_owned());
    state
        .send_text(&c1(), "one".into(), reply.clone(), &[])
        .await
        .unwrap();
    let replies = form_of(&requests_to(&routes, "/api/conversations.replies")[0]);
    assert_eq!(
        (
            replies["channel"].as_str(),
            replies["ts"].as_str(),
            replies["limit"].as_str()
        ),
        ("c1", "1712345800.000200", "1")
    );
    let events = drain_events(&mut rx);
    let [Event::Message(m)] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!(
        m.reply_to.as_deref(),
        Some("slack.acme:C1:1712345700.000000")
    );

    // The same target again, and our own reply just sent: the cache remembers both.
    routes.ok("chat.postMessage", &posted("1712345902.000000"));
    routes.ok("chat.postMessage", &posted("1712345903.000000"));
    state
        .send_text(&c1(), "two".into(), reply, &[])
        .await
        .unwrap();
    let ours = Some("slack.acme:C1:1712345901.000000".to_owned());
    state
        .send_text(&c1(), "three".into(), ours, &[])
        .await
        .unwrap();
    assert_eq!(
        requests_to(&routes, "/api/conversations.replies").len(),
        1,
        "{:?}",
        routes.lines()
    );
    let posts = requests_to(&routes, "/api/chat.postMessage");
    assert!(
        posts
            .iter()
            .all(|p| form_of(p)["thread_ts"] == "1712345700.000000"),
        "{posts:?}"
    );

    // A message in no thread becomes the root of a new one.
    routes.ok(
        "conversations.replies",
        r#"{"ok":true,"messages":[{"ts":"1712345600.000000","text":"plain"}]}"#,
    );
    routes.ok("chat.postMessage", &posted("1712345904.000000"));
    let plain = Some("slack.acme:C1:1712345600.000000".to_owned());
    state
        .send_text(&c1(), "four".into(), plain, &[])
        .await
        .unwrap();
    let last = requests_to(&routes, "/api/chat.postMessage").pop().unwrap();
    assert_eq!(form_of(&last)["thread_ts"], "1712345600.000000");

    // A gone parent and a message of another chat are not worth a retry.
    failed(&routes, "conversations.replies", "thread_not_found");
    let gone = Some("slack.acme:C1:1712345500.000000".to_owned());
    let err = state
        .send_text(&c1(), "five".into(), gone, &[])
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    let elsewhere = Some("slack.acme:C2:1712345500.000000".to_owned());
    let err = state
        .send_text(&c1(), "six".into(), elsewhere, &[])
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    assert_eq!(requests_to(&routes, "/api/chat.postMessage").len(), 4);
    assert_eq!(drain_events(&mut rx).len(), 3);
}

#[tokio::test]
async fn send_errors_are_permanent_only_when_a_retry_cannot_help() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = state(&routes, own_file());
    failed(&routes, "chat.postMessage", "internal_error");
    let err = state
        .send_text(&c1(), "hi".into(), None, &[])
        .await
        .unwrap_err();
    assert!(!is_permanent(&err), "{err:#}");
    failed(&routes, "chat.postMessage", "channel_not_found");
    let err = state
        .send_text(&c1(), "hi".into(), None, &[])
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    let err = state
        .send_text(&c1(), "x".repeat(40_001), None, &[])
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    assert_eq!(routes.requests().len(), 2, "too long is refused before");
    assert!(drain_events(&mut rx).is_empty());
}

#[tokio::test]
async fn a_refused_token_fails_the_send_and_signs_out_at_once() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = state(&routes, own_file());
    let mut handler = Handler {
        state: Arc::clone(&state),
        poll: None,
        transfers: JoinSet::new(),
    };
    failed(&routes, "chat.postMessage", "token_revoked");
    let answer_rx = handler.send_text(SendText::new(c1(), "hi")).await;
    let err = answer_rx.unwrap_err();
    assert!(is_permanent(&err) && is_auth(&err), "{err:#}");
    tokio::time::timeout(Duration::from_secs(1), state.signed_out.notified())
        .await
        .expect("the session hears of the refused token and asks for a login");
}

#[tokio::test]
async fn a_toned_reaction_without_unicode_is_removed_with_its_tone() {
    let routes = Routes::start().await;
    let (state, _rx, _dir) = state(&routes, own_file());
    let emoji = emoji_of(&state.names, "partyparrot::skin-tone-2");
    assert_eq!(emoji, ":partyparrot::skin-tone-2:");
    failed(&routes, "reactions.remove", "no_reaction");
    let id = "slack.acme:C1:1712345800.000200";
    state.react(&c1(), id.into(), emoji, true).await.unwrap();
    let remove = form_of(&requests_to(&routes, "/api/reactions.remove")[0]);
    assert_eq!(remove["name"], "partyparrot::skin-tone-2");
}

#[tokio::test]
async fn reactions_use_slack_names_and_count_what_already_holds_as_done() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = state(&routes, own_file());
    let id = "slack.acme:C1:1712345800.000200";
    routes.ok("reactions.add", r#"{"ok":true}"#);
    state
        .react(&c1(), id.into(), "👍🏽".into(), false)
        .await
        .unwrap();
    let form = only_call(&routes, "reactions.add");
    assert_eq!(
        (
            form["channel"].as_str(),
            form["timestamp"].as_str(),
            form["name"].as_str()
        ),
        ("c1", "1712345800.000200", "+1::skin-tone-4")
    );
    failed(&routes, "reactions.add", "already_reacted");
    state
        .react(&c1(), id.into(), "🎉".into(), false)
        .await
        .unwrap();
    failed(&routes, "reactions.remove", "no_reaction");
    state
        .react(&c1(), id.into(), "🎉".into(), true)
        .await
        .unwrap();
    let remove = form_of(&requests_to(&routes, "/api/reactions.remove")[0]);
    assert_eq!(remove["name"], "tada");
    let events = drain_events(&mut rx);
    let reactions: Vec<_> = events
        .iter()
        .map(|e| match e {
            Event::Reaction {
                conv,
                message_id,
                reaction,
                removed,
            } => {
                assert_eq!((conv, message_id.as_str()), (&c1(), id));
                assert_eq!(reaction.sender_id, ME);
                (reaction.emoji.as_str(), *removed)
            }
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(reactions, [("👍🏽", false), ("🎉", false), ("🎉", true)]);

    let err = state
        .react(&c1(), id.into(), "🦖".into(), false)
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    assert!(err.to_string().contains("no Slack name"), "{err:#}");
    failed(&routes, "reactions.add", "message_not_found");
    let err = state
        .react(&c1(), id.into(), "👍".into(), false)
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    failed(&routes, "reactions.add", "internal_error");
    let err = state
        .react(&c1(), id.into(), "👍".into(), false)
        .await
        .unwrap_err();
    assert!(!is_permanent(&err), "{err:#}");
    assert!(drain_events(&mut rx).is_empty());
}

#[tokio::test]
async fn edits_and_deletes_emit_the_edited_message_and_the_tombstone() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = state(&routes, own_file());
    let id = "slack.acme:C1:1712345800.000200";
    routes.ok(
        "chat.update",
        r#"{"ok":true,"channel":"C1","ts":"1712345800.000200","text":"fixed &amp; done"}"#,
    );
    state
        .edit(&c1(), id.into(), "fixed & done".into(), &[])
        .await
        .unwrap();
    let form = only_call(&routes, "chat.update");
    assert_eq!(
        (
            form["channel"].as_str(),
            form["ts"].as_str(),
            form["text"].as_str()
        ),
        ("c1", "1712345800.000200", "fixed &amp; done")
    );
    routes.ok(
        "chat.delete",
        r#"{"ok":true,"channel":"C1","ts":"1712345800.000200"}"#,
    );
    state.delete(&c1(), id.into()).await.unwrap();
    let form = only_call(&routes, "chat.delete");
    assert_eq!(form["ts"], "1712345800.000200");
    // Deleted already (elsewhere): the tombstone is still right.
    failed(&routes, "chat.delete", "message_not_found");
    state.delete(&c1(), id.into()).await.unwrap();
    let events = drain_events(&mut rx);
    let [
        Event::Message(edited),
        Event::Message(gone),
        Event::Message(again),
    ] = &events[..]
    else {
        panic!("{events:?}");
    };
    assert_eq!(
        (edited.id.as_str(), edited.body.as_str()),
        (id, "fixed & done")
    );
    assert_eq!((edited.ts, edited.from_me), (1_712_345_800_000, true));
    assert!(edited.edited_at.is_some());
    assert_eq!((gone.id.as_str(), gone.kind), (id, MsgKind::Deleted));
    assert_eq!((gone.ts, gone.sender_id.as_str()), (1_712_345_800_000, ME));
    assert_eq!(again.kind, MsgKind::Deleted);

    for (method, code) in [
        ("chat.update", "cant_update_message"),
        ("chat.update", "edit_window_closed"),
        ("chat.update", "message_not_found"),
        ("chat.delete", "cant_delete_message"),
    ] {
        failed(&routes, method, code);
        let err = if method == "chat.update" {
            state.edit(&c1(), id.into(), "x".into(), &[]).await
        } else {
            state.delete(&c1(), id.into()).await
        }
        .unwrap_err();
        assert!(is_permanent(&err), "{code}: {err:#}");
    }
    failed(&routes, "chat.update", "internal_error");
    let err = state
        .edit(&c1(), id.into(), "x".into(), &[])
        .await
        .unwrap_err();
    assert!(!is_permanent(&err), "{err:#}");
    let err = state
        .edit(
            &c1(),
            "slack.acme:C2:1712345800.000200".into(),
            "x".into(),
            &[],
        )
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    assert!(drain_events(&mut rx).is_empty());
}

#[tokio::test]
async fn files_go_up_in_three_steps_with_size_caption_and_thread() {
    let routes = Routes::start().await;
    let (state, mut rx, dir) = state(&routes, own_file());
    let path = dir.path().join("photo.png");
    // Over one read chunk, ASCII so the lower-cased request keeps its length.
    let content = "abcdefghij".repeat(30_000);
    std::fs::write(&path, &content).unwrap();
    routes.ok(
        "files.getUploadURLExternal",
        r#"{"ok":true,"upload_url":"BASEupload/v1/abc","file_id":"F9"}"#,
    );
    routes.on("/upload/v1/abc", typed(200, "text/plain", "OK - 300000"));
    routes.ok(
        "files.completeUploadExternal",
        r#"{"ok":true,"files":[{"id":"F9","title":"photo.png"}]}"#,
    );
    let deadline = tokio::time::Instant::now() + Duration::from_mins(1);
    state
        .upload(
            deadline,
            "C1",
            &path,
            Some("look <here>"),
            Some("1712345700.000000"),
        )
        .await
        .unwrap();
    assert_eq!(
        routes.lines(),
        [
            "post /api/files.getuploadurlexternal",
            "post /upload/v1/abc",
            "post /api/files.completeuploadexternal",
        ]
    );
    let requests = routes.requests();
    let asked = form_of(&requests[0]);
    assert_eq!(
        (asked["filename"].as_str(), asked["length"].as_str()),
        ("photo.png", "300000")
    );
    let (head, body) = requests[1].split_once("\r\n\r\n").unwrap();
    assert!(head.contains("content-length: 300000"), "{head}");
    assert!(head.contains("content-type: image/png"), "{head}");
    assert_eq!(body, content);
    let done = form_of(&requests[2]);
    let files: serde_json::Value = serde_json::from_str(&done["files"]).unwrap();
    assert_eq!(
        files,
        serde_json::json!([{"id": "f9", "title": "photo.png"}])
    );
    assert_eq!(done["channel_id"], "c1");
    assert_eq!(done["initial_comment"], "look &lt;here&gt;");
    assert_eq!(done["thread_ts"], "1712345700.000000");

    // From the outbox: no caption, no thread, and no own message (Slack sends the event).
    routes.ok(
        "files.getUploadURLExternal",
        r#"{"ok":true,"upload_url":"BASEupload/v1/def","file_id":"F10"}"#,
    );
    routes.on("/upload/v1/def", typed(200, "text/plain", "OK"));
    routes.ok("files.completeUploadExternal", r#"{"ok":true,"files":[]}"#);
    state.send_file(&c1(), &path, None, None).await.unwrap();
    let done = form_of(&routes.requests()[5]);
    assert!(!done.contains_key("initial_comment") && !done.contains_key("thread_ts"));
    assert!(drain_events(&mut rx).is_empty());

    // Empty and oversized files never reach Slack.
    let empty = dir.path().join("empty.txt");
    std::fs::write(&empty, "").unwrap();
    let huge = dir.path().join("huge.bin");
    std::fs::File::create(&huge)
        .unwrap()
        .set_len((1 << 30) + 1)
        .unwrap();
    for file in [&empty, &huge] {
        let err = state.send_file(&c1(), file, None, None).await.unwrap_err();
        assert!(is_permanent(&err), "{err:#}");
    }
    assert_eq!(routes.requests().len(), 6);

    // A failed upload stops before the share, and the outbox retries it.
    routes.ok(
        "files.getUploadURLExternal",
        r#"{"ok":true,"upload_url":"BASEupload/v1/ghi","file_id":"F11"}"#,
    );
    routes.on("/upload/v1/ghi", typed(500, "text/plain", "busy"));
    let err = state.send_file(&c1(), &path, None, None).await.unwrap_err();
    assert!(!is_permanent(&err), "{err:#}");
    assert_eq!(routes.requests().len(), 8);
}

#[tokio::test]
async fn reading_marks_the_newest_always_and_the_poll_keeps_quiet() {
    let routes = Routes::start().await;
    let (state, mut rx, _dir) = state(&routes, own_file());
    let mut handler = Handler {
        state: Arc::clone(&state),
        poll: None,
        transfers: JoinSet::new(),
    };
    let receipt = |ts: &str| Receipt {
        message_id: format!("slack.acme:C1:{ts}"),
        sender_id: "U1".into(),
        ts: 0,
    };
    let answer = handler
        .mark_read(MarkRead::new(c1(), Vec::new(), false))
        .await;
    answer.unwrap();
    assert!(routes.requests().is_empty(), "nothing newly read");

    state
        .read
        .lock()
        .unwrap()
        .incoming("C1", "1712345802.000000");
    routes.ok("conversations.mark", r#"{"ok":true}"#);
    let receipts = vec![
        receipt("1712345801.000000"),
        receipt("1712345802.000000"),
        receipt("1712345800.000000"),
    ];
    // Without read receipts too: Slack shows no one our read state.
    let answer = handler
        .mark_read(MarkRead::new(c1(), receipts, false))
        .await;
    answer.unwrap();
    let form = only_call(&routes, "conversations.mark");
    assert_eq!(
        (form["channel"].as_str(), form["ts"].as_str()),
        ("c1", "1712345802.000000")
    );
    state.poll_read().await;
    assert_eq!(
        routes.requests().len(),
        1,
        "the poll knows the new position"
    );
    assert!(drain_events(&mut rx).is_empty());

    // The adapter reports a failed mark, so the daemon tries again after the next reconnect.
    failed(&routes, "conversations.mark", "internal_error");
    let receipts = vec![receipt("1712345803.000000")];
    let answer = handler.mark_read(MarkRead::new(c1(), receipts, true)).await;
    assert!(answer.is_err());
    assert_eq!(routes.requests().len(), 2);
}

#[tokio::test]
async fn an_upload_that_cannot_make_it_in_time_is_tried_again() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/upload/f1", listener.local_addr().unwrap());
    let hold = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
        drop(socket);
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.bin");
    let length = 4 * 1024 * 1024;
    std::fs::write(&path, vec![0u8; length]).unwrap();
    let err = api("http://127.0.0.1:9/api/")
        .upload(
            &url,
            &path,
            length as u64,
            "application/octet-stream",
            Duration::from_millis(300),
        )
        .await
        .unwrap_err();
    assert!(
        !is_permanent(&err) && err.to_string().contains("upload too slow"),
        "a stall after a lost network is tried again: {err:#}"
    );
    hold.abort();
    let late = within(
        tokio::time::Instant::now(),
        std::future::pending::<Result<()>>(),
    )
    .await
    .unwrap_err();
    assert!(!is_permanent(&late), "a send out of time is tried again");
}

#[tokio::test]
async fn an_upload_after_slow_lookups_stops_at_the_deadline_of_the_send() {
    // A Slack that takes connections and never answers.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/", listener.local_addr().unwrap());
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
    let state = State::new(ctx, api(&base), adapter, own_file());
    let path = dir.path().join("note.txt");
    std::fs::write(&path, "hi").unwrap();
    // The lookups before the upload used up the budget.
    let spent = tokio::time::Instant::now();
    let err = state
        .upload(spent, "C1", &path, None, None)
        .await
        .unwrap_err();
    assert!(
        !is_permanent(&err) && err.to_string().contains("took too long"),
        "the outbox tries again: {err:#}"
    );
    hold.abort();
}

#[tokio::test]
async fn a_file_sent_in_reply_goes_into_the_thread() {
    let routes = Routes::start().await;
    let (state, _rx, dir) = state(&routes, own_file());
    let path = dir.path().join("note.txt");
    std::fs::write(&path, "hi").unwrap();
    routes.ok(
        "files.getUploadURLExternal",
        r#"{"ok":true,"upload_url":"BASEupload/v1/t","file_id":"F7"}"#,
    );
    routes.on("/upload/v1/t", typed(200, "text/plain", "OK - 2"));
    routes.ok(
        "files.completeUploadExternal",
        r#"{"ok":true,"files":[{"id":"F7","title":"note.txt"}]}"#,
    );
    // The reply target is a thread reply, so the adapter asks Slack for its root.
    routes.ok(
        "conversations.replies",
        r#"{"ok":true,"messages":[{"user":"U1","text":"root","ts":"1712345600.000100",
            "thread_ts":"1712345600.000100"}]}"#,
    );
    let reply_to = message_id("slack.acme", "C1", "1712345601.000200");
    state
        .send_file(&c1(), &path, None, Some(reply_to))
        .await
        .unwrap();
    let done = form_of(routes.requests().last().unwrap());
    assert_eq!(done["thread_ts"].as_str(), "1712345600.000100");
}

#[test]
fn a_thread_reply_seen_again_updates_its_remembered_root() {
    let mut threads = send::Threads::default();
    threads.remember("C1", "1712345801.000000", "1712345800.000000");
    assert_eq!(
        threads.root("C1", "1712345801.000000"),
        Some("1712345800.000000")
    );
    threads.remember("C1", "1712345801.000000", "1712345700.000000");
    assert_eq!(
        threads.root("C1", "1712345801.000000"),
        Some("1712345700.000000")
    );
    assert_eq!(threads.root("C2", "1712345801.000000"), None);
}
