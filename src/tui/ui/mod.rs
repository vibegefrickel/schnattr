//! Drawing. `draw` lays out the screen. Each widget has its own file. Nothing here mutates
//! state except the image cache (decoded pictures).

mod chat_row;
mod composer;
mod header;
mod help;
mod search;
mod sidebar;
mod status;
pub(crate) mod timeline;

#[cfg(test)]
pub(crate) use help::COMMAND_TEXT_WIDTH;

use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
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

/// The chat list and the chat from the top of the screen, with one line between them, side by
/// side. When the screen is narrower than `NARROW_BELOW`, the list sits above the chat. The
/// status bar sits right under them, as in vim, with the network tabs at its left edge. The
/// omnibox is the last row. The omnibox grows with its text, up to eight rows, and leaves rows
/// for the chat above. The pane without the focus is dimmed.
pub fn draw(f: &mut Frame<'_>, app: &mut App) {
    app.images.begin_frame();
    let body = f.area();
    let max_input = body.height.saturating_sub(5).clamp(1, 8);
    let input_h = composer::lines(app, body.width).clamp(1, max_input);
    let [middle, bar, input] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(input_h),
    ])
    .areas(body);
    let (list, split, main) = split(app, middle);
    app.hits = sidebar::draw(f, app, list);
    app.hits.main = main;
    app.hits.composer = input;
    if let Some(search) = &app.search {
        // The chat header stays over a search in that chat. The results take the place of the
        // timeline. A search over a network or all chats has nothing to do with the open chat.
        let below = if matches!(search.scope, SearchScope::Conversation(_)) && app.open.is_some() {
            header::draw_top(f, app, main).unwrap_or(main)
        } else {
            main
        };
        (app.hits.results, app.hits.results_offset) = search::draw(f, app, below);
    } else {
        header::draw_main(f, app, main);
    }
    app.hits.tabs = status::draw_bar(f, app, bar);
    composer::draw(f, app, input);
    draw_divider(f, split);
    dim_pane(f.buffer_mut(), app, list, main);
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

/// The one line between the list and the chat: vertical beside it, horizontal above it, down
/// to the status bar, with no joints. With the list hidden, there is none.
fn draw_divider(f: &mut Frame<'_>, split: Split) {
    let buf = f.buffer_mut();
    let (area, symbol) = match split {
        Split::Hidden => return,
        Split::Beside(divider) => (divider, "│"),
        Split::Above(line) => (line, "─"),
    };
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_symbol(symbol).set_style(dim());
            }
        }
    }
}

/// The pane without the focus is faint: the list while the chat or the composer has the focus,
/// the chat while the list has it. With the list hidden there is one pane, and nothing to tell
/// apart. The cells cannot dim a picture, because the terminal draws it over them. So the list
/// draws the dimmed form of its pictures itself (`list_dimmed`).
fn dim_pane(buf: &mut Buffer, app: &App, list: Rect, main: Rect) {
    if !app.show_list {
        return;
    }
    let inactive = if list_dimmed(app) { list } else { main };
    let faint = Style::default().add_modifier(Modifier::DIM);
    for y in inactive.top()..inactive.bottom() {
        for x in inactive.left()..inactive.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_style(faint);
            }
        }
    }
}

/// Whether `dim_pane` dims the list: the list is on screen, and the chat or the composer has the
/// focus. The list then draws the dimmed form of its pictures.
fn list_dimmed(app: &App) -> bool {
    app.show_list && app.focus != Focus::Sidebar
}

/// Three tenths of the width, at least 36 columns (room for every network tab and the two rows
/// of a chat). The list is never wider than the chat: below 72 columns, both get half.
fn sidebar_width(total: u16) -> u16 {
    let share = u16::try_from(u32::from(total) * 3 / 10).unwrap_or(u16::MAX);
    share.max(36).min(total / 2)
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

/// Secondary text: timestamps, hints, separators.
fn dim() -> Style {
    Style::default().fg(Color::DarkGray)
}

/// The selected row in a focused pane: the dark of the palette on its gray (slot 7). A terminal
/// multiplexer such as herdr draws its active tab in the same way. It is not reverse video.
/// Reverse video takes the bright text color as the ground, which is brighter than the rest of
/// the screen.
fn selection() -> Style {
    Style::default().fg(Color::Black).bg(Color::Gray)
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
    fn sidebar_takes_three_tenths_and_yields_to_the_chat_on_narrow_terminals() {
        for (total, sidebar) in [
            (u16::MAX, 19_660),
            (220, 66),
            (160, 48),
            (120, 36),
            (100, 36),
            (80, 36),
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
