//! Questions, search, selection, sticky errors, the mouse on messages and results, and the
//! command line.

use super::*;

// ---------------------------------------------------------------------------------------------
// Questions, search, selection, sticky errors, mouse on messages and results

#[test]
fn opening_a_chat_from_a_notification_cancels_a_pending_question() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    command(&mut app, "block");
    assert!(matches!(app.status.asks(), Some(&Ask::Block(_))));
    let id = app.convs[0].id.clone();
    actions::open_chat(&mut app, &id);
    assert!(app.status.question.is_none());
    assert_eq!(app.status.text, "block cancelled");
}

#[test]
fn a_click_or_wheel_cancels_a_pending_question() {
    let (_dir, mut app) = fixture();
    render(&mut app, 100, 30);
    let list = app.hits.list;
    app.focus = Focus::Timeline;
    app.timeline.cursor = 1;
    command(&mut app, "delete");
    assert!(matches!(app.status.asks(), Some(&Ask::DeleteMessage(_))));
    mouse(&mut app, MouseEventKind::ScrollUp, (list.x + 3, list.y + 2));
    assert!(app.status.question.is_none(), "the wheel answers no");
    assert_eq!(app.status.text, "delete cancelled");

    app.focus = Focus::Sidebar;
    command(&mut app, "block");
    assert!(matches!(app.status.asks(), Some(&Ask::Block(_))));
    mouse(&mut app, LEFT, (list.x + 3, list.y + 2));
    assert!(app.status.question.is_none(), "the click answers no");
    assert_eq!(app.status.text, "block cancelled");
    command(&mut app, "block");
    assert_eq!(
        app.status.asks(),
        Some(&Ask::Block(conv("imessage:chat1"))),
        "a new question for the clicked chat, not the old one"
    );
}

#[test]
fn the_mouse_and_a_search_do_not_fight() {
    let (_dir, mut app) = fixture();
    searching(&mut app);
    render(&mut app, 100, 30);
    let (list, main, results) = (app.hits.list, app.hits.main, app.hits.results);
    // The wheel over the chat list leaves it alone while the results are shown ...
    mouse(
        &mut app,
        MouseEventKind::ScrollDown,
        (list.x + 3, list.y + 1),
    );
    assert_eq!((app.sidebar_sel, app.pending_open), (0, None));
    // ... and moves the results instead, bounded at both ends.
    for _ in 0..3 {
        mouse(
            &mut app,
            MouseEventKind::ScrollDown,
            (main.x + 5, main.y + 5),
        );
    }
    assert_eq!(app.search.as_ref().map(|s| s.sel), Some(1));
    mouse(&mut app, MouseEventKind::ScrollUp, (main.x + 5, main.y + 5));
    assert_eq!(app.search.as_ref().map(|s| s.sel), Some(0));
    // A click on a hit jumps to it, like enter.
    mouse(&mut app, LEFT, (results.x + 3, results.y + 1));
    assert!(app.search.is_none());
    assert_eq!(app.open, Some(conv("imessage:chat1")));
    assert_eq!(app.focus, Focus::Timeline);

    // A click on a chat or a tab closes the search first.
    searching(&mut app);
    render(&mut app, 100, 30);
    mouse(&mut app, LEFT, (list.x + 3, list.y));
    assert!(app.search.is_none());
    assert_eq!(app.open, Some(conv("signal:alice")));
    searching(&mut app);
    render(&mut app, 100, 30);
    let r = tab_rect(&app, Some(Network::Signal));
    mouse(&mut app, LEFT, (r.x + 1, r.y));
    assert!(app.search.is_none());
    assert_eq!(app.tab, Some(Network::Signal));
}

#[test]
fn a_click_on_a_message_selects_it() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    render(&mut app, 100, 40);
    let &(rect, idx) = app
        .hits
        .messages
        .iter()
        .find(|(_, idx)| *idx == 2)
        .expect("message 2 on screen");
    mouse(&mut app, LEFT, (rect.x + 2, rect.y));
    assert_eq!(
        (app.timeline.cursor, idx, app.focus),
        (2, 2, Focus::Timeline)
    );
    // Between messages and outside: only the focus moves, the cursor stays.
    let main = app.hits.main;
    mouse(&mut app, LEFT, (main.x + 1, main.y));
    assert_eq!(app.timeline.cursor, 2);
}

