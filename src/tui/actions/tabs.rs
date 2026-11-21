//! Network tabs and moving between chats.

use crate::model::{ConvId, Network};

use std::time::Instant;

use super::{close_search, open_selected};
use crate::tui::{App, Focus};

/// Show the conversations of `tab` and select the chat that it had when the user left it. Else,
/// if the open chat is listed there, select the open chat. Else select the first. A selection
/// that is not the open chat opens after the usual debounce.
pub(crate) fn select_tab(app: &mut App, tab: Option<Network>) {
    if app.tab == tab {
        return;
    }
    if app.search.is_some() {
        close_search(app);
    }
    if let Some(id) = app.selected_id() {
        app.tab_selection.insert(app.tab, id);
    }
    app.tab = tab;
    let sel = app
        .tab_selection
        .get(&tab)
        .and_then(|id| app.position_of(id))
        .or_else(|| app.open.as_ref().and_then(|id| app.position_of(id)))
        .unwrap_or(0);
    app.sidebar_sel = sel;
    if app
        .selected_conv()
        .is_some_and(|c| app.open.as_ref() != Some(&c.id))
    {
        app.pending_open = Some(Instant::now());
    }
}

/// Select `conv` in the list. If the chat is not on the current network tab, the TUI leaves that
/// tab for All. All remembers the selection of the tab for a later return. If the chat is not
/// listed, it returns false.
pub(crate) fn select_conv_anywhere(app: &mut App, conv: &ConvId) -> bool {
    let Some(network) = app.convs.iter().find(|c| &c.id == conv).map(|c| c.network) else {
        return false;
    };
    if app.tab.is_some_and(|n| n != network) {
        select_tab(app, None);
    }
    let Some(pos) = app.position_of(conv) else {
        return false;
    };
    app.sidebar_sel = pos;
    // The caller opens it (or it is open already): nothing is left for the debounce.
    app.pending_open = None;
    true
}

/// `ctrl+b`: hide the chat list in the minimal layout, or show it in the layout from before.
/// Hiding needs an open chat to look at. The focus leaves the hidden list for that chat. A key
/// that focuses the list again shows it (`keys::handle_key`).
pub(crate) fn toggle_list(app: &mut App) {
    if app.panes.list_shown() && app.open.is_none() {
        return;
    }
    app.panes.toggle_list();
    if !app.panes.list_shown() && app.focus == Focus::Sidebar {
        app.focus = Focus::Timeline;
    }
}

/// `B`: the other layout for this run. The config file keeps its own value.
pub(crate) const fn toggle_layout(app: &mut App) {
    app.panes.toggle_layout();
}

/// `H` / `L`: the previous or next tab, with a wrap-around.
pub(crate) fn cycle_tab(app: &mut App, forward: bool) {
    let tabs = app.tabs();
    let n = tabs.len();
    let i = tabs.iter().position(|t| *t == app.tab).unwrap_or(0);
    let next = if forward {
        (i + 1) % n
    } else {
        (i + n - 1) % n
    };
    select_tab(app, tabs[next]);
}

/// A click on a chat in the list: select it and open it at once, without the key debounce.
pub(crate) fn click_conversation(app: &mut App, index: usize) {
    if index >= app.sidebar_items().len() {
        return;
    }
    if app.search.is_some() {
        close_search(app);
    }
    app.sidebar_sel = index;
    app.focus = Focus::Sidebar;
    open_selected(app);
}

/// `u`: open the next unread chat of this tab at once, as a click does, and read it.
pub(crate) fn open_next_unread(app: &mut App) {
    let Some(index) = app.next_unread() else {
        let elsewhere = app.convs.iter().any(|c| app.wants_reading(c));
        app.status.notice(if elsewhere {
            "no unread chats in this tab"
        } else {
            "no unread chats"
        });
        return;
    };
    app.sidebar_sel = index;
    open_selected(app);
    app.focus = Focus::Timeline;
}
