//! `/` search: the query, its results and the jump to a hit.

use tuilibr::text_field::TextField;

use crate::{
    ipc::{Request, Response},
    model::SearchScope,
};

use super::{open::open_conversation, select_conv_anywhere};
use crate::tui::{App, Focus, app::Search, tasks::Msg};

/// `/`: search where the user is, the open chat from the timeline, else the tab of the list.
pub(crate) fn start_search(app: &mut App) {
    let scope = match (app.focus, &app.open) {
        (Focus::Timeline, Some(conv)) => SearchScope::Conversation(conv.clone()),
        _ => app.tab.map_or(SearchScope::All, SearchScope::Network),
    };
    app.search = Some(Search {
        query: TextField::default(),
        results: Vec::new(),
        sel: 0,
        editing: true,
        asked: None,
        scope,
    });
    app.focus = Focus::Search;
}

/// Back to where the search started: the chat for a search in it, else the list.
pub(crate) fn close_search(app: &mut App) {
    let in_conversation = app
        .search
        .take()
        .is_some_and(|s| matches!(s.scope, SearchScope::Conversation(_)));
    app.focus = if in_conversation && app.open.is_some() {
        Focus::Timeline
    } else {
        Focus::Sidebar
    };
}

/// A change to the search query that the user types. `change` tells whether the text changed:
/// then an answer that is still on its way is for the query as it was, so the TUI drops it.
pub(crate) fn edit_search_query(app: &mut App, change: impl FnOnce(&mut TextField) -> bool) {
    if let Some(s) = app.search.as_mut()
        && change(&mut s.query)
    {
        s.asked = None;
    }
}

/// Ask the daemon for the hits of `query`. Only the answer to the latest request fills the
/// search.
pub(crate) fn run_search(app: &mut App, query: String, limit: u32) {
    app.search_generation += 1;
    let generation = app.search_generation;
    let scope = app.search.as_mut().map_or(SearchScope::All, |s| {
        s.asked = Some(generation);
        s.scope.clone()
    });
    app.status.text = "Searching…".into();
    app.tasks.request_or_report(
        Request::Search {
            query,
            limit,
            scope,
        },
        "search",
        move |resp| match resp {
            Response::Messages { messages, .. } => Some(Msg::Search {
                generation,
                results: messages,
            }),
            _ => None,
        },
    );
}

/// Enter on a search hit: open its conversation and put the cursor on the message.
pub(crate) fn jump_to_result(app: &mut App) {
    let Some(m) = app
        .search
        .as_ref()
        .and_then(|s| s.results.get(s.sel))
        .cloned()
    else {
        return;
    };
    close_search(app);
    // The hit lies in the scope of the search. If the list changed, the TUI finds it anywhere.
    if !select_conv_anywhere(app, &m.conv) {
        // The conversation of the hit is gone from the list: opening whatever is under the cursor
        // lands the jump target in the wrong chat.
        app.status.text = format!("Chat {} is not listed any more", m.conv);
        return;
    }
    let loaded = (app.open.as_ref() == Some(&m.conv))
        .then(|| app.timeline.messages.iter().position(|x| x.id == m.id))
        .flatten();
    if let Some(i) = loaded {
        app.timeline.cursor = i;
        app.timeline.top_line = None;
    } else {
        // Another chat, or older than the loaded window: the page ending at the hit.
        app.timeline.jump_to = Some(m.id);
        open_conversation(app, m.conv, Some(m.ts));
    }
    app.focus = Focus::Timeline;
}
