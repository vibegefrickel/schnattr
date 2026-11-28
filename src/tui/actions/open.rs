//! Opening chats and paging their history.

use crate::{
    ipc::{Request, Response},
    model::{ConvId, SearchScope},
};

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use super::{run_search, select_tab};
use crate::tui::{
    App, Focus,
    app::{ComposerMode, HISTORY_PAGE, SEARCH_LIMIT},
    drafts, find,
    tasks::{self, Msg, Page},
};

/// When no further key arrives for this long, sidebar movement opens the selected conversation.
pub(crate) const OPEN_DEBOUNCE: Duration = Duration::from_millis(80);

/// Open the conversation under the sidebar cursor and fetch its newest history page.
pub(crate) fn open_selected(app: &mut App) {
    app.pending_open = None;
    let Some(conv) = app.selected_id() else {
        return;
    };
    if app.open.as_ref() == Some(&conv) {
        return;
    }
    open_conversation(app, conv, None);
}

/// A click on the notification of `conv`. Leave whatever covers the chat (help, finder,
/// search, command line, a question). Open the chat in normal mode, as the finder does. If the
/// list has no such chat, it returns false.
pub(crate) fn open_chat(app: &mut App, conv: &ConvId) -> bool {
    // A recording keeps its chat: only enter or esc ends it.
    if app.records() {
        return false;
    }
    app.show_help = false;
    app.command = None;
    if let Some(q) = app.status.question.take() {
        app.status.text = q.cancelled().into();
    }
    find::close(app);
    app.search = None;
    open_anywhere(app, conv)
}

/// Open `conv` in normal mode, from any tab. Only the user enters insert mode (`i`, `r`). The chat opens before the TUI asks the list for its
/// row. The list hides a Signal contact without a message until it is the open chat
/// (`app::list::is_empty_contact`). The finder shows such a chat. If the list has no such chat, it
/// returns false.
pub(crate) fn open_anywhere(app: &mut App, conv: &ConvId) -> bool {
    let Some(network) = app.convs.iter().find(|c| &c.id == conv).map(|c| c.network) else {
        return false;
    };
    if app.tab.is_some_and(|n| n != network) {
        select_tab(app, None);
    }
    if app.open.as_ref() != Some(conv) {
        open_conversation(app, conv.clone(), None);
    }
    app.pending_open = None;
    app.sidebar_sel = app.position_of(conv).unwrap_or(0);
    // A chat that just opened has no messages yet (its history page marks it read on arrival).
    // This only marks a chat that was open already.
    mark_read(app);
    app.focus = Focus::Timeline;
    app.leave_hidden_mode();
    true
}

/// Open the selection, unless the finder covers the list. The highlight of the finder is a
/// match, not a choice, so the open waits until the user leaves the finder.
fn open_selected_or_defer(app: &mut App) {
    if app.find.is_some() {
        app.pending_open = Some(Instant::now());
    } else {
        open_selected(app);
    }
}

/// From the event loop tick: open the selection after the debounce. If it opens it, it returns
/// true. While the finder is open, the open stays pending, so esc opens the restored selection,
/// not a match.
pub(crate) fn flush_pending_open(app: &mut App, now: Instant) -> bool {
    if app.find.is_some()
        || app
            .pending_open
            .is_none_or(|t| now.duration_since(t) < OPEN_DEBOUNCE)
    {
        return false;
    }
    open_selected(app);
    true
}

/// Fetch the open conversation again from scratch (after a reconnect or a missed-events resync).
pub(crate) fn reopen(app: &mut App) {
    if let Some(conv) = app.open.clone() {
        open_conversation(app, conv, None);
    }
}

/// Close the open chat (gone from the list): empty timeline, the focus back on the list. The
/// chat that is now under the selection opens after the usual debounce.
pub(crate) fn close_open(app: &mut App) {
    if let Some(conv) = app.open.take() {
        drafts::forget(app, &conv);
    }
    app.timeline.messages.clear();
    app.timeline.unread_marker = None;
    app.timeline.cursor = 0;
    if app.focus != Focus::Search {
        app.focus = Focus::Sidebar;
    }
    if !app.sidebar_items().is_empty() {
        app.pending_open = Some(Instant::now());
    }
}

/// `from` joined `into` (the network re-keyed the chat). The selection, the remembered tab
/// selections, an unsaved draft and the open chat (at the newest page of `into`) go with it. If
/// `into` is not listed, it returns false and changes nothing.
pub(crate) fn follow_merge(app: &mut App, from: &ConvId, into: &ConvId) -> bool {
    if !app.convs.iter().any(|c| &c.id == into) {
        return false;
    }
    let selected = app.selected_id().as_ref() == Some(from);
    for remembered in app.tab_selection.values_mut().filter(|id| *id == from) {
        remembered.clone_from(into);
    }
    drafts::follow(app, from, into);
    app.update_convs(|convs| convs.retain(|c| &c.id != from));
    if selected && let Some(pos) = app.position_of(into) {
        app.sidebar_sel = pos;
    }
    if app.open.as_ref() == Some(from) {
        open_conversation(app, into.clone(), None);
    }
    follow_merge_in_search(app, from, into);
    true
}

