//! The dialog import and the background backfill.

use super::*;

/// A dialog with everything zeroed except the read markers and the mute deadline.
fn dialog(mute_until: Option<i32>) -> tl::enums::Dialog {
    use grammers_client::tl::{enums, types};
    enums::Dialog::Dialog(types::Dialog {
        pinned: false,
        unread_mark: false,
        view_forum_as_messages: false,
        peer: enums::Peer::User(types::PeerUser { user_id: 1 }),
        top_message: 9,
        read_inbox_max_id: 7,
        read_outbox_max_id: 8,
        unread_count: 0,
        unread_mentions_count: 0,
        unread_reactions_count: 0,
        unread_poll_votes_count: 0,
        notify_settings: notify(mute_until),
        pts: None,
        draft: None,
        folder_id: None,
        ttl_period: None,
    })
}

#[test]
fn dialog_info_reads_markers_and_mute_deadline() {
    let now = now_s();
    assert_eq!(dialog_info(&dialog(None)), (7, 8, Some(false)));
    assert_eq!(
        dialog_info(&dialog(Some(now - 60))).2,
        Some(false),
        "expired mute"
    );
    assert_eq!(dialog_info(&dialog(Some(now + 3600))).2, Some(true));
    assert_eq!(
        dialog_info(&dialog(Some(i32::MAX))).2,
        Some(true),
        "muted forever"
    );
    let folder = tl::types::DialogFolder {
        pinned: false,
        folder: tl::types::Folder {
            autofill_new_broadcasts: false,
            autofill_public_groups: false,
            autofill_new_correspondents: false,
            id: 1,
            title: "Archive".into(),
            photo: None,
        }
        .into(),
        peer: user_peer(1),
        top_message: 0,
        unread_muted_peers_count: 0,
        unread_unmuted_peers_count: 0,
        unread_muted_messages_count: 0,
        unread_unmuted_messages_count: 0,
    };
    assert_eq!(
        dialog_info(&folder.into()),
        (0, 0, None),
        "a folder reports no mute"
    );
}

struct Pages<T>(VecDeque<Page<T>>);

impl<T> Listing<T> for Pages<T> {
    fn next_item(&mut self) -> impl Future<Output = Result<Option<T>, InvocationError>> {
        std::future::ready(match self.0.pop_front() {
            Some(Page::Item(item)) => Ok(Some(item)),
            Some(Page::Fail) => Err(InvocationError::Dropped("test")),
            Some(Page::Flood(seconds)) => Err(flood(seconds)),
            Some(Page::Rpc(name)) => Err(rpc(name)),
            None => Ok(None),
        })
    }
}

fn pages<T>(items: impl IntoIterator<Item = Page<T>>) -> Pages<T> {
    Pages(items.into_iter().collect())
}

fn tg_dialog(peer: Peer, last_message: Option<GrammersMessage>) -> Dialog {
    Dialog {
        raw: dialog(None),
        peer,
        last_message,
    }
}

