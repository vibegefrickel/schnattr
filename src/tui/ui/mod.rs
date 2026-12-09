//! Drawing. `draw` lays out the screen. Each widget has its own file. Nothing here mutates
//! state except the image cache (decoded pictures).

mod chat_row;
mod composer;
mod header;
mod help;
mod pictures;
mod search;
mod sidebar;
mod status;
pub(crate) mod timeline;

pub(super) use header::is_network_id;
#[cfg(test)]
pub(crate) use help::COMMAND_TEXT_WIDTH;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Color,
};

use super::{App, Focus, frame};
use crate::{
    config::Icons,
    model::{ConnState, Network, SearchScope},
};

/// The chat list and the chat from the top of the screen, side by side, with one line between them
/// or each in a box (`frame::Layout`). When the screen is narrower than `frame::NARROW_BELOW`,
/// the list sits above the chat. The status bar sits right under them, as in vim, with the
/// network tabs at its left edge. The omnibox is the last row. The omnibox grows with its text,
/// up to eight rows, and leaves rows for the chat above. The pane without the focus is dimmed.
pub(super) fn draw(f: &mut Frame<'_>, app: &mut App) {
    let body = f.area();
    app.images.begin_frame(body);
    let max_input = body.height.saturating_sub(5).clamp(1, 8);
    let input_h = composer::lines(app, body.width).clamp(1, max_input);
    let [middle, bar, input] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(input_h),
    ])
    .areas(body);
    let (list, main) = panes(f, app, middle);
    app.hits = sidebar::draw(f, app, list);
    app.hits.main = main;
    app.hits.composer = input;
    let below_header = if let Some(search) = &app.search {
        // The chat header stays over a search in that chat. The results take the place of the
        // timeline. A search over a network or all chats has nothing to do with the open chat.
        let below = if matches!(search.scope, SearchScope::Conversation(_)) && app.open.is_some() {
            header::draw_top(f, app, main)
        } else {
            None
        };
        (app.hits.results, app.hits.results_offset) = search::draw(f, app, below.unwrap_or(main));
        below
    } else {
        header::draw_main(f, app, main)
    };
    app.hits.tabs = status::draw_bar(f, app, bar);
    composer::draw(f, app, input);
    // The cells cannot dim a picture. So each pane draws the dimmed form of its pictures itself
    // while it is dimmed (`list_dimmed`, `chat_dimmed`).
    let inactive = if list_dimmed(app) { list } else { main };
    frame::dim_pane(f.buffer_mut(), app.panes.list_shown().then_some(inactive));
    // After the dimming: the joined rule is part of the box, so it keeps the color of the border.
    if let Some(below) = below_header {
        join_header_rule(f, app, middle, below.y.saturating_sub(1));
    }
    if app.show_help {
        // The terminal draws the pictures above the text, so they go under the cells, and the
        // ground of the box covers them.
        app.images.cover();
        help::draw(f, app.help);
    }
}

/// The list and the main pane in `middle`, with the divider of the minimal layout or the boxes
/// of the maximal layout drawn around them. In the maximal layout, the panes are the areas
/// inside the boxes, so the text, the pictures and the click areas stay inside.
fn panes(f: &mut Frame<'_>, app: &App, middle: Rect) -> (Rect, Rect) {
    if app.panes.layout() == frame::Layout::Minimal {
        let (list, split, main) = frame::split(middle, app.panes.list_shown());
        frame::divider(f.buffer_mut(), split);
        return (list, main);
    }
    let (list_box, main_box) = frame::split_boxed(middle, app.panes.list_shown());
    let main_title = if app.search.is_some() {
        "Search"
    } else {
        "Chat"
    };
    let main = frame::pane_box(f.buffer_mut(), main_box, main_title, !list_active(app));
    if !app.panes.list_shown() {
        return (list_box, main);
    }
    let list = frame::pane_box(f.buffer_mut(), list_box, "Contacts", list_active(app));
    (list, main)
}

/// In the maximal layout, the rule under the chat header at row `y` meets the sides of the chat
/// box. The minimal layout has no box to join.
fn join_header_rule(f: &mut Frame<'_>, app: &App, middle: Rect, y: u16) {
    if app.panes.layout() == frame::Layout::Minimal {
        return;
    }
    let (_, main_box) = frame::split_boxed(middle, app.panes.list_shown());
    frame::join_rule(f.buffer_mut(), main_box, y, !list_active(app));
}

/// The empty rows at the bottom of the list and the timeline. The minimal layout keeps one over
/// the status bar. In the maximal layout, the bottom border of the box does that work.
fn spare_rows(app: &App) -> u16 {
    u16::from(app.panes.layout() == frame::Layout::Minimal)
}

/// Whether the list box is the box with the focus (the accent). Else the chat box is, also while
/// the composer has the focus.
fn list_active(app: &App) -> bool {
    app.panes.list_shown() && app.focus == Focus::Sidebar
}

/// Whether `frame::dim_pane` dims the list: the list is on screen, and the chat or the composer
/// has the focus. The list then draws the dimmed form of its pictures.
fn list_dimmed(app: &App) -> bool {
    app.panes.list_shown() && app.focus != Focus::Sidebar
}

/// Whether `frame::dim_pane` dims the chat: the list is on screen and has the focus. The header
/// and the timeline then place the dimmed copies of their pictures.
fn chat_dimmed(app: &App) -> bool {
    list_active(app)
}

pub(super) const fn network_color(n: Network) -> Color {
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
const fn state_color(state: &ConnState) -> Color {
    match state {
        ConnState::Connected => Color::Green,
        ConnState::Connecting => Color::Yellow,
        ConnState::Disconnected => Color::DarkGray,
        ConnState::LoggedOut | ConnState::Error(_) => Color::Red,
    }
}

/// Marker in front of group conversations.
const fn group_marker(icons: Icons) -> &'static str {
    match icons {
        Icons::Nerd => "\u{F000E} ", // md-account_multiple
        Icons::Text => "# ",
    }
}

/// Marker after the title of muted conversations.
const fn muted_marker(icons: Icons) -> &'static str {
    match icons {
        Icons::Nerd => " \u{F0581}", // md-volume_off
        Icons::Text => " (muted)",
    }
}

/// Marker right after the title of conversations with a draft, before the pinned one.
const fn draft_marker(icons: Icons) -> &'static str {
    match icons {
        Icons::Nerd => " \u{F03EB}", // md-pencil
        Icons::Text => " (draft)",
    }
}

/// Marker after all others, for conversations that the network no longer lists.
const fn unlisted_marker(icons: Icons) -> &'static str {
    match icons {
        Icons::Nerd => " \u{F0164}", // md-cloud_off_outline
        Icons::Text => " (gone)",
    }
}

/// Marker after the title of pinned conversations, before the muted one.
const fn pinned_marker(icons: Icons) -> &'static str {
    match icons {
        Icons::Nerd => " \u{F0403}", // md-pin
        Icons::Text => " (pinned)",
    }
}