/// Hits in `from` name ids that are gone. The TUI asks a search on screen again (the hits are
/// under `into` now). A search that the user edits only loses them. A search in `from` searches
/// `into`.
fn follow_merge_in_search(app: &mut App, from: &ConvId, into: &ConvId) {
    let Some(s) = app.search.as_mut() else {
        return;
    };
    if matches!(&s.scope, SearchScope::Conversation(c) if c == from) {
        s.scope = SearchScope::Conversation(into.clone());
    }
    if !s.results.iter().any(|m| &m.conv == from) {
        return;
    }
    if s.editing {
        s.results.retain(|m| &m.conv != from);
        s.sel = s.sel.min(s.results.len().saturating_sub(1));
    } else {
        let query = s.query.text().to_owned();
        run_search(app, query, SEARCH_LIMIT);
    }
}

/// A fresh conversation list arrived. If the list no longer has the open chat, the chat closes
/// and the selection goes to the first chat. If the list still has it, the chat gets a draft
/// that the daemon missed again. When `reopen_open` asks for that (after a resync), the TUI
/// fetches the chat again. With no chat open, the selection opens.
pub(crate) fn after_reload(app: &mut App, reopen_open: bool) {
    let open_gone = app
        .open
        .as_ref()
        .is_some_and(|open| !app.convs.iter().any(|c| &c.id == open));
    if open_gone {
        close_open(app);
        app.sidebar_sel = 0;
    } else {
        drafts::resync(app);
        if reopen_open {
            reopen(app);
        }
    }
    if app.open.is_none() && !app.sidebar_items().is_empty() {
        open_selected_or_defer(app);
    }
}

/// Open `conv` at its newest page. With `around` (the time of a search hit), open the page that
/// ends there. Newer pages follow as the user scrolls the view down.
pub(super) fn open_conversation(app: &mut App, conv: ConvId, around: Option<i64>) {
    // A jump belongs to the page that it was asked with. A plain open of another chat drops it.
    if around.is_none() {
        app.timeline.jump_to = None;
    }
    // Taken now. When the history page marks the chat read, the count of the daemon drops to 0.

    app.timeline.unread_at_open = app
        .convs
        .iter()
        .find(|c| c.id == conv)
        .map_or(0, |c| c.unread);
    app.timeline.unread_marker = None;
    app.timeline.unread_beyond = 0;
    let same_conversation = app.open.as_ref() == Some(&conv);
    app.open = Some(conv.clone());
    app.timeline.messages.clear();
    app.timeline.line_cache.clear();
    app.timeline.cursor = 0;
    app.timeline.top_line = None;
    // A reaction, vote or edit targets a message of the conversation that the user leaves. A path
    // to attach still applies. When the same chat only opens again (Resync), an edit also applies.
    if !same_conversation
        && matches!(
            app.composer.mode,
            ComposerMode::React { .. } | ComposerMode::Vote { .. } | ComposerMode::Edit { .. }
        )
    {
        app.leave_mode();
    }
    drafts::switch(app, &conv);
    app.timeline.oldest_reached = false;
    app.timeline.loading_older = false;
    app.timeline.newest_reached = around.is_none();
    app.timeline.loading_newer = false;
    app.timeline.open_generation += 1;
    let generation = app.timeline.open_generation;
    let page = if around.is_some() {
        Page::Around
    } else {
        Page::Newest
    };
    let req = Request::History {
        conv: conv.clone(),
        before_ts: around.map(|ts| ts.saturating_add(1)),
        after_ts: None,
        limit: HISTORY_PAGE,
    };
    app.tasks
        .request_or_report(req, "history", move |resp| match resp {
            Response::Messages { messages, more } => Some(Msg::History {
                conv,
                generation,
                page,
                messages,
                more,
            }),
            _ => None,
        });
}

/// Fetch the page before the oldest loaded message (`k` at the top, `g`). After a failure, the
/// next `k` asks again.
pub(crate) fn load_older(app: &mut App) {
    if app.timeline.loading_older || app.timeline.oldest_reached {
        return;
    }
    let (Some(conv), Some(first)) = (app.open.clone(), app.timeline.messages.first()) else {
        return;
    };
    app.timeline.loading_older = true;
    let generation = app.timeline.open_generation;
    let req = Request::History {
        conv: conv.clone(),
        before_ts: Some(first.ts),
        after_ts: None,
        limit: HISTORY_PAGE,
    };
    app.tasks.request(req, move |res| match res {
        Ok(Response::Messages { messages, more }) => vec![Msg::History {
            conv,
            generation,
            page: Page::Older,
            messages,
            more,
        }],
        Ok(_) => vec![Msg::OlderFailed { generation }],
        Err(e) => vec![
            tasks::failed("history", &e),
            Msg::OlderFailed { generation },
        ],
    });
}

