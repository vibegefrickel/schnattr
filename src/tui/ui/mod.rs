//! Drawing. `draw` lays out the screen; each widget has its own file. Nothing here mutates
//! state except the image cache (decoded pictures).

mod composer;
mod header;
mod help;
mod search;
mod sidebar;
pub(crate) mod timeline;

#[cfg(test)]
pub(crate) use help::COMMAND_TEXT_WIDTH;

use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
};

use super::{App, Focus};
use crate::{
    config::Icons,
    model::{ConnState, Network, SearchScope},
};

/// Below this width, the chat list sits above the chat instead of beside it, and the mode block
/// shrinks to one letter.
pub(super) const NARROW_BELOW: u16 = 60;

/// Where the chat list is next to the chat, with the one line between them.
#[derive(Clone, Copy)]
enum Split {
    /// `ctrl+b` hides it: the chat has the whole area.
    Hidden,
    /// Beside the chat, with a vertical divider (wide enough).
    Beside(Rect),
    /// Above the chat, a third of the height, with a horizontal line (narrow).
    Above(Rect),
}

/// The tabs on top (one row, more when text tabs wrap), then one line over the full width.
/// Below it, the chat list and the chat share one divider: side by side, or the list above the
/// chat when the screen is narrower than `NARROW_BELOW`. The composer spans the whole width at
/// the bottom, between its top line and its status line, and grows with its text, up to ten rows,
/// without starving the chat above.
pub fn draw(f: &mut Frame<'_>, app: &mut App) {
    let body = f.area();
    let max_composer = body.height.saturating_sub(6).clamp(3, 10);
    let composer_h = composer::lines(app, body.width)
        .saturating_add(2)
        .clamp(3, max_composer);
    let labels = sidebar::tab_labels(app);
    let [tabs, top, middle, composer] = Layout::vertical([
        Constraint::Length(sidebar::tab_rows(&labels, body.width)),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(composer_h),
    ])
    .areas(body);
    let (list, split, main) = split(app, middle);
    app.hits = sidebar::draw(f, app, &labels, tabs, list);
    app.hits.main = main;
    app.hits.composer = composer;
    let header_rule = if let Some(search) = &app.search {
        // The chat header stays over a search in that chat; the results take the place of the
        // timeline. A search over a network or all chats has nothing to do with the open chat.
        let top = if matches!(search.scope, SearchScope::Conversation(_)) && app.open.is_some() {
            header::draw_top(f, app, main)
        } else {
            None
        };
        let (below, rule) = match top {
            Some((below, rule)) => (below, Some(rule)),
            None => (main, None),
        };
        (app.hits.results, app.hits.results_offset) = search::draw(f, app, below);
        rule
    } else {
        header::draw_main(f, app, main)
    };
    composer::draw(f, app, composer);
    draw_lines(f, app, [top, composer], split, header_rule);
    if app.show_help {
        help::draw(f, app.help);
    }
}