#[test]
fn a_removed_chat_keeps_a_search_focused_and_opens_the_next() {
    let (_dir, mut app) = fixture();
    searching(&mut app);
    daemon_push(
        &mut app,
        "signal",
        Push::ConversationRemoved {
            conv: conv("signal:alice"),
        },
    );
    assert_eq!(app.open, None);
    assert_eq!(app.focus, Focus::Search, "the search keeps the focus");
    assert!(
        app.pending_open.is_some(),
        "the chat now selected opens next"
    );
    assert!(actions::flush_pending_open(
        &mut app,
        Instant::now() + Duration::from_secs(1)
    ));
    assert_eq!(
        app.open.as_ref(),
        Some(&app.sidebar_items()[app.sidebar_sel].id)
    );
}

#[test]
fn the_selection_follows_its_chat_through_resorts_and_reloads() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    app.open = None;
    app.sidebar_sel = 2;
    let selected = app.sidebar_items()[2].id.clone();
    // Another chat gets newer: the list re-sorts, the highlight stays on its chat.
    let mut family = app.convs[1].clone();
    family.last_activity += 10_000;
    daemon_push(&mut app, "imessage", Push::Conversation(family));
    assert_eq!(app.selected_conv().map(|c| c.id.clone()), Some(selected));

    // A reload with fewer chats clamps the selection into the list.
    app.sidebar_sel = 2;
    let fewer = vec![app.convs[0].clone()];
    handle_msg(&mut app, Msg::Conversations(fewer));
    assert_eq!(app.sidebar_sel, 0);
    assert!(app.selected_conv().is_some());
}

#[test]
fn errors_stay_until_dismissed_and_notices_restart_their_time() {
    use crate::tui::actions::{STATUS_SHOWN_FOR, expire_status};
    let (_dir, mut app) = fixture();
    let t0 = Instant::now();
    handle_msg(&mut app, Msg::Error("mark all read failed: boom".into()));
    assert!(!expire_status(&mut app, t0));
    assert!(!expire_status(&mut app, t0 + STATUS_SHOWN_FOR * 10));
    assert_eq!(app.status.text, "mark all read failed: boom");
    // The next status line replaces it and expires normally.
    handle_msg(&mut app, Msg::Status("Queued".into()));
    assert!(!expire_status(&mut app, t0));
    // The same notice again starts its time anew.
    handle_msg(&mut app, Msg::Status("Queued".into()));
    assert!(!expire_status(&mut app, t0 + STATUS_SHOWN_FOR / 2));
    assert!(!expire_status(&mut app, t0 + STATUS_SHOWN_FOR));
    assert!(expire_status(&mut app, t0 + STATUS_SHOWN_FOR * 2));

    // Login hints are alerts too. Esc in the list dismisses them.
    daemon_push(&mut app, "telegram", Push::LoginRequired);
    assert!(!expire_status(&mut app, t0 + STATUS_SHOWN_FOR * 99));
    app.focus = Focus::Sidebar;
    handle_key(&mut app, key(KeyCode::Esc));
    assert_eq!(app.status.text, "");
}

