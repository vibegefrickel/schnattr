//! Network tabs and the status text.

use ratatui::layout::Rect;

use super::*;

/// The first rendered line containing `text`, cut to the sidebar's 36 columns.
fn sidebar_row(screen: &str, text: &str) -> String {
    screen
        .lines()
        .map(|l| l.chars().take(36).collect::<String>())
        .find(|l| l.contains(text))
        .unwrap_or_default()
}

#[test]
fn tabs_are_all_then_each_network_once_in_its_worst_state() {
    let (_dir, mut app) = fixture();
    app.accounts
        .push(account("slack.acme", Network::Slack, ConnState::Connected));
    app.accounts.push(account(
        "slack.globex",
        Network::Slack,
        ConnState::LoggedOut,
    ));
    assert_eq!(
        app.tabs(),
        [
            None,
            Some(Network::Signal),
            Some(Network::Imessage),
            Some(Network::Slack)
        ]
    );
    assert!(
        matches!(
            app.network_state(Network::Slack),
            Some(ConnState::LoggedOut)
        ),
        "one broken account colours the tab"
    );
    assert!(matches!(
        app.network_state(Network::Signal),
        Some(ConnState::Connected)
    ));
    assert!(app.network_state(Network::Telegram).is_none());
}

#[test]
fn a_network_tab_lists_only_its_chats_in_the_rows_of_the_all_tab() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    let all = render(&mut app, 100, 30);
    let second_row = format!("{}  2 days ago", Network::Signal.icon());
    let row = sidebar_row(&all, "Alice Example");
    assert!(row.ends_with(" 3 "), "the pill on the first row:\n{all}");
    assert!(sidebar_row(&all, &second_row).contains(&second_row));
    assert!(all.contains("Family"));
    assert_eq!(app.hits.list_row_height, 2);

    actions::select_tab(&mut app, Some(Network::Signal));
    let ids: Vec<String> = app
        .sidebar_items()
        .iter()
        .map(|c| c.id.to_string())
        .collect();
    assert_eq!(ids, ["signal:alice", "signal:g:abcd"]);
    let signal = render(&mut app, 100, 30);
    assert!(!signal.contains("Family"), "{signal}");
    // Two rows per chat: the shared icon for the one that is not there (a person, two for a
    // for a group), the name and the pill next to it, and below it the network and the age.
    let lines: Vec<&str> = signal.lines().collect();
    let next_to_the_picture = |line: &str| line.chars().skip(5).collect::<String>();
    render_buffer(&mut app, 100, 30);
    let direct = picture_colors(&app, Rect::new(0, 0, 4, 2));
    let group = picture_colors(&app, Rect::new(0, 2, 4, 2));
    assert!(
        !direct.is_empty()
            && next_to_the_picture(lines[0]).starts_with("Alice Example")
            && sidebar_row(&signal, "Alice Example").ends_with(" 3 "),
        "{signal}"
    );
    let below = next_to_the_picture(&sidebar_row(&signal, "2 days ago"));
    assert!(
        below.starts_with(&second_row),
        "the same second row as on the All tab:\n{signal}"
    );
    assert!(
        !group.is_empty() && next_to_the_picture(lines[2]).contains("Very long group name"),
        "{signal}"
    );
    assert_ne!(direct, group, "a person, and two for a group");
    assert_eq!(app.hits.list_row_height, 2);
    insta::assert_snapshot!(signal);
}

#[test]
fn clicks_on_a_network_tab_map_through_the_two_rows_of_each_chat() {
    let (_dir, mut app) = fixture();
    for n in 0..40 {
        app.convs.push(with_activity(Conversation::new(
            format!("signal:extra{n}").parse().unwrap(),
            Network::Signal,
            ConvKind::Dm,
            format!("Extra {n}"),
        )));
    }
    actions::select_tab(&mut app, Some(Network::Signal));
    app.sidebar_sel = 0;
    render(&mut app, 100, 30);
    let list = app.hits.list;
    assert_eq!(app.hits.list_offset, 0);
    mouse(&mut app, LEFT, (list.x + 3, list.y + 1));
    assert_eq!(app.sidebar_sel, 0, "the second row of the first chat");
    mouse(&mut app, LEFT, (list.x + 3, list.y + 2));
    assert_eq!(app.sidebar_sel, 1, "the first row of the second chat");
    // Far down, the list scrolls so that the selection is the last chat shown.
    app.sidebar_sel = app.sidebar_items().len() - 1;
    render(&mut app, 100, 30);
    let per_page = usize::from(list.height / 2);
    assert_eq!(app.hits.list_offset, app.sidebar_sel + 1 - per_page);
    mouse(&mut app, LEFT, (list.x + 3, list.y));
    assert_eq!(app.sidebar_sel, app.hits.list_offset);
}

