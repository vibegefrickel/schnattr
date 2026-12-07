//! Messages, reactions, edits and tombstones from the network, and our own ids.

use super::*;

#[tokio::test]
async fn first_message_of_an_unknown_thread_creates_a_placeholder() {
    let mut h = harness().await;
    let m = incoming("signal:+49:1", "signal:+49", 10, "hello");
    h.daemon.event("signal", Event::Message(m)).await;
    let c = h
        .daemon
        .store
        .conversation(&"signal:+49".parse().unwrap())
        .await
        .unwrap()
        .expect("placeholder conversation");
    assert_eq!(c.title, "Alice");
    assert_eq!(c.kind, ConvKind::Dm);
    assert_eq!(c.unread, 1);
    expect_push(
        &mut h.pushes,
        |e| matches!(e, Push::Message(m) if m.id == "signal:+49:1"),
    );
}

#[tokio::test]
async fn re_emitted_messages_keep_reactions_attachments_and_delivery() {
    let h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let mut first = incoming("signal:+49:1", "signal:+49", 10, "photo");
    first.from_me = true;
    first.sender = ME.into();
    first.sender_id = ME.into();
    first.delivery = Delivery::Read;
    first.reactions.push(Reaction {
        emoji: "👍".into(),
        sender: "Alice".into(),
        sender_id: "alice-uuid".into(),
        ts: 11,
    });
    first.attachments.push(Attachment {
        size: Some(10),
        local_path: Some("/tmp/x.jpg".into()),
        ..Attachment::new("signal:+49:1:a0".into(), "image/jpeg")
    });
    h.daemon
        .event("signal", Event::Message(first.clone()))
        .await;

    // The adapter sees the message again (an edit): no reactions, pointer-only attachment, Sent.
    let mut again = first.clone();
    again.body = "photo (edited)".into();
    again.edited_at = Some(20);
    again.reactions.clear();
    again.attachments[0].local_path = None;
    again.delivery = Delivery::Sent;
    h.daemon.event("signal", Event::Message(again)).await;

    let stored = h.daemon.stored_msg("signal:+49:1").await;
    assert_eq!(stored.body, "photo (edited)");
    assert_eq!(stored.reactions.len(), 1, "reactions survive a re-emit");
    assert!(
        stored.attachments[0].local_path.is_some(),
        "downloaded file is kept"
    );
    assert_eq!(stored.delivery, Delivery::Read, "delivery never regresses");
}

#[tokio::test]
async fn a_re_import_with_the_full_text_drops_the_stored_long_text_file() {
    let h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let long_text = |path: Option<&str>| Attachment {
        size: Some(3000),
        local_path: path.map(Into::into),
        ..Attachment::new("signal:+49:1:a0".into(), "text/x-signal-plain")
    };
    let photo = |index: u8| Attachment {
        size: Some(10),
        local_path: Some("/tmp/x.jpg".into()),
        ..Attachment::new(format!("signal:+49:1:a{index}"), "image/jpeg")
    };
    // An earlier run stored the cut body with the long text as a file.
    let mut first = incoming("signal:+49:1", "signal:+49", 10, "cut");
    first.attachments = vec![long_text(Some("/tmp/attachment.bin")), photo(1)];
    h.daemon.event("signal", Event::Message(first)).await;

    // A fetch that fails again (a pointer-only re-emit) keeps the file.
    let mut cut = incoming("signal:+49:1", "signal:+49", 10, "cut");
    cut.attachments = vec![long_text(None), photo(1)];
    cut.attachments[1].local_path = None;
    h.daemon.event("signal", Event::Message(cut)).await;
    let stored = h.daemon.stored_msg("signal:+49:1").await;
    assert_eq!(stored.body, "cut");
    assert_eq!(stored.attachments.len(), 2);
    assert!(stored.attachments[0].local_path.is_some());

    // The adapter fetched the text into the body: the file goes, the photo stays.
    let mut full = incoming("signal:+49:1", "signal:+49", 10, "cut and the rest");
    full.attachments = vec![photo(1)];
    h.daemon.event("signal", Event::Message(full)).await;
    let stored = h.daemon.stored_msg("signal:+49:1").await;
    assert_eq!(stored.body, "cut and the rest");
    assert_eq!(stored.attachments.len(), 1);
    assert_eq!(stored.attachments[0].id, "signal:+49:1:a1");
    assert!(stored.attachments[0].local_path.is_some());
}

#[tokio::test]
async fn an_edit_with_the_full_text_drops_the_stored_long_text_file() {
    let h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let mut first = incoming("signal:+49:1", "signal:+49", 10, "cut");
    first.attachments = vec![
        Attachment {
            size: Some(3000),
            local_path: Some("/tmp/attachment.bin".into()),
            ..Attachment::new("signal:+49:1:a0".into(), "text/x-signal-plain")
        },
        Attachment {
            size: Some(10),
            local_path: Some("/tmp/x.jpg".into()),
            ..Attachment::new("signal:+49:1:a1".into(), "image/jpeg")
        },
    ];
    h.daemon.event("signal", Event::Message(first)).await;

    // The edit brings the full new text and no attachments: the file goes, the photo stays.
    let mut edit = incoming("signal:+49:1", "signal:+49", 10, "the full new text");
    edit.edited_at = Some(500);
    h.daemon.event("signal", Event::Message(edit)).await;
    let stored = h.daemon.stored_msg("signal:+49:1").await;
    assert_eq!(
        (stored.body.as_str(), stored.edited_at),
        ("the full new text", Some(500))
    );
    assert_eq!(stored.attachments.len(), 1);
    assert_eq!(stored.attachments[0].id, "signal:+49:1:a1");
    assert!(stored.attachments[0].local_path.is_some());
}