#[test]
fn alerts_arriving_together_share_the_line_and_esc_dismisses_them_one_by_one() {
    use crate::tui::{
        actions::{STATUS_SHOWN_FOR, expire_status},
        app::MAX_ALERTS,
    };
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    // First start: every account's trouble arrives at once, none hides another.
    daemon_push(&mut app, "signal", Push::LoginRequired);
    daemon_push(
        &mut app,
        "imessage",
        Push::State(ConnState::Error("no Full Disk Access".into())),
    );
    assert_eq!(
        app.status.text,
        "signal: not linked, run `schnattr login signal` · imessage: no Full Disk Access"
    );
    assert!(!expire_status(
        &mut app,
        Instant::now() + STATUS_SHOWN_FOR * 9
    ));
    // The same alert again (a reconnect) is not repeated.
    daemon_push(&mut app, "signal", Push::LoginRequired);
    assert_eq!(app.status.alerts.len(), 2);
    assert_eq!(
        app.status.alerts[1], "signal: not linked, run `schnattr login signal`",
        "repeated: newest last"
    );
    // Narrow terminals cut the line, never panic.
    for w in [8u16, 20, 40, 60] {
        render(&mut app, w, 12);
    }
    let narrow = render(&mut app, 40, 12);
    assert!(narrow.contains("imessage: n"), "{narrow}");
    assert!(!narrow.contains("not linked"), "{narrow}");

    handle_key(&mut app, key(KeyCode::Esc));
    assert_eq!(
        app.status.text,
        "signal: not linked, run `schnattr login signal`"
    );
    handle_key(&mut app, key(KeyCode::Esc));
    assert_eq!(app.status.text, "");
    assert!(app.status.alerts.is_empty());

    // A notice in between replaces the line. A later alert starts a new line, not a reunion.
    app.status.alert("one");
    app.status.notice("Queued");
    app.status.alert("two");
    assert_eq!(app.status.text, "two");
    // The line stays short: the oldest alerts give way.
    for i in 0..10 {
        app.status.alert(format!("alert {i}"));
    }
    assert_eq!(app.status.alerts.len(), MAX_ALERTS);
    assert_eq!(app.status.text, "alert 6 · alert 7 · alert 8 · alert 9");
}

// ---------------------------------------------------------------------------------------------
// The command line

/// The line as typed and the names Tab listed.
fn command_line(app: &App) -> Option<(&str, Vec<&'static str>)> {
    app.command
        .as_ref()
        .map(|c| (c.field.text(), c.candidates.clone()))
}

#[test]
fn colon_opens_the_command_line_in_the_list_and_the_chat_and_esc_closes_it() {
    let (_dir, mut app) = fixture();
    app.status.notice("Queued");
    for focus in [Focus::Sidebar, Focus::Timeline] {
        app.focus = focus;
        press(&mut app, ":pi");
        assert_eq!(command_line(&app), Some(("pi", vec![])));
        assert_eq!(app.focus, focus, "the focus stays where `:` was pressed");
        assert_eq!(app.status.text, "Queued", "the status text waits behind it");
        handle_key(&mut app, key(KeyCode::Esc));
        assert!(app.command.is_none());
        assert_eq!(app.status.text, "Queued", "and comes back");
    }
    // Backspace on an empty line closes it too. ctrl+u and ctrl+w edit it.
    press(&mut app, ":pin");
    handle_key(&mut app, ctrl('u'));
    assert_eq!(command_line(&app), Some(("", vec![])));
    press(&mut app, "pin");
    handle_key(&mut app, ctrl('w'));
    assert_eq!(command_line(&app), Some(("", vec![])));
    press(&mut app, "x");
    handle_key(&mut app, key(KeyCode::Backspace));
    assert_eq!(command_line(&app), Some(("", vec![])));
    handle_key(&mut app, key(KeyCode::Backspace));
    assert!(app.command.is_none());
    // Not from the composer, find or search: `:` is text there.
    app.focus = Focus::Composer;
    press(&mut app, ":");
    assert!(app.command.is_none());
    assert_eq!(app.composer.field.text(), ":");
    app.focus = Focus::Sidebar;
    press(&mut app, "f:");
    assert!(app.command.is_none());
    assert_eq!(app.find.as_ref().unwrap().query.text(), ":");
}