#[test]
fn a_click_on_the_spare_row_under_the_last_chat_opens_nothing() {
    let (_dir, mut app) = fixture();
    for n in 0..40 {
        app.convs.push(with_activity(Conversation::new(
            format!("signal:extra{n}").parse().unwrap(),
            Network::Signal,
            ConvKind::Dm,
            format!("Extra {n}"),
        )));
    }
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 0;
    // Find the height that gives the list an odd number of rows, and so one spare row.
    let height = (30..32)
        .find(|&height| {
            render(&mut app, 100, height);
            app.hits.list.height % 2 == 1
        })
        .unwrap();
    let s = render(&mut app, 100, height);
    let list = app.hits.list;
    let spare = list.bottom() - 1;
    let below = s.lines().nth(usize::from(spare)).unwrap_or_default();
    assert!(!below.contains("Extra"), "the spare row is empty:\n{s}");
    let open = app.open.clone();
    mouse(&mut app, LEFT, (list.x + 3, spare));
    assert_eq!(app.sidebar_sel, 0, "no chat under the spare row");
    assert_eq!(app.open, open);
    mouse(&mut app, LEFT, (list.x + 3, spare - 1));
    assert_eq!(
        app.sidebar_sel,
        usize::from(list.height / 2) - 1,
        "the last chat shown"
    );
}

#[tokio::test]
async fn a_network_tab_shows_the_picture_of_a_chat_once_it_is_decoded() {
    let (dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.convs[0].avatar = Some(png(dir.path(), "alice.png", 40, 40));
    actions::select_tab(&mut app, Some(Network::Signal));
    let pictured = |app: &mut App| picture_colors_after(app, 100, 30, Rect::new(0, 0, 4, 2));
    let stand_in = pictured(&mut app);
    assert!(
        !stand_in.is_empty() && !stand_in.contains(&PNG_COLOR),
        "the shared icon until the decode is done"
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while fake.settle(&mut app).await == 0 {}
    })
    .await
    .unwrap();
    assert!(
        pictured(&mut app).iter().all(|c| *c == PNG_COLOR),
        "the picture replaced the shared icon in the first two rows"
    );
    // The All tab shows the same two rows per chat with the picture.
    actions::select_tab(&mut app, None);
    assert!(pictured(&mut app).iter().all(|c| *c == PNG_COLOR));
    assert_eq!(app.hits.list_row_height, 2);
    // The finder keeps one row per chat, without pictures.
    press(&mut app, "f");
    assert!(picture_colors_after(&mut app, 100, 30, Rect::new(0, 0, 4, 1)).is_empty());
    assert_eq!(app.hits.list_row_height, 1);
}

#[test]
fn shift_h_and_l_cycle_the_tabs_and_wrap_around() {
    let (_dir, mut app) = fixture();
    for focus in [Focus::Sidebar, Focus::Timeline] {
        app.focus = focus;
        app.tab = None;
        press(&mut app, "L");
        assert_eq!(app.tab, Some(Network::Signal), "{focus:?}");
        press(&mut app, "L");
        assert_eq!(app.tab, Some(Network::Imessage), "{focus:?}");
        press(&mut app, "L");
        assert_eq!(app.tab, None, "{focus:?}: wraps to All");
        press(&mut app, "H");
        assert_eq!(app.tab, Some(Network::Imessage), "{focus:?}: wraps back");
    }
    app.focus = Focus::Composer;
    app.tab = None;
    press(&mut app, "HL");
    assert_eq!(app.tab, None);
    assert_eq!(
        app.composer.field.text(),
        "HL",
        "in the composer they are text"
    );
}