#[tokio::test]
async fn a_refused_edit_keeps_the_stored_long_text_file() {
    let h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let mut first = incoming("signal:+49:1", "signal:+49", 10, "cut");
    first.attachments = vec![Attachment {
        size: Some(3000),
        local_path: Some("/tmp/attachment.bin".into()),
        ..Attachment::new("signal:+49:1:a0".into(), "text/x-signal-plain")
    }];
    h.daemon.event("signal", Event::Message(first)).await;

    let mut edit = incoming("signal:+49:1", "signal:+49", 10, "forged");
    edit.sender_id = "mallory-uuid".into();
    edit.edited_at = Some(500);
    h.daemon.event("signal", Event::Message(edit)).await;
    let stored = h.daemon.stored_msg("signal:+49:1").await;
    assert_eq!((stored.body.as_str(), stored.edited_at), ("cut", None));
    assert_eq!(stored.attachments.len(), 1, "the long-text file stays");
    assert_eq!(stored.attachments[0].id, "signal:+49:1:a0");
}

#[tokio::test]
async fn a_re_import_that_demotes_a_file_drops_the_stored_path() {
    let h = harness().await;
    h.daemon.put_conv("imessage:+49").await;
    let sender_file = "/Users/me/Library/Messages/Attachments/ab/report.pdf";
    let file = |local: Option<&str>, remote: Option<&str>| Attachment {
        local_path: local.map(Into::into),
        remote_ref: remote.map(Into::into),
        ..Attachment::new("imessage:+49:1:a0".into(), "application/pdf")
    };
    let mut first = incoming("imessage:+49:1", "imessage:+49", 10, "");
    first.attachments = vec![file(Some(sender_file), None)];
    h.daemon
        .event("imessage", Event::Message(first.clone()))
        .await;

    // Another handle is no demotion: the stored file stays.
    let mut other = first.clone();
    other.attachments = vec![file(None, Some("/elsewhere/report.pdf"))];
    h.daemon.event("imessage", Event::Message(other)).await;
    let stored = h.daemon.stored_msg("imessage:+49:1").await;
    assert_eq!(
        stored.attachments[0].local_path.as_deref(),
        Some(std::path::Path::new(sender_file))
    );

    // The adapter hands the path of the sender back as the handle for the media cache.
    let mut demoted = first;
    demoted.attachments = vec![file(None, Some(sender_file))];
    h.daemon.event("imessage", Event::Message(demoted)).await;
    let stored = h.daemon.stored_msg("imessage:+49:1").await;
    assert_eq!(stored.attachments[0].local_path, None);
    assert_eq!(
        stored.attachments[0].remote_ref.as_deref(),
        Some(sender_file)
    );
}

#[tokio::test]
async fn a_re_import_that_keeps_the_stored_file_brings_the_animation_and_the_motion() {
    let h = harness().await;
    h.daemon.put_conv("imessage:+49").await;
    let mut first = incoming("imessage:+49:1", "imessage:+49", 10, "");
    first.attachments = vec![Attachment {
        local_path: Some("/tmp/still.heic".into()),
        ..Attachment::new("imessage:+49:1:a0".into(), "image/heic")
    }];
    h.daemon
        .event("imessage", Event::Message(first.clone()))
        .await;

    let mut again = first;
    again.attachments = vec![Attachment {
        animated: true,
        motion: Some("/tmp/still.mov".into()),
        ..Attachment::new("imessage:+49:1:a0".into(), "image/heic")
    }];
    h.daemon.event("imessage", Event::Message(again)).await;
    let stored = h.daemon.stored_msg("imessage:+49:1").await;
    let att = &stored.attachments[0];
    assert_eq!(
        att.local_path.as_deref(),
        Some(std::path::Path::new("/tmp/still.heic"))
    );
    assert!(att.animated);
    assert_eq!(
        att.motion.as_deref(),
        Some(std::path::Path::new("/tmp/still.mov"))
    );
}

#[tokio::test]
async fn a_re_import_without_the_duration_keeps_the_stored_one() {
    let h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let mut echo = incoming("signal:+49:1", "signal:+49", 10, "");
    echo.from_me = true;
    echo.sender = ME.into();
    echo.sender_id = ME.into();
    echo.attachments.push(Attachment {
        duration_ms: Some(7_250),
        width: Some(640),
        height: Some(480),
        ..Attachment::new("signal:+49:1:a0".into(), "audio/aac")
    });
    h.daemon.event("signal", Event::Message(echo.clone())).await;

    // The start-up import brings the pointer again: no file, no duration, no size.
    let mut again = echo.clone();
    again.attachments[0].duration_ms = None;
    again.attachments[0].width = None;
    again.attachments[0].height = None;
    again.attachments[0].remote_ref = Some("pointer".into());
    h.daemon.event("signal", Event::Message(again)).await;
    let stored = h.daemon.stored_msg("signal:+49:1").await;
    let attachment = &stored.attachments[0];
    assert_eq!(
        (attachment.duration_ms, attachment.width, attachment.height),
        (Some(7_250), Some(640), Some(480))
    );
    assert_eq!(attachment.remote_ref.as_deref(), Some("pointer"));

    // A value from the network wins over the stored one.
    let mut measured = echo;
    measured.attachments[0].duration_ms = Some(8_000);
    h.daemon.event("signal", Event::Message(measured)).await;
    let stored = h.daemon.stored_msg("signal:+49:1").await;
    assert_eq!(stored.attachments[0].duration_ms, Some(8_000));
}