#[test]
fn the_command_line_takes_the_bottom_row_and_the_cursor() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    app.status.notice("Queued");
    press(&mut app, ":re");
    handle_key(&mut app, key(KeyCode::Tab));
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
    let s = render(&mut app, 100, 30);
    let lines: Vec<&str> = s.lines().collect();
    let input = lines[29];
    assert!(input.starts_with("❯ :re"), "{input}");
    assert!(lines[28].contains(" COMMAND "), "{}", lines[28]);
    assert!(
        lines[28].contains(" Queued  read-all  reload "),
        "the notice that the omnibox cannot show, as a group of its own, then the candidates: {}",
        lines[28]
    );
    assert_eq!(
        terminal.get_cursor_position().unwrap(),
        ratatui::layout::Position::new(5, 29),
        "after the text"
    );
    insta::assert_snapshot!(s);
    // Esc gives the omnibox back to the notice.
    handle_key(&mut app, key(KeyCode::Esc));
    let s = render(&mut app, 100, 30);
    assert!(s.lines().nth(29).unwrap().starts_with("Queued"), "{s}");
    assert!(!s.lines().nth(28).unwrap().contains("Queued"), "{s}");
    // A text wider than the line keeps its end, where the cursor is.
    press(&mut app, ":");
    press(&mut app, &"abcdefghij".repeat(12));
    terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
    let s = render(&mut app, 100, 30);
    let input = s.lines().nth(29).unwrap();
    assert!(
        input.starts_with("❯ ") && input.trim_end().ends_with("abcdefghij"),
        "{input}"
    );
    assert!(!input.contains(':'), "the start is scrolled away");
    assert_eq!(
        terminal.get_cursor_position().unwrap(),
        ratatui::layout::Position::new(98, 29)
    );
}

#[test]
fn the_arrows_move_the_cursor_on_the_command_line() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    press(&mut app, ":rload");
    for _ in 0..4 {
        handle_key(&mut app, key(KeyCode::Left));
    }
    press(&mut app, "e");
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
    assert_eq!(
        terminal.get_cursor_position().unwrap(),
        ratatui::layout::Position::new(5, 29),
        "on the `l` after `❯ :re`"
    );
    handle_key(&mut app, key(KeyCode::Right));
    handle_key(&mut app, key(KeyCode::End));
    assert_eq!(
        app.command
            .as_ref()
            .map(|c| (c.field.text(), c.field.cursor())),
        Some(("reload", 6))
    );
}

#[test]
fn delete_and_block_with_nothing_selected_say_so() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    app.timeline.messages.clear();
    command(&mut app, "delete");
    assert_eq!(app.status.text, "Nothing selected");
    app.focus = Focus::Sidebar;
    app.update_convs(Vec::clear);
    for text in ["delete", "block", "delete!"] {
        app.status.text.clear();
        command(&mut app, text);
        assert_eq!(app.status.text, "Nothing selected", "{text}");
        assert!(app.status.question.is_none());
    }
}

#[test]
fn logout_with_nothing_selected_says_so() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    app.update_convs(Vec::clear);
    command(&mut app, "logout");
    assert_eq!(app.status.text, "Nothing selected");
    assert!(app.status.question.is_none());
}

#[tokio::test]
async fn enter_runs_the_command_as_its_key_would() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 1;
    let target = app.selected_id().unwrap();
    command(&mut app, "pin");
    assert!(app.command.is_none(), "enter closes the line");
    assert_eq!(fake.settle(&mut app).await, 1);
    assert_eq!(app.status.text, "pinned");
    command(&mut app, " mute ");
    fake.settle(&mut app).await;
    let reqs = fake.requests();
    assert!(
        matches!(
            &reqs[..],
            [
                Request::SetPinned { conv: a, pinned: true },
                Request::SetMuted { conv: b, muted: true }
            ] if *a == target && *b == target
        ),
        "{reqs:?}"
    );
    command(&mut app, "list");
    assert_eq!(
        app.status.text, "unknown command: list",
        "ctrl+b hides the list, so no command does"
    );
    command(&mut app, "reload");
    assert_eq!(app.status.text, "Reloading…");
    command(&mut app, "");
    assert_eq!(app.status.text, "Reloading…", "a blank line only closes");
}