#[test]
fn switching_tabs_keeps_the_open_chat_or_opens_the_tabs_first() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    actions::select_tab(&mut app, Some(Network::Signal));
    assert_eq!(
        app.selected_conv().map(|c| c.id.clone()),
        Some(conv("signal:alice"))
    );
    assert!(app.pending_open.is_none(), "the open chat stays open");

    actions::select_tab(&mut app, Some(Network::Imessage));
    assert_eq!(app.sidebar_sel, 0);
    assert_eq!(
        app.selected_conv().map(|c| c.id.clone()),
        Some(conv("imessage:chat1"))
    );
    assert!(actions::flush_pending_open(
        &mut app,
        Instant::now() + Duration::from_secs(1)
    ));
    assert_eq!(app.open, Some(conv("imessage:chat1")));

    // A network without chats yet: an empty list, the open chat stays.
    app.accounts.push(account(
        "telegram",
        Network::Telegram,
        ConnState::Connecting,
    ));
    actions::select_tab(&mut app, Some(Network::Telegram));
    assert!(app.sidebar_items().is_empty() && app.pending_open.is_none());
    assert_eq!(app.open, Some(conv("imessage:chat1")));
    render(&mut app, 100, 30);
}

#[test]
fn a_left_click_on_a_tab_selects_it_and_other_clicks_do_nothing() {
    let (_dir, mut app) = fixture();
    render(&mut app, 100, 30);
    assert_eq!(app.hits.tabs.len(), 3);
    let r = tab_rect(&app, Some(Network::Imessage));
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Right),
        (r.x, r.y),
    );
    assert_eq!(app.tab, None, "only left clicks");
    mouse(&mut app, LEFT, (r.x + 1, r.y));
    assert_eq!(app.tab, Some(Network::Imessage));
    render(&mut app, 100, 30);
    mouse(&mut app, LEFT, (50, 10));
    assert_eq!(app.tab, Some(Network::Imessage), "outside the tabs");
    let r = tab_rect(&app, None);
    mouse(&mut app, LEFT, (r.x, r.y));
    assert_eq!(app.tab, None);
}

#[test]
fn a_click_on_a_chat_opens_it_at_once() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Timeline;
    render(&mut app, 100, 30);
    let list = app.hits.list;
    mouse(&mut app, LEFT, (list.x + 3, list.y + 2));
    assert_eq!(app.open, Some(conv("imessage:chat1")));
    assert_eq!((app.focus, app.sidebar_sel), (Focus::Sidebar, 1));
    assert!(app.pending_open.is_none(), "no debounce for a click");
    mouse(&mut app, LEFT, (list.x + 3, list.y + 8));
    assert_eq!(
        app.open,
        Some(conv("imessage:chat1")),
        "below the last chat"
    );
    assert_eq!(app.sidebar_sel, 1);
}

#[test]
fn signal_contacts_without_messages_leave_the_list_but_not_the_finder() {
    let (_dir, mut app) = fixture();
    let id = conv("signal:contact");
    app.convs.push(Conversation::new(
        id.clone(),
        Network::Signal,
        ConvKind::Dm,
        "Contact Only",
    ));
    let listed = |app: &App| app.sidebar_items().iter().any(|c| c.id == id);
    assert!(!listed(&app), "a contact without a message is hidden");
    press(&mut app, "f");
    press(&mut app, "contact");
    assert!(listed(&app), "the finder still finds it");
    handle_key(&mut app, key(KeyCode::Esc));
    app.open = Some(id.clone());
    assert!(listed(&app), "an open one stays in view");
    app.open = None;
    let row = app.convs.iter_mut().find(|c| c.id == id).unwrap();
    row.last_activity = 5;
    assert!(listed(&app), "a first message brings it");
}

#[test]
fn clicks_map_through_a_scrolled_list() {
    let (_dir, mut app) = fixture();
    for n in 0..40 {
        app.convs.push(with_activity(Conversation::new(
            format!("signal:extra{n}").parse().unwrap(),
            Network::Signal,
            ConvKind::Dm,
            format!("Extra {n}"),
        )));
    }
    app.sidebar_sel = app.convs.len() - 1;
    render(&mut app, 100, 30);
    let first = app.hits.list_offset;
    assert!(first > 0, "the list scrolled to keep the selection visible");
    let list = app.hits.list;
    mouse(&mut app, LEFT, (list.x + 3, list.y));
    assert_eq!(app.sidebar_sel, first);
    assert_eq!(
        app.open.as_ref(),
        Some(&app.sidebar_items()[first].id),
        "the chat in the clicked row"
    );
}