#[tokio::test(start_paused = true)]
async fn dialog_pages_are_retried_three_times_over_the_listing() {
    let (_st, client, _rx, _dir) = harness();
    let bea = tg_dialog(user(&client, named(CHAT, "Bea")), None);
    let mut listing = pages(vec![
        Page::Fail,
        Page::Fail,
        Page::Item(bea),
        Page::Fail,
        Page::Fail,
    ]);
    let mut failures = 0;
    assert!(
        next_dialog(&mut listing, &mut failures)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(failures, 2);
    assert!(
        next_dialog(&mut listing, &mut failures).await.is_err(),
        "the fourth failure ends the listing"
    );
    assert_eq!(failures, 3);
    assert!(
        next_dialog(&mut pages(Vec::<Page<Dialog>>::new()), &mut 0)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test(start_paused = true)]
async fn the_import_announces_dialogs_and_prunes_only_after_a_full_listing() {
    let (st, client, mut rx, _dir) = harness();
    let mut me = raw_user(ME);
    me.is_self = true;
    // One reading: a second boundary between the message and the assertion fails the test.
    let now = now_s();
    let listing = pages(vec![
        Page::Item(tg_dialog(
            user(&client, named(CHAT, "Bea")),
            Some(text(&client, 2, now, "new")),
        )),
        Page::Fail,
        Page::Item(tg_dialog(user(&client, me), None)),
        Page::Item(tg_dialog(
            chat_peer(&client, raw_chat(77, "Crew", 3)),
            Some(text(&client, 1, 1_000, "old")),
        )),
    ]);
    let left = CHANNEL;
    st.backfill.lock().unwrap().discovered(left, 1_000);
    st.import_from(&client, listing).await.unwrap();
    let stored = Backfill::load(&st.session.backfill_path());
    assert_eq!(stored, *st.backfill.lock().unwrap());
    assert!(
        stored.chats.contains_key(&CHAT) && !stored.chats.contains_key(&left),
        "a full listing drops the progress of a chat that we left: {stored:?}"
    );
    let events = drain_events(&mut rx);
    let titles: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Conversation(c) => Some((c.title.as_str(), c.last_activity)),
            _ => None,
        })
        .collect();
    assert_eq!(
        titles,
        [("Bea", i64::from(now) * 1000), ("Crew", 1_000_000)],
        "Saved Messages are dropped"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ConversationsComplete { ids } if ids.len() == 2)),
        "{events:?}"
    );
    assert!(
        matches!(events.last(), Some(Event::Log(l)) if l == "telegram: imported 0 messages from 2 chats"),
        "{events:?}"
    );

    st.backfill.lock().unwrap().discovered(left, 1_000);
    let broken = pages(vec![Page::Fail, Page::Fail, Page::Fail, Page::Fail]);
    st.import_from(&client, broken).await.unwrap();
    let events = drain_events(&mut rx);
    assert!(
        matches!(&events[..], [Event::Log(_)]),
        "an incomplete listing prunes nothing: {events:?}"
    );
    assert!(st.backfill.lock().unwrap().chats.contains_key(&left));
    st.import(&client).await.unwrap();
    assert!(matches!(&drain_events(&mut rx)[..], [Event::Log(_)]));
}

#[tokio::test]
async fn pages_are_oldest_first_and_keep_what_came_before_a_failure() {
    let (_st, client, _rx, _dir) = harness();
    let ids =
        |messages: &[GrammersMessage]| messages.iter().map(GrammersMessage::id).collect::<Vec<_>>();
    let listing = pages(vec![
        Page::Item(text(&client, 3, 3_000, "c")),
        Page::Item(text(&client, 2, 2_000, "b")),
        Page::Item(text(&client, 1, 1, "ancient")),
    ]);
    let all = page(listing).await;
    assert_eq!(ids(&all.messages), [1, 2, 3], "no age limit");
    assert!(all.error.is_none());
    let listing = pages(vec![Page::Item(text(&client, 3, 3_000, "c")), Page::Fail]);
    let cut = page(listing).await;
    assert_eq!(ids(&cut.messages), [3]);
    assert!(matches!(cut.error, Some(InvocationError::Dropped(_))));
}

#[tokio::test]
async fn imported_history_carries_read_state() {
    let (st, client, mut rx, _dir) = harness();
    let mut own = text(&client, 2, 2_000, "mine");
    raw_mut(&mut own).out = true;
    let history = [
        text(&client, 1, 1_000, "a"),
        own,
        text(&client, 3, 3_000, "c"),
        text(&client, 4, 4_000, ""),
    ];
    let conv = ConvId::new("telegram", "4711");
    let imported = st.import_history(&client, &conv, &history, 3, 2).await;
    assert_eq!(imported, 3, "the empty message is skipped");
    let events = drain_events(&mut rx);
    assert!(
        matches!(
            events.last(),
            Some(Event::Read {
                upto_ts: 3_000_000,
                ..
            })
        ),
        "{events:?}"
    );
    assert!(st.seen_of(CHAT, 2).unwrap().read_by_them);
    assert!(
        matches!(&events[2], Event::Message(m) if m.delivery == Delivery::Read),
        "{events:?}"
    );
    st.import_history(&client, &conv, &history[..1], 0, 0).await;
    assert!(
        !drain_events(&mut rx)
            .iter()
            .any(|e| matches!(e, Event::Read { .. })),
        "nothing read yet: the marker stays"
    );
}

