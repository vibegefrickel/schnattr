//! Snapshots (insta), the modes on the status bar and the command line, the header and the
//! rendering details.

use ratatui::layout::Rect;

use super::*;

// ---------------------------------------------------------------------------------------------
// Snapshots (insta)

#[test]
fn snapshot_sidebar_focus() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn snapshot_timeline_focus() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn snapshot_help_overlay() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    app.show_help = true;
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn snapshot_polls_with_votes_our_pick_and_a_closed_one() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    let mut ours = poll_message("p2", false, true);
    ours.from_me = true;
    ours.ts += 1000;
    app.timeline.messages = vec![poll_message("p1", true, false), ours];
    app.timeline.cursor = 0;
    let s = render(&mut app, 100, 30);
    assert!(s.contains("✓ 3. Tacos (2) Ben, me"), "{s}");
    assert!(s.contains("  1. Pizza (2) Anna, Ben"), "{s}");
    assert!(
        s.contains("poll · multiple choice") && s.contains("poll · closed"),
        "{s}"
    );
    insta::assert_snapshot!(s);
}

#[test]
fn a_narrow_poll_cuts_the_voters_and_keeps_the_counts() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    let mut poll = poll_message("p1", true, false);
    if let Some(p) = &mut poll.poll {
        p.options[0] = "Pizza from the place round the corner".into();
    }
    app.timeline.messages = vec![poll];
    app.timeline.cursor = 0;
    let s = render(&mut app, 50, 30);
    assert!(s.contains("2. Sushi (0)"), "{s}");
    if let Some(p) = &mut app.timeline.messages[0].poll {
        p.options[1] = "Su\nshi\tbar".into();
    }
    app.timeline.line_cache.clear();
    let with_controls = render(&mut app, 50, 30);
    assert!(
        with_controls.contains("2. Su shi bar (0)"),
        "control characters stay on one line:\n{with_controls}"
    );
    assert!(s.contains("✓ 3. Tacos (2) Ben, me"), "{s}");
    assert!(
        s.contains("1. Pizza from the place round the corner (2)") && !s.contains("Anna"),
        "no room for the voters of a long option:\n{s}"
    );
}

#[tokio::test]
async fn colon_logout_asks_then_logs_out_the_account_of_the_chat() {
    // Signal keeps nothing in the Keychain, so the test never runs `security`.
    assert!(crate::config::secret_names(Network::Signal).is_empty());
    let (_dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::Logout { account } if account == "signal" => Ok(Response::LoggedOut {
            network: Ok("this device is unlinked".into()),
        }),
        _ => Ok(Response::Ok),
    });
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 0;
    assert_eq!(app.selected_conv().unwrap().id.account, "signal");
    command(&mut app, "logout");
    assert_eq!(
        app.status.text,
        "log out of signal: revoke this device and remove its chats here?"
    );
    press(&mut app, "n");
    assert_eq!(app.status.text, "logout cancelled");
    assert!(fake.requests().is_empty(), "nothing goes out without y");

    command(&mut app, "logout");
    press(&mut app, "y");
    assert_eq!(fake.settle(&mut app).await, 1);
    assert!(
        app.status
            .text
            .starts_with("Logged out of signal: this device is unlinked. Delete [accounts.signal]"),
        "{}",
        app.status.text
    );
    command(&mut app, "logout!");
    fake.settle(&mut app).await;
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [Request::Logout { account: a }, Request::Logout { account: b }]
            if a == "signal" && b == "signal"),
        "`!` logs out at once: {reqs:?}"
    );
}

#[tokio::test]
async fn a_logout_that_the_network_did_not_revoke_says_how_to_unlink() {
    assert!(crate::config::secret_names(Network::Signal).is_empty());
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| {
        Ok(Response::LoggedOut {
            network: Err("offline".into()),
        })
    });
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 0;
    command(&mut app, "logout!");
    fake.settle(&mut app).await;
    assert!(
        app.status.alerts_shown()
            && app.status.text.contains("did not revoke it (offline)")
            && app.status.text.contains("Linked devices"),
        "{}",
        app.status.text
    );
}

#[test]
fn colon_help_lists_the_commands_and_any_key_closes_it() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    command(&mut app, "help");
    assert!(app.show_help);
    insta::assert_snapshot!(render(&mut app, 80, 24));
    let screen = render(&mut app, 80, 24);
    for name in crate::tui::command::COMMANDS.map(|spec| spec.name) {
        assert!(screen.contains(&format!(":{name}")), ":{name}");
    }
    press(&mut app, "j");
    assert!(!app.show_help);
    assert_eq!(app.sidebar_sel, 0, "the closing key does nothing else");
    // `?` shows the keys again, not the commands.
    press(&mut app, "?");
    assert!(render(&mut app, 80, 24).contains("schnattr keys"));
}

#[test]
fn snapshot_attach_mode_with_a_muted_conversation() {
    let (_dir, mut app) = fixture();
    app.convs[1].muted = true;
    app.focus = Focus::Timeline;
    handle_key(&mut app, key(KeyCode::Char('a')));
    compose::insert(&mut app, "~/Pictures/cat.jpg");
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn snapshot_narrow() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    insta::assert_snapshot!(render(&mut app, 40, 12));
}

/// The terminal of the tests has a cell of 10 x 20 pixels, so the snapshots keep a list
/// picture of 4 columns.
#[test]
fn the_test_cell_is_1_to_2_and_gives_the_list_picture_4_columns() {
    let (_dir, app) = fixture();
    let font = app.images.font_size();
    assert_eq!((font.width, font.height), (10, 20));
    assert_eq!(frame::square_columns(font, 2), 4);
}

/// `app` in a terminal without the Kitty graphics protocol.
fn without_kitty(app: &mut App) {
    app.images = ImageCache::new(Start::without_kitty(), app.tasks.sender());
}

#[test]
fn without_the_kitty_protocol_the_list_and_the_header_show_chat_glyphs() {
    use crate::tui::images::stand_in_color;
    use tuilibr::icons::Icon;

    let (_dir, mut app) = fixture();
    without_kitty(&mut app);
    app.focus = Focus::Sidebar;
    app.open = Some(conv("imessage:chat1"));
    let s = render(&mut app, 100, 30);
    let lines: Vec<&str> = s.lines().collect();
    assert!(
        lines[0].starts_with(Icon::User.glyph()),
        "the direct chat glyph starts the entry:\n{s}"
    );
    assert!(
        lines[1].contains(Icon::Users.glyph()),
        "the group glyph on row two of the header:\n{s}"
    );
    assert!(
        lines[2].starts_with(Icon::Users.glyph()),
        "the group glyph starts the list entry:\n{s}"
    );
    assert!(
        lines[4].contains("│───"),
        "a header of four rows, the rule below it:\n{s}"
    );
    assert_eq!(
        list_style(&mut app, &Icon::User.glyph().to_string()).fg,
        Some(stand_in_color("Alice Example"))
    );
    assert!(app.images.placed().is_empty());
}