#[test]
fn clicks_move_the_focus_and_close_the_help() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    render(&mut app, 100, 30);
    let (main, composer) = (app.hits.main, app.hits.composer);
    mouse(&mut app, LEFT, (main.x + 5, main.y + 5));
    assert_eq!(app.focus, Focus::Timeline);
    mouse(&mut app, LEFT, (composer.x + 5, composer.y));
    assert_eq!(app.focus, Focus::Composer);

    app.show_help = true;
    mouse(&mut app, LEFT, (main.x + 5, main.y + 5));
    assert!(!app.show_help);
    assert_eq!(
        app.focus,
        Focus::Composer,
        "the closing click does nothing else"
    );

    app.open = None;
    app.focus = Focus::Sidebar;
    mouse(&mut app, LEFT, (main.x + 5, main.y + 5));
    mouse(&mut app, LEFT, (composer.x + 5, composer.y));
    assert_eq!(app.focus, Focus::Sidebar, "nothing open, nothing to focus");
}

#[test]
fn the_wheel_moves_the_list_or_chat_under_the_pointer() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Composer;
    render(&mut app, 100, 30);
    let (list, main, composer) = (app.hits.list, app.hits.main, app.hits.composer);
    mouse(
        &mut app,
        MouseEventKind::ScrollDown,
        (list.x + 3, list.y + 1),
    );
    assert_eq!(app.sidebar_sel, 1);
    assert!(
        app.pending_open.is_some(),
        "opens like j after the debounce"
    );
    assert_eq!(app.focus, Focus::Composer, "the focus stays");

    app.timeline.cursor = 5;
    let chat = (main.x + 5, main.y + 5);
    mouse(&mut app, MouseEventKind::ScrollUp, chat);
    assert_eq!(app.timeline.cursor, 4);
    mouse(&mut app, MouseEventKind::ScrollDown, chat);
    mouse(&mut app, MouseEventKind::ScrollDown, chat);
    assert_eq!(app.timeline.cursor, 5, "stops at the newest message");

    mouse(
        &mut app,
        MouseEventKind::ScrollDown,
        (composer.x + 5, composer.y),
    );
    app.show_help = true;
    mouse(
        &mut app,
        MouseEventKind::ScrollDown,
        (list.x + 3, list.y + 1),
    );
    assert_eq!(
        (app.sidebar_sel, app.timeline.cursor),
        (1, 5),
        "nothing else moves"
    );
    assert_eq!(
        app.composer.field.text(),
        "",
        "and the composer gets no text"
    );
}

#[test]
fn tabs_show_the_connection_state_and_the_current_one_on_the_selection_ground() {
    use ratatui::style::{Color, Modifier};
    let (_dir, mut app) = fixture();
    let buf = render_buffer(&mut app, 100, 30);
    let cell = |tab| {
        let r = tab_rect(&app, tab);
        buf[(r.x + 1, r.y)].clone()
    };
    assert_eq!(cell(Some(Network::Signal)).fg, Color::Green);
    assert_eq!(
        cell(None).fg,
        Color::Green,
        "All looks like a connected network"
    );
    assert_eq!(cell(Some(Network::Imessage)).fg, Color::Red);
    assert_eq!(
        cell(None).bg,
        Color::DarkGray,
        "the ground of a selected row"
    );
    assert!(cell(None).modifier.contains(Modifier::BOLD));
    assert!(
        !cell(None).modifier.contains(Modifier::REVERSED),
        "no block"
    );
    assert_eq!(cell(Some(Network::Signal)).bg, Color::Black, "the bar");
    assert!(
        !cell(Some(Network::Signal))
            .modifier
            .contains(Modifier::BOLD)
    );
    assert_eq!(cell(None).symbol(), "\u{F0AC}", "a globe for All");
}

