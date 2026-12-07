//! Whole-UI renders at many sizes, composer edits, the sidebar debounce, the bounded history
//! window and the timeline upserts.

use super::*;

#[test]
fn renders_everything_at_many_sizes_without_panicking() {
    let (_dir, mut app) = fixture();
    for focus in [Focus::Sidebar, Focus::Timeline, Focus::Composer] {
        app.focus = focus;
        for (w, h) in [
            (120u16, 40u16),
            (80, 24),
            (60, 16),
            (40, 10),
            (24, 6),
            (10, 3),
            (3, 1),
            (1, 1),
        ] {
            for cursor in [0usize, 2, 5] {
                app.timeline.cursor = cursor;
                app.timeline.top_line = None;
                let _ = render(&mut app, w, h);
            }
        }
    }
    app.cfg.icons = crate::config::Icons::Text;
    let s = render(&mut app, 80, 24);
    assert!(
        s.contains("signal  2 days ago"),
        "network names in text mode"
    );
    // The activity at 2023-11-14T22:13:20Z falls on the calendar day before this now.
    app.now = || timestamp("2023-11-15T23:00:00Z");
    assert!(render(&mut app, 80, 24).contains("signal  yesterday"));
    app.now = || timestamp("2023-11-16T22:13:00Z");
    app.cfg.icons = crate::config::Icons::Nerd;
    let s = render(&mut app, 80, 24);
    assert!(s.contains("\u{F0B79}"), "signal glyph in nerd mode");
    app.show_help = true;
    let s = render(&mut app, 80, 24);
    assert!(s.contains("schnattr keys"));
    let _ = render(&mut app, 8, 3);
    app.show_help = false;
    app.timeline.messages.clear();
    app.open = None;
    app.convs.clear();
    let s = render(&mut app, 80, 24);
    assert!(s.contains("no chat selected"));
}
#[test]
fn every_view_renders_at_every_small_size_and_help_fits_large_ones() {
    type View = (&'static str, fn(&mut App));
    let views: [View; 7] = [
        ("list", |app| app.focus = Focus::Sidebar),
        ("chat", |app| app.focus = Focus::Timeline),
        ("composer", |app| {
            app.focus = Focus::Composer;
            compose::insert(app, "a draft long enough to wrap in narrow terminals");
            app.composer.field.move_start();
            for _ in 0..5 {
                app.composer.field.move_right();
            }
        }),
        ("search", searching),
        ("search typing", |app| {
            searching(app);
            app.search.as_mut().unwrap().editing = true;
        }),
        ("finder", |app| {
            app.focus = Focus::Sidebar;
            press(app, "fal");
        }),
        ("help", |app| app.show_help = true),
    ];
    for (name, setup) in views {
        let (_dir, mut app) = fixture();
        setup(&mut app);
        for w in 1..=40 {
            for h in 1..=12 {
                app.timeline.top_line = None;
                let _ = render(&mut app, w, h);
            }
        }
        for (w, h) in [
            (80, 26),
            (81, 27),
            (100, 30),
            (120, 26),
            (80, 50),
            (300, 100),
        ] {
            let s = render(&mut app, w, h);
            if name == "help" {
                // The first and the last row of each column and the footer: nothing cut.
                for line in [
                    "Move",
                    "Messages",
                    "q ctrl+c   quit",
                    "↑ ↓ enter  pick and open",
                    "any key closes",
                ] {
                    assert!(s.contains(line), "{line} at {w}x{h}:\n{s}");
                }
            }
        }
    }
}
#[test]
fn content_taller_than_a_terminal_can_count_still_renders() {
    let (_dir, mut app) = fixture();
    let tall = "x\n".repeat(70_000);
    app.timeline.messages[0].body.clone_from(&tall);
    app.timeline.cursor = 0;
    let _ = render(&mut app, 80, 24);
    app.focus = Focus::Composer;
    compose::insert(&mut app, &tall);
    let _ = render(&mut app, 80, 24);
}
#[test]
fn shows_conversations_messages_and_marks() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    let s = render(&mut app, 120, 40);
    assert!(s.contains("Alice Example"), "sidebar title");
    assert!(s.contains("Family"), "group title");
    assert!(s.contains("hello there"), "message body");
    assert!(s.contains("invoice.pdf"), "attachment card");
    assert!(s.contains("(not downloaded)"));
    assert!(s.contains("❤️"), "reaction");
    assert!(s.contains("(edited)"));
    assert!(s.contains("message deleted"));
    assert!(s.contains("✗ failed"));
    assert!(s.contains("┃ Alice: hello there"), "reply quote");
    assert!(!s.contains("Nov 2023 ──"), "no day separators");
    assert!(
        s.contains("14 Nov 2023"),
        "dated timestamp for old messages"
    );
    assert!(s.contains('3'), "unread badge");
}
#[test]
fn search_and_composer_views_render() {
    let (_dir, mut app) = fixture();
    app.search = Some(Search {
        query: "hello".into(),
        results: app.timeline.messages.clone(),
        sel: 1,
        editing: false,
        asked: None,
        scope: SearchScope::All,
    });
    app.focus = Focus::Search;
    let s = render(&mut app, 100, 30);
    assert!(s.contains("❯ hello"), "the query in the omnibox: {s}");
    assert!(
        s.contains("all chats  ") && s.contains(" results  enter opens"),
        "{s}"
    );
    assert!(s.contains("Alice Example"));
    app.search.as_mut().unwrap().editing = true;
    let _ = render(&mut app, 100, 30);
    app.search = None;
    app.focus = Focus::Composer;
    app.composer.field.set_text("typing something".into());
    app.composer.reply_to = Some("m1".into());
    let s = render(&mut app, 100, 30);
    assert!(s.contains("typing something"));
    assert!(s.contains("replying to Alice"));
}
#[test]
fn selection_follows_the_open_conversation_across_sorts() {
    let (_dir, mut app) = fixture();
    assert_eq!(app.sidebar_items().len(), 3);
    app.convs[2].last_activity = 1_800_000_000_000;
    app.update_convs(|_| {});
    assert!(app.convs[0].title.starts_with("Very long"));
    assert_eq!(
        app.sidebar_sel, 1,
        "selection still points at the open conversation"
    );
    let newer = Message {
        ts: 1_900_000_000_000,
        id: "m7".into(),
        ..app.timeline.messages[0].clone()
    };
    app.timeline.cursor = app.timeline.messages.len() - 1;
    assert!(app.timeline.upsert_message(newer));
    assert_eq!(
        app.timeline.cursor,
        app.timeline.messages.len() - 1,
        "cursor sticks to the bottom"
    );
}
#[test]
fn composer_ctrl_w_cuts_whole_words_on_any_whitespace() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    // U+3000 (ideographic space) is three bytes: byte arithmetic cuts inside it.
    compose::insert(&mut app, "foo\u{3000}bär ");
    handle_key(&mut app, ctrl('w'));
    assert_eq!(app.composer.field.text(), "foo\u{3000}");
    handle_key(&mut app, ctrl('w'));
    assert_eq!(app.composer.field.text(), "");
    handle_key(&mut app, ctrl('w'));
    assert_eq!(app.composer.field.text(), "");
    assert_eq!(app.composer.field.cursor(), 0);
}
#[test]
fn composer_keys_follow_the_readline_map_of_the_text_field() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    compose::insert(&mut app, "one two\nthree");
    handle_key(&mut app, key(KeyCode::Up));
    assert_eq!(app.composer.field.cursor(), 5, "up moves one line");
    let alt = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
    handle_key(&mut app, alt('b'));
    assert_eq!(app.composer.field.cursor(), 4, "alt+b moves one word");
    handle_key(&mut app, ctrl('k'));
    assert_eq!(app.composer.field.text(), "one ", "ctrl+k cuts to the end");
    handle_key(&mut app, alt('x'));
    assert_eq!(app.composer.field.text(), "one x", "alt+letter types");
    handle_key(&mut app, ctrl('g'));
    assert!(app.composer.pending_editor);
}
#[test]
fn composer_edits_at_the_cursor_in_graphemes() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    compose::insert(&mut app, "ab 👨‍👩‍👧 cd");
    handle_key(&mut app, key(KeyCode::Left));
    handle_key(&mut app, key(KeyCode::Left));
    handle_key(&mut app, key(KeyCode::Left));
    assert_eq!(app.composer.field.cursor(), "ab 👨‍👩‍👧".chars().count());
    handle_key(&mut app, key(KeyCode::Backspace));
    assert_eq!(
        app.composer.field.text(),
        "ab  cd",
        "the family is one grapheme"
    );
    handle_key(&mut app, key(KeyCode::Char('X')));
    assert_eq!(app.composer.field.text(), "ab X cd");
    handle_key(&mut app, key(KeyCode::Home));
    handle_key(&mut app, key(KeyCode::Delete));
    assert_eq!(app.composer.field.text(), "b X cd");
    handle_key(&mut app, key(KeyCode::End));
    handle_key(&mut app, key(KeyCode::Right));
    assert_eq!(
        app.composer.field.cursor(),
        app.composer.field.text().chars().count(),
        "right stops at the end"
    );
    handle_key(&mut app, ctrl('w'));
    assert_eq!(app.composer.field.text(), "b X ");
    handle_key(&mut app, key(KeyCode::Home));
    handle_key(&mut app, key(KeyCode::Right));
    handle_key(&mut app, key(KeyCode::Right));
    handle_key(&mut app, ctrl('w'));
    assert_eq!(
        app.composer.field.text(),
        "X ",
        "ctrl+w only cuts before the cursor"
    );
    assert_eq!(app.composer.field.cursor(), 0);
    handle_key(&mut app, ctrl('u'));
    assert_eq!(
        (app.composer.field.text(), app.composer.field.cursor()),
        ("", 0)
    );
}
#[test]
fn sidebar_movement_debounces_the_open() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 0;
    handle_key(&mut app, key(KeyCode::Char('j')));
    assert_eq!(app.sidebar_sel, 1);
    assert!(app.pending_open.is_some());
    assert_eq!(
        app.open.as_ref().map(ToString::to_string).as_deref(),
        Some("signal:alice"),
        "nothing opens on the key itself"
    );
    let pressed = app.pending_open.unwrap();
    assert!(!actions::flush_pending_open(
        &mut app,
        pressed + Duration::from_millis(10)
    ));
    assert!(actions::flush_pending_open(
        &mut app,
        pressed + Duration::from_millis(100)
    ));
    assert!(app.pending_open.is_none());
    assert_eq!(
        app.open.as_ref().map(ToString::to_string).as_deref(),
        Some("imessage:chat1")
    );
    assert!(!actions::flush_pending_open(&mut app, Instant::now()));
    handle_key(&mut app, key(KeyCode::Char('G')));
    handle_key(&mut app, key(KeyCode::Enter));
    assert!(app.pending_open.is_none(), "enter opens right away");
    assert_eq!(app.focus, Focus::Timeline);
    assert_eq!(
        app.open.as_ref().map(ToString::to_string).as_deref(),
        Some("signal:g:abcd")
    );
}
#[test]
fn stale_history_pages_are_dropped_and_older_pages_deduplicated() {
    use crate::tui::{events::handle_msg, tasks::Msg};
    let (_dir, mut app) = fixture();
    let conv = app.open.clone().unwrap();
    let before = app.timeline.messages.len();
    app.timeline.open_generation = 2;
    app.timeline.loading_older = true;
    let page = vec![Message {
        id: "older".into(),
        ts: 1,
        ..app.timeline.messages[0].clone()
    }];
    handle_msg(
        &mut app,
        Msg::History {
            conv: conv.clone(),
            generation: 1,
            page: Page::Older,
            messages: page.clone(),
            more: true,
        },
    );
    assert_eq!(
        app.timeline.messages.len(),
        before,
        "page from an earlier open is ignored"
    );
    assert!(
        app.timeline.loading_older,
        "an ignored page does not touch the flag"
    );

    let mut with_dup = page;
    with_dup.push(app.timeline.messages[0].clone());
    handle_msg(
        &mut app,
        Msg::History {
            conv,
            generation: 2,
            page: Page::Older,
            messages: with_dup,
            more: true,
        },
    );
    assert!(!app.timeline.loading_older);
    assert_eq!(
        app.timeline.messages.len(),
        before + 1,
        "the duplicate is not prepended twice"
    );
    assert_eq!(app.timeline.messages[0].id, "older");
}
#[test]
fn reaction_emoji_show_in_emoji_style() {
    use crate::tui::{format::emoji_style, frame::display_width};
    assert_eq!(
        emoji_style("❤"),
        "❤️",
        "Telegram's heart becomes the red heart"
    );
    assert_eq!(emoji_style("❤️"), "❤️", "a selector is not added twice");
    assert_eq!(
        emoji_style("❤\u{FE0E}"),
        "❤\u{FE0E}",
        "an explicit text style stays"
    );
    assert_eq!(emoji_style("❤‍🔥"), "❤️‍🔥");
    assert_eq!(emoji_style("🤷‍♂"), "🤷‍♂️");
    assert_eq!(emoji_style("👍"), "👍");
    assert_eq!(display_width(&emoji_style("❤")), 2);
}
#[tokio::test]
async fn the_same_heart_takes_our_reaction_back_in_either_spelling() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    // Telegram spells our heart without U+FE0F. The quick pick 5 is ❤️ with it.
    app.timeline.messages[2]
        .reactions
        .push(Reaction::new("❤", crate::model::Author::Me, 1));
    app.focus = Focus::Timeline;
    app.timeline.cursor = 2;
    press(&mut app, "+5");
    fake.settle(&mut app).await;
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [Request::React { message_id, remove: true, .. }] if message_id == "m3"),
        "{reqs:?}"
    );
}
#[test]
fn loaded_messages_stay_bounded() {
    use crate::tui::app::MAX_LOADED_MESSAGES;
    let (_dir, mut app) = fixture();
    let template = app.timeline.messages[0].clone();
    app.timeline.messages.clear();
    app.timeline.cursor = 0;
    for i in 0..(MAX_LOADED_MESSAGES + 10) {
        app.timeline.upsert_message(Message {
            id: format!("bulk{i}"),
            ts: 1_700_000_000_000 + index_ts(i),
            ..template.clone()
        });
    }
    assert_eq!(app.timeline.messages.len(), MAX_LOADED_MESSAGES);
    assert_eq!(
        app.timeline.cursor,
        MAX_LOADED_MESSAGES - 1,
        "cursor still at the bottom"
    );
    assert!(
        !app.timeline.oldest_reached,
        "the dropped head can be paged in again"
    );
}
#[test]
fn a_trim_keeps_messages_of_one_timestamp_together() {
    use crate::tui::app::MAX_LOADED_MESSAGES as MAX;
    let (_dir, mut app) = fixture();
    let template = app.timeline.messages[0].clone();
    // Ten messages over the bound. Those in `run` share one timestamp.
    let window = |app: &mut App, run: std::ops::RangeInclusive<usize>| {
        app.timeline.messages = (0..MAX + 10)
            .map(|i| Message {
                id: format!("m{i}"),
                ts: index_ts(if run.contains(&i) { *run.start() } else { i }),
                ..template.clone()
            })
            .collect();
        app.timeline.oldest_reached = true;
        app.timeline.newest_reached = true;
    };
    let ids = |app: &App| {
        let first = app.timeline.messages.first().map(|m| m.id.clone());
        (
            app.timeline.messages.len(),
            first,
            app.timeline.messages.last().map(|m| m.id.clone()),
        )
    };
    // Cut from the oldest end: the run across the cut stays whole.
    window(&mut app, 5..=14);
    app.timeline.cursor = MAX;
    app.timeline.trim_messages();
    assert_eq!(
        ids(&app),
        (MAX + 5, Some("m5".into()), Some(format!("m{}", MAX + 9)))
    );
    assert_eq!(app.timeline.cursor, MAX - 5);
    assert!(!app.timeline.oldest_reached);
    // One run up to the cursor: nothing to cut.
    window(&mut app, 0..=20);
    app.timeline.cursor = MAX;
    app.timeline.trim_messages();
    assert_eq!(app.timeline.messages.len(), MAX + 10);
    assert!(app.timeline.oldest_reached);
    // Cut from the newest end, the same.
    window(&mut app, MAX - 3..=MAX + 4);
    app.timeline.cursor = 0;
    app.timeline.trim_messages();
    assert_eq!(
        ids(&app),
        (MAX + 5, Some("m0".into()), Some(format!("m{}", MAX + 4)))
    );
    assert!(!app.timeline.newest_reached);
    window(&mut app, MAX - 3..=MAX + 9);
    app.timeline.trim_messages();
    assert_eq!(app.timeline.messages.len(), MAX + 10);
    assert!(app.timeline.newest_reached);
}
#[test]
fn backspace_removes_a_whole_grapheme() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    compose::insert(&mut app, "ok 👨‍👩‍👧");
    handle_key(&mut app, key(KeyCode::Backspace));
    assert_eq!(app.composer.field.text(), "ok ");
}