#[test]
fn without_the_kitty_protocol_text_icons_keep_the_picture_boxes_empty() {
    let (_dir, mut app) = fixture();
    without_kitty(&mut app);
    app.cfg.icons = crate::config::Icons::Text;
    app.focus = Focus::Sidebar;
    let s = render(&mut app, 100, 30);
    let lines: Vec<&str> = s.lines().collect();
    assert!(
        lines[0].starts_with("Alice Example") && !lines[1].starts_with(' '),
        "the text of the entry takes the width:\n{s}"
    );
    assert!(
        lines[1].contains("│───"),
        "a header of one row, the rule below it:\n{s}"
    );
    assert!(app.images.placed().is_empty());
}

#[test]
fn without_the_kitty_protocol_the_first_status_line_says_so_once() {
    use crate::tui::{images::NO_PICTURES, tasks::Msg};
    let (_dir, mut app) = fixture();
    let convs = app.convs.clone();
    app.status.notice(crate::tui::events::CONNECTING);
    handle_msg(&mut app, Msg::Conversations(convs.clone()));
    assert!(
        app.status.text.is_empty(),
        "a Kitty terminal needs no notice"
    );

    without_kitty(&mut app);
    app.status.notice(crate::tui::events::CONNECTING);
    handle_msg(&mut app, Msg::Conversations(convs.clone()));
    assert_eq!(app.status.text, NO_PICTURES);
    app.status.notice(crate::tui::events::CONNECTING);
    handle_msg(&mut app, Msg::Conversations(convs));
    assert!(app.status.text.is_empty(), "once per run");
}

#[test]
fn a_screen_of_79_x_26_keeps_the_keys_in_two_columns() {
    let (_dir, mut app) = fixture();
    app.show_help = true;
    let screen = render(&mut app, 79, 26);
    assert!(
        screen
            .lines()
            .any(|row| row.contains("Move") && row.contains("Messages")),
        "two columns:\n{screen}"
    );
    for text in ["pick and open", "complete path / editor"] {
        assert!(screen.contains(text), "{text} is cut:\n{screen}");
    }
}

#[test]
fn a_narrow_screen_shows_the_keys_in_one_column() {
    let (_dir, mut app) = fixture();
    app.show_help = true;
    let screen = render(&mut app, 60, 50);
    let rows: Vec<&str> = screen.lines().collect();
    let row_of = |text: &str| rows.iter().position(|row| row.contains(text));
    let (Some(first), Some(last)) = (row_of("down, up, first, last"), row_of("new line")) else {
        panic!("a key is cut:\n{screen}");
    };
    assert!(first < last, "the second column goes below the first");
    // One symbol per cell, so the count of chars is the column.
    let column = |row: &str, text| {
        row.split_once(text)
            .map(|(before, _)| before.chars().count())
    };
    assert_eq!(
        column(rows[first], "down, up"),
        column(rows[last], "new line"),
        "one column"
    );
}

// ---------------------------------------------------------------------------------------------
// Modes: the status bar and the command line

#[test]
fn the_mode_follows_the_state() {
    use crate::tui::app::Mode;
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    assert_eq!(app.mode(), Mode::Normal);
    app.focus = Focus::Timeline;
    assert_eq!(app.mode(), Mode::Normal);
    app.focus = Focus::Composer;
    assert_eq!(app.mode(), Mode::Insert);
    app.composer.mode = ComposerMode::Edit {
        message_id: "m1".into(),
    };
    assert_eq!(app.mode(), Mode::Edit);
    app.composer.mode = ComposerMode::React {
        message_id: "m1".into(),
    };
    assert_eq!(app.mode(), Mode::React);
    app.composer.mode = ComposerMode::Vote {
        message_id: "m1".into(),
    };
    assert_eq!(app.mode(), Mode::Vote);
    assert_eq!(Mode::Vote.letter(), 'V');
    app.composer.mode = ComposerMode::Attach;
    assert_eq!(app.mode(), Mode::Attach);
    app.composer.mode = ComposerMode::Write;
    app.focus = Focus::Sidebar;
    press(&mut app, "f");
    assert_eq!(app.mode(), Mode::Filter);
    handle_key(&mut app, key(KeyCode::Esc));
    press(&mut app, "/");
    assert_eq!(app.mode(), Mode::Search);
    handle_key(&mut app, key(KeyCode::Esc));
    press(&mut app, ":");
    assert_eq!(app.mode(), Mode::Command);
    handle_key(&mut app, key(KeyCode::Esc));
    command(&mut app, "delete");
    assert_eq!(app.mode(), Mode::Confirm);
    handle_key(&mut app, key(KeyCode::Esc));
    assert_eq!(app.mode(), Mode::Normal);
    assert_eq!(Mode::Confirm.letter(), '?');
    assert_eq!(Mode::Command.letter(), 'C');
}

#[test]
fn the_caret_starts_the_first_row_and_the_next_rows_are_indented() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    compose::insert(&mut app, "one\ntwo");
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
    let s = render(&mut app, 100, 30);
    let lines: Vec<&str> = s.lines().collect();
    // The status bar sits right over the omnibox, which has the two rows of the draft.
    assert!(lines[27].contains(" INSERT "), "{}", lines[27]);
    assert!(lines[28].starts_with("❯ one"), "{}", lines[28]);
    assert!(lines[29].starts_with("  two"), "{}", lines[29]);
    assert_eq!(
        terminal.get_cursor_position().unwrap(),
        ratatui::layout::Position::new(5, 29)
    );
    // In NORMAL the draft shows with a dimmed caret.
    app.focus = Focus::Timeline;
    let buf = render_buffer(&mut app, 100, 30);
    assert_eq!(buf[(0, 28)].symbol(), "❯");
    assert_eq!(buf[(0, 28)].fg, ratatui::style::Color::DarkGray);
}

#[test]
fn the_pane_without_the_focus_is_dimmed_and_the_divider_is_one_plain_line() {
    use ratatui::style::{Color::DarkGray, Modifier};
    const DIM: Modifier = Modifier::DIM;
    let (_dir, mut app) = fixture();
    let (width, height) = (100, 30);
    // A cell of the list, one of the chat, and the divider between them.
    let faint = |app: &mut App| {
        let buf = render_buffer(app, width, height);
        let (list, main) = (app.hits.list, app.hits.main);
        (
            buf[(list.x + 2, list.y)].modifier.contains(DIM),
            buf[(main.x + 2, main.y)].modifier.contains(DIM),
        )
    };
    app.focus = Focus::Sidebar;
    assert_eq!(faint(&mut app), (false, true), "list");
    app.focus = Focus::Timeline;
    assert_eq!(faint(&mut app), (true, false), "chat");
    app.focus = Focus::Composer;
    assert_eq!(
        faint(&mut app),
        (true, false),
        "the composer writes to the chat"
    );
    // The divider: one vertical line from the first row down to the bar, no joints.
    let buf = render_buffer(&mut app, width, height);
    let x = app.hits.main.x - 1;
    for y in 0..height - 2 {
        assert_eq!(buf[(x, y)].symbol(), "│", "row {y}");
        assert_eq!(buf[(x, y)].fg, DarkGray, "row {y}");
    }
    let s = render(&mut app, width, height);
    assert!(
        !s.contains('┬') && !s.contains('├') && !s.contains('┴'),
        "{s}"
    );
    assert!(
        s.lines().next().unwrap().contains("Alice Example"),
        "the list starts on row 0"
    );
    // With the list hidden there is one pane, and nothing is dimmed.
    app.panes = frame::Panes::new(app.panes.layout(), false);
    let buf = render_buffer(&mut app, width, height);
    assert!(!buf[(2, 0)].modifier.contains(DIM));
}