#[test]
fn ctrl_b_hides_the_list_and_the_chat_takes_the_width() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    handle_key(&mut app, ctrl('b'));
    assert!(!app.panes.list_shown());
    assert_eq!(
        app.focus,
        Focus::Timeline,
        "the focus leaves the hidden list"
    );
    let s = render(&mut app, 100, 30);
    let lines: Vec<&str> = s.lines().collect();
    let above_the_bar = lines[..28].join("\n");
    assert!(
        !above_the_bar.contains('┬')
            && !above_the_bar.contains('│')
            && !above_the_bar.contains('┴'),
        "no divider without a list:\n{s}"
    );
    render_buffer(&mut app, 100, 30);
    assert!(
        lines[0]
            .chars()
            .skip(10)
            .collect::<String>()
            .starts_with(" Alice Example")
            && picture_colors(&app, Rect::new(0, 0, 1, 4)).is_empty()
            && !picture_colors(&app, Rect::new(1, 0, 8, 4)).is_empty(),
        "the header at the left edge, on the first row, with the stand-in in its box:\n{s}"
    );
    assert!(!s.contains("Family"), "the list is gone:\n{s}");
    assert!(app.hits.list.width == 0, "no list for the mouse");
    insta::assert_snapshot!(s);

    // Esc goes back to the list, so the list comes back.
    handle_key(&mut app, key(KeyCode::Esc));
    assert!(app.panes.list_shown() && app.focus == Focus::Sidebar);
    assert!(render(&mut app, 100, 30).contains("Family"));

    // In the composer too, and the finder shows the list again.
    app.focus = Focus::Composer;
    handle_key(&mut app, ctrl('b'));
    assert!(!app.panes.list_shown() && app.focus == Focus::Composer);
    handle_key(&mut app, key(KeyCode::Esc));
    press(&mut app, "f");
    assert!(app.panes.list_shown() && app.find.is_some());
    handle_key(&mut app, key(KeyCode::Esc));

    // Without an open chat there is nothing to look at: the list stays.
    app.open = None;
    app.focus = Focus::Sidebar;
    handle_key(&mut app, ctrl('b'));
    assert!(app.panes.list_shown());
}

#[test]
fn text_tabs_sit_in_the_bar_and_scroll_to_the_current_one_when_they_do_not_fit() {
    let (_dir, mut app) = fixture();
    app.cfg.icons = crate::config::Icons::Text;
    app.accounts
        .push(account("whatsapp", Network::Whatsapp, ConnState::Connected));
    app.accounts
        .push(account("telegram", Network::Telegram, ConnState::Connected));
    // At 100 columns all five tabs sit at the left edge of the bar, and the list starts on
    // the first row.
    let s = render(&mut app, 100, 30);
    let lines: Vec<&str> = s.lines().collect();
    assert_eq!(app.hits.tabs.len(), 5, "{s}");
    assert!(app.hits.tabs.iter().all(|(r, _)| r.y == 28), "{s}");
    assert!(
        lines[28].starts_with(" NORMAL  all  signal  imessage  whatsapp  telegram ")
            && lines[28].ends_with(" notify  daemon "),
        "the tabs after the mode, the icons at the right edge:\n{s}"
    );
    assert!(lines[0].contains("Alice Example"), "the list on top:\n{s}");
    // Narrower, the bar leaves out the tabs that have no room beside the mode, the time and
    // the icons. A left-out tab has an empty hit. The time and the icons stay whole.
    let right = " Thu 16 Nov 22:13  notify  daemon ";
    let shown = |app: &App| app.hits.tabs.iter().filter(|(r, _)| !r.is_empty()).count();
    for (width, count) in [(60, 2), (40, 0)] {
        let s = render(&mut app, width, 30);
        let bar = s.lines().nth(28).unwrap_or_default();
        assert_eq!(shown(&app), count, "{width} columns:\n{s}");
        assert!(!bar.contains("imessage"), "{width} columns:\n{s}");
        assert!(
            bar.ends_with(right),
            "the time and the icons whole at the right edge at {width} columns:\n{s}"
        );
        let right = u16::try_from(right.len()).unwrap_or(u16::MAX);
        assert!(
            app.hits
                .tabs
                .iter()
                .all(|(r, _)| r.right() <= width - right),
            "the tab hits stay inside the bar, before the time, at {width} columns:\n{s}"
        );
    }
    app.focus = Focus::Sidebar;
    app.tab = None;
    press(&mut app, "LLLL");
    assert_eq!(
        app.tab,
        Some(Network::Telegram),
        "L reaches a tab that is left out"
    );
    // The tabs scroll: the current tab shows, and its hit selects it.
    let s = render(&mut app, 60, 30);
    let bar = s.lines().nth(28).unwrap_or_default();
    assert!(
        bar.contains("telegram") && !bar.contains(" all "),
        "60 columns:\n{s}"
    );
    assert_eq!(
        shown(&app),
        1,
        "whatsapp and telegram need 20 cells, the room is 18:\n{s}"
    );
    let telegram = app.hits.tabs.iter().find(|(r, _)| !r.is_empty());
    assert_eq!(
        telegram.map(|(_, tab)| *tab),
        Some(Some(Network::Telegram)),
        "{s}"
    );
}