/// The import reports the dialog's notify setting either way: unmuting on the phone must
/// reach the store as much as muting.
#[tokio::test(start_paused = true)]
async fn the_import_reports_the_dialogs_mute_either_way() {
    let (st, client, mut rx, _dir) = harness();
    for (mute_until, muted) in [(Some(i32::MAX), true), (None, false)] {
        let dialog = Dialog {
            raw: dialog(mute_until),
            peer: user(&client, named(CHAT, "Bea")),
            last_message: None,
        };
        st.import_dialog(&client, &dialog).await;
        let events = drain_events(&mut rx);
        assert!(
            matches!(&events[..], [Event::Conversation(c)] if c.network_muted == Some(muted)),
            "{events:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn an_old_dialog_is_imported_and_left_to_the_backfill() {
    let (st, client, mut rx, _dir) = harness();
    let mut news = raw_channel(456, "News");
    news.megagroup = true;
    news.photo = chat_photo(99);
    let peer = chat_peer(&client, news);
    let avatar = st.avatar_path(&peer).unwrap();
    std::fs::create_dir_all(avatar.parent().unwrap()).unwrap();
    std::fs::write(&avatar, b"jpg").unwrap();
    let old = tg_dialog(peer, None);
    assert_eq!(
        st.import_dialog(&client, &old).await,
        0,
        "offline: the page fails"
    );
    let events = drain_events(&mut rx);
    assert!(
        matches!(&events[..], [Event::Conversation(c)] if c.last_activity == 0 && c.participants_count.is_none() && c.avatar.as_ref() == Some(&avatar)),
        "{events:?}"
    );
    assert!(st.known.lock().unwrap().contains(&CHANNEL));
    let progress = st.backfill.lock().unwrap().chats[&CHANNEL];
    assert_eq!(
        (progress.oldest, progress.complete),
        (0, false),
        "a failed page is no proof of an empty chat"
    );
}

fn progress(oldest: i32, complete: bool, last_activity: i64) -> Progress {
    Progress {
        oldest,
        complete,
        last_activity,
        read_in: 5,
        read_out: 4,
        ..Progress::default()
    }
}

#[test]
fn gaps_come_from_the_import_and_from_channel_jumps() {
    let none = HashSet::new();
    let seen = |oldest, newest, complete| Progress {
        newest,
        ..progress(oldest, complete, 1_000)
    };
    let mut b = Backfill::default();
    b.imported(1, seen(41, 100, false));
    assert_eq!(
        b.chats[&1].gap, None,
        "the first import has nothing to compare"
    );
    // The next start: a full page that does not reach the newest message of the earlier run.
    b.imported(1, seen(300, 359, false));
    let gap = Gap {
        after: 100,
        before: 300,
    };
    assert_eq!((b.chats[&1].gap, b.chats[&1].newest), (Some(gap), 359));
    b.imported(1, seen(350, 400, false));
    assert_eq!(
        b.chats[&1].gap,
        Some(gap),
        "a page that reaches back adds nothing"
    );
    b.imported(2, seen(1, 10, true));
    b.imported(2, seen(500, 520, true));
    assert_eq!(b.chats[&2].gap, None, "a short page is the whole history");

    // A channel counts its own ids: a jump leaves a gap, and a second one widens it.
    b.imported(
        3,
        Progress {
            complete: true,
            ..seen(1, 50, true)
        },
    );
    b.arrived(3, 51);
    assert_eq!(b.chats[&3].gap, None);
    b.arrived(3, 300);
    b.arrived(3, 250);
    b.arrived(3, 400);
    let gap = Gap {
        after: 51,
        before: 400,
    };
    assert_eq!((b.chats[&3].gap, b.chats[&3].newest), (Some(gap), 400));
    b.arrived(99, 5);
    assert!(!b.chats.contains_key(&99), "an unknown chat stays unknown");

    // Gaps come first, before a more recent chat, also in a complete chat.
    b.imported(
        4,
        Progress {
            last_activity: 9_000,
            ..seen(0, 0, false)
        },
    );
    assert_eq!(b.next_chat(&none).unwrap().0, 1);
    assert_eq!(b.next_chat(&HashSet::from([1])).unwrap().0, 3);
    assert_eq!(b.remaining(), 3);

    // A full page shrinks the gap, a page from before a wider gap changes nothing, and a page
    // that reaches the floor closes it.
    b.gap_filled(3, gap, Some(300), BACKFILL_PAGE);
    let rest = Gap {
        after: 51,
        before: 300,
    };
    assert_eq!(b.chats[&3].gap, Some(rest));
    b.gap_filled(3, gap, Some(200), BACKFILL_PAGE);
    assert_eq!(
        b.chats[&3].gap,
        Some(rest),
        "a live jump widened the gap meanwhile"
    );
    b.gap_filled(3, rest, Some(20), BACKFILL_PAGE);
    assert_eq!(b.chats[&3].gap, None);
    b.gap_filled(
        1,
        Gap {
            after: 100,
            before: 300,
        },
        Some(250),
        3,
    );
    assert_eq!(b.chats[&1].gap, None, "a short page is the end of the gap");
    assert_eq!(b.next_chat(&none).unwrap().0, 4);
}

#[test]
fn a_backfill_file_without_gaps_still_loads() {
    let old = r#"{"chats":{"7":{"oldest":3,"complete":false,"last_activity":1,"read_in":0,"read_out":0}}}"#;
    let b: Backfill = serde_json::from_str(old).unwrap();
    assert_eq!((b.chats[&7].newest, b.chats[&7].gap), (0, None));
}

#[tokio::test(start_paused = true)]
async fn the_backfill_fills_a_gap_down_to_its_floor() {
    let (st, client, mut rx, _dir) = harness();
    know(&st, CHAT).await;
    let gap = Gap {
        after: 50,
        before: 300,
    };
    st.backfill.lock().unwrap().chats.insert(
        CHAT,
        Progress {
            gap: Some(gap),
            ..progress(1, true, 1_000)
        },
    );
    let full = i32::try_from(BACKFILL_PAGE).unwrap();
    let mut answers = VecDeque::from([
        pages(listed(&client, 299, full)),
        pages(listed(&client, 120, full)),
    ]);
    let mut offsets = Vec::new();
    st.backfill_pass(|_, offset| {
        offsets.push(offset);
        answers.pop_front().unwrap()
    })
    .await;
    assert_eq!(offsets, [300, 200]);
    let ids: Vec<i32> = drain_events(&mut rx)
        .iter()
        .filter_map(|e| match e {
            Event::Message(m) => m.id.rsplit(':').next()?.parse().ok(),
            _ => None,
        })
        .collect();
    let expected: Vec<i32> = (200..=299).chain(51..=120).collect();
    assert_eq!(ids, expected, "nothing at or below the floor of the gap");
    assert!(
        st.seen_of(CHAT, 120).is_some(),
        "deletes find a gap message"
    );
    assert!(st.seen_of(CHAT, 50).is_none());
    let stored = Backfill::load(&st.session.backfill_path());
    assert_eq!((stored.chats[&CHAT].gap, stored.remaining()), (None, 0));
}

#[test]
fn backfill_progress_resumes_newest_chats_first() {
    let mut b = Backfill::default();
    b.imported(1, progress(500, false, 1_000));
    b.imported(2, progress(0, true, 3_000));
    b.imported(3, progress(900, false, 2_000));
    b.discovered(4, 500);
    let none = HashSet::new();
    assert_eq!(
        b.next_chat(&none).map(|(chat, p)| (chat, p.oldest)),
        Some((3, 900)),
        "the most recent incomplete chat, continuing below its imported page"
    );
    assert_eq!(b.next_chat(&HashSet::from([3])).map(|(c, _)| c), Some(1));
    assert_eq!(b.remaining(), 3, "complete chats are skipped");

    assert!(!b.advanced(3, Some(800), BACKFILL_PAGE));
    assert_eq!(b.next_chat(&none).unwrap().1.oldest, 800, "the next offset");
    assert!(b.advanced(3, Some(790), 10), "a short page is the start");
    assert!(b.advanced(1, None, 0), "so is an empty one");
    assert!(
        !b.advanced(4, Some(50), BACKFILL_PAGE),
        "a live chat starts at the newest"
    );
    assert!(
        b.advanced(4, Some(50), BACKFILL_PAGE),
        "nothing older than before ends the chat instead of looping"
    );
    assert!(b.advanced(99, Some(1), 1), "an unknown chat counts as done");
    assert_eq!(b.next_chat(&none), None);
    assert_eq!(b.remaining(), 0);

    // The next run's import refreshes activity and read positions, never the progress.
    b.imported(
        3,
        Progress {
            read_in: 7,
            ..progress(2_000, false, 9_000)
        },
    );
    assert_eq!(
        b.chats[&3],
        Progress {
            read_in: 7,
            ..progress(790, true, 9_000)
        }
    );
    // A chat seen live before the import reached it takes the imported page as its start.
    b.discovered(5, 100);
    b.discovered(5, 999);
    assert_eq!(
        b.chats[&5].last_activity, 100,
        "discovering twice changes nothing"
    );
    b.imported(5, progress(70, false, 100));
    assert_eq!(b.chats[&5].oldest, 70);
}

#[test]
fn backfill_progress_persists_privately_next_to_the_session() {
    let (st, _rx, dir) = state();
    let path = st.session.backfill_path();
    assert_eq!(path, dir.path().join("telegram-backfill.json"));
    assert_eq!(Backfill::load(&path), Backfill::default(), "nothing yet");
    let mut b = Backfill::default();
    b.imported(CHANNEL, progress(42, false, 1_000));
    b.imported(CHAT, progress(0, true, 2_000));
    b.save(&path).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(Backfill::load(&path), b);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("\"-1000000000456\":{\"oldest\":42"), "{text}");
    let restarted = State::with_me(st.ctx.clone(), Arc::clone(&st.session), ME);
    assert_eq!(*restarted.backfill.lock().unwrap(), b, "a restart resumes");
    std::fs::write(&path, b"{broken").unwrap();
    assert_eq!(Backfill::load(&path), Backfill::default(), "starts over");
}

#[test]
fn flood_waits_are_honoured_and_network_failures_retried_a_few_times() {
    assert_eq!(flood_wait(Some(75)), Duration::from_secs(76));
    assert_eq!(flood_wait(None), Duration::from_secs(60));
    let mut pass = Pass::default();
    for _ in 0..5 {
        assert_eq!(pass.failed(CHAT, &flood(75)), Some(Duration::from_secs(76)));
    }
    assert_eq!(pass.failures, 0, "flood waits are no failures");
    for _ in 0..3 {
        assert_eq!(
            pass.failed(CHAT, &InvocationError::Dropped("test")),
            Some(NETWORK_PAUSE)
        );
    }
    let reset = InvocationError::Io(std::io::Error::other("reset"));
    assert_eq!(pass.failed(CHAT, &reset), None, "the fourth gives up");
    assert!(pass.skipped.contains(&CHAT));
    assert_eq!(pass.failures, 0);
    assert_eq!(pass.failed(CHANNEL, &rpc("CHAT_ADMIN_REQUIRED")), None);
    assert!(pass.skipped.contains(&CHANNEL), "left for the next pass");
}

#[tokio::test(start_paused = true)]
async fn the_backfill_forgets_a_chat_that_we_left() {
    let (st, _client, _rx, _dir) = harness();
    know(&st, CHAT).await;
    st.backfill
        .lock()
        .unwrap()
        .imported(CHAT, progress(500, false, 1_000));
    let pass = st
        .backfill_pass(|_, _| pages::<GrammersMessage>(vec![Page::Rpc("CHANNEL_PRIVATE")]))
        .await;
    assert_eq!(pass.pages, 0);
    assert!(st.backfill.lock().unwrap().chats.is_empty());
    let stored = Backfill::load(&st.session.backfill_path());
    assert!(stored.chats.is_empty(), "{stored:?}");
}

#[tokio::test(start_paused = true)]
async fn the_backfill_walks_chats_back_to_their_first_message() {
    let (st, client, mut rx, _dir) = harness();
    know(&st, CHAT).await;
    {
        let mut backfill = st.backfill.lock().unwrap();
        backfill.imported(
            CHAT,
            Progress {
                read_in: 150,
                read_out: 0,
                ..progress(201, false, 2_000)
            },
        );
        backfill.imported(77, progress(0, true, 9_000));
        backfill.discovered(88, 5_000);
    }
    let full = i32::try_from(BACKFILL_PAGE).unwrap();
    let mut last = listed(&client, 100, 40);
    last[39] = Page::Item(with_media(text(&client, 61, 61, ""), photo_media(1_000)));
    let mut answers = VecDeque::from([
        pages(vec![Page::Flood(5)]),
        pages(listed(&client, 200, full)),
        pages(last),
    ]);
    let mut offsets = Vec::new();
    let start = tokio::time::Instant::now();
    let pass = st
        .backfill_pass(|_, offset| {
            offsets.push(offset);
            answers.pop_front().unwrap()
        })
        .await;
    assert_eq!(
        offsets,
        [201, 201, 101],
        "after the flood wait, the same page again"
    );
    assert!(
        start.elapsed() >= Duration::from_secs(6 + 3),
        "flood wait and pacing"
    );
    assert_eq!((pass.pages, pass.messages, pass.completed), (2, 140, 1));
    assert!(
        pass.skipped.contains(&88),
        "an unknown peer waits for the next pass"
    );

    let events = drain_events(&mut rx);
    let ids: Vec<i32> = events
        .iter()
        .filter_map(|e| match e {
            Event::Message(m) => m.id.rsplit(':').next()?.parse().ok(),
            _ => None,
        })
        .collect();
    let expected: Vec<i32> = (101..=200).chain(61..=100).collect();
    assert_eq!(ids, expected, "each page oldest first");
    let reads: Vec<i64> = events
        .iter()
        .filter_map(|e| match e {
            Event::Read { upto_ts, .. } => Some(*upto_ts),
            _ => None,
        })
        .collect();
    assert_eq!(
        reads,
        [150_000, 100_000],
        "the daemon keeps the higher marker"
    );
    let photo = events
        .iter()
        .find_map(|e| match e {
            Event::Message(m) if m.id == "telegram:4711:61" => Some(m),
            _ => None,
        })
        .unwrap();
    assert!(
        photo.attachments[0].local_path.is_none(),
        "old media is fetched on demand"
    );
    assert!(!photo.from_me && photo.delivery == Delivery::Delivered);

    let stored = Backfill::load(&st.session.backfill_path());
    assert_eq!(stored, *st.backfill.lock().unwrap());
    assert_eq!(
        (stored.chats[&CHAT].oldest, stored.chats[&CHAT].complete),
        (61, true)
    );
    assert_eq!(stored.remaining(), 1, "only the unknown chat is left");
}

#[tokio::test]
async fn imported_and_live_messages_bring_their_reactions() {
    let (st, client, mut rx, _dir) = harness();
    st.names.remember("12", "Cy");
    let mut m = text(&client, 3, 3_000, "hi");
    raw_mut(&mut m).reactions = Some(
        reactions(
            vec![counted("👍", 1, false), counted("❤️", 1, true)],
            Some(vec![reacted(12, "👍")]),
        )
        .into(),
    );
    let conv = ConvId::new("telegram", "4711");
    st.import_history(&client, &conv, std::slice::from_ref(&m), 0, 0)
        .await;
    let events = drain_events(&mut rx);
    assert!(
        matches!(
            &events[..],
            [Event::Message(msg), Event::Reactions { message_id, reactions, keep_own: false, .. }]
                if msg.id == *message_id && shown(reactions) == ["👍 Cy 12", "❤️ me me"]
                    && reactions[1].ts == 3_000_000
        ),
        "{events:?}"
    );

    st.emit_message(&client, &m, true, false).await;
    let events = drain_events(&mut rx);
    assert!(
        matches!(
            &events[..],
            [.., Event::Message(_), Event::Reactions { .. }]
        ),
        "{events:?}"
    );
    let plain = text(&client, 4, 3_000, "plain");
    st.emit_message(&client, &plain, true, false).await;
    let events = drain_events(&mut rx);
    assert!(
        matches!(&events[..], [Event::Message(_)]),
        "a new message has no reactions to replace: {events:?}"
    );
    // For a stored one (edit, start-up import), an empty list replaces them: a removal made
    // offline.
    st.emit_message(&client, &plain, true, true).await;
    let events = drain_events(&mut rx);
    assert!(
        matches!(&events[..], [Event::Message(_), Event::Reactions { reactions, keep_own: false, .. }]
            if reactions.is_empty()),
        "{events:?}"
    );
    // Backfill pages are new rows: no empty replace there.
    st.emit_reactions(&plain, false).await;
    assert!(drain_events(&mut rx).is_empty());
}