#[test]
fn j_and_k_scroll_through_a_message_taller_than_the_chat() {
    let (_dir, mut app) = fixture();
    let body: Vec<String> = (1..=80).map(|n| format!("row {n:02}")).collect();
    let last = app.timeline.messages.len() - 1;
    app.timeline.messages[last].body = body.join("\n");
    app.timeline.messages[last].kind = MsgKind::Text;
    app.timeline.messages[last].attachments.clear();
    app.focus = Focus::Timeline;
    app.timeline.cursor = last;
    let shows = |app: &mut App, row: u16| render(app, 100, 30).contains(&format!("row {row:02}"));

    // The newest message opens at its end, and nothing above it is lost: k scrolls it up.
    assert!(shows(&mut app, 80) && !shows(&mut app, 1));
    let mut presses = 0;
    while !shows(&mut app, 1) {
        press(&mut app, "k");
        presses += 1;
        assert_eq!(
            app.timeline.cursor, last,
            "k scrolls inside the message first"
        );
        assert!(presses < 20, "the start of the message comes into view");
    }
    assert!(
        presses > 1,
        "half a screen for each k, not the whole message at once"
    );
    // At its start, k moves on to the previous message, and j comes back to the start.
    press(&mut app, "k");
    render(&mut app, 100, 30);
    assert_eq!(app.timeline.cursor, last - 1);
    press(&mut app, "j");
    assert_eq!(app.timeline.cursor, last);
    assert!(shows(&mut app, 1), "coming from above shows the start");
    // j scrolls down to the end, then stays on the last message.
    while !shows(&mut app, 80) {
        press(&mut app, "j");
        assert_eq!(app.timeline.cursor, last);
    }
    assert_eq!(app.timeline.hidden_rows.1, 0);
}

#[test]
fn below_sixty_columns_the_list_sits_above_the_chat() {
    use ratatui::style::{Color::DarkGray, Modifier};
    let (_dir, mut app) = fixture();
    let (width, height) = (50, 30);
    app.focus = Focus::Sidebar;
    render(&mut app, width, height);
    let (list, main) = (app.hits.list, app.hits.main);
    assert_eq!(
        (list.width, main.width),
        (width, width),
        "both take the whole width"
    );
    // The list leaves its last row empty, then comes the line.
    let line = list.bottom() + 1;
    assert_eq!(
        line + 1,
        main.y,
        "one empty row and one line between the list and the chat"
    );
    let middle = list.height + 2 + main.height;
    assert_eq!(list.height + 1, middle / 3, "the list takes a third");

    // The line between list and chat is plain, and the pane without the focus is dimmed.
    let buf = render_buffer(&mut app, width, height);
    assert_eq!(buf[(width / 2, line)].symbol(), "─");
    assert_eq!(buf[(width / 2, line)].fg, DarkGray);
    assert_eq!(buf[(2, list.bottom())].symbol(), " ", "the empty row");
    assert!(
        buf[(2, main.y)].modifier.contains(Modifier::DIM),
        "list focus"
    );
    app.focus = Focus::Timeline;
    let buf = render_buffer(&mut app, width, height);
    assert!(
        buf[(2, list.y)].modifier.contains(Modifier::DIM),
        "chat focus"
    );

    // A click on a row of the list opens that chat, as beside the chat.
    let second = app.sidebar_items()[1].id.clone();
    mouse(&mut app, LEFT, (2, list.y + 2));
    assert_eq!(app.open, Some(second));

    // `ctrl+b` hides the list: the chat takes the whole height, and `ctrl+b` shows it again.
    app.focus = Focus::Timeline;
    handle_key(&mut app, ctrl('b'));
    render(&mut app, width, height);
    assert_eq!(app.hits.list.height, 0);
    assert_eq!((app.hits.main.y, app.hits.main.height), (list.y, middle));
    handle_key(&mut app, ctrl('b'));
    render(&mut app, width, height);
    assert_eq!(app.hits.list, list);
}

#[test]
fn the_hint_follows_the_mode_block_and_the_command_hint_lists_matches_live() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    app.composer.mode = ComposerMode::Attach;
    let s = render(&mut app, 100, 30);
    assert!(s.contains(" ATTACH ") && s.contains(" attach: path"), "{s}");
    app.composer.mode = ComposerMode::Write;
    app.focus = Focus::Timeline;
    press(&mut app, ":re");
    let s = render(&mut app, 100, 30);
    assert!(s.contains("read-all  reload"), "{s}");
}

#[test]
fn a_search_without_an_open_chat_has_no_empty_header_row() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    app.open = None;
    press(&mut app, "/");
    let results = app.timeline.messages.clone();
    let search = app.search.as_mut().unwrap();
    search.query = "hello".into();
    search.editing = false;
    search.results = results;
    let s = render(&mut app, 100, 30);
    let first = s.lines().next().unwrap();
    assert!(
        first.contains("hello there"),
        "results start at the top: {first}"
    );
    assert_eq!(app.hits.results.y, 0, "{:?}", app.hits.results);
}

// ---------------------------------------------------------------------------------------------
// Status bar and command line

#[test]
fn the_omnibox_grows_from_the_bottom_under_the_status_bar_at_every_size() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    compose::insert(&mut app, &"row\n".repeat(20));
    for (width, height) in [(100u16, 30u16), (100, 12), (40, 10), (50, 40)] {
        let s = render(&mut app, width, height);
        let lines: Vec<&str> = s.lines().collect();
        let omnibox = app.hits.composer;
        assert_eq!(omnibox.bottom(), height, "{width}x{height}: the last rows");
        assert!(omnibox.height <= 8, "{width}x{height}: eight rows at most");
        let bar = lines[usize::from(omnibox.y) - 1];
        assert!(
            bar.contains(" INSERT ") || bar.contains(" I "),
            "{width}x{height}: the bar right over it:\n{s}"
        );
        assert!(
            bar.trim_end().ends_with("22:13  \u{F009A}  \u{F0318}"),
            "{width}x{height}: the time, then the icons at the right edge: {bar}"
        );
        assert!(
            app.hits.main.height >= 1,
            "{width}x{height}: the chat keeps rows"
        );
    }
    render(&mut app, 100, 30);
    assert_eq!(
        app.hits.composer.height, 8,
        "a long draft takes the eight rows"
    );
}