#[test]
fn a_line_input_removes_a_whole_grapheme() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    press(&mut app, "fgo ❤️");
    let query = |app: &App| app.find.as_ref().unwrap().query.text().to_owned();
    handle_key(&mut app, key(KeyCode::Backspace));
    assert_eq!(query(&app), "go ");
    press(&mut app, "x");
    handle_key(&mut app, ctrl('w'));
    assert_eq!(query(&app), "go ");
    handle_key(&mut app, ctrl('w'));
    assert_eq!(query(&app), "");
}

// ---------------------------------------------------------------------------------------------
// App helpers

#[test]
fn upserts_insert_new_rows_and_keep_the_cursor_on_its_message() {
    let (_dir, mut app) = fixture();
    let n = app.convs.len();
    app.upsert_convs(vec![fixtures::conv("signal:new")]);
    assert_eq!(app.convs.len(), n + 1);

    app.timeline.cursor = 2;
    let early = Message {
        id: "early".into(),
        ts: 1,
        ..app.timeline.messages[0].clone()
    };
    // Older than the window while older pages exist: left for paging, so no gap opens.
    app.timeline.oldest_reached = false;
    assert!(!app.timeline.upsert_message(early.clone()), "stays out");
    assert_ne!(app.timeline.messages[0].id, "early");
    app.timeline.oldest_reached = true;
    assert!(app.timeline.upsert_message(early));
    assert_eq!(
        (app.timeline.messages[0].id.as_str(), app.timeline.cursor),
        ("early", 3)
    );

    let late = Message {
        id: "late".into(),
        ts: i64::MAX,
        ..app.timeline.messages[0].clone()
    };
    assert!(app.timeline.upsert_message(late));
    assert_eq!(
        app.timeline.cursor, 3,
        "a row below the cursor does not move it"
    );
}

