//! Conversation list on the left: network marker (All tab only), group marker, title, draft,
//! pinned and muted markers, unread.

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
        format::{display_width, truncate_width},
    },
};

/// Draws the list in `list_area` but its last row, which stays empty over the status bar (or
/// over the line to the chat in the narrow layout), without padding: the divider in
/// `ui::draw` frames it. Returns where it landed, for the mouse.
pub fn draw(f: &mut Frame<'_>, app: &App, list_area: Rect) -> Hits {
    let list_area = Rect {
        height: list_area.height.saturating_sub(1),
        ..list_area
    };
    if list_area.height == 0 || list_area.width < 4 {
        return Hits::default();
    }
    let list_offset = draw_list(f, app, list_area);
    Hits {
        list: list_area,
        list_offset,
        ..Hits::default()
    }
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

/// The title of a chat that the network no longer lists. On the selected row of an unfocused
/// list, the highlight is dark gray too, so the title is faint there instead.
fn unlisted_title(on_highlight: bool) -> Style {
    if on_highlight {
        Style::default().add_modifier(Modifier::DIM)
    } else {
        dim()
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
            let title_style = if c.unlisted {
                unlisted_title(!focused && at == app.sidebar_sel)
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
                Span::styled(markers, dim()),
            ];
            if !unread.is_empty() {
                spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
                spans.push(Span::styled(
                    unread,
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ));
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
