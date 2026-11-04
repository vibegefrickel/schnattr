//! Conversation list on the left, under one tab per network: network marker (All tab only),
//! group marker, title, draft, pinned and muted markers, unread.

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph},
};

use super::{
    dim, draft_marker, group_marker, muted_marker, network_color, network_label, pinned_marker,
    state_color, unlisted_marker,
};
use crate::{
    config::Icons,
    model::{ConvKind, Conversation, Network},
    tui::{
        App, Focus,
        app::Hits,
        format::{display_width, truncate_width},
    },
};

/// Draws the tabs in `tabs_row` and the list in `list_area`, without padding: the divider and
/// the lines in `ui::draw` frame them. Returns where they landed, for the mouse.
pub fn draw(f: &mut Frame<'_>, app: &App, labels: &[Tab], tabs_row: Rect, list_area: Rect) -> Hits {
    let tabs = draw_tabs(f, app, labels, tabs_row);
    if list_area.height == 0 || list_area.width < 4 {
        return Hits {
            tabs,
            ..Hits::default()
        };
    }
    let list_offset = draw_list(f, app, list_area);
    Hits {
        tabs,
        list: list_area,
        list_offset,
        ..Hits::default()
    }
}

/// The globe for All, the network glyph (or name) for the rest.
fn tab_label(icons: Icons, tab: Option<Network>) -> String {
    match (icons, tab) {
        (Icons::Nerd, None) => "  \u{F0AC}  ".to_owned(), // fa-globe
        (Icons::Text, None) => "  all  ".to_owned(),
        (Icons::Nerd, Some(n)) => format!("  {}  ", n.icon()),
        (Icons::Text, Some(n)) => format!("  {}  ", n.name()),
    }
}

/// A tab: its label and its network (`None` for all).
pub(super) type Tab = (String, Option<Network>);

/// The label of each tab, with its network.
pub(super) fn tab_labels(app: &App) -> Vec<Tab> {
    app.tabs()
        .into_iter()
        .map(|t| (tab_label(app.cfg.icons, t), t))
        .collect()
}

/// How many rows the tabs take at this width: text tabs of many networks wrap.
pub(super) fn tab_rows(labels: &[Tab], width: u16) -> u16 {
    tab_layout(labels, Rect::new(0, 0, width, u16::MAX))
        .last()
        .map_or(1, |(r, _)| r.y + 1)
}

/// Left to right, wrapping onto another row when a label does not fit.
fn tab_layout(labels: &[Tab], area: Rect) -> Vec<(Rect, Option<Network>)> {
    let (mut x, mut y) = (area.x, area.y);
    let mut out = Vec::with_capacity(labels.len());
    for (label, tab) in labels {
        let w = u16::try_from(display_width(label))
            .unwrap_or(u16::MAX)
            .min(area.width);
        if x > area.x && x + w > area.right() {
            (x, y) = (area.x, y + 1);
        }
        out.push((Rect::new(x, y, w, 1), *tab));
        x += w;
    }
    out
}

/// One padded cell per tab, coloured by the network's connection state; the current one
/// reversed.
fn draw_tabs(
    f: &mut Frame<'_>,
    app: &App,
    labels: &[Tab],
    area: Rect,
) -> Vec<(Rect, Option<Network>)> {
    let hits = tab_layout(labels, area);
    for ((label, tab), (rect, _)) in labels.iter().zip(&hits) {
        if rect.bottom() > area.bottom() {
            break;
        }
        // All is always "connected": it only differs from the others when it is selected.
        let color = match tab {
            None => Color::Green,
            Some(n) => app.network_state(*n).map_or(Color::Reset, state_color),
        };
        let mut style = Style::default().fg(color);
        if *tab == app.tab {
            style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
        }
        f.render_widget(Paragraph::new(Span::styled(label.as_str(), style)), *rect);
    }
    hits.into_iter()
        .filter(|(r, _)| r.bottom() <= area.bottom())
        .collect()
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