#[tokio::test]
async fn delete_and_block_ask_in_the_line_and_y_confirms() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::DeleteConversation { .. } => Ok(Response::ConversationDeleted {
            network: NetworkDelete::Done,
        }),
        _ => Ok(Response::Ok),
    });
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 0;
    let first = app.sidebar_items()[0].clone();
    command(&mut app, "delete");
    assert_eq!(
        app.status.asks(),
        Some(&Ask::DeleteConversation(first.id.clone()))
    );
    assert_eq!(app.status.text, format!("delete {} for you?", first.title));
    press(&mut app, "j");
    assert!(app.status.question.is_none(), "only `y` confirms");
    assert_eq!(app.status.text, "delete cancelled");
    assert_eq!(app.sidebar_sel, 1, "the cancelling key still does its job");
    assert!(fake.requests().is_empty());
    app.sidebar_sel = 0;
    command(&mut app, "delete");
    press(&mut app, "y");
    assert!(app.status.question.is_none());
    assert_eq!(fake.settle(&mut app).await, 1);
    assert_eq!(app.status.text, "Chat deleted, here and on signal");

    command(&mut app, "block");
    assert_eq!(app.status.asks(), Some(&Ask::Block(first.id.clone())));
    assert_eq!(
        app.status.text,
        format!("report {} as spam, block and delete it?", first.title)
    );
    press(&mut app, "y");
    fake.settle(&mut app).await;

    // In the chat, `:delete` is the selected own message.
    app.focus = Focus::Timeline;
    app.timeline.cursor = 0;
    command(&mut app, "delete");
    assert_eq!(app.status.text, "Only your own messages can be deleted");
    app.timeline.cursor = 1;
    command(&mut app, "delete");
    assert_eq!(app.status.asks(), Some(&Ask::DeleteMessage("m2".into())));
    assert_eq!(app.status.text, "delete for everyone?");
    press(&mut app, "y");
    fake.settle(&mut app).await;
    let reqs = fake.requests();
    assert!(
        matches!(
            &reqs[..],
            [
                Request::DeleteConversation { conv: a },
                Request::Block { conv: b },
                Request::Delete { message_id }
            ] if *a == first.id && *b == first.id && message_id == "m2"
        ),
        "{reqs:?}"
    );
    // `:block` blocks the selected chat of the list, so it needs the list.
    command(&mut app, "block");
    assert!(app.status.question.is_none());
    assert_eq!(app.status.text, ":block needs the chat list");
}

#[tokio::test]
async fn a_bang_runs_delete_and_block_at_once() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::DeleteConversation { .. } => Ok(Response::ConversationDeleted {
            network: NetworkDelete::Done,
        }),
        _ => Ok(Response::Ok),
    });
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 0;
    let first = app.sidebar_items()[0].id.clone();
    command(&mut app, "delete!");
    assert!(app.status.question.is_none());
    assert_eq!(fake.settle(&mut app).await, 1);
    assert_eq!(app.status.text, "Chat deleted, here and on signal");
    command(&mut app, "block!");
    assert!(app.status.question.is_none());
    fake.settle(&mut app).await;
    app.focus = Focus::Timeline;
    app.timeline.cursor = 1;
    command(&mut app, "delete!");
    assert!(app.status.question.is_none());
    fake.settle(&mut app).await;
    let reqs = fake.requests();
    assert!(
        matches!(
            &reqs[..],
            [
                Request::DeleteConversation { conv: a },
                Request::Block { conv: b },
                Request::Delete { message_id }
            ] if *a == first && *b == first && message_id == "m2"
        ),
        "{reqs:?}"
    );
    // The bang belongs to the commands that ask.
    command(&mut app, "pin!");
    assert_eq!(app.status.text, "no ! for :pin");
    assert_eq!(fake.requests().len(), 3);
}

