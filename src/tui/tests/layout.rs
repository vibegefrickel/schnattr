//! The maximal layout: the rounded boxes around the panes, their titles and colours, the areas
//! inside them, and the `B` key that switches the layout for one run.

use ratatui::{
    buffer::Buffer,
    layout::{Margin, Rect},
    style::{Color, Modifier},
};

use super::*;
use crate::tui::frame::Layout;

/// The fixture in the maximal layout.
fn maximal() -> (tempfile::TempDir, App, Fake) {
    let (dir, mut app, fake) = fixture_with_fake(|_| Ok(empty_page()));
    app.panes = frame::Panes::new(Layout::Maximal, app.panes.list_shown());
    (dir, app, fake)
}

/// The text of row `y` from column `x` on, `width` cells long.
fn cells(buf: &Buffer, x: u16, y: u16, width: u16) -> String {
    (x..x + width).map(|x| buf[(x, y)].symbol()).collect()
}

/// The colour of the four corners and of the middle of each side of `area`, without repeats.
fn border_colors(buf: &Buffer, area: Rect) -> Vec<Color> {
    let (right, bottom) = (area.right() - 1, area.bottom() - 1);
    let (middle_x, middle_y) = (area.x + area.width / 2, area.y + area.height / 2);
    let mut colors: Vec<Color> = [
        (area.x, area.y),
        (right, area.y),
        (area.x, bottom),
        (right, bottom),
        (middle_x, area.y),
        (middle_x, bottom),
        (area.x, middle_y),
        (right, middle_y),
    ]
    .iter()
    .map(|&at| buf[at].fg)
    .collect();
    colors.dedup();
    colors
}

/// The boxes at 100 x 30: the list box has the width of `frame::list_width`, and the chat box
/// touches it. The bar and the omnibox take the last two rows.
const LIST_BOX: Rect = Rect::new(0, 0, 36, 28);
const CHAT_BOX: Rect = Rect::new(36, 0, 64, 28);
/// The row of the rule under the chat header: the top border, then the four rows of the header.
const RULE_ROW: u16 = 5;