#[test]
fn a_full_window_drops_the_newest_rows_when_reading_old_history() {
    use crate::tui::app::MAX_LOADED_MESSAGES;
    let (_dir, mut app) = fixture();
    let template = app.timeline.messages[0].clone();
    app.timeline.messages = (0..MAX_LOADED_MESSAGES)
        .map(|i| Message {
            id: format!("b{i}"),
            ts: 10 + index_ts(i),
            ..template.clone()
        })
        .collect();
    app.timeline.cursor = 0;
    app.timeline.oldest_reached = true;
    app.timeline.upsert_message(Message {
        id: "oldest".into(),
        ts: 1,
        ..template
    });
    assert_eq!(app.timeline.messages.len(), MAX_LOADED_MESSAGES);
    assert_eq!(app.timeline.messages[0].id, "oldest");
    assert_eq!(app.timeline.cursor, 1);
    assert!(app.timeline.oldest_reached, "the head stays");
}

#[test]
fn a_replaced_or_removed_message_loses_its_measured_height() {
    let (_dir, mut app) = fixture();
    let m = app.timeline.messages[0].clone();
    let day = jiff::civil::date(2026, 11, 28);
    assert_eq!(app.timeline.text_lines(&m, 40, day, || 3), 3);
    assert_eq!(app.timeline.text_lines(&m, 40, day, || 9), 3, "cached");
    // After midnight, the header of yesterday shows the date and can wrap.
    let next_day = jiff::civil::date(2026, 11, 29);
    assert_eq!(app.timeline.text_lines(&m, 40, next_day, || 4), 4);
    // The same length and width, a different header: the measure must run again.
    assert!(!app.timeline.upsert_message(m.clone()));
    assert_eq!(app.timeline.text_lines(&m, 40, next_day, || 5), 5);

    let open = app.open.clone().unwrap();
    let account = open.account.clone();
    daemon_push(
        &mut app,
        &account,
        Push::MessageRemoved {
            conv: open,
            message_id: m.id.clone(),
        },
    );
    assert!(!app.timeline.line_cache.contains_key(&m.id));
}

