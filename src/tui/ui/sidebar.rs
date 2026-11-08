//! Conversation list on the left: two rows per chat, its picture (or its generated stand-in)
//! next to the name and the unread pill, and below it the network, the age of the newest
//! activity and the markers. The finder keeps one row per chat: network marker, group marker, title,
//! markers, unread.

use std::path::PathBuf;

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph},
};

use super::{
    chat_row::{SecondRow, markers, spread},
    dim, group_marker, list_dimmed, network_color, network_label, selection,
};
use crate::{
    model::{ConvKind, Conversation},
    tui::{
        App, Focus,
        app::Hits,
        format::{display_width, one_line, truncate_width},
        images::{dimmed_list_stand_in_key, list_avatar_key, list_stand_in_key},
    },
};

/// The picture of a chat in the list: two rows high, four columns for a square one.
const PICTURE_COLS: u16 = 4;
const PICTURE_ROWS: u16 = 2;

/// Draws the list in `list_area` but its last row, which stays empty over the status bar (or
/// over the line to the chat in the narrow layout), without padding: the divider in
/// `ui::draw` frames it. Returns where it landed, for the mouse.
pub fn draw(f: &mut Frame<'_>, app: &mut App, list_area: Rect) -> Hits {
    let list_area = Rect {
        height: list_area.height.saturating_sub(1),
        ..list_area
    };
    if list_area.height == 0 || list_area.width < 4 {
        return Hits::default();
    }
    let no_accounts = app.cfg.accounts.is_empty() && app.accounts.is_empty();
    let two_rows = app.find.is_none() && !no_accounts && list_area.height >= PICTURE_ROWS;
    let (list_offset, list_row_height) = if two_rows {
        (draw_pictured_list(f, app, list_area), PICTURE_ROWS)
    } else {
        (draw_list(f, app, list_area), 1)
    };
    Hits {
        list: list_area,
        list_offset,
        list_row_height,
        ..Hits::default()
    }
}

/// One chat of the list, taken out of it so the pictures can be drawn: the image cache is
/// borrowed mutably while the chat is read.
struct Entry {
    key: String,
    avatar: Option<PathBuf>,
    group: bool,
    /// The whole title, for the color of the generated picture.
    name: String,
    /// The name and the unread pill at the right edge.
    title: Line<'static>,
    /// The network and the age, the markers at the right edge, as the chat header shows them.
    second: Line<'static>,
}

/// The list: two rows per chat, the picture at the left, the name and the unread pill on the
/// first row, the shared second row below. Returns the index of its first visible chat: the
/// selected one stays in view, at the bottom when the list scrolled.
fn draw_pictured_list(f: &mut Frame<'_>, app: &mut App, list_area: Rect) -> usize {
    let focused = app.focus == Focus::Sidebar;
    let dimmed = list_dimmed(app);
    let per_page = usize::from(list_area.height / PICTURE_ROWS).max(1);
    let offset = app.sidebar_sel.saturating_sub(per_page - 1);
    let text_width = usize::from(list_area.width.saturating_sub(PICTURE_COLS + 1));
    let entries: Vec<(usize, Entry)> = app
        .sidebar_items()
        .iter()
        .enumerate()
        .skip(offset)
        .take(per_page)
        .map(|(at, c)| (at, entry(app, c, at, text_width, focused)))
        .collect();
    for (slot, (at, entry)) in entries.into_iter().enumerate() {
        let y = list_area.y + u16::try_from(slot).unwrap_or(u16::MAX) * PICTURE_ROWS;
        let rows = Rect::new(list_area.x, y, list_area.width, PICTURE_ROWS).intersection(list_area);
        let picture = Rect::new(rows.x, rows.y, PICTURE_COLS.min(rows.width), rows.height);
        let text = Rect::new(
            rows.x + PICTURE_COLS + 1,
            rows.y,
            rows.width.saturating_sub(PICTURE_COLS + 1),
            rows.height,
        );
        let style = if at != app.sidebar_sel {
            Style::default()
        } else if focused {
            selection()
        } else {
            Style::default().bg(Color::DarkGray)
        };
        f.render_widget(Paragraph::new("").style(style), text);
        draw_picture(f, app, &entry, picture, dimmed);
        f.render_widget(
            Paragraph::new(entry.title).style(style),
            Rect { height: 1, ..text },
        );
        if text.height > 1 {
            let second = Rect {
                y: text.y + 1,
                height: 1,
                ..text
            };
            f.render_widget(Paragraph::new(entry.second).style(style), second);
        }
    }
    offset
}

/// The two rows of one chat in the list, placed in `width`: the name, bold while unread and
/// dimmed while the network no longer lists the chat, with the unread pill at the right edge,
/// then the shared second row.
fn entry(app: &App, c: &Conversation, at: usize, width: usize, focused: bool) -> Entry {
    let secondary = secondary(at == app.sidebar_sel, focused);
    let mut title_style = if c.unlisted {
        secondary
    } else {
        Style::default()
    };
    let mut pill = Vec::new();
    if c.unread > 0 {
        pill.push(Span::styled(format!(" {} ", c.unread), pill_style()));
    }
    // The selected name stays bold, so the open chat keeps its weight after its read.
    if c.unread > 0 || at == app.sidebar_sel {
        title_style = title_style.add_modifier(Modifier::BOLD);
    }
    let name = vec![Span::styled(one_line(&c.title), title_style)];
    let on_selection = at == app.sidebar_sel && focused;
    let second = SecondRow::of(app.cfg.icons, c, (app.now)(), secondary, on_selection);
    Entry {
        key: list_avatar_key(&c.id),
        avatar: c.avatar.clone(),
        group: c.kind == ConvKind::Group,
        name: c.title.clone(),
        title: spread(name, pill, width),
        second: spread(second.left, second.icons, width),
    }
}