#[test]
fn snapshot_maximal_with_the_list_focused() {
    let (_dir, mut app, _fake) = maximal();
    app.focus = Focus::Sidebar;
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn snapshot_maximal_narrow() {
    let (_dir, mut app, _fake) = maximal();
    app.focus = Focus::Sidebar;
    insta::assert_snapshot!(render(&mut app, 50, 30));
}

#[test]
fn snapshot_maximal_without_the_list() {
    let (_dir, mut app, _fake) = maximal();
    app.focus = Focus::Timeline;
    handle_key(&mut app, ctrl('b'));
    assert_eq!(app.panes.layout(), Layout::Minimal, "ctrl+b sets minimal");
    assert!(!render(&mut app, 100, 30).contains('╭'));
    press(&mut app, "B");
    insta::assert_snapshot!(render(&mut app, 100, 30));
    handle_key(&mut app, ctrl('b'));
    assert!(app.panes.list_shown());
    assert_eq!(
        app.panes.layout(),
        Layout::Maximal,
        "the layout from before ctrl+b, after the B in between"
    );
}

#[test]
fn the_box_with_the_focus_takes_the_accent_and_the_other_is_dark_gray() {
    let accent = frame::accent;
    let (_dir, mut app, _fake) = maximal();
    let (width, height) = (100, 30);
    // The boxes and their titles, for each focus: the list, then the chat.
    let look = |app: &mut App| {
        let buf = render_buffer(app, width, height);
        (
            border_colors(&buf, LIST_BOX),
            border_colors(&buf, CHAT_BOX),
            buf[(LIST_BOX.x + 3, LIST_BOX.y)].fg,
            buf[(CHAT_BOX.x + 3, CHAT_BOX.y)].fg,
        )
    };
    app.focus = Focus::Sidebar;
    assert_eq!(
        look(&mut app),
        (
            vec![accent()],
            vec![Color::DarkGray],
            accent(),
            Color::DarkGray
        ),
        "list"
    );
    let chat = (
        vec![Color::DarkGray],
        vec![accent()],
        Color::DarkGray,
        accent(),
    );
    app.focus = Focus::Timeline;
    assert_eq!(look(&mut app), chat, "chat");
    app.focus = Focus::Composer;
    assert_eq!(look(&mut app), chat, "the composer writes to the chat");

    // The rule under the chat header meets the sides of the chat box in T pieces, in the colour
    // of the box.
    let rule = |app: &mut App| {
        let buf = render_buffer(app, width, height);
        let (left, right) = (&buf[(CHAT_BOX.x, RULE_ROW)], &buf[(99, RULE_ROW)]);
        (
            left.symbol().to_owned(),
            right.symbol().to_owned(),
            left.fg,
            right.fg,
        )
    };
    let joined = |color| ("├".to_owned(), "┤".to_owned(), color, color);
    assert_eq!(rule(&mut app), joined(accent()), "chat");
    app.focus = Focus::Sidebar;
    assert_eq!(rule(&mut app), joined(Color::DarkGray), "list");
    let buf = render_buffer(&mut app, width, height);
    assert_eq!(cells(&buf, CHAT_BOX.x, RULE_ROW, 4), "├───");
    // The dimmed chat pane does not dim its rule: it looks like the border.
    let border = &buf[(CHAT_BOX.x, RULE_ROW + 1)];
    for x in [CHAT_BOX.x, CHAT_BOX.x + 10, 99] {
        let cell = &buf[(x, RULE_ROW)];
        assert_eq!(
            (cell.fg, cell.modifier),
            (border.fg, border.modifier),
            "x {x}"
        );
    }
    app.focus = Focus::Composer;

    // Rounded corners, the titles in the top borders, and the boxes touch.
    let buf = render_buffer(&mut app, width, height);
    assert_eq!(app.hits.main, CHAT_BOX.inner(Margin::new(1, 1)));
    assert_eq!(cells(&buf, 0, 0, 13), "╭─ Contacts ─");
    assert_eq!(cells(&buf, 36, 0, 9), "╭─ Chat ─");
    assert_eq!(buf[(35, 0)].symbol(), "╮");
    assert_eq!(buf[(0, 27)].symbol(), "╰");
    assert_eq!(buf[(99, 27)].symbol(), "╯");
    // The pane without the focus stays dimmed inside its box.
    assert!(buf[(2, 1)].modifier.contains(Modifier::DIM));
    assert!(!buf[(38, 1)].modifier.contains(Modifier::DIM));
}

#[test]
fn the_right_box_says_search_while_it_shows_search_results() {
    let (_dir, mut app, _fake) = maximal();
    searching(&mut app);
    let buf = render_buffer(&mut app, 100, 30);
    assert_eq!(cells(&buf, CHAT_BOX.x, 0, 11), "╭─ Search ─");
    let inner = CHAT_BOX.inner(Margin::new(1, 1));
    assert_eq!(
        app.hits.results.intersection(inner),
        app.hits.results,
        "the results stay inside the box"
    );
}

#[test]
fn a_picture_of_the_chat_stays_inside_the_chat_box() {
    let (dir, mut app, _fake) = maximal();
    let mut m = fixtures::message("p", "signal:alice", 1_700_000_000_000, false, "photo");
    m.attachments.push(Attachment {
        filename: Some("beach.png".into()),
        width: Some(600),
        height: Some(400),
        local_path: Some(png(dir.path(), "beach.png", 600, 400)),
        ..Attachment::new("p:a0".into(), "image/png")
    });
    app.images
        .insert_decoded("p:a0".into(), Some(image::DynamicImage::new_rgb8(600, 400)));
    app.timeline.messages = vec![m];
    app.timeline.cursor = 0;
    app.timeline.unread_marker = None;
    app.timeline.top_line = None;
    app.focus = Focus::Timeline;
    render(&mut app, 100, 30);
    let inner = app.hits.main;
    assert_eq!(inner, CHAT_BOX.inner(Margin::new(1, 1)));
    let placed = app.images.placed();
    let picture: Vec<_> = placed.iter().filter(|p| p.key.starts_with("p:")).collect();
    assert!(!picture.is_empty(), "the picture is placed");
    for placed in placed {
        let pane = if placed.cells.x < inner.x {
            app.hits.list
        } else {
            inner
        };
        assert_eq!(
            placed.cells.intersection(pane),
            placed.cells,
            "{} stays inside its box",
            placed.key
        );
    }
}

#[tokio::test]
async fn a_click_on_a_list_row_opens_that_chat_inside_the_box() {
    let (_dir, mut app, _fake) = maximal();
    app.focus = Focus::Sidebar;
    render(&mut app, 100, 30);
    let list = app.hits.list;
    assert_eq!(
        (list.x, list.y, list.width),
        (1, 1, 34),
        "the area inside the list box"
    );
    // The top border holds no chat. The second chat starts two rows below the first.
    let first = app.sidebar_items()[0].id.clone();
    let second = app.sidebar_items()[1].id.clone();
    assert_eq!(app.hits.list_row((5, 0).into()), None, "the border");
    mouse(&mut app, LEFT, (5, list.y + 2));
    assert_eq!(app.open, Some(second));
    render(&mut app, 100, 30);
    mouse(&mut app, LEFT, (5, list.y + 1));
    assert_eq!(app.open, Some(first));
}

#[test]
fn shift_b_switches_the_layout_for_this_run() {
    let (_dir, mut app, _fake) = fixture_with_fake(|_| Ok(empty_page()));
    assert_eq!(app.panes.layout(), Layout::Minimal, "the fixture");
    app.focus = Focus::Sidebar;
    press(&mut app, "B");
    assert_eq!(app.panes.layout(), Layout::Maximal, "from the list");
    assert!(render(&mut app, 100, 30).starts_with("╭─ Contacts ─"));
    app.focus = Focus::Timeline;
    press(&mut app, "B");
    assert_eq!(app.panes.layout(), Layout::Minimal, "from the chat");
    assert!(!render(&mut app, 100, 30).contains('╭'));
    // In the composer, `B` is a letter.
    app.focus = Focus::Composer;
    press(&mut app, "B");
    assert_eq!(app.panes.layout(), Layout::Minimal, "the composer types it");
}
