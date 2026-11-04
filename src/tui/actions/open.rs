//! Opening chats and paging their history.

use crate::{
    ipc::{Request, Response},
    model::{ConvId, SearchScope},
};

use std::time::{Duration, Instant};

use super::{run_search, select_tab};
use crate::tui::{
    App, Focus,
    app::{ComposerMode, HISTORY_PAGE, SEARCH_LIMIT},
    drafts, find,
    tasks::{self, Msg, Page},
};

/// Sidebar movement opens the selected conversation once no further key arrived for this long.
pub const OPEN_DEBOUNCE: Duration = Duration::from_millis(80);

/// Open the conversation under the sidebar cursor and fetch its newest history page.
pub fn open_selected(app: &mut App) {
    app.pending_open = None;
    let Some(conv) = app.selected_id() else {
        return;
    };
    if app.open.as_ref() == Some(&conv) {
        return;
    }
    open_conversation(app, conv, None);
}

/// A click on the notification of `conv`: leave whatever covers the chat (help, finder,
/// search, command line, a question) and open it ready to write, as the finder does. False when
/// the list has no such chat.
pub fn open_chat(app: &mut App, conv: &ConvId) -> bool {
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

/// Open `conv` ready to write, from any tab. The chat opens before the list is asked for its
/// row: a Signal contact without a message is hidden from the list until it is the open chat
/// (`app::is_empty_contact`), and the finder shows such a chat. False when the list has no such
/// chat.
pub fn open_anywhere(app: &mut App, conv: &ConvId) -> bool {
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
    // A chat just opened has no messages yet (its history page marks it read on arrival);
    // this only marks a chat that was open already.
    mark_read(app);
    app.focus = Focus::Composer;
    true
}

/// Open the selection, unless the finder covers the list: its highlight is a match, not a
/// choice, so the open waits until the finder is left.
fn open_selected_or_defer(app: &mut App) {
    if app.find.is_some() {
        app.pending_open = Some(Instant::now());
    } else {
        open_selected(app);
    }
}

/// From the event loop tick: open the selection once the debounce has elapsed; true if it did.
/// While finding it stays pending, so esc opens the restored selection, not a match.
pub fn flush_pending_open(app: &mut App, now: Instant) -> bool {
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
pub fn reopen(app: &mut App) {
    if let Some(conv) = app.open.clone() {
        open_conversation(app, conv, None);
    }
}

/// Close the open chat (gone from the list): empty timeline, the focus back on the list; the
/// chat now under the selection opens after the usual debounce.
pub fn close_open(app: &mut App) {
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

/// `from` joined `into` (the network re-keyed the chat): the selection, the remembered tab
/// selections, an unsaved draft and the open chat (at `into`'s newest page) go with it. False,
/// and nothing changed, when `into` is not listed.
pub fn follow_merge(app: &mut App, from: &ConvId, into: &ConvId) -> bool {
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

/// Hits in `from` name ids that are gone: a search on screen is asked again (they are under
/// `into` now), one being edited only loses them; a search in `from` searches `into`.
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
        let query = s.query.clone();
        run_search(app, query, SEARCH_LIMIT);
    }
}

/// A fresh conversation list arrived: an open chat it no longer has is closed and the selection
/// goes to the first chat; one it still has gets a draft the daemon missed again and is fetched
/// again when `reopen_open` asks for that (after a resync); with no chat open, the selection
/// opens.
pub fn after_reload(app: &mut App, reopen_open: bool) {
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

/// Open `conv` at its newest page, or with `around` (a search hit's time) at the page ending
/// there; newer pages follow as the view is scrolled down.
pub(super) fn open_conversation(app: &mut App, conv: ConvId, around: Option<i64>) {
    // A jump belongs to the page it was asked with; a plain open of another chat drops it.
    if around.is_none() {
        app.timeline.jump_to = None;
    }
    // Taken now: the daemon's count drops to 0 once the history page marks the chat read.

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
    // A reaction, vote or edit targets a message of the conversation being left; a path to attach
    // still applies, and so does an edit when the same chat is only reopened (Resync).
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

/// Fetch the page before the oldest loaded message (`k` at the top, `g`).
pub fn load_older(app: &mut App) {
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
    app.tasks.request(req, move |res| {
        let (messages, more) = match res {
            Ok(Response::Messages { messages, more }) => (messages, more),
            _ => (Vec::new(), false),
        };
        Some(Msg::History {
            conv,
            generation,
            page: Page::Older,
            messages,
            more,
        })
    });
}

/// Fetch the page after the newest loaded message (`j` at the bottom) while the view does not
/// reach the newest; after a failure the next `j` asks again.
pub fn load_newer(app: &mut App) {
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
/// hidden in that direction. False when nothing is hidden there, so the key moves the cursor.
pub fn scroll_tall_message(app: &mut App, down: bool) -> bool {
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
pub fn step_up(app: &mut App) {
    if app.timeline.cursor == 0 {
        load_older(app);
    } else {
        app.timeline.cursor -= 1;
    }
}

/// `j` / ctrl+d: the cursor `n` messages down; already at the bottom of a view that does not
/// reach the newest message, the next page comes in.
pub fn step_down(app: &mut App, n: usize) {
    let last = app.timeline.last_index();
    if app.timeline.cursor >= last {
        load_newer(app);
    }
    app.timeline.cursor = (app.timeline.cursor + n).min(last);
}

/// `G`: the newest message; a view that does not reach it opens the newest page instead.
pub fn to_newest(app: &mut App) {
    if app.timeline.newest_reached {
        app.timeline.cursor = app.timeline.last_index();
    } else {
        reopen(app);
    }
}

/// Tell the daemon everything up to the newest loaded message has been read. The daemon
/// decides whether the network gets read receipts; the local marker always moves.
pub fn mark_read(app: &App) {
    let (Some(conv), Some(last)) = (app.open.clone(), app.timeline.messages.last()) else {
        return;
    };
    let req = Request::MarkRead {
        conv,
        upto_ts: last.ts,
    };
    app.tasks.request(req, |_| None);
}

/// `:reload`: fetch the conversation list again.
pub fn reload(app: &mut App) {
    reload_conversations(app);
    app.status.text = "Reloading…".into();
}

/// The account states again: a resync means that pushes of state changes were dropped.
pub fn reload_accounts(app: &App) {
    app.tasks.request_or_report(
        Request::Accounts,
        "loading the accounts",
        |resp| match resp {
            Response::Accounts(accounts) => Some(Msg::Accounts(accounts)),
            _ => None,
        },
    );
}

/// One conversation list fetch at a time, however often it is asked for.
pub fn reload_conversations(app: &mut App) {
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