#[tokio::test]
async fn a_receipt_before_its_message_is_applied_when_the_message_comes() {
    let h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let conv: ConvId = "signal:+49".parse().unwrap();
    let receipt = |id: &str, delivery| Event::Receipt {
        conv: conv.clone(),
        message_id: id.into(),
        delivery,
    };
    h.daemon
        .event("signal", receipt("signal:+49:1", Delivery::Delivered))
        .await;
    h.daemon
        .event("signal", receipt("signal:+49:1", Delivery::Sent))
        .await;
    let mut echo = incoming("signal:+49:1", "signal:+49", 10, "hi");
    echo.from_me = true;
    echo.delivery = Delivery::Sent;
    h.daemon.event("signal", Event::Message(echo.clone())).await;
    assert_eq!(
        h.daemon.stored_msg("signal:+49:1").await.delivery,
        Delivery::Delivered
    );
    assert!(h.daemon.early_receipts.lock().unwrap().is_empty());

    // Receipts of messages that never come leave the map once it is full.
    for n in 0..=1_000 {
        h.daemon
            .event(
                "signal",
                receipt(&format!("signal:+49:{}", n + 2), Delivery::Read),
            )
            .await;
    }
    let early = h.daemon.early_receipts.lock().unwrap();
    assert_eq!(early.len(), 1_000);
    assert!(!early.contains_key("signal:+49:2"), "the oldest went first");
}

#[tokio::test]
async fn reactions_and_receipts_update_the_stored_message() {
    let h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let mut m = incoming("signal:+49:1", "signal:+49", 10, "hi");
    m.from_me = true;
    m.delivery = Delivery::Sent;
    h.daemon.event("signal", Event::Message(m)).await;
    let conv_id: ConvId = "signal:+49".parse().unwrap();
    let reaction = Reaction {
        emoji: "❤️".into(),
        sender: "Alice".into(),
        sender_id: "alice-uuid".into(),
        ts: 12,
    };
    h.daemon
        .event(
            "signal",
            Event::Reaction {
                conv: conv_id.clone(),
                message_id: "signal:+49:1".into(),
                reaction: reaction.clone(),
                removed: false,
            },
        )
        .await;
    assert_eq!(
        h.daemon.stored_msg("signal:+49:1").await.reactions,
        vec![reaction.clone()]
    );
    h.daemon
        .event(
            "signal",
            Event::Reaction {
                conv: conv_id.clone(),
                message_id: "signal:+49:1".into(),
                reaction,
                removed: true,
            },
        )
        .await;
    assert!(
        h.daemon
            .stored_msg("signal:+49:1")
            .await
            .reactions
            .is_empty()
    );

    for (delivery, expected) in [
        (Delivery::Read, Delivery::Read),
        (Delivery::Delivered, Delivery::Read),
    ] {
        h.daemon
            .event(
                "signal",
                Event::Receipt {
                    conv: conv_id.clone(),
                    message_id: "signal:+49:1".into(),
                    delivery,
                },
            )
            .await;
        assert_eq!(h.daemon.stored_msg("signal:+49:1").await.delivery, expected);
    }
}

#[tokio::test]
async fn votes_are_recorded_on_the_poll_until_its_author_closes_it() {
    let h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    h.daemon
        .event("signal", Event::Message(poll_message("signal:+49:5", None)))
        .await;
    let conv_id: ConvId = "signal:+49".parse().unwrap();
    let vote = |vote: PollVote| Event::PollVote {
        conv: conv_id.clone(),
        message_id: "signal:+49:5".into(),
        vote,
    };
    let alice = |options: Vec<u32>, count: u32| {
        PollVote::new(Author::of(false, "Alice", "alice-uuid"), options, count, 50)
    };
    let votes = |m: &Message| {
        m.poll
            .as_ref()
            .unwrap()
            .votes
            .iter()
            .map(|v| (v.sender_id.clone(), v.options.clone(), v.count))
            .collect::<Vec<_>>()
    };

    h.daemon.event("signal", vote(alice(vec![0], 1))).await;
    h.daemon.event("signal", vote(alice(vec![1], 2))).await;
    // A late first vote never undoes the second.
    h.daemon.event("signal", vote(alice(vec![2], 1))).await;
    h.daemon
        .event(
            "signal",
            Event::own_vote(conv_id.clone(), "signal:+49:5".into(), vec![2], 1, 60),
        )
        .await;
    let m = h.daemon.stored_msg("signal:+49:5").await;
    assert_eq!(
        votes(&m),
        vec![
            ("alice-uuid".to_owned(), vec![1], 2),
            (ME.to_owned(), vec![2], 1)
        ]
    );
    assert_eq!(m.poll.as_ref().unwrap().own_vote().unwrap().options, [2]);

    // A re-import of the poll brings its options and keeps the stored votes.
    h.daemon
        .event("signal", Event::Message(poll_message("signal:+49:5", None)))
        .await;
    assert_eq!(votes(&h.daemon.stored_msg("signal:+49:5").await).len(), 2);

    h.daemon
        .event(
            "signal",
            Event::PollClosed {
                conv: conv_id.clone(),
                message_id: "signal:+49:5".into(),
            },
        )
        .await;
    h.daemon.event("signal", vote(alice(vec![0], 3))).await;
    let m = h.daemon.stored_msg("signal:+49:5").await;
    assert!(m.poll.as_ref().unwrap().closed);
    assert_eq!(votes(&m)[0], ("alice-uuid".to_owned(), vec![1], 2));

    // The daemon drops a vote outside the options, or on several options of a single-choice poll.
    h.daemon.event("signal", vote(alice(vec![3], 4))).await;
    h.daemon.event("signal", vote(alice(vec![0, 1], 4))).await;
    assert_eq!(
        votes(&h.daemon.stored_msg("signal:+49:5").await)[0],
        ("alice-uuid".to_owned(), vec![1], 2)
    );

    // A vote on a text message, or on an unknown message, changes nothing.
    h.daemon
        .event(
            "signal",
            Event::PollVote {
                conv: conv_id.clone(),
                message_id: "signal:+49:99".into(),
                vote: alice(vec![0], 1),
            },
        )
        .await;
    let text = incoming("signal:+49:7", "signal:+49", 70, "hi");
    h.daemon.event("signal", Event::Message(text)).await;
    h.daemon
        .event(
            "signal",
            Event::PollVote {
                conv: conv_id,
                message_id: "signal:+49:7".into(),
                vote: alice(vec![0], 1),
            },
        )
        .await;
    assert!(h.daemon.stored_msg("signal:+49:7").await.poll.is_none());
}