#[test]
fn the_omnibox_shows_the_notice_gray_and_the_alert_red_on_no_ground() {
    use ratatui::style::Color::{Gray, Red, Reset};
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    app.status.notice("Queued");
    let buf = render_buffer(&mut app, 100, 30);
    assert_eq!(buf[(0, 29)].symbol(), "Q");
    assert_eq!((buf[(0, 29)].fg, buf[(0, 29)].bg), (Gray, Reset));
    app.status.alert("signal: not linked");
    let buf = render_buffer(&mut app, 100, 30);
    assert_eq!(buf[(0, 29)].symbol(), "s");
    assert_eq!((buf[(0, 29)].fg, buf[(0, 29)].bg), (Red, Reset));
    // The bar above keeps its ground under the alert.
    assert_eq!(buf[(50, 28)].bg, ratatui::style::Color::Black);
}

#[test]
fn a_typed_command_takes_one_row_of_the_omnibox_and_the_draft_comes_back() {
    use ratatui::style::{
        Color::{Black, Reset},
        Modifier,
    };
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    compose::insert(&mut app, "one\ntwo");
    app.focus = Focus::Timeline;
    press(&mut app, ":");
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
    let buf = terminal.backend().buffer().clone();
    // One row: the bar moves down over it, and the draft waits in its state.
    assert_eq!(app.hits.composer.height, 1);
    assert_eq!((buf[(0, 29)].symbol(), buf[(2, 29)].symbol()), ("❯", ":"));
    assert_eq!(
        terminal.get_cursor_position().unwrap(),
        ratatui::layout::Position::new(3, 29)
    );
    // The block comes first. It is bold reverse video, and the ground of the bar does not
    // show through it. The tabs follow it, then the divider.
    let block = &buf[(1, 28)];
    assert_eq!(block.symbol(), "C");
    assert_eq!(block.bg, Reset);
    assert!(block.modifier.contains(Modifier::REVERSED | Modifier::BOLD));
    let after_tabs = app.hits.tabs.last().map(|(r, _)| r.right()).unwrap();
    assert_eq!(buf[(after_tabs, 28)].symbol(), " ", "a gap after the tabs");
    assert_eq!(buf[(after_tabs + 2, 28)].bg, Black, "the ground after it");
    // Esc: the two rows of the draft come back.
    handle_key(&mut app, key(KeyCode::Esc));
    let s = render(&mut app, 100, 30);
    let lines: Vec<&str> = s.lines().collect();
    assert_eq!(app.hits.composer.height, 2);
    assert!(
        lines[28].starts_with("❯ one") && lines[29].starts_with("  two"),
        "{s}"
    );
}

#[test]
fn the_middle_of_the_bar_is_centered_and_the_icons_are_green_or_red() {
    use ratatui::style::Color::{Green, Red};
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    app.composer.mode = ComposerMode::Edit {
        message_id: "m1".into(),
    };
    let bar = render(&mut app, 120, 30)
        .lines()
        .nth(28)
        .unwrap()
        .to_owned();
    let hint = " edit message, enter saves ";
    let cells: Vec<char> = bar.chars().collect();
    let find = |needle: &str| {
        let needle: Vec<char> = needle.chars().collect();
        cells
            .windows(needle.len())
            .position(|w| w == needle.as_slice())
            .unwrap()
    };
    let (at, right) = (find(hint), find(" Signal:"));
    // The middle sits between the tabs and the right edge.
    let tabs_end = usize::from(app.hits.tabs.last().map(|(r, _)| r.right()).unwrap());
    let before = at - tabs_end;
    let after = right - at - hint.chars().count();
    assert!(
        before.abs_diff(after) <= 1,
        "centered: {before} before, {after} after\n{bar}"
    );

    // The icons sit at the right edge, always: green while fine, red when not. Each takes
    // three cells, the glyph in the middle.
    let icon_colors = |app: &mut App| {
        let buf = render_buffer(app, 120, 30);
        let bar: String = (0..120).map(|x| buf[(x, 28)].symbol().to_owned()).collect();
        let cells: Vec<&str> = bar.split("").filter(|c| !c.is_empty()).collect();
        let (bell, daemon) = (120 - 5, 120 - 2);
        let x = |i: usize| u16::try_from(i).unwrap();
        (
            (cells[bell].to_owned(), buf[(x(bell), 28)].fg),
            (cells[daemon].to_owned(), buf[(x(daemon), 28)].fg),
        )
    };
    assert_eq!(
        icon_colors(&mut app),
        (("\u{F009A}".into(), Green), ("\u{F0318}".into(), Green))
    );
    app.daemon_linked = false;
    app.notifications = Notifications::Off;
    assert_eq!(
        icon_colors(&mut app),
        (("\u{F009B}".into(), Red), ("\u{F0319}".into(), Red))
    );
    app.cfg.icons = crate::config::Icons::Text;
    let s = render(&mut app, 120, 30);
    assert!(
        s.lines()
            .nth(28)
            .unwrap()
            .ends_with("22:13  quiet  no daemon "),
        "the icons after the time, at the right edge:\n{s}"
    );
}

#[test]
fn day_rules_name_the_day_and_a_busy_day_gets_hour_rules() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    let s = render(&mut app, 100, 40);
    let rules: Vec<&str> = s
        .lines()
        .filter(|l| l.contains("── ") && l.contains(" ──"))
        .collect();
    // The fixture runs on 2023-11-16: its messages are of the 14th, the 15th and the 16th.
    assert!(rules[0].contains("─ last Tuesday ─"), "{s}");
    assert!(rules[1].contains("─ Yesterday ─"), "{s}");
    assert!(rules[2].contains("─ Today ─"), "{s}");
    assert_eq!(rules.len(), 3, "{s}");

    // A day with more than 30 messages gets a rule at each hour that has messages.
    let nine = timestamp("2023-11-16T09:00:00Z").as_millisecond();
    let ten = nine + 3_600_000;
    app.timeline.messages = (0..32)
        .map(|n| {
            let ts = if n < 16 { nine } else { ten } + i64::from(n) * 1000;
            fixtures::message(&format!("b{n}"), "signal:alice", ts, n % 2 == 0, "hi")
        })
        .collect();
    app.timeline.cursor = 0;
    app.timeline.unread_marker = None;
    let s = render(&mut app, 100, 40);
    assert!(s.contains("─ Today, 09:00 ─"), "{s}");
    // The rule of the next hour sits right above its first message, in view with the cursor.
    app.timeline.cursor = 16;
    let s = render(&mut app, 100, 40);
    assert!(s.contains("─ Today, 10:00 ─"), "{s}");
    assert!(!s.contains("─ Today ─"), "{s}");

    // A day older than a week gets no rule, busy or not: each message shows its date.
    let old = timestamp("2023-11-01T09:00:00Z").as_millisecond();
    let mut messages: Vec<_> = (0..32)
        .map(|n| {
            fixtures::message(
                &format!("o{n}"),
                "signal:alice",
                old + i64::from(n),
                false,
                "hi",
            )
        })
        .collect();
    messages.push(fixtures::message("t", "signal:alice", nine, false, "hi"));
    app.timeline.messages = messages;
    app.timeline.cursor = 32;
    let s = render(&mut app, 100, 40);
    let rules: Vec<&str> = s
        .lines()
        .filter(|l| l.contains("── ") && l.contains(" ──"))
        .collect();
    assert_eq!(rules.len(), 1, "only the rule of today:\n{s}");
    assert!(rules[0].contains("─ Today ─"), "{s}");
}

