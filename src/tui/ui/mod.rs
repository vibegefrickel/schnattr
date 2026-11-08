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

#[cfg(test)]
pub(crate) use help::COMMAND_TEXT_WIDTH;

use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::Color,
};

use super::{App, Focus, frame};
use crate::{
    config::Icons,
    model::{ConnState, Network, SearchScope},
};

/// The chat list and the chat from the top of the screen, with one line between them, side by
/// side. When the screen is narrower than `frame::NARROW_BELOW`, the list sits above the chat. The
/// status bar sits right under them, as in vim, with the network tabs at its left edge. The
/// omnibox is the last row. The omnibox grows with its text, up to eight rows, and leaves rows
/// for the chat above. The pane without the focus is dimmed.
pub fn draw(f: &mut Frame<'_>, app: &mut App) {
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
    let (list, split, main) = frame::split(middle, app.show_list);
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
    frame::divider(f.buffer_mut(), split);
    // The cells cannot dim a picture. So the list draws the dimmed form of its pictures itself
    // while it has no focus (`frame::Shade::Dimmed`).
    let inactive = if list_dimmed(app) { list } else { main };
    frame::dim_pane(f.buffer_mut(), app.show_list.then_some(inactive));
    if app.show_help {
        // The terminal draws the pictures above the text, so the box hides them.
        app.images.hide();
        help::draw(f, app.help);
    }
}

/// Whether `frame::dim_pane` dims the list: the list is on screen, and the chat or the composer
/// has the focus. The list then draws the dimmed form of its pictures.
fn list_dimmed(app: &App) -> bool {
    app.show_list && app.focus != Focus::Sidebar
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