/// The list, how it sits next to the chat, and the chat. A hidden list has no area.
fn split(app: &App, middle: Rect) -> (Rect, Split, Rect) {
    if !app.show_list {
        return (Rect::default(), Split::Hidden, middle);
    }
    if middle.width < NARROW_BELOW {
        let [list, line, main] = Layout::vertical([
            Constraint::Length(middle.height / 3),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .areas(middle);
        return (list, Split::Above(line), main);
    }
    let [list, divider, main] = Layout::horizontal([
        Constraint::Length(sidebar_width(middle.width)),
        Constraint::Length(1),
        Constraint::Min(10),
    ])
    .areas(middle);
    (list, Split::Beside(divider), main)
}

/// The shared lines: the one under the tabs (`┬` above a divider), the divider (`├` where the
/// rule of the chat header or the search meets it) and the joint `┴` in the composer's top line.
/// A line next to the focused part takes the focus color. With the list hidden, there is no
/// divider and no joint. With the list above the chat, the divider is a line over the full width
/// and there are no joints.
fn draw_lines(
    f: &mut Frame<'_>,
    app: &App,
    [top, composer]: [Rect; 2],
    split: Split,
    rule: Option<u16>,
) {
    let (list_focus, chat_focus) = focused_parts(app);
    let buf = f.buffer_mut();
    focus_input_top(buf, app, composer, split);
    let divider = match split {
        Split::Hidden => {
            horizontal(buf, top, chat_focus);
            return;
        }
        Split::Above(line) => {
            horizontal(buf, top, list_focus);
            horizontal(buf, line, list_focus || chat_focus);
            return;
        }
        Split::Beside(divider) => divider,
    };
    let x = divider.x;
    for cx in top.left()..top.right() {
        let symbol = if cx == x { "┬" } else { "─" };
        let focused = side_focused(cx, x, list_focus, chat_focus);
        if let Some(cell) = buf.cell_mut((cx, top.y)) {
            cell.set_symbol(symbol).set_style(border(focused));
        }
    }
    for y in divider.top()..divider.bottom() {
        let symbol = if Some(y) == rule { "├" } else { "│" };
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_symbol(symbol)
                .set_style(border(list_focus || chat_focus));
        }
    }
    // The composer's title is cut to the chat's width, so the joint stays free. The guard is for
    // a terminal too narrow for that.
    if composer.height > 0
        && let Some(cell) = buf.cell_mut((x, composer.y))
        && cell.symbol() == "─"
    {
        cell.set_symbol("┴");
    }
}

/// Whether the list and the chat have the focus.
fn focused_parts(app: &App) -> (bool, bool) {
    (
        app.focus == Focus::Sidebar,
        matches!(app.focus, Focus::Timeline | Focus::Search),
    )
}

/// Whether the line cell in column `cx` takes the focus color: the list side of a divider at
/// column `x` follows the list, the chat side the chat, and the joint either.
fn side_focused(cx: u16, x: u16, list_focus: bool, chat_focus: bool) -> bool {
    match cx.cmp(&x) {
        std::cmp::Ordering::Less => list_focus,
        std::cmp::Ordering::Equal => list_focus || chat_focus,
        std::cmp::Ordering::Greater => chat_focus,
    }
}

/// One line over the width of `row`, in the focus color when `focused`.
fn horizontal(buf: &mut Buffer, row: Rect, focused: bool) {
    for cx in row.left()..row.right() {
        if let Some(cell) = buf.cell_mut((cx, row.y)) {
            cell.set_symbol("─").set_style(border(focused));
        }
    }
}

/// The top line of the input box is the bottom edge of the list and of the chat: it takes the
/// focus color of the part above it, and the joint of either. The box keeps its own color while
/// it has the focus. The hint keeps its style: only the line cells change.
fn focus_input_top(buf: &mut Buffer, app: &App, composer: Rect, split: Split) {
    if app.mode().holds_the_box() {
        return;
    }
    let (list_focus, chat_focus) = focused_parts(app);
    for cx in composer.left()..composer.right() {
        let focused = match split {
            // Only the chat is above the box.
            Split::Hidden | Split::Above(_) => chat_focus,
            Split::Beside(divider) => side_focused(cx, divider.x, list_focus, chat_focus),
        };
        if let Some(cell) = buf.cell_mut((cx, composer.y))
            && cell.symbol() == "─"
        {
            cell.set_style(border(focused));
        }
    }
}

/// The columns of the chat list beside the chat: none while it is hidden or above the chat.
pub(super) fn list_width(app: &App, total: u16) -> u16 {
    if app.show_list && total >= NARROW_BELOW {
        sidebar_width(total)
    } else {
        0
    }
}

/// A quarter of the width, 36 to 48 columns (room for every network tab), but never wider
/// than the chat: below 72 columns both get half.
fn sidebar_width(total: u16) -> u16 {
    (total / 4).clamp(36, 48).min(total / 2)
}

pub fn network_color(n: Network) -> Color {
    match n {
        Network::Signal => Color::Blue,
        Network::Imessage => Color::Green,
        Network::Whatsapp => Color::LightGreen,
        Network::Telegram => Color::Cyan,
        Network::Slack => Color::LightMagenta,
    }
}

/// Network marker for lists: glyph plus a space, or a padded text badge.
fn network_label(icons: Icons, n: Network) -> String {
    match icons {
        Icons::Nerd => format!("{} ", n.icon()),
        Icons::Text => format!("{:<9}", n.name()),
    }
}

/// Connection state as a colour: the tabs show it on the network glyph.
fn state_color(state: &ConnState) -> Color {
    match state {
        ConnState::Connected => Color::Green,
        ConnState::Connecting => Color::Yellow,
        ConnState::Disconnected => Color::DarkGray,
        ConnState::LoggedOut | ConnState::Error(_) => Color::Red,
    }
}

fn border(focused: bool) -> Style {
    if focused {
        Style::default().fg(Color::Yellow)
    } else {
        dim()
    }
}

/// Secondary text: timestamps, hints, separators.
fn dim() -> Style {
    Style::default().fg(Color::DarkGray)
}

/// Marker in front of group conversations.
fn group_marker(icons: Icons) -> &'static str {
    match icons {
        Icons::Nerd => "\u{F000E} ", // md-account_multiple
        Icons::Text => "# ",
    }
}

/// Marker after the title of muted conversations.
fn muted_marker(icons: Icons) -> &'static str {
    match icons {
        Icons::Nerd => " \u{F0581}", // md-volume_off
        Icons::Text => " (muted)",
    }
}

/// Marker right after the title of conversations with a draft, before the pinned one.
fn draft_marker(icons: Icons) -> &'static str {
    match icons {
        Icons::Nerd => " \u{F03EB}", // md-pencil
        Icons::Text => " (draft)",
    }
}

/// Marker after all others, for conversations that the network no longer lists.
fn unlisted_marker(icons: Icons) -> &'static str {
    match icons {
        Icons::Nerd => " \u{F0164}", // md-cloud_off_outline
        Icons::Text => " (gone)",
    }
}

/// Marker after the title of pinned conversations, before the muted one.
fn pinned_marker(icons: Icons) -> &'static str {
    match icons {
        Icons::Nerd => " \u{F0403}", // md-pin
        Icons::Text => " (pinned)",
    }
}

#[cfg(test)]
mod tests {
    use super::sidebar_width;

    #[test]
    fn sidebar_yields_to_the_chat_on_narrow_terminals() {
        for (total, sidebar) in [
            (240, 48),
            (160, 40),
            (120, 36),
            (72, 36),
            (60, 30),
            (50, 25),
            (40, 20),
            (20, 10),
            (1, 0),
        ] {
            assert_eq!(sidebar_width(total), sidebar, "{total} columns");
            assert!(sidebar <= total - sidebar, "never wider than the chat");
        }
    }
}