#[test]
fn day_labels_are_spelled_out() {
    use crate::tui::format::day_label;
    let now = timestamp("2026-11-07T12:00:00Z");
    let utc = TimeZone::UTC;
    let today = now.to_zoned_datetime(utc.clone()).date();
    let day = |back: i64| {
        let date = today.checked_sub(jiff::Span::new().days(back)).unwrap();
        day_label(date, now, &utc)
    };
    assert_eq!(day(0).as_deref(), Some("Today"));
    assert_eq!(day(1).as_deref(), Some("Yesterday"));
    assert_eq!(day(2).as_deref(), Some("last Thursday"));
    assert_eq!(day(6).as_deref(), Some("last Sunday"));
    assert_eq!(day(7), None, "a week back: the messages show their dates");
    assert_eq!(day(400), None);
}

#[test]
fn the_secondary_text_of_the_selected_chat_stays_readable() {
    use ratatui::style::{Color, Modifier};
    let (_dir, mut app) = fixture();
    actions::select_tab(&mut app, Some(Network::Signal));
    app.sidebar_sel = 0;
    // The focused list highlights with the accent: the age is the one text tone of the ground,
    // not dim and not dark gray, because a second tone has no contrast there.
    app.focus = Focus::Sidebar;
    let style = list_style(&mut app, "2 days ago");
    assert!(!style.add_modifier.contains(Modifier::DIM), "{style:?}");
    assert_ne!(style.fg, Some(Color::DarkGray), "{style:?}");
    assert_eq!(style.bg, Some(frame::accent()), "{style:?}");
    // The network glyph has no color there: on the accent, a color makes a colored block. The
    // ground is the accent, as herdr draws its active tab.
    let glyph = Network::Signal.icon();
    let style = list_style(&mut app, glyph);
    assert_eq!(style.bg, Some(frame::accent()), "{style:?}");
    assert!(
        !style.add_modifier.contains(Modifier::REVERSED),
        "{style:?}"
    );
    assert_ne!(style.fg, Some(Color::Blue), "{style:?}");
    // The unfocused list keeps the color of the network.
    app.focus = Focus::Timeline;
    assert_eq!(list_style(&mut app, glyph).fg, Some(Color::Blue));
    // The unfocused list highlights with a dark gray ground: the age keeps the one text tone,
    // and the dim of the whole pane softens the row.
    app.focus = Focus::Timeline;
    let style = list_style(&mut app, "2 days ago");
    assert_eq!(style.fg, Some(Color::Reset), "{style:?}");
    assert_eq!(style.bg, Some(Color::DarkGray), "{style:?}");
    // A chat that is not selected keeps the dim text.
    app.sidebar_sel = 1;
    assert_eq!(list_style(&mut app, "2 days ago").fg, Some(Color::DarkGray));
}

#[test]
fn snapshot_mode_normal_with_a_notice() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    app.status.notice("Queued");
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn snapshot_mode_insert_with_a_reply() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    compose::insert(&mut app, "typing a reply");
    app.composer.reply_to = Some("m1".into());
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn snapshot_mode_edit() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    app.composer.mode = ComposerMode::Edit {
        message_id: "m1".into(),
    };
    compose::insert(&mut app, "the old text");
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn snapshot_mode_filter() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    press(&mut app, "fal");
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn snapshot_mode_search_in_a_chat() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    press(&mut app, "/");
    let id = app.open.clone().unwrap();
    let results = app.timeline.messages.clone();
    let search = app.search.as_mut().unwrap();
    search.scope = SearchScope::Conversation(id);
    search.query = "hello".into();
    search.editing = false;
    search.results = results;
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn snapshot_mode_search_over_all_chats() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    press(&mut app, "/");
    let results = app.timeline.messages.clone();
    let search = app.search.as_mut().unwrap();
    search.query = "hello".into();
    search.editing = false;
    search.results = results;
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn the_search_prompt_is_dim_while_the_results_take_the_keys() {
    use ratatui::style::Color::DarkGray;
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    press(&mut app, "/");
    let results = app.timeline.messages.clone();
    let search = app.search.as_mut().unwrap();
    search.query = "hello".into();
    search.results = results;
    let prompt_is_dim = |app: &mut App| {
        let buf = render_buffer(app, 100, 30);
        assert_eq!(buf[(0, 29)].symbol(), "❯");
        buf[(0, 29)].fg == DarkGray
    };
    assert!(!prompt_is_dim(&mut app), "the query takes text");
    app.search.as_mut().unwrap().editing = false;
    assert!(prompt_is_dim(&mut app), "the results take the keys");
}

#[test]
fn snapshot_mode_command_with_completions() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    press(&mut app, ":re");
    handle_key(&mut app, key(KeyCode::Tab));
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn snapshot_mode_confirm() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    command(&mut app, "delete");
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn snapshot_mode_insert_with_a_long_alert_on_a_narrow_screen() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    compose::insert(&mut app, "typing");
    app.status
        .alert("signal: the connection failed and schnattr tries again in a minute");
    insta::assert_snapshot!(render(&mut app, 50, 20));
}

// ---------------------------------------------------------------------------------------------
// Header