#[tokio::test]
async fn mark_all_read_on_a_network_tab_marks_only_that_network() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::MarkAllRead {
            account: Some(account),
        } if account == "signal" => Ok(Response::Count(2)),
        _ => anyhow::bail!("unexpected {req:?}"),
    });
    app.focus = Focus::Sidebar;
    actions::select_tab(&mut app, Some(Network::Signal));
    command(&mut app, "read-all");
    assert_eq!(fake.settle(&mut app).await, 1);
    assert_eq!(app.status.text, "2 chats marked read");
}

#[test]
fn a_hit_from_another_network_leaves_the_network_tab() {
    let (_dir, mut app) = fixture();
    let search = |id: &str, conv: &str| Search {
        query: "x".into(),
        results: vec![fixtures::message(id, conv, 0, false, "x")],
        sel: 0,
        editing: false,
        asked: None,
        scope: SearchScope::All,
    };
    actions::select_tab(&mut app, Some(Network::Signal));
    app.search = Some(search("signal:g:abcd:1", "signal:g:abcd"));
    actions::jump_to_result(&mut app);
    assert_eq!(app.tab, Some(Network::Signal), "a hit on this tab keeps it");
    assert_eq!(app.open, Some(conv("signal:g:abcd")));

    app.search = Some(search("imessage:chat1:9", "imessage:chat1"));
    actions::jump_to_result(&mut app);
    assert_eq!(app.tab, None);
    assert_eq!(app.open, Some(conv("imessage:chat1")));
    assert_eq!(
        app.selected_conv().map(|c| c.id.clone()),
        Some(conv("imessage:chat1"))
    );
}

#[test]
fn the_status_text_fills_the_command_line_under_the_bar() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    app.status.text = "Reported, blocked and deleted".into();
    let s = render(&mut app, 100, 30);
    let lines: Vec<&str> = s.lines().collect();
    assert_eq!(lines[29].trim_end(), "Reported, blocked and deleted");
    assert!(lines[28].contains(" NORMAL "), "{}", lines[28]);
    assert!(!s.contains("i to write") && !s.contains("? help"), "{s}");

    // Narrow: one letter in the block, the text cut to the width.
    app.status.text = "x".repeat(200);
    let s = render(&mut app, 40, 20);
    let lines: Vec<&str> = s.lines().collect();
    assert!(lines[18].contains(" N "), "{}", lines[18]);
    assert!(
        lines[19].starts_with("xxx") && lines[19].trim_end().ends_with('…'),
        "cut to fit:\n{}",
        lines[19]
    );
}

#[test]
fn every_tab_remembers_its_selected_chat() {
    let (_dir, mut app) = fixture();
    app.focus = Focus::Sidebar;
    let later = Instant::now() + Duration::from_secs(1);
    let selected = |app: &App| app.selected_conv().map(|c| c.id.to_string());
    // All: pick the group further down and open it.
    press(&mut app, "jj");
    actions::flush_pending_open(&mut app, later);
    assert_eq!(app.open, Some(conv("signal:g:abcd")));

    // iMessage opens its own chat. Back on All, the group is selected and opens again.
    press(&mut app, "LL");
    assert_eq!(app.tab, Some(Network::Imessage));
    actions::flush_pending_open(&mut app, later);
    assert_eq!(app.open, Some(conv("imessage:chat1")));
    press(&mut app, "L");
    assert_eq!(app.tab, None);
    assert_eq!(selected(&app).as_deref(), Some("signal:g:abcd"));
    assert!(actions::flush_pending_open(&mut app, later));
    assert_eq!(app.open, Some(conv("signal:g:abcd")));

    // Signal has no memory yet: the open chat is listed there, so it stays.
    press(&mut app, "L");
    assert_eq!(selected(&app).as_deref(), Some("signal:g:abcd"));
    assert!(app.pending_open.is_none());
    press(&mut app, "k");
    actions::flush_pending_open(&mut app, later);
    assert_eq!(app.open, Some(conv("signal:alice")));
    press(&mut app, "H");
    assert_eq!(
        selected(&app).as_deref(),
        Some("signal:g:abcd"),
        "All kept its own"
    );
    press(&mut app, "L");
    assert_eq!(
        selected(&app).as_deref(),
        Some("signal:alice"),
        "and Signal its own"
    );

    // A remembered chat that is gone falls back to the open chat, then the first.
    app.convs.retain(|c| c.id != conv("signal:g:abcd"));
    actions::flush_pending_open(&mut app, later);
    press(&mut app, "H");
    assert_eq!(selected(&app).as_deref(), Some("signal:alice"));
}