#[tokio::test]
async fn a_repeated_vote_and_a_vote_on_a_closed_poll_push_nothing() {
    let mut h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let own = PollVote::new(Author::Me, vec![0], 1, 41);
    h.daemon
        .event(
            "signal",
            Event::Message(poll_message("signal:+49:5", Some(own.clone()))),
        )
        .await;
    drain_pushes(&mut h.pushes);
    let conv_id: ConvId = "signal:+49".parse().unwrap();
    h.daemon
        .event(
            "signal",
            Event::PollVote {
                conv: conv_id.clone(),
                message_id: "signal:+49:5".into(),
                vote: own,
            },
        )
        .await;
    assert!(
        drain_pushes(&mut h.pushes).is_empty(),
        "the same vote again"
    );
    h.daemon
        .event(
            "signal",
            Event::PollClosed {
                conv: conv_id.clone(),
                message_id: "signal:+49:5".into(),
            },
        )
        .await;
    expect_push(
        &mut h.pushes,
        |e| matches!(e, Push::Message(m) if m.poll.as_ref().is_some_and(|p| p.closed)),
    );
    h.daemon
        .event(
            "signal",
            Event::PollVote {
                conv: conv_id,
                message_id: "signal:+49:5".into(),
                vote: PollVote::new(Author::Me, vec![1], 2, 42),
            },
        )
        .await;
    assert!(
        drain_pushes(&mut h.pushes).is_empty(),
        "a vote after the close"
    );
}

/// The emoji of `id`'s stored reactions, in order.
async fn reaction_emoji(h: &Harness, id: &str) -> Vec<String> {
    let m = h.daemon.stored_msg(id).await;
    m.reactions.into_iter().map(|r| r.emoji).collect()
}

#[tokio::test]
async fn several_reactions_per_sender_stay_only_where_the_network_keeps_them() {
    let h = harness_with(ReadReceipts::OnOpen, &[("slack.acme", Network::Slack)]).await;
    for (account, conv) in [("signal", "signal:+49"), ("slack.acme", "slack.acme:C1")] {
        h.daemon.put_row(&fixtures::conv(conv)).await;
        let id = format!("{conv}:1");
        h.daemon
            .event(account, Event::Message(incoming(&id, conv, 10, "hi")))
            .await;
        for (emoji, removed) in [("👍", false), ("🎉", false), ("👍", false), ("🎉", true)]
        {
            let reaction = Reaction {
                emoji: emoji.into(),
                sender: "Alice".into(),
                sender_id: "U1".into(),
                ts: 12,
            };
            let event = Event::Reaction {
                conv: conv.parse().unwrap(),
                message_id: id.clone(),
                reaction,
                removed,
            };
            h.daemon.event(account, event).await;
        }
    }
    assert!(
        reaction_emoji(&h, "signal:+49:1").await.is_empty(),
        "one per sender: the removal takes the only one"
    );
    assert_eq!(reaction_emoji(&h, "slack.acme:C1:1").await, ["👍"]);
    let both = |emoji: &str| Event::Reaction {
        conv: "slack.acme:C1".parse().unwrap(),
        message_id: "slack.acme:C1:1".into(),
        reaction: Reaction {
            emoji: emoji.into(),
            sender: "Alice".into(),
            sender_id: "U1".into(),
            ts: 13,
        },
        removed: false,
    };
    h.daemon.event("slack.acme", both("🚀")).await;
    assert_eq!(
        reaction_emoji(&h, "slack.acme:C1:1").await,
        ["👍", "🚀"],
        "Slack keeps both"
    );
}

/// Whether one of `pushes` is a message push.
fn pushes_a_message(pushes: &[Push]) -> bool {
    pushes.iter().any(|p| matches!(p, Push::Message(_)))
}

#[tokio::test]
async fn an_older_reaction_or_a_repeat_changes_nothing() {
    let mut h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let m = incoming("signal:+49:1", "signal:+49", 10, "hi");
    h.daemon.event("signal", Event::Message(m)).await;
    let react = |emoji: &str, ts, removed| Event::Reaction {
        conv: "signal:+49".parse().unwrap(),
        message_id: "signal:+49:1".into(),
        reaction: Reaction {
            emoji: emoji.into(),
            sender: "Alice".into(),
            sender_id: "alice-uuid".into(),
            ts,
        },
        removed,
    };
    h.daemon.event("signal", react("🎉", 20, false)).await;
    drain_pushes(&mut h.pushes);
    for late in [
        react("👍", 15, false),
        react("🎉", 15, true),
        react("🎉", 20, false),
    ] {
        h.daemon.event("signal", late).await;
    }
    assert_eq!(reaction_emoji(&h, "signal:+49:1").await, ["🎉"]);
    assert!(!pushes_a_message(&drain_pushes(&mut h.pushes)));
}