#[tokio::test]
async fn the_header_shows_picture_members_and_read_only() {
    let (dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let family = conv("imessage:chat1");
    app.convs[1].avatar = Some(png(dir.path(), "family.png", 40, 40));
    app.convs[1].participants_count = Some(5);
    app.open = Some(family);
    // Four header rows from the start: the shared icon of a group where the picture goes, the
    // name, the second row of the list with the details, and the members next to it.
    let s = render(&mut app, 120, 30);
    let lines: Vec<&str> = s.lines().collect();
    let divider = lines[1].chars().position(|c| c == '│').unwrap();
    let header_box = Rect::new(u16::try_from(divider).unwrap() + 2, 0, 12, 4);
    let stand_in = picture_colors_after(&mut app, 120, 30, header_box);
    assert!(
        !stand_in.is_empty() && !stand_in.contains(&PNG_COLOR) && lines[0].contains("Family"),
        "the shared icon until the picture is decoded:\n{s}"
    );
    let rows = |lines: &[&str]| {
        lines[0].contains("Family")
            && lines[1].contains("  2 days ago")
            && lines[1].contains("read-only")
            && lines[2].contains("5 participants: a, b")
    };
    assert!(rows(&lines), "{s}");
    assert!(lines[4].contains("│───"), "the rule under four rows:\n{s}");
    tokio::time::timeout(Duration::from_secs(5), async {
        while fake.settle(&mut app).await == 0 {}
    })
    .await
    .unwrap();
    let s = render(&mut app, 120, 30);
    let lines: Vec<&str> = s.lines().collect();
    assert!(rows(&lines), "the four rows next to the picture:\n{s}");
    let decoded = picture_colors_after(&mut app, 120, 30, header_box);
    assert!(
        !decoded.is_empty() && decoded.iter().all(|c| *c == PNG_COLOR),
        "the picture replaced the shared icon:\n{s}"
    );
    // Too narrow for picture and title (the chat area under 24 columns): no picture, because
    // Kitty cannot clip it. The list is hidden, so its pictures do not count.
    app.panes = frame::Panes::new(app.panes.layout(), false);
    let picture = |app: &mut App, w: u16| {
        render_buffer(app, w, 30);
        !app.images.placed().is_empty()
    };
    for w in [20, 23] {
        assert!(!picture(&mut app, w), "{w} columns");
    }
    // Below 60 columns the list sits above the chat, so the chat has the whole width.
    for w in [24, 48, 50, 60] {
        assert!(picture(&mut app, w), "{w} columns");
    }
    // A chat area of 3 to 5 rows has no room for four header rows, the rule and one row of
    // the timeline: the header is one row, and no picture cell sits on or under the rule.
    for height in 5..=8 {
        let mut terminal = Terminal::new(TestBackend::new(60, height)).unwrap();
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let rule = (0..height)
            .find(|&y| buf[(30, y)].symbol() == "─")
            .unwrap_or_else(|| panic!("a rule in {height} rows:\n{buf:?}"));
        let pictured: Vec<u16> = (0..height)
            .filter(|&y| {
                app.images
                    .placed()
                    .iter()
                    .any(|placed| (placed.cells.top()..placed.cells.bottom()).contains(&y))
            })
            .collect();
        let chat_rows = height - 2;
        if chat_rows < 6 {
            assert_eq!(rule, 1, "the one-row header at {chat_rows} rows:\n{buf:?}");
            assert!(
                pictured.is_empty(),
                "no picture at {chat_rows} rows:\n{buf:?}"
            );
        } else {
            assert_eq!(rule, 4, "four header rows at {chat_rows} rows:\n{buf:?}");
            assert!(
                !pictured.is_empty() && pictured.iter().all(|&y| y < rule),
                "the picture above the rule at {chat_rows} rows:\n{buf:?}"
            );
        }
    }
    app.panes.show_list();
    app.convs[1].participants = Vec::new();
    app.convs[1].participants_count = None;
    app.convs[1].can_send = true;
    let s = render(&mut app, 120, 30);
    assert!(!s.contains("participants") && !s.contains("read-only"));
}

#[test]
fn the_members_of_a_group_fill_two_header_rows_at_every_width() {
    let (_dir, mut app) = fixture();
    app.convs[1].participants = (1..=60)
        .map(|n| crate::model::Member::new("", format!("Member {n}")))
        .collect();
    app.convs[1].participants_count = None;
    app.open = Some(conv("imessage:chat1"));
    for width in [80, 100, 120, 160, 220] {
        let s = render(&mut app, width, 30);
        let lines: Vec<&str> = s.lines().collect();
        let divider = lines[1].chars().position(|c| c == '│').unwrap();
        let header = |at: usize| {
            lines[at]
                .chars()
                .skip(divider + 1)
                .collect::<String>()
                .trim()
                .trim_start_matches(['▄', '▀', ' '])
                .to_owned()
        };
        assert!(
            header(2).starts_with("60 participants: Member 1,"),
            "{width} columns:\n{s}"
        );
        let second = header(3);
        assert!(
            second.starts_with("Member ") && second.ends_with(", …"),
            "{width} columns: whole names, then the ellipsis:\n{s}"
        );
        assert!(lines[4].contains("│───"), "the rule under four rows:\n{s}");
    }
}

#[test]
fn a_tab_or_a_newline_in_a_title_moves_nothing_in_the_list_and_the_header() {
    let (_dir, mut app) = fixture();
    app.convs[0].unread = 3;
    app.convs[0].pinned = true;
    let rows = |app: &mut App, title: &str| {
        app.convs[0].title = title.to_owned();
        let s = render(app, 120, 30);
        let lines: Vec<String> = s.lines().map(str::to_owned).collect();
        let list = lines
            .iter()
            .position(|l| l.contains("Alice Example Two"))
            .unwrap_or_else(|| panic!("the title in the list:\n{s}"));
        // The name row and the second row of the list, the first two rows of the header.
        (lines[list..list + 2].to_vec(), lines[0..2].to_vec(), s)
    };
    let (plain_list, plain_header, _) = rows(&mut app, "Alice Example Two");
    let (list, header, s) = rows(&mut app, "Alice\tExample\nTwo");
    assert_eq!(
        list, plain_list,
        "the pill and the markers stay in place:\n{s}"
    );
    assert_eq!(header, plain_header, "the header stays in place:\n{s}");
    app.panes = frame::Panes::new(app.panes.layout(), false);
    let one_row = render(&mut app, 23, 20);
    assert!(
        one_row.starts_with(" Alice Example Two"),
        "the one-row header: {one_row}"
    );
}

#[test]
fn the_one_row_header_keeps_the_name_before_the_details() {
    let (_dir, mut app) = fixture();
    app.panes = frame::Panes::new(app.panes.layout(), false);
    app.convs[0].unlisted = true;
    app.convs[0].pinned = true;
    let first_row = |app: &mut App, width: u16| {
        render(app, width, 20)
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned()
    };
    let wide = first_row(&mut app, 23);
    assert!(
        wide.contains("Alice Example") && wide.contains("\u{F0403} \u{F0164}"),
        "the details give way to the name, the markers stay: {wide}"
    );
    assert!(!wide.contains("not on Signal"), "{wide}");
    let narrow = first_row(&mut app, 15);
    assert!(
        narrow.starts_with(" Alice Example"),
        "the name stays when nothing else fits: {narrow}"
    );
    app.panes.show_list();
    let s = render(&mut app, 120, 30);
    assert!(
        s.contains("not on Signal any more  \u{F0403} \u{F0164} "),
        "the details beside a picture:\n{s}"
    );
}

#[test]
fn the_list_and_the_header_show_the_same_second_row() {
    let (_dir, mut app) = fixture();
    app.convs[0].unread = 0;
    app.convs[0].pinned = true;
    app.convs[0].draft = Some(crate::model::Draft::of("later", None));
    let s = render(&mut app, 120, 30);
    let lines: Vec<&str> = s.lines().collect();
    let divider = lines[1].chars().position(|c| c == '│').unwrap();
    // The list: the picture in four columns and one gap, the name, then the second row with
    // the network and the age at the left and the markers at the right edge.
    let list: String = lines[1].chars().skip(5).take(divider - 5).collect();
    let left = "\u{F0B79}  2 days ago";
    let icons = "\u{F03EB} \u{F0403}";
    assert!(
        list.starts_with(left) && list.ends_with(&format!("{icons} ")),
        "the second row:\n{s}"
    );
    let name: String = lines[0].chars().skip(5).take(divider - 5).collect();
    assert_eq!(name.trim(), "Alice Example", "the name alone:\n{s}");
    let header: String = lines[1].chars().skip(divider + 1).collect();
    let header = header.trim();
    assert!(
        header.contains(left) && header.ends_with(icons),
        "the header repeats the row:\n{s}"
    );
}

#[test]
fn the_pill_sits_on_the_first_row_and_the_icons_on_the_second() {
    let (_dir, mut app) = fixture();
    app.convs[0].unread = 3;
    app.convs[0].muted = true;
    for width in [80, 100, 120, 160, 220] {
        let s = render(&mut app, width, 30);
        let lines: Vec<&str> = s.lines().collect();
        let divider = lines[1].chars().position(|c| c == '│').unwrap();
        let row = |at: usize| lines[at].chars().take(divider).collect::<String>();
        assert!(
            row(0).contains("Alice Example") && row(0).ends_with(" 3 "),
            "{width} columns: the name and the pill at the right edge:\n{s}"
        );
        assert!(
            row(1).contains("\u{F0B79}  ") && row(1).ends_with("\u{F0581} "),
            "{width} columns: the second row and the icon at the right edge:\n{s}"
        );
    }
}

#[tokio::test]
async fn a_removed_picture_leaves_the_header_and_the_cache() {
    let (dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let family = conv("imessage:chat1");
    let key = crate::tui::images::avatar_key(&family);
    let path = png(dir.path(), "family.png", 40, 40);
    app.convs[1].avatar = Some(path.clone());
    app.open = Some(family.clone());
    render(&mut app, 120, 30);
    tokio::time::timeout(Duration::from_secs(5), async {
        while fake.settle(&mut app).await == 0 {}
    })
    .await
    .unwrap();
    let colors = |app: &mut App| picture_colors_after(app, 120, 30, Rect::new(0, 0, 120, 30));
    let pictured = |app: &mut App| colors(app).contains(&PNG_COLOR);
    assert!(pictured(&mut app), "the picture is shown");

    let mut cleared = app.convs[1].clone();
    cleared.avatar = None;
    daemon_push(&mut app, "imessage", Push::Conversation(cleared.clone()));
    assert!(!pictured(&mut app), "no picture once removed");
    assert!(!colors(&mut app).is_empty(), "the shared icon is back");

    // A new picture at the old path is decoded afresh, not taken from the cache.
    png(dir.path(), "family.png", 20, 40);
    let renewed = Conversation {
        avatar: Some(path),
        ..cleared
    };
    daemon_push(&mut app, "imessage", Push::Conversation(renewed));
    render(&mut app, 120, 30);
    assert!(app.images.is_pending(&key));
}

// ---------------------------------------------------------------------------------------------
// Rendering details

#[test]
fn decoded_pictures_are_drawn_or_cropped_when_partly_scrolled_out() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    // A photo-sized picture: pictures are never drawn larger than their pixels.
    app.images.insert_decoded(
        "m4:a0".into(),
        Some(image::DynamicImage::new_rgb8(1200, 900)),
    );
    app.timeline.cursor = 3;
    let s = render(&mut app, 100, 30);
    assert!(!s.contains("missing.png"), "drawn, not named:\n{s}");
    let mut partly = false;
    for h in 8..30 {
        for cursor in 0..app.timeline.messages.len() {
            app.timeline.cursor = cursor;
            app.timeline.top_line = None;
            let s = render(&mut app, 60, h);
            assert!(!s.contains("missing.png"), "cropped, not named:\n{s}");
            partly |= app
                .images
                .placed()
                .iter()
                .any(|placed| placed.key == "m4:a0" && placed.crop.is_some());
        }
    }
    assert!(partly, "some size cuts the picture");
    app.timeline.messages[3].from_me = true;
    app.timeline.cursor = 3;
    app.timeline.top_line = None;
    let s = render(&mut app, 100, 30);
    assert!(
        !s.contains("missing.png"),
        "our own pictures are drawn too:\n{s}"
    );
}

#[test]
fn timeline_shows_delivery_marks_quotes_and_wrapped_reactions() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    app.timeline.oldest_reached = false;
    app.timeline.loading_older = true;
    let mine = |id: &str, delivery| Message {
        delivery,
        ..fixtures::message(id, "signal:alice", 1_700_000_100_000, true, id)
    };
    let mut theirs = fixtures::message("t1", "signal:alice", 1_700_000_200_000, false, "edited");
    theirs.edited_at = Some(1);
    theirs.reply_to = Some("not-loaded".into());
    let senders = [
        "Alexandra",
        "Bartholomew",
        "Constantine",
        "Dorothea",
        "Eve",
        "Fred",
    ];
    for (i, sender) in senders.iter().enumerate() {
        theirs.reactions.push(Reaction {
            emoji: "👍".into(),
            sender: (*sender).into(),
            sender_id: format!("s{i}"),
            ts: 0,
        });
    }
    app.timeline.messages = vec![
        mine("pending", Delivery::Pending),
        mine("sent", Delivery::Sent),
        mine("delivered", Delivery::Delivered),
        theirs,
    ];
    app.timeline.cursor = 0;
    let s = render(&mut app, 90, 40);
    assert!(s.contains("loading older messages…"), "{s}");
    assert!(s.contains("○  "), "pending mark");
    assert!(s.contains("✓  "), "sent mark");
    assert!(s.contains("Alice  ") && s.contains("(edited)"), "{s}");
    assert!(s.contains("(original message not loaded)"));
    let rows: Vec<&str> = s.lines().filter(|l| l.contains("👍")).collect();
    assert!(
        rows.len() > 1 && rows[0].matches("👍").count() > 1,
        "reactions share rows and wrap:\n{s}"
    );
    assert!(s.contains("Fred"));
    app.timeline.loading_older = false;
    assert!(render(&mut app, 120, 40).contains("k / gg: load older messages"));
}

