//! Reactions, edits and deletes that the user sends.

use super::*;
use crate::model::{Member, Mention};

#[tokio::test]
async fn react_edit_and_delete_reach_the_adapter_with_their_fields() {
    for (request, expected_id, expected_what) in [
        (
            Request::React {
                message_id: "signal:+49:1".into(),
                emoji: "👍".into(),
                remove: false,
            },
            "signal:+49:1",
            "react 👍 remove=false by=alice-uuid",
        ),
        (
            Request::React {
                message_id: "signal:+49:4".into(),
                emoji: "❤️".into(),
                remove: true,
            },
            "signal:+49:4",
            "react ❤️ remove=true by=me",
        ),
        (
            Request::Edit {
                message_id: "signal:+49:4".into(),
                body: "better".into(),
            },
            "signal:+49:4",
            "edit better",
        ),
        (
            Request::Delete {
                message_id: "signal:+49:4".into(),
            },
            "signal:+49:4",
            "delete",
        ),
    ] {
        let Harness {
            daemon,
            commands,
            mut pushes,
            dir: _dir,
            ..
        } = harness().await;
        seed_thread_on(&daemon).await;
        let answerer = answer_action(commands, Ok(()));
        let r = daemon.handle(request).await;
        assert!(matches!(r, Response::Ok), "{expected_what}: {r:?}");
        let (conv, message_id, what) = answerer.await.unwrap();
        assert_eq!(conv, "signal:+49");
        assert_eq!(message_id, expected_id);
        assert_eq!(what, expected_what);
        assert!(
            matches!(
                pushes.try_recv(),
                Err(broadcast::error::TryRecvError::Empty)
            ),
            "the daemon does not update the store optimistically"
        );
        assert_eq!(daemon.stored_msg("signal:+49:4").await.body, "me");
    }
}

#[tokio::test]
async fn a_vote_reaches_the_adapter_numbered_above_our_stored_one() {
    for (own, expected_what) in [
        (None, "vote [2] count=1 by=alice-uuid"),
        (
            Some(PollVote::new(Author::Me, vec![0], 3, 41)),
            "vote [2] count=4 by=alice-uuid",
        ),
    ] {
        let Harness {
            daemon,
            commands,
            dir: _dir,
            ..
        } = harness().await;
        seed_thread_on(&daemon).await;
        daemon.put_msg(&poll_message("signal:+49:5", own)).await;
        let answerer = answer_action(commands, Ok(()));
        let r = daemon
            .handle(Request::Vote {
                message_id: "signal:+49:5".into(),
                options: vec![2],
            })
            .await;
        assert!(matches!(r, Response::Ok), "{expected_what}: {r:?}");
        let (conv, message_id, what) = answerer.await.unwrap();
        assert_eq!(conv, "signal:+49");
        assert_eq!(message_id, "signal:+49:5");
        assert_eq!(what, expected_what);
        assert!(
            daemon
                .stored_msg("signal:+49:5")
                .await
                .poll
                .unwrap()
                .own_vote()
                .is_none_or(|v| v.count == 3),
            "the daemon does not record the vote before the network accepts it"
        );
    }
}

#[tokio::test]
async fn a_vote_is_refused_for_closed_polls_bad_options_and_non_polls() {
    let mut h = harness().await;
    seed_thread_on(&h.daemon).await;
    h.daemon.put_msg(&poll_message("signal:+49:5", None)).await;
    let mut closed = poll_message("signal:+49:6", None);
    closed.poll.as_mut().unwrap().closed = true;
    h.daemon.put_msg(&closed).await;
    let vote = |id: &str, options: Vec<u32>| Request::Vote {
        message_id: format!("signal:+49:{id}"),
        options,
    };
    let cases = [
        (vote("1", vec![0]), "not a poll"),
        (vote("6", vec![0]), "closed"),
        (vote("5", vec![3]), "no such option"),
        (vote("5", vec![0, 1]), "one option"),
        (vote("99", vec![0]), "unknown message"),
    ];
    for (request, expected) in cases {
        let e = error(h.daemon.handle(request).await);
        assert!(e.contains(expected), "{e}");
    }
    no_command(&mut h.commands);
}