#[test]
fn a_full_chat_list_fills_down_to_the_status_bar() {
    let (_dir, mut app) = fixture();
    for n in 0..40 {
        app.convs.push(with_activity(Conversation::new(
            format!("signal:extra{n}").parse().unwrap(),
            Network::Signal,
            ConvKind::Dm,
            format!("Extra {n}"),
        )));
    }
    let s = render(&mut app, 100, 30);
    let lines: Vec<&str> = s.lines().collect();
    let bar = lines
        .iter()
        .position(|l| l.contains(" NORMAL "))
        .expect("the status bar");
    // Two rows per chat: the 27 rows of the list hold 13 chats, so the odd row stays empty
    // next to the empty row over the bar.
    let list = |at: usize| lines[at].chars().take(35).collect::<String>();
    assert!(
        list(bar - 3).contains(" ago")
            && list(bar - 2).trim().is_empty()
            && list(bar - 1).trim().is_empty(),
        "the list fills up to the odd row and the empty row over the bar:\n{s}"
    );
}

#[test]
fn status_lines_expire_after_a_few_seconds_unless_they_ask() {
    use crate::tui::actions::{STATUS_SHOWN_FOR, expire_status};
    let (_dir, mut app) = fixture();
    let t0 = Instant::now();
    app.status.text = "sent".into();
    assert!(!expire_status(&mut app, t0), "first seen");
    assert!(!expire_status(&mut app, t0 + STATUS_SHOWN_FOR / 2));
    app.status.text = "Queued".into();
    assert!(
        !expire_status(&mut app, t0 + STATUS_SHOWN_FOR),
        "a new text starts its own time"
    );
    assert!(!expire_status(
        &mut app,
        t0 + STATUS_SHOWN_FOR + STATUS_SHOWN_FOR / 2
    ));
    assert!(expire_status(&mut app, t0 + STATUS_SHOWN_FOR * 2));
    assert_eq!(app.status.text, "");
    assert!(
        !expire_status(&mut app, t0 + STATUS_SHOWN_FOR * 3),
        "nothing left"
    );

    // A pending confirmation keeps its question until it is answered.
    app.focus = Focus::Sidebar;
    command(&mut app, "block");
    assert!(matches!(app.status.asks(), Some(&Ask::Block(_))));
    let question = app.status.text.clone();
    assert!(!expire_status(&mut app, t0));
    assert!(!expire_status(&mut app, t0 + STATUS_SHOWN_FOR * 10));
    assert_eq!(app.status.text, question);
}

#[test]
fn only_the_last_esc_dismisses_the_status_line() {
    let (_dir, mut app) = fixture();
    let esc = |app: &mut App| handle_key(app, key(KeyCode::Esc));
    app.status.text = "something went wrong".into();
    app.focus = Focus::Composer;
    esc(&mut app);
    assert_eq!(
        app.status.text, "something went wrong",
        "esc leaves the composer"
    );
    app.focus = Focus::Timeline;
    esc(&mut app);
    assert_eq!(app.focus, Focus::Sidebar);
    assert_eq!(
        app.status.text, "something went wrong",
        "esc leaves the chat"
    );
    esc(&mut app);
    assert_eq!(app.status.text, "", "nothing left to leave: dismissed");

    app.status.text = "kept".into();
    app.show_help = true;
    esc(&mut app);
    assert!(!app.show_help);
    assert_eq!(
        app.status.text, "kept",
        "closing the help does nothing else"
    );

    command(&mut app, "block");
    esc(&mut app);
    assert!(app.status.question.is_none());
    assert_eq!(
        app.status.text, "block cancelled",
        "esc only cancels the question"
    );
    app.focus = Focus::Timeline;
    app.timeline.cursor = 1;
    command(&mut app, "delete");
    esc(&mut app);
    assert!(app.status.question.is_none());
    assert_eq!(
        (app.focus, app.status.text.as_str()),
        (Focus::Timeline, "delete cancelled")
    );
}