#[test]
fn tab_colours_every_connection_state_and_networks_have_colours() {
    let (_dir, mut app) = fixture();
    for (net, state) in [
        (Network::Whatsapp, ConnState::Connecting),
        (Network::Telegram, ConnState::Disconnected),
        (Network::Slack, ConnState::LoggedOut),
    ] {
        let id = net.name().to_owned();
        app.accounts.push(Account {
            id: id.clone(),
            network: net,
            label: id.clone(),
            state,
        });
        app.convs.push(Conversation::new(
            format!("{id}:x").parse().unwrap(),
            net,
            ConvKind::Dm,
            format!("{id} chat"),
        ));
    }
    app.cfg.icons = crate::config::Icons::Text;
    let s = render(&mut app, 120, 40);
    for net in ["whatsapp", "telegram", "slack"] {
        assert!(s.contains(&format!("{net} chat")), "{net}:\n{s}");
    }
    let colours: std::collections::HashSet<_> = [
        Network::Signal,
        Network::Imessage,
        Network::Whatsapp,
        Network::Telegram,
        Network::Slack,
    ]
    .into_iter()
    .map(|n| format!("{:?}", ui::network_color(n)))
    .collect();
    assert_eq!(colours.len(), 5, "one colour per network");
}

#[test]
fn a_tall_draft_scrolls_to_keep_the_cursor_visible() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    compose::insert(&mut app, &"line\n".repeat(30));
    let bottom = render(&mut app, 80, 24);
    // Home goes to the start of the line, ctrl+home to the start of the draft.
    handle_key(
        &mut app,
        KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL),
    );
    let top = render(&mut app, 80, 24);
    assert_ne!(bottom, top, "the composer follows its cursor to the top");
}