#[tokio::test]
async fn edit_delete_and_react_refuse_foreign_unknown_and_queued_messages() {
    let mut h = harness().await;
    seed_thread_on(&h.daemon).await;
    let cases: [(Request, &str); 7] = [
        (
            Request::Edit {
                message_id: "signal:+49:1".into(),
                body: "x".into(),
            },
            "not our message",
        ),
        (
            Request::Delete {
                message_id: "signal:+49:1".into(),
            },
            "not our message",
        ),
        (
            Request::Edit {
                message_id: "signal:+49:99".into(),
                body: "x".into(),
            },
            "unknown message",
        ),
        (
            Request::React {
                message_id: "signal:+49:99".into(),
                emoji: "x".into(),
                remove: false,
            },
            "unknown message",
        ),
        (
            Request::Edit {
                message_id: "signal:local:7".into(),
                body: "x".into(),
            },
            "still being sent",
        ),
        (
            // A local copy without its outbox row: the send finished before the delete.
            Request::Delete {
                message_id: "signal:local:7".into(),
            },
            "went out before the delete",
        ),
        (
            Request::React {
                message_id: "signal:local:7".into(),
                emoji: "👍".into(),
                remove: false,
            },
            "still being sent",
        ),
    ];
    for (request, expected) in cases {
        let e = error(h.daemon.handle(request).await);
        assert!(e.contains(expected), "{e}");
    }
    no_command(&mut h.commands);
}

#[tokio::test]
async fn adapter_errors_on_actions_are_reported() {
    let Harness {
        daemon,
        commands,
        dir: _dir,
        ..
    } = harness().await;
    seed_thread_on(&daemon).await;
    let answerer = answer_action(commands, Err(permanent(anyhow::anyhow!("not linked"))));
    let e = error(
        daemon
            .handle(Request::Delete {
                message_id: "signal:+49:4".into(),
            })
            .await,
    );
    assert!(e.contains("not linked"), "{e}");
    answerer.await.unwrap();
    // No adapter at all for the account.
    let h = harness_with(ReadReceipts::OnOpen, &[("telegram", Network::Telegram)]).await;
    h.daemon
        .put_row(&Conversation::new(
            "whatsapp:+1".parse().unwrap(),
            Network::Whatsapp,
            ConvKind::Dm,
            "Bob",
        ))
        .await;
    h.daemon
        .put_msg(&fixtures::message(
            "whatsapp:+1:1",
            "whatsapp:+1",
            1,
            true,
            "hi",
        ))
        .await;
    let e = error(
        h.daemon
            .handle(Request::React {
                message_id: "whatsapp:+1:1".into(),
                emoji: "x".into(),
                remove: false,
            })
            .await,
    );
    assert!(e.contains("no adapter"), "{e}");
}

#[tokio::test]
async fn a_message_action_the_network_never_answers_is_reported_as_transient() {
    let Harness {
        daemon,
        mut commands,
        dir: _dir,
        ..
    } = harness().await;
    seed_thread_on(&daemon).await;
    let request = {
        let daemon = Arc::clone(&daemon);
        tokio::spawn(async move {
            daemon
                .handle(Request::React {
                    message_id: "signal:+49:1".into(),
                    emoji: "👍".into(),
                    remove: false,
                })
                .await
        })
    };
    let Some(Command::React(_, reply)) = commands.recv().await else {
        panic!("expected a reaction");
    };
    tokio::time::pause();
    let r = request.await.unwrap();
    tokio::time::resume();
    drop(reply);
    assert!(
        matches!(&r, Response::Error(e) if e.contains("did not answer within")),
        "{r:?}"
    );
}

#[tokio::test]
async fn an_edit_names_the_stored_members_that_its_body_mentions() {
    let Harness {
        daemon,
        mut commands,
        dir: _dir,
        ..
    } = harness().await;
    seed_thread_on(&daemon).await;
    let mut group = conv("signal:+49");
    group.participants = vec![Member::new("member-id", "Kim Example")];
    daemon.put_row(&group).await;
    let adapter = tokio::spawn(async move {
        let Some(Command::Edit {
            body,
            mentions,
            reply,
            ..
        }) = commands.recv().await
        else {
            panic!("the adapter got no edit");
        };
        reply.send(Ok(())).unwrap();
        (body, mentions)
    });
    let r = daemon
        .handle(Request::Edit {
            message_id: "signal:+49:4".into(),
            body: "ask @Kim Example".into(),
        })
        .await;
    assert!(matches!(r, Response::Ok), "{r:?}");
    let (body, mentions) = adapter.await.unwrap();
    assert_eq!(body, "ask @Kim Example");
    assert_eq!(
        mentions,
        [Mention {
            at: 4,
            member: Member::new("member-id", "Kim Example"),
        }]
    );
}