#[tokio::test]
async fn a_replayed_message_pushes_nothing() {
    let mut h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let m = incoming("signal:+49:1", "signal:+49", 10, "hi");
    h.daemon.event("signal", Event::Message(m.clone())).await;
    assert!(pushes_a_message(&drain_pushes(&mut h.pushes)));
    h.daemon.event("signal", Event::Message(m)).await;
    assert!(!pushes_a_message(&drain_pushes(&mut h.pushes)));
}

#[tokio::test]
async fn only_the_author_deletes_a_whatsapp_message() {
    let networks = [
        ("whatsapp", Network::Whatsapp),
        ("telegram", Network::Telegram),
    ];
    let mut h = harness_with(ReadReceipts::OnOpen, &networks).await;
    let (dm, group) = ("whatsapp:49@lid", "whatsapp:120@g.us");
    // The chat, the stored author, the author of the tombstone, and whether it applies.
    let cases = [
        ("whatsapp", dm, ME, "49@lid", false),
        ("whatsapp", group, "1@lid", "2@lid", false),
        ("whatsapp", group, "1@lid", "1@lid", true),
        ("whatsapp", group, "1@lid", "4917@s.whatsapp.net", true),
        // Telegram lets a direct chat delete for both sides.
        ("telegram", "telegram:4711", ME, "4711", true),
    ];
    for (n, (account, conv, author, deleter, gone)) in cases.into_iter().enumerate() {
        let mut row = fixtures::conv(conv);
        row.network = networks.iter().find(|(a, _)| *a == account).unwrap().1;
        h.daemon.put_row(&row).await;
        let id = format!("{conv}:{n}");
        let mut m = incoming(&id, conv, 10, "text");
        m.from_me = author == ME;
        (m.sender, m.sender_id) = (author.into(), author.into());
        h.daemon.event(account, Event::Message(m)).await;
        drain_pushes(&mut h.pushes);
        let by = Author::of(deleter == ME, deleter, deleter);
        let tomb = Message::tombstone(id.clone(), conv.parse().unwrap(), 20, by);
        h.daemon.event(account, Event::Message(tomb)).await;
        let stored = h.daemon.stored_msg(&id).await;
        assert_eq!(stored.kind == MsgKind::Deleted, gone, "case {n}");
        let pushed = pushes_a_message(&drain_pushes(&mut h.pushes));
        assert_eq!(pushed, gone, "case {n}");
    }
}

#[tokio::test]
async fn our_own_message_marks_everything_before_it_read() {
    let h = harness().await;
    let conv_id: ConvId = "signal:+49".parse().unwrap();
    for m in [
        incoming("signal:+49:1", "signal:+49", 10, "one"),
        incoming("signal:+49:2", "signal:+49", 20, "two"),
    ] {
        h.daemon.event("signal", Event::Message(m)).await;
    }
    let unread = async || h.daemon.stored_row(&conv_id).await.unread;
    assert_eq!(unread().await, 2);
    let mut reply = incoming("signal:+49:3", "signal:+49", 30, "answered on the phone");
    reply.from_me = true;
    reply.sender = ME.into();
    reply.sender_id = ME.into();
    h.daemon.event("signal", Event::Message(reply)).await;
    assert_eq!(unread().await, 0);
    let later = incoming("signal:+49:4", "signal:+49", 40, "and then");
    h.daemon.event("signal", Event::Message(later)).await;
    assert_eq!(unread().await, 1, "only what came after our message");
}

#[tokio::test]
async fn our_network_ids_are_filed_under_me_in_new_and_stored_content() {
    let mut h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let react = |sender: &str, sender_id: &str, ts| Reaction {
        emoji: "❤️".into(),
        sender: sender.into(),
        sender_id: sender_id.into(),
        ts,
    };
    // As stored before the ids were known: our reaction under ME (the send echo) and again
    // under our id (the sync of the phone). Also a sync of our message as the message of
    // someone else.
    let mut theirs = incoming("signal:+49:1", "signal:+49", 10, "hi");
    theirs.reactions = vec![
        react(ME, ME, 11),
        react(ME, "own_aci", 12),
        react("Alice", "alice-uuid", 13),
    ];
    let mut synced = incoming("signal:+49:2", "signal:+49", 20, "from the phone");
    synced.sender_id = "own_aci".into();
    for m in [&theirs, &synced] {
        h.daemon.put_msg(m).await;
    }
    let identity = Event::Identity {
        ids: vec!["own_aci".into(), String::new(), ME.into()],
    };
    h.daemon.event("signal", identity).await;
    assert_eq!(
        h.daemon.stored_msg("signal:+49:1").await.reactions,
        [react(ME, ME, 12), react("Alice", "alice-uuid", 13)],
        "one reaction of ours, the newest"
    );
    let refiled = h.daemon.stored_msg("signal:+49:2").await;
    assert_eq!((refiled.sender_id.as_str(), refiled.from_me), (ME, true));
    expect_push(
        &mut h.pushes,
        |e| matches!(e, Push::Message(m) if m.id == "signal:+49:2"),
    );

    let mut again = incoming("signal:+49:3", "signal:+49", 30, "new sync");
    again.sender_id = "own_aci".into();
    h.daemon.event("signal", Event::Message(again)).await;
    let r = Event::Reaction {
        conv: "signal:+49".parse().unwrap(),
        message_id: "signal:+49:1".into(),
        reaction: react("Me on the phone", "own_aci", 14),
        removed: false,
    };
    h.daemon.event("signal", r).await;
    assert_eq!(h.daemon.stored_msg("signal:+49:3").await.sender_id, ME);
    assert_eq!(
        h.daemon.stored_msg("signal:+49:1").await.reactions,
        [react("Alice", "alice-uuid", 13), react(ME, ME, 14)],
        "a new reaction from our id replaces ours"
    );
    let other = Event::Reaction {
        conv: "telegram:1".parse().unwrap(),
        message_id: "signal:+49:1".into(),
        reaction: react("Bob", "own_aci", 15),
        removed: false,
    };
    h.daemon.event("telegram", other).await;
    assert_eq!(
        h.daemon.stored_msg("signal:+49:1").await.reactions.len(),
        3,
        "another account's ids are its own"
    );
}