/// Fetch the page after the newest loaded message (`j` at the bottom) while the view does not
/// reach the newest. After a failure, the next `j` asks again.
pub(crate) fn load_newer(app: &mut App) {
    if app.timeline.loading_newer || app.timeline.newest_reached {
        return;
    }
    let (Some(conv), Some(last)) = (app.open.clone(), app.timeline.messages.last()) else {
        return;
    };
    app.timeline.loading_newer = true;
    let generation = app.timeline.open_generation;
    let req = Request::History {
        conv: conv.clone(),
        before_ts: None,
        after_ts: Some(last.ts),
        limit: HISTORY_PAGE,
    };
    app.tasks.request(req, move |res| match res {
        Ok(Response::Messages { messages, more }) => vec![Msg::History {
            conv,
            generation,
            page: Page::Newer,
            messages,
            more,
        }],
        Ok(_) => vec![Msg::NewerFailed { generation }],
        Err(e) => vec![
            tasks::failed("history", &e),
            Msg::NewerFailed { generation },
        ],
    });
}

/// `j` / `k` in a message taller than the chat: scroll it by half a screen while some of it is
/// hidden in that direction. If nothing is hidden there, it returns false, so the key moves the
/// cursor.
pub(crate) fn scroll_tall_message(app: &mut App, down: bool) -> bool {
    let (above, below) = app.timeline.hidden_rows;
    let hidden = if down { below } else { above };
    let Some(top) = app.timeline.top_line.filter(|_| hidden > 0) else {
        return false;
    };
    let rows = (app.timeline.view_rows / 2).max(1).min(hidden);
    if down {
        app.timeline.top_line = Some(top + rows);
        app.timeline.hidden_rows = (above + rows, below - rows);
    } else {
        app.timeline.top_line = Some(top.saturating_sub(rows));
        app.timeline.hidden_rows = (above - rows, below + rows);
    }
    true
}

/// `k`: the previous message, or an older page at the first one.
pub(crate) fn step_up(app: &mut App) {
    if app.timeline.cursor == 0 {
        load_older(app);
    } else {
        app.timeline.cursor -= 1;
    }
}

/// `j` / ctrl+d: the cursor `n` messages down. If the cursor is at the bottom of a view that does
/// not reach the newest message, the next page comes in.
pub(crate) fn step_down(app: &mut App, n: usize) {
    let last = app.timeline.last_index();
    if app.timeline.cursor >= last {
        load_newer(app);
    }
    app.timeline.cursor = (app.timeline.cursor + n).min(last);
}

/// `G`: the newest message. If the view does not reach it, the newest page opens instead.
pub(crate) fn to_newest(app: &mut App) {
    if app.timeline.newest_reached {
        app.timeline.cursor = app.timeline.last_index();
    } else {
        reopen(app);
    }
}

/// Tell the daemon that the user read everything up to the newest loaded message. The daemon
/// decides whether the network gets read receipts. The local marker always moves, but never
/// past now: a sender clock ahead of ours must not mark its next messages read.
pub(crate) fn mark_read(app: &mut App) {
    app.read_due = None;
    let (Some(conv), Some(last)) = (app.open.clone(), app.timeline.messages.last()) else {
        return;
    };
    let now = (app.now)().as_millisecond();
    app.read_due = (last.ts > now).then(|| (conv.clone(), last.ts));
    let req = Request::MarkRead {
        conv,
        upto_ts: last.ts.min(now),
    };
    app.tasks.request(req, |_| None);
}

/// A message from a sender clock ahead of ours stays unread until our clock passes it, so the
/// tick reads the open chat again then. Another chat drops the wait.
pub(crate) fn mark_read_when_due(app: &mut App) {
    let Some((conv, ts)) = &app.read_due else {
        return;
    };
    if app.open.as_ref() != Some(conv) {
        app.read_due = None;
    } else if (app.now)().as_millisecond() >= *ts && app.terminal_focused && app.search.is_none() {
        mark_read(app);
    }
}

/// `:reload`: fetch the conversation list again.
pub(crate) fn reload(app: &mut App) {
    reload_conversations(app);
    app.status.text = "Reloading…".into();
}

/// The account states again: a resync means that the TUI missed pushes of state changes.
pub(crate) fn reload_accounts(app: &mut App) {
    // shortcut: the first answer of two fetches in flight ends the map, so the second answer can
    // undo a state pushed between them; count the fetches if a resync at the start shows it.
    app.states_during_reload = Some(HashMap::new());
    app.tasks.request(Request::Accounts, |res| match res {
        Ok(Response::Accounts(accounts)) => Some(Msg::Accounts(accounts)),
        Ok(_) => None,
        Err(e) => Some(Msg::AccountsFailed(tasks::failure_text(
            "loading the accounts",
            &e,
        ))),
    });
}

/// One conversation list fetch at a time, however often it is asked for.
pub(crate) fn reload_conversations(app: &mut App) {
    if app.conversations_refresh_pending {
        return;
    }
    app.conversations_refresh_pending = true;
    app.tasks.request(Request::Conversations, |res| match res {
        Ok(Response::Conversations(convs)) => Some(Msg::Conversations(convs)),
        Ok(_) => None,
        Err(e) => Some(Msg::ConversationsFailed(tasks::failure_text("reload", &e))),
    });
}