/// The picture of the chat in its box, centered; the generated stand-in while there is none
/// or the decode runs, so the titles line up. While the list pane is `dimmed`, both draw in
/// their dimmed form, and a picture without its dimmed form shows the dimmed stand-in.
fn draw_picture(f: &mut Frame<'_>, app: &mut App, entry: &Entry, area: Rect, dimmed: bool) {
    let placed = entry.avatar.as_ref().and_then(|path| {
        let (cols, rows) = app
            .images
            .size_for_path(&entry.key, path, area.width, area.height)?;
        let place = centered(area, cols, rows);
        if dimmed {
            return app
                .images
                .render_path_dimmed(f, &entry.key, path, place)
                .then_some(());
        }
        app.images.render_path(f, &entry.key, path, place);
        Some(())
    });
    if placed.is_some() {
        return;
    }
    let key = if dimmed {
        dimmed_list_stand_in_key(entry.group, &entry.name)
    } else {
        list_stand_in_key(entry.group, &entry.name)
    };
    if let Some((cols, rows)) =
        app.images
            .size_for_stand_in(&key, entry.group, &entry.name, area.width, area.height)
    {
        app.images
            .render_stand_in(f, &key, centered(area, cols, rows));
    }
}

/// A box of `cols`×`rows` in the middle of `area`, as a picture sits in its place.
pub(super) fn centered(area: Rect, cols: u16, rows: u16) -> Rect {
    Rect::new(
        area.x + area.width.saturating_sub(cols) / 2,
        area.y + area.height.saturating_sub(rows) / 2,
        cols.min(area.width),
        rows.min(area.height),
    )
}

/// The unread count as a pill on the right edge.
fn pill_style() -> Style {
    Style::default()
        .fg(Color::Black)
        .bg(Color::Yellow)
        .add_modifier(Modifier::BOLD)
}

/// Secondary text (the second row, the markers, the title of a gone chat): dim, but readable on the
/// selected chat too. There the dark gray would vanish: the faint dark on the gray selection
/// of the focused list, the lighter gray on the dark gray ground of the unfocused one.
fn secondary(selected: bool, focused: bool) -> Style {
    match (selected, focused) {
        (false, _) => dim(),
        (true, true) => Style::default().add_modifier(Modifier::DIM),
        (true, false) => Style::default().fg(Color::Gray),
    }
}

/// What the list area says while no account is enabled, in the config or in the daemon.
const NO_ACCOUNTS: &str =
    "No account is enabled. Edit ~/.config/schnattr/config.toml, then run :reload.";

/// One row per chat, with the network marker: the finder, and a list one row high. Returns the
/// index of its first visible row.
fn draw_list(f: &mut Frame<'_>, app: &App, list_area: Rect) -> usize {
    if list_area.height < 1 {
        return 0;
    }
    if app.cfg.accounts.is_empty() && app.accounts.is_empty() {
        f.render_widget(
            Paragraph::new(NO_ACCOUNTS)
                .style(dim())
                .wrap(ratatui::widgets::Wrap { trim: true }),
            list_area,
        );
        return 0;
    }
    let focused = app.focus == Focus::Sidebar;
    let width = list_area.width as usize;
    let icons = app.cfg.icons;
    let items: Vec<ListItem<'_>> = app
        .sidebar_items()
        .iter()
        .enumerate()
        .map(|(at, c)| {
            // On a network tab every row is of that network: the marker only repeats it.
            // The finder lists every network.
            let badge = if app.tab.is_some() && app.find.is_none() {
                String::new()
            } else {
                network_label(icons, c.network)
            };
            let unread = if c.unread > 0 {
                format!(" {} ", c.unread)
            } else {
                String::new()
            };
            let kind = if c.kind == ConvKind::Group {
                group_marker(icons)
            } else {
                ""
            };
            // The title gives way first, then the markers: the pill always fits.
            let fixed = display_width(&badge) + display_width(kind) + unread.len();
            let markers = truncate_width(&markers(icons, c), width.saturating_sub(fixed));
            let avail = width.saturating_sub(fixed + display_width(&markers) + 1);
            let title = truncate_width(&one_line(&c.title), avail);
            // Unread rows: bold title and the count as a pill on the right edge, so they stand out.
            // A chat that the network no longer lists is dimmed: only the user keeps it.
            let secondary = secondary(at == app.sidebar_sel, focused);
            let title_style = if c.unlisted {
                secondary
            } else {
                Style::default()
            };
            let title_style = if unread.is_empty() && at != app.sidebar_sel {
                title_style
            } else {
                title_style.add_modifier(Modifier::BOLD)
            };
            let used = display_width(&badge)
                + display_width(kind)
                + display_width(&title)
                + display_width(&markers)
                + unread.len();
            let mut spans = vec![
                Span::styled(badge, Style::default().fg(network_color(c.network))),
                Span::raw(kind),
                Span::styled(title, title_style),
                Span::styled(markers, secondary),
            ];
            if !unread.is_empty() {
                spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
                spans.push(Span::styled(unread, pill_style()));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();
    let highlight = if focused {
        selection()
    } else {
        Style::default().bg(Color::DarkGray)
    };
    let list = List::new(items).highlight_style(highlight);
    let mut state = ListState::default().with_selected(Some(app.sidebar_sel));
    f.render_stateful_widget(list, list_area, &mut state);
    state.offset()
}
