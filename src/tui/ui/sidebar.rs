//! Conversation list on the left: network marker (All tab only), group marker, title, draft,
//! pinned and muted markers, unread. On a network tab, each chat has two rows: its picture
//! (or a stand-in glyph) next to the title, and the age of its newest activity below.

use std::path::PathBuf;

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph},
};

use super::{
    dim, draft_marker, group_marker, muted_marker, network_color, network_label, pinned_marker,
    unlisted_marker,
};
use crate::{
    config::Icons,
    model::{ConvKind, Conversation},
    tui::{
        App, Focus,
        app::Hits,
        format::{age, display_width, truncate_width},
        images::list_avatar_key,
    },
};

/// The picture of a chat on a network tab: two rows high, four columns for a square one.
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
    let two_rows = app.tab.is_some() && app.find.is_none();
    let (list_offset, list_row_height) = if two_rows && list_area.height >= PICTURE_ROWS {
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

/// One chat of a network tab, taken out of the list so the pictures can be drawn: the image
/// cache is borrowed mutably while the chat is read.
struct Entry {
    key: String,
    avatar: Option<PathBuf>,
    group: bool,
    title: Line<'static>,
    unread: String,
    when: String,
    /// The style of the time and the markers: readable on the selected chat too.
    secondary: Style,
}

/// The list of a network tab: two rows per chat, the picture at the left, the title and the
/// unread count on the first row, the age of the newest activity on the second. Returns the
/// index of its first visible chat: the selected one stays in view, at the bottom when the
/// list scrolled.
fn draw_pictured_list(f: &mut Frame<'_>, app: &mut App, list_area: Rect) -> usize {
    let focused = app.focus == Focus::Sidebar;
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
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default().bg(Color::DarkGray)
        };
        f.render_widget(Paragraph::new("").style(style), text);
        draw_picture(f, app, &entry, picture);
        let first = Rect { height: 1, ..text };
        let unread = u16::try_from(entry.unread.len()).unwrap_or(u16::MAX);
        f.render_widget(Paragraph::new(entry.title).style(style), first);
        if unread > 0 && first.width > unread {
            let pill = Rect::new(first.right() - unread, first.y, unread, 1);
            f.render_widget(Paragraph::new(entry.unread).style(pill_style()), pill);
        }
        if text.height > 1 {
            let second = Rect {
                y: text.y + 1,
                height: 1,
                ..text
            };
            f.render_widget(
                Paragraph::new(Span::styled(entry.when, entry.secondary)).style(style),
                second,
            );
        }
    }
    offset
}

/// The texts of one chat on a network tab: the title with its markers, cut to `width`, the
/// unread pill and the age of the newest activity in words.
fn entry(app: &App, c: &Conversation, at: usize, width: usize, focused: bool) -> Entry {
    let icons = app.cfg.icons;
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
    let fixed = display_width(kind) + unread.len();
    let markers = truncate_width(&markers(icons, c), width.saturating_sub(fixed));
    let avail = width.saturating_sub(fixed + display_width(&markers) + 1);
    let title = truncate_width(&c.title, avail);
    let secondary = secondary(at == app.sidebar_sel, focused);
    let mut title_style = if c.unlisted {
        secondary
    } else {
        Style::default()
    };
    if !unread.is_empty() {
        title_style = title_style.add_modifier(Modifier::BOLD);
    }
    Entry {
        key: list_avatar_key(&c.id),
        avatar: c.avatar.clone(),
        group: c.kind == ConvKind::Group,
        title: Line::from(vec![
            Span::raw(kind),
            Span::styled(title, title_style),
            Span::styled(markers, secondary),
        ]),
        unread,
        when: age(c.last_activity, (app.now)()),
        secondary,
    }
}

/// The picture of the chat in its box, centered; the stand-in glyph while there is none or
/// the decode runs, so the titles line up.
fn draw_picture(f: &mut Frame<'_>, app: &mut App, entry: &Entry, area: Rect) {
    let placed = entry.avatar.as_ref().and_then(|path| {
        let (cols, rows) = app
            .images
            .size_for_path(&entry.key, path, area.width, area.height)?;
        let at = Rect::new(
            area.x + (area.width - cols) / 2,
            area.y + (area.height - rows) / 2,
            cols,
            rows,
        );
        app.images.render_path(f, &entry.key, path, at);
        Some(())
    });
    if placed.is_none() {
        draw_stand_in(f, app.cfg.icons, entry.group, area);
    }
}

/// The stand-in for a missing picture, centered in its box: a person for a direct chat, the
/// group glyph for a group, dim. A nerd glyph takes two cells, so it starts one left of the
/// middle.
pub(super) fn draw_stand_in(f: &mut Frame<'_>, icons: Icons, group: bool, area: Rect) {
    let glyph = match (icons, group) {
        (Icons::Nerd, false) => "\u{F0004}", // md-account
        (Icons::Nerd, true) => "\u{F000E}",  // md-account_multiple
        (Icons::Text, false) => "o",
        (Icons::Text, true) => "#",
    };
    let cols = if icons == Icons::Nerd { 2 } else { 1 };
    if area.width < cols || area.height == 0 {
        return;
    }
    let at = Rect::new(
        area.x + (area.width - cols) / 2,
        area.y + (area.height - 1) / 2,
        cols,
        1,
    );
    f.render_widget(Paragraph::new(Span::styled(glyph, dim())), at);
}

/// The unread count as a pill on the right edge.
fn pill_style() -> Style {
    Style::default()
        .fg(Color::Black)
        .bg(Color::Yellow)
        .add_modifier(Modifier::BOLD)
}

/// What follows a title: draft, pinned, muted and unlisted markers, in that order.
fn markers(icons: Icons, c: &Conversation) -> String {
    [
        (c.draft.is_some(), draft_marker(icons)),
        (c.pinned, pinned_marker(icons)),
        (c.muted, muted_marker(icons)),
        (c.unlisted, unlisted_marker(icons)),
    ]
    .into_iter()
    .filter_map(|(on, marker)| on.then_some(marker))
    .collect()
}

/// Secondary text (the time, the markers, the title of a gone chat): dim, but readable on the
/// selected chat too. There the dark gray would vanish: faint on the reverse video of the
/// focused list, the lighter gray on the dark gray ground of the unfocused one.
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

/// The list under the tabs; returns the index of its first visible row.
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
            let title = truncate_width(&c.title, avail);
            // Unread rows: bold title and the count as a pill on the right edge, so they stand out.
            // A chat that the network no longer lists is dimmed: only the user keeps it.
            let secondary = secondary(at == app.sidebar_sel, focused);
            let title_style = if c.unlisted {
                secondary
            } else {
                Style::default()
            };
            let title_style = if unread.is_empty() {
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
        Style::default().add_modifier(Modifier::REVERSED)
    } else {
        Style::default().bg(Color::DarkGray)
    };
    let list = List::new(items).highlight_style(highlight);
    let mut state = ListState::default().with_selected(Some(app.sidebar_sel));
    f.render_stateful_widget(list, list_area, &mut state);
    state.offset()
}