#[test]
fn tab_completes_the_command_and_lists_the_candidates() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    press(&mut app, ":p");
    handle_key(&mut app, key(KeyCode::Tab));
    assert_eq!(command_line(&app), Some(("pin", vec![])));
    handle_key(&mut app, key(KeyCode::Esc));
    press(&mut app, ":r");
    handle_key(&mut app, key(KeyCode::Tab));
    assert_eq!(
        command_line(&app),
        Some(("re", vec!["read-all", "reload"])),
        "the shared start, and the names"
    );
    press(&mut app, "l");
    assert_eq!(
        command_line(&app),
        Some(("rel", vec![])),
        "typing drops the names"
    );
    handle_key(&mut app, key(KeyCode::Tab));
    assert_eq!(command_line(&app), Some(("reload", vec![])));
    handle_key(&mut app, key(KeyCode::Esc));
    press(&mut app, ":");
    handle_key(&mut app, key(KeyCode::Tab));
    let names: Vec<&str> = crate::tui::command::COMMANDS
        .iter()
        .map(|spec| spec.name)
        .collect();
    assert_eq!(command_line(&app), Some(("", names)), "every command");
    handle_key(&mut app, key(KeyCode::Esc));
    press(&mut app, ":z");
    handle_key(&mut app, key(KeyCode::Tab));
    assert_eq!(command_line(&app), Some(("z", vec![])), "nothing matches");
}

#[test]
fn an_unknown_command_is_a_notice() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    command(&mut app, "frob");
    assert!(app.command.is_none());
    assert_eq!(app.status.text, "unknown command: frob");
    assert!(app.status.question.is_none());
    assert!(
        !actions::expire_status(&mut app, Instant::now()),
        "seen by the tick"
    );
    assert!(
        actions::expire_status(&mut app, Instant::now() + actions::STATUS_SHOWN_FOR),
        "and gone like any notice"
    );
    assert_eq!(app.status.text, "");
}

#[test]
fn a_click_closes_the_command_line_and_a_pending_question_gives_way_to_it() {
    let (_dir, mut app) = fixture();
    render(&mut app, 100, 30);
    let list = app.hits.list;
    app.focus = Focus::Sidebar;
    press(&mut app, ":pi");
    mouse(&mut app, LEFT, (list.x + 3, list.y + 1));
    assert!(app.command.is_none(), "the click cancels the line");
    assert!(app.status.text.is_empty());
    // `:` while a `:block` question waits: the question is cancelled first, then the line
    // opens.
    command(&mut app, "block");
    press(&mut app, ":");
    assert!(app.status.question.is_none());
    assert_eq!(app.status.text, "block cancelled");
    assert_eq!(app.command, Some(CommandLine::default()));
}

#[test]
fn notify_flips_the_run_against_the_config_and_the_bell_shows_the_difference() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    // Notifications on in the config (the fixture's run already is): `:notify` silences them.
    app.cfg.notifications = Notifications::Auto;
    command(&mut app, "notify");
    assert_eq!(app.notifications, Notifications::Off);
    assert_eq!(app.status.text, "notifications off until you quit");
    let bar = render(&mut app, 100, 30)
        .lines()
        .nth(28)
        .unwrap()
        .to_owned();
    assert!(
        bar.starts_with(" NORMAL ") && bar.ends_with(" \u{F009B}  \u{F0318} "),
        "the crossed bell at the right edge: {bar}"
    );
    app.cfg.icons = crate::config::Icons::Text;
    assert!(render(&mut app, 100, 30).contains(" quiet  daemon \n"));
    command(&mut app, "notify");
    assert_eq!(app.notifications, Notifications::Auto, "back to the config");
    assert_eq!(app.status.text, "notifications on");
    assert!(render(&mut app, 100, 30).contains(" notify  daemon \n"));

    // Off in the config: `:notify` allows them for this run, with a ringing bell.
    app.cfg.icons = crate::config::Icons::Nerd;
    app.cfg.notifications = Notifications::Off;
    app.notifications = Notifications::Off;
    assert!(
        render(&mut app, 100, 30).contains(" \u{F009B}  \u{F0318} \n"),
        "crossed"
    );
    command(&mut app, "notify");
    assert_eq!(app.notifications, Notifications::Auto);
    assert_eq!(app.status.text, "notifications on until you quit");
    assert!(
        render(&mut app, 100, 30).contains(" \u{F009A}  \u{F0318} \n"),
        "ringing"
    );
    command(&mut app, "notify");
    assert_eq!(app.notifications, Notifications::Off);
    assert_eq!(app.status.text, "notifications off");
    assert!(
        render(&mut app, 100, 30).contains(" \u{F009B}  \u{F0318} \n"),
        "crossed again"
    );
}