#[test]
fn the_composer_cursor_inside_a_wrapped_word_sits_on_its_row() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    // 80 columns, 77 for the text after the prompt and the padding: the long word wraps as a
    // whole onto the second row.
    let wide = "日".repeat(3);
    compose::insert(
        &mut app,
        &format!("{} {wide}bbbbbbbbbbbbbbbbbbbb", "a".repeat(70)),
    );
    // The cursor as a character index: every grapheme of this text is one char.
    let cursor_at = |app: &mut App, chars: usize| {
        app.composer.field.move_start();
        for _ in 0..chars {
            app.composer.field.move_right();
        }
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| ui::draw(f, app)).unwrap();
        terminal.get_cursor_position().unwrap()
    };
    let len = app.composer.field.text().chars().count();
    let end = cursor_at(&mut app, len);
    assert_eq!(end.x, 2 + 6 + 20);
    let start_of_word = 71;
    let on_wide = cursor_at(&mut app, start_of_word + 1);
    assert_eq!(
        (on_wide.x, on_wide.y),
        (2 + 2, end.y),
        "on the second wide one"
    );
    let inside = cursor_at(&mut app, start_of_word + 3 + 3);
    assert_eq!((inside.x, inside.y), (2 + 6 + 3, end.y));
    let before_space = cursor_at(&mut app, 70);
    assert_eq!((before_space.x, before_space.y), (2 + 70, end.y - 1));
}

#[test]
fn search_results_from_unlisted_chats_and_tiny_areas_render() {
    let (_dir, mut app) = fixture();
    app.search = Some(Search {
        query: "x".into(),
        results: vec![fixtures::message("z", "signal:zed", 0, false, "lost")],
        sel: 0,
        editing: false,
        asked: None,
        scope: SearchScope::All,
    });
    app.focus = Focus::Search;
    assert!(render(&mut app, 100, 30).contains("? "));
    for (w, h) in [(12, 5), (100, 4), (9, 30)] {
        let _ = render(&mut app, w, h);
    }
}

#[test]
fn timestamps_show_time_today_weekday_this_year_and_full_dates_before() {
    use crate::tui::format::fmt_when;
    let utc = TimeZone::UTC;
    assert_eq!(fmt_when(i64::MAX, &utc), "", "out of range");
    assert_eq!(fmt_when(946_684_800_000, &utc), "1 Jan 2000 00:00");
    let now = now_ms();
    assert_eq!(fmt_when(now, &utc).len(), 5, "HH:MM today");
    let today = jiff::Timestamp::now().to_zoned_datetime(utc.clone()).date();
    let yesterday = now - 86_400_000;
    if today.day_of_year() > 1 {
        let s = fmt_when(yesterday, &utc);
        assert!(!s.contains(&today.year().to_string()), "no year: {s}");
        assert!(s.len() > 5, "weekday and date: {s}");
    }
}

/// The style of the first cell of `needle` in the chat list (the left 40 columns).
fn list_style(app: &mut App, needle: &str) -> ratatui::style::Style {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    let buf = terminal.backend().buffer().clone();
    let first = needle.chars().next().unwrap().to_string();
    (0..buf.area.height)
        .flat_map(|y| (0..40).map(move |x| (x, y)))
        .find(|&(x, y)| {
            let text: String = (x..x + tuilibr::cells::to_u16(needle.chars().count()))
                .map(|x| buf[(x, y)].symbol())
                .collect();
            buf[(x, y)].symbol() == first && text == needle
        })
        .map_or_else(|| panic!("no {needle:?} in the list"), |at| buf[at].style())
}

#[test]
fn an_unlisted_chat_is_dimmed_and_marked_in_the_list_and_the_header() {
    use ratatui::style::{Color, Modifier};
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    app.update_convs(|convs| {
        convs[0].pinned = true;
        convs[0].unlisted = true;
    });
    let s = render(&mut app, 100, 30);
    assert!(
        s.contains("\u{F0403} \u{F0164} │"),
        "the mark follows the pin:\n{s}"
    );
    // The header has four rows: the state sits on the second row, before the markers.
    let lines: Vec<&str> = s.lines().collect();
    assert!(
        lines[0].contains("Alice Example")
            && lines[1].matches("\u{F0B79}  2 days ago").count() == 2
            && lines[1].contains("not on Signal any more  \u{F0403} \u{F0164}"),
        "{s}"
    );
    insta::assert_snapshot!(s);
    // The selected row of an unfocused list is dark gray already: the title is faint there.
    assert_eq!(
        app.selected_conv().map(|c| c.title.as_str()),
        Some("Alice Example")
    );
    let style = list_style(&mut app, "Alice Example");
    assert!(style.add_modifier.contains(Modifier::DIM), "{style:?}");
    app.sidebar_sel = 1;
    assert_eq!(
        list_style(&mut app, "Alice Example").fg,
        Some(Color::DarkGray)
    );
    assert_ne!(
        list_style(&mut app, "Family").fg,
        Some(Color::DarkGray),
        "a listed chat stays"
    );
    app.cfg.icons = crate::config::Icons::Text;
    let s = render(&mut app, 100, 30);
    assert!(s.contains("(pinned) (gone) │"), "{s}");
}

#[test]
fn the_selected_message_header_is_dark_text_on_the_accent() {
    use ratatui::style::Color;
    let accent = frame::accent();
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    let buf = render_buffer(&mut app, 100, 30);
    let selected: Vec<_> = buf
        .content()
        .iter()
        .filter(|cell| cell.bg == accent && cell.symbol().trim() != "")
        .collect();
    assert!(!selected.is_empty(), "a message header is selected");
    assert!(
        selected.iter().all(|cell| cell.fg == Color::Black),
        "every letter of the selected header is dark: {:?}",
        selected
            .iter()
            .map(|cell| (cell.symbol(), cell.fg))
            .collect::<Vec<_>>()
    );
}