#[tokio::test]
async fn an_edit_from_the_network_keeps_the_stored_timestamp_and_sender() {
    let mut h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let original = incoming("signal:+49:1", "signal:+49", 10, "typo");
    h.daemon
        .event("signal", Event::Message(original.clone()))
        .await;
    // A store-less adapter stamps the edit with now and can lose the sender's name.
    let mut edit = original;
    edit.ts = 500;
    edit.sender = String::new();
    edit.body = "fixed".into();
    edit.edited_at = Some(500);
    h.daemon.event("signal", Event::Message(edit)).await;
    let stored = h.daemon.stored_msg("signal:+49:1").await;
    assert_eq!(stored.body, "fixed");
    assert_eq!(stored.edited_at, Some(500));
    assert_eq!(stored.ts, 10, "an edit does not move the message");
    assert!(!stored.from_me);
    assert_eq!(stored.sender, "Alice");
    assert_eq!(stored.sender_id, "alice-uuid");
    let pushed = expect_push(
        &mut h.pushes,
        |e| matches!(e, Push::Message(m) if m.edited_at == Some(500)),
    );
    assert!(matches!(pushed, Push::Message(m) if m.ts == 10));
}

#[tokio::test]
async fn an_edit_from_the_same_sender_brings_its_current_name() {
    let h = harness().await;
    h.daemon.put_conv("telegram:-4").await;
    let mut original = incoming("telegram:-4:1", "telegram:-4", 10, "typo");
    original.sender = "Family".into();
    h.daemon
        .event("telegram", Event::Message(original.clone()))
        .await;
    let mut edit = original;
    edit.sender = "Alice".into();
    edit.body = "fixed".into();
    edit.edited_at = Some(500);
    h.daemon.event("telegram", Event::Message(edit)).await;
    let stored = h.daemon.stored_msg("telegram:-4:1").await;
    assert_eq!(
        (stored.sender.as_str(), stored.body.as_str()),
        ("Alice", "fixed")
    );
}

#[tokio::test]
async fn a_tombstone_replaces_the_stored_message() {
    let h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let mut photo = fixtures::message("signal:+49:1", "signal:+49", 10, true, "photo");
    photo.kind = MsgKind::Media;
    photo.attachments.push(Attachment {
        local_path: Some("/tmp/x.jpg".into()),
        ..Attachment::new("signal:+49:1:a0".into(), "image/jpeg")
    });
    h.daemon.event("signal", Event::Message(photo)).await;
    let tomb = Message::tombstone(
        "signal:+49:1".into(),
        "signal:+49".parse().unwrap(),
        10,
        Author::Me,
    );
    h.daemon.event("signal", Event::Message(tomb)).await;
    let stored = h.daemon.stored_msg("signal:+49:1").await;
    assert_eq!(stored.kind, MsgKind::Deleted);
    assert!(stored.body.is_empty());
    assert!(
        stored.attachments.is_empty(),
        "old attachments do not survive"
    );
}

#[tokio::test]
async fn a_tombstone_keeps_the_original_time_and_does_not_reopen_the_chat() {
    let h = harness().await;
    let id = seed_thread(&h).await;
    h.daemon
        .handle(Request::MarkRead {
            conv: id.clone(),
            upto_ts: 30,
        })
        .await;
    // WhatsApp stamps a revoke with the time of the revoke, not of the message.
    let tomb = Message::tombstone(
        "signal:+49:2".into(),
        id.clone(),
        500,
        Author::of(false, "Alice", "+49"),
    );
    h.daemon.event("signal", Event::Message(tomb)).await;
    let stored = h.daemon.stored_msg("signal:+49:2").await;
    assert_eq!(stored.ts, 20, "the deleted message stays where it was");
    let c = h.daemon.stored_row(&id).await;
    assert_eq!(
        c.unread, 0,
        "a read message does not become unread by its deletion"
    );
}