#[test]
fn the_selected_name_is_bold_and_a_read_name_is_not() {
    use ratatui::style::Modifier;
    let (_dir, mut app) = fixture();
    for c in &mut app.convs {
        c.unread = 0;
    }
    app.sidebar_sel = 1;
    let buf = render_buffer(&mut app, 100, 30);
    let list = app.hits.list;
    let bold = |at: usize| {
        let title = app.sidebar_items()[at].title.clone();
        let first = title.chars().next().unwrap().to_string();
        let y = list.y + u16::try_from((at - app.hits.list_offset) * 2).unwrap();
        let x = (list.x..list.right())
            .find(|&x| buf[(x, y)].symbol() == first)
            .unwrap_or_else(|| panic!("{title} is not on row {y}"));
        buf[(x, y)].modifier.contains(Modifier::BOLD)
    };
    assert!(bold(1), "the selected chat");
    assert!(!bold(0), "a read chat that is not selected");
}

#[tokio::test]
async fn the_list_pictures_dim_with_the_list_pane_and_a_focus_change_decodes_nothing() {
    use crate::tui::images::{avatar_key, stand_in_key};
    let (dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let alice = conv("signal:alice");
    let picture = png(dir.path(), "alice.png", 40, 40);
    app.update_convs(|convs| {
        if let Some(c) = convs.iter_mut().find(|c| c.id == alice) {
            c.avatar = Some(picture);
        }
    });
    let key = avatar_key(&alice);
    let alice_stand_in = stand_in_key(false, "Alice Example");
    let family = stand_in_key(true, "Family");
    // The forms of a picture in the list after the last render, `true` for the dimmed copy.
    // The list entry has two rows, and the header has four.
    let list_forms = |app: &App, key: &str| -> Vec<bool> {
        app.images
            .placed()
            .iter()
            .filter(|placed| placed.key == key && placed.cells.height <= 2)
            .map(|placed| placed.dimmed)
            .collect()
    };

    // The chat has the focus, and the picture still decodes: its stand-in shows dimmed.
    app.focus = Focus::Timeline;
    render(&mut app, 100, 30);
    assert!(app.images.is_pending(&key));
    assert_eq!(list_forms(&app, &alice_stand_in), [true]);
    assert_eq!(list_forms(&app, &family), [true]);
    for _ in 0..60 {
        fake.settle(&mut app).await;
        render(&mut app, 100, 30);
        if app.images.is_ready(&key) {
            break;
        }
    }
    assert!(
        app.images.is_ready(&key),
        "one decode for the list and the header"
    );
    render(&mut app, 100, 30);
    assert_eq!(list_forms(&app, &key), [true]);
    assert!(
        app.images
            .placed()
            .iter()
            .any(|placed| placed.key == key && placed.cells.height == 4 && !placed.dimmed),
        "the header keeps the bright copy"
    );
    let decodes = app.images.decodes_started();

    // The list gets the focus: the bright copies show at once.
    app.focus = Focus::Sidebar;
    render(&mut app, 100, 30);
    assert_eq!(list_forms(&app, &key), [false]);
    assert_eq!(list_forms(&app, &family), [false]);

    // The composer dims the list too, also in the narrow layout with the list above the chat.
    app.focus = Focus::Composer;
    render(&mut app, 50, 30);
    assert_eq!(list_forms(&app, &key), [true]);
    app.focus = Focus::Sidebar;
    render(&mut app, 50, 30);
    assert_eq!(list_forms(&app, &key), [false]);
    assert_eq!(
        app.images.decodes_started(),
        decodes,
        "a focus change decodes no file"
    );
    assert_eq!(fake.settle(&mut app).await, 0);
}