#[test]
fn line_counts_go_with_the_messages_that_leave_the_window() {
    let (_dir, mut app) = fixture();
    let count = crate::tui::app::MAX_LOADED_MESSAGES + 10;
    app.timeline.messages = (0..count)
        .map(|i| {
            let ts = i64::try_from(i).unwrap();
            fixtures::message(&format!("w{i}"), "signal:alice", ts, false, "text")
        })
        .collect();
    let messages = app.timeline.messages.clone();
    for m in &messages {
        app.timeline
            .text_lines(m, 40, jiff::civil::date(2026, 11, 28), || 1);
    }
    // The cursor at the newest end: the oldest ten go.
    app.timeline.cursor = count - 1;
    app.timeline.trim_messages();
    assert_eq!(
        app.timeline.line_cache.len(),
        crate::tui::app::MAX_LOADED_MESSAGES
    );
    assert!(!app.timeline.line_cache.contains_key("w9"));
    assert!(app.timeline.line_cache.contains_key("w10"));

    // The cursor at the oldest end: the newest ten go.
    let older: Vec<_> = (0..10)
        .map(|i| fixtures::message(&format!("o{i}"), "signal:alice", -10 + i, false, "x"))
        .collect();
    for m in &older {
        app.timeline
            .text_lines(m, 40, jiff::civil::date(2026, 11, 28), || 1);
    }
    let mut window = older;
    window.append(&mut app.timeline.messages);
    app.timeline.messages = window;
    app.timeline.cursor = 0;
    app.timeline.trim_messages();
    assert_eq!(
        app.timeline.line_cache.len(),
        crate::tui::app::MAX_LOADED_MESSAGES
    );
    assert!(app.timeline.line_cache.contains_key("o0"));
    let newest = format!("w{}", count - 1);
    assert!(!app.timeline.line_cache.contains_key(&newest));

    // A page that replaces the window keeps only its own counts.
    let page = app.timeline.messages[..3].to_vec();
    app.timeline.replace_page(page, true);
    let mut kept: Vec<_> = app.timeline.line_cache.keys().cloned().collect();
    kept.sort();
    assert_eq!(kept, ["o0", "o1", "o2"]);
}