#[tokio::test]
async fn a_complete_reaction_list_replaces_the_stored_one_and_pushes_only_changes() {
    let mut h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let id = "signal:+49:1";
    h.daemon
        .put_msg(&incoming(id, "signal:+49", 10, "hi"))
        .await;
    let reaction = |emoji: &str, sender_id: &str| Reaction {
        emoji: emoji.into(),
        sender: sender_id.into(),
        sender_id: sender_id.into(),
        ts: 11,
    };
    let list = |reactions: Vec<Reaction>, keep_own: bool| Event::Reactions {
        conv: "signal:+49".parse().unwrap(),
        message_id: id.into(),
        reactions,
        keep_own,
    };

    h.daemon
        .event("signal", list(vec![reaction("👍", "U1")], false))
        .await;
    assert_eq!(reaction_emoji(&h, id).await, ["👍"]);
    expect_push(
        &mut h.pushes,
        |p| matches!(p, Push::Message(m) if m.id == id && m.reactions.len() == 1),
    );

    // The same list again changes nothing, so nothing goes out.
    h.daemon
        .event("signal", list(vec![reaction("👍", "U1")], false))
        .await;
    assert!(
        !drain_pushes(&mut h.pushes)
            .iter()
            .any(|p| matches!(p, Push::Message(m) if m.id == id)),
        "unchanged reactions are not pushed"
    );

    // Our own reaction stays where the network did not say which one is ours.
    h.daemon
        .event("signal", list(vec![reaction("👍", ME)], false))
        .await;
    h.daemon
        .event("signal", list(vec![reaction("🎉", "U2")], true))
        .await;
    let mut pairs: Vec<(String, String)> = h
        .daemon
        .stored_msg(id)
        .await
        .reactions
        .into_iter()
        .map(|r| (r.emoji, r.sender_id))
        .collect();
    pairs.sort();
    assert_eq!(
        pairs,
        [
            ("🎉".to_owned(), "U2".to_owned()),
            ("👍".to_owned(), ME.to_owned())
        ],
        "the kept 👍 is ours, the one from U1 is gone"
    );

    // The daemon drops a list for an unknown message.
    let unknown = Event::Reactions {
        conv: "signal:+49".parse().unwrap(),
        message_id: "signal:+49:nope".into(),
        reactions: vec![reaction("👍", "U1")],
        keep_own: false,
    };
    h.daemon.event("signal", unknown).await;
    assert!(
        h.daemon
            .store
            .message("signal:+49:nope")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn the_placeholder_of_our_first_message_is_named_after_the_other_side() {
    let h = harness().await;
    let mine = fixtures::message("signal:+49:1", "signal:+49", 10, true, "hello");
    h.daemon.event("signal", Event::Message(mine)).await;
    let row = h.daemon.stored_row(&"signal:+49".parse().unwrap()).await;
    assert_eq!(row.title, "+49");
    assert_eq!(row.kind, ConvKind::Dm);
    assert_eq!(row.unread, 0, "our own message is not unread");
}

#[tokio::test]
async fn a_reaction_list_from_our_own_id_is_filed_under_me_and_a_repeated_identity_is_cheap() {
    let mut h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let id = "signal:+49:1";
    h.daemon
        .put_msg(&incoming(id, "signal:+49", 10, "hi"))
        .await;
    let identity = || Event::Identity {
        ids: vec!["own_aci".into()],
    };
    h.daemon.event("signal", identity()).await;
    while h.pushes.try_recv().is_ok() {}

    let react = |sender: &str, sender_id: &str| Reaction {
        emoji: "👍".into(),
        sender: sender.into(),
        sender_id: sender_id.into(),
        ts: 12,
    };
    let list = Event::Reactions {
        conv: "signal:+49".parse().unwrap(),
        message_id: id.into(),
        reactions: vec![react("Phone", "own_aci"), react("Alice", "alice-uuid")],
        keep_own: false,
    };
    h.daemon.event("signal", list).await;
    assert_eq!(
        h.daemon.stored_msg(id).await.reactions,
        [react(ME, ME), react("Alice", "alice-uuid")]
    );

    // The same ids on the next connection: remembered, nothing scanned, nothing pushed.
    while h.pushes.try_recv().is_ok() {}
    h.daemon.event("signal", identity()).await;
    assert!(drain_pushes(&mut h.pushes).is_empty());
    assert!(h.daemon.own_ids.read().await["signal"].contains("own_aci"));
}

#[tokio::test]
async fn a_refile_that_fails_later_still_touches_the_chats_that_it_changed() {
    use sqlx::Executor as _;
    let dir = tempfile::tempdir().unwrap();
    let (daemon, mut writer) = impatient_daemon(dir.path(), Duration::from_secs(1)).await;
    for conv in ["signal:+49", "signal:+50"] {
        daemon.put_conv(conv).await;
        let mut m = incoming(&format!("{conv}:1"), conv, 10, "hi");
        m.sender_id = "own_aci".into();
        daemon.put_msg(&m).await;
    }
    daemon.touched.lock().await.clear();
    // The refile of the first chat commits, the second fails, as a busy store can. A retry then
    // finds nothing to change in the first chat.
    writer
        .execute(
            "CREATE TRIGGER no_refile BEFORE UPDATE ON messages WHEN NEW.id = 'signal:+50:1'
             BEGIN SELECT RAISE(ABORT, 'test'); END",
        )
        .await
        .unwrap();
    daemon
        .on_identity("signal", vec!["own_aci".into()])
        .await
        .unwrap_err();
    assert!(daemon.stored_msg("signal:+49:1").await.from_me);
    assert!(!daemon.stored_msg("signal:+50:1").await.from_me);
    let conv: ConvId = "signal:+49".parse().unwrap();
    assert!(daemon.touched.lock().await.contains(&conv));
}

#[tokio::test]
async fn an_identity_without_stored_content_refiles_nothing() {
    let mut h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    h.daemon
        .put_msg(&incoming("signal:+49:1", "signal:+49", 10, "hi"))
        .await;
    while h.pushes.try_recv().is_ok() {}
    h.daemon
        .event(
            "signal",
            Event::Identity {
                ids: vec!["unused_id".into()],
            },
        )
        .await;
    assert!(drain_pushes(&mut h.pushes).is_empty());
    assert_eq!(
        h.daemon.store.own_ids("signal").await.unwrap(),
        ["unused_id"]
    );
    assert!(!h.daemon.stored_msg("signal:+49:1").await.from_me);
}

#[tokio::test]
async fn edits_and_deletes_from_another_sender_do_not_take_over_a_message() {
    let h = harness().await;
    let id = seed_thread(&h).await;
    h.daemon
        .handle(Request::MarkRead {
            conv: id.clone(),
            upto_ts: 30,
        })
        .await;
    let bob = |m: &mut Message| {
        m.from_me = false;
        m.sender = "Bob".into();
        m.sender_id = "bob-uuid".into();
    };
    // A group member edits Alice's message and ours: the daemon refuses both.
    for (message_id, body) in [("signal:+49:1", "alice 1"), ("signal:+49:4", "me")] {
        let mut edit = incoming(message_id, "signal:+49", 40, "spoofed");
        bob(&mut edit);
        edit.edited_at = Some(40);
        h.daemon.event("signal", Event::Message(edit)).await;
        let stored = h.daemon.stored_msg(message_id).await;
        assert_eq!((stored.body.as_str(), stored.edited_at), (body, None));
    }
    // Our own edit, rebuilt without a sender id (Telegram), goes through.
    let mut own = Message::own(
        id.clone(),
        "signal:+49:4".into(),
        500,
        "mine".into(),
        None,
        Vec::new(),
    );
    own.edited_at = Some(500);
    h.daemon.event("signal", Event::Message(own)).await;
    assert_eq!(h.daemon.stored_msg("signal:+49:4").await.body, "mine");
    // A delete of ours from someone else removes the content, but the row stays ours and read.
    let tomb = Message::tombstone(
        "signal:+49:4".into(),
        id.clone(),
        25,
        Author::of(false, "Bob", "bob-uuid"),
    );
    h.daemon.event("signal", Event::Message(tomb)).await;
    let stored = h.daemon.stored_msg("signal:+49:4").await;
    assert_eq!(stored.kind, MsgKind::Deleted);
    assert!(stored.from_me);
    assert_eq!(
        (stored.sender.as_str(), stored.sender_id.as_str()),
        (ME, ME)
    );
    assert_eq!(h.daemon.stored_row(&id).await.unread, 0);
}

#[tokio::test]
async fn every_text_of_a_message_a_reaction_and_a_vote_loses_control_and_bidi_characters() {
    let h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let mut m = poll_message("signal:+49:5", None);
    m.sender = "Alice\u{202D}".into();
    m.poll.as_mut().unwrap().options[0] = "yes\x1b[2J".into();
    let mut attachment = Attachment::new("a1".into(), "image/png");
    attachment.filename = Some("holiday\u{202E}gnp.exe".into());
    m.attachments.push(attachment);
    let bob = Author::of(false, "Bob\u{202D}", "bob-uuid");
    m.reactions.push(Reaction::new("👍\x07", bob, 41));
    h.daemon.event("signal", Event::Message(m)).await;
    let stored = h.daemon.stored_msg("signal:+49:5").await;
    assert_eq!(stored.sender, "Alice");
    assert_eq!(stored.poll.unwrap().options, ["yes[2J", "no", "later"]);
    assert_eq!(
        stored.attachments[0].filename.as_deref(),
        Some("holidaygnp.exe")
    );
    assert_eq!(
        (
            stored.reactions[0].emoji.as_str(),
            stored.reactions[0].sender.as_str()
        ),
        ("👍", "Bob")
    );

    let conv: ConvId = "signal:+49".parse().unwrap();
    let carol = Author::of(false, "Carol\x1b", "carol-uuid");
    h.daemon
        .event(
            "signal",
            Event::Reaction {
                conv: conv.clone(),
                message_id: "signal:+49:5".into(),
                reaction: Reaction::new("❤️", carol, 42),
                removed: false,
            },
        )
        .await;
    let dave = Author::of(false, "Dave\u{202E}", "dave-uuid");
    h.daemon
        .event(
            "signal",
            Event::PollVote {
                conv,
                message_id: "signal:+49:5".into(),
                vote: PollVote::new(dave, vec![1], 1, 43),
            },
        )
        .await;
    let stored = h.daemon.stored_msg("signal:+49:5").await;
    assert!(stored.reactions.iter().any(|r| r.sender == "Carol"));
    assert_eq!(stored.poll.unwrap().votes[0].sender, "Dave");
}

#[tokio::test]
async fn a_member_edits_and_deletes_their_own_message_and_a_refused_edit_logs_by_network() {
    let h = harness().await;
    let (_guard, logs) = capture_logs();
    for (account, conv) in [("whatsapp", "whatsapp:120@g.us"), ("signal", "signal:g:00")] {
        let id = format!("{conv}:1");
        h.daemon.put_conv(conv).await;
        let mut original = incoming(&id, conv, 10, "typo");
        original.sender = "Member".into();
        original.sender_id = "member-id".into();
        h.daemon
            .event(account, Event::Message(original.clone()))
            .await;
        let mut edit = original;
        edit.body = "fixed".into();
        edit.edited_at = Some(20);
        h.daemon.event(account, Event::Message(edit.clone())).await;
        assert_eq!(h.daemon.stored_msg(&id).await.body, "fixed", "{account}");
        // The same member under another id (on WhatsApp, a LID next to a phone number).
        edit.sender_id = "other-id".into();
        edit.body = "again".into();
        edit.edited_at = Some(30);
        h.daemon.event(account, Event::Message(edit)).await;
        assert_eq!(h.daemon.stored_msg(&id).await.body, "fixed", "{account}");
        let tomb = Message::tombstone(
            id.clone(),
            conv.parse().unwrap(),
            40,
            Author::of(false, "Member", "member-id"),
        );
        h.daemon.event(account, Event::Message(tomb)).await;
        let stored = h.daemon.stored_msg(&id).await;
        assert_eq!(
            (stored.kind, stored.sender_id.as_str()),
            (MsgKind::Deleted, "member-id")
        );
    }
    let levels: Vec<String> = logs
        .lines("refused an edit")
        .iter()
        .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
        .collect();
    assert_eq!(levels, ["INFO", "DEBUG"], "WhatsApp first, then Signal");
}
