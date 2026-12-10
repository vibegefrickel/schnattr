//! Apply daemon pushes and background-task results to the UI state.

use crate::{
    ipc::{AccountPush, Push, Pushed},
    model::{Account, ConnState, ConvId, Conversation, Message, now_ms},
};

use super::{
    App,
    actions::{
        after_reload, close_open, follow_merge, load_newer, mark_read, open_chat,
        recording_stopped, reload_accounts, reload_conversations, reopen, restore_edit,
        restore_unsent, show_gallery,
    },
    app::{first_unread, unread_before},
    drafts,
    notify::{self, NOTIFY_WINDOW_MS, show_this_tui},
    tasks::{Msg, Page},
};

/// The status line until the first conversation list arrives.
pub(super) const CONNECTING: &str = "Connecting to the daemon…";

/// Applies the result of a background task.
pub(super) fn handle_msg(app: &mut App, msg: Msg) {
    match msg {
        Msg::Status(s) => app.status.notice(s),
        Msg::Error(s) => app.status.alert(s),
        Msg::Conversations(mut convs) => {
            app.conversations_refresh_pending = false;
            app.loading = false;
            let pushed = std::mem::take(&mut app.pushed_during_reload);
            convs.retain(|c| !pushed.contains_key(&c.id));
            convs.extend(pushed.into_values().flatten());
            if app.status.text == CONNECTING {
                app.status.text.clear();
                // The first line after the connect says once why no picture shows.
                if let Some(notice) = app.images.take_notice() {
                    app.status.notice(notice);
                }
            }
            app.forget_changed_avatars(&convs);
            app.update_convs(|old| *old = convs);
            let reopen_open = std::mem::take(&mut app.reopen_after_reload);
            after_reload(app, reopen_open);
            reload_if_due(app);
        }
        Msg::ConversationsFailed(text) => {
            app.conversations_refresh_pending = false;
            app.pushed_during_reload.clear();
            app.loading = false;
            app.status.alert(text);
            reload_if_due(app);
        }
        Msg::Accounts(accounts) => apply_accounts(app, accounts),
        Msg::AccountsFailed(text) => {
            app.states_during_reload = None;
            app.status.alert(text);
        }
        Msg::Sent { result: Ok(()), .. } => app.status.text = "Queued".into(),
        Msg::Sent {
            result: Err(e),
            unsent,
        } => {
            app.status.alert(format!("Send failed: {e:#}"));
            restore_unsent(app, unsent);
        }
        Msg::Edited { result: Ok(()), .. } => app.status.text = "Edited".into(),
        Msg::Edited {
            result: Err(e),
            conv,
            message_id,
            left,
            body,
        } => {
            app.status.alert(format!("Edit failed: {e:#}"));
            restore_edit(app, &conv, message_id, &left, &body);
        }
        Msg::ImageReady { key, decode, image } => app.images.ready(key, decode, image),
        Msg::LoopReady(result) => app.images.loop_ready(result),
        Msg::Gallery { conv, item, cmd } => show_gallery(app, conv, item, cmd),
        Msg::RecordingStopped(result) => recording_stopped(app, result),
        Msg::DraftSaved { conv, draft } => drafts::confirmed(app, &conv, &draft),
        Msg::Search {
            generation,
            results,
        } => {
            if let Some(s) = &mut app.search
                && s.asked == Some(generation)
            {
                app.status.text = format!("{} results", results.len());
                s.results = results;
                s.sel = 0;
                s.editing = false;
                s.asked = None;
            }
        }
        Msg::NewerFailed { generation } => {
            if generation == app.timeline.open_generation {
                app.timeline.loading_newer = false;
            }
        }
        Msg::OlderFailed { generation } => {
            if generation == app.timeline.open_generation {
                app.timeline.loading_older = false;
            }
        }
        Msg::History {
            conv,
            generation,
            page,
            messages,
            more,
        } => {
            if app.open.as_ref() != Some(&conv) || generation != app.timeline.open_generation {
                return;
            }
            match page {
                Page::Newest => show_newest_page(app, messages, more),
                Page::Older => prepend_older_page(app, messages, more),
                Page::Newer => append_newer_page(app, messages, more),
                Page::Around => show_page_around(app, messages, more),
            }
        }
    }
}

/// The list fetch that a resync asked for while an earlier one ran.
fn reload_if_due(app: &mut App) {
    if std::mem::take(&mut app.reload_again) {
        reload_conversations(app);
    }
}

/// While a list fetch runs, a pushed row is newer than the answer: keep it for that answer.
fn keep_for_reload(app: &mut App, id: &ConvId, row: Option<&Conversation>) {
    if app.conversations_refresh_pending {
        app.pushed_during_reload.insert(id.clone(), row.cloned());
    }
}

/// An older page goes in front, and the TUI trims the newest end. Even when the daemon says that
/// older rows remain, an empty page ends the paging: there is nothing to page on from.
fn prepend_older_page(app: &mut App, messages: Vec<Message>, more: bool) {
    app.timeline.loading_older = false;
    // Live messages can arrive in between: keep only truly older rows.
    let mut page: Vec<_> = messages
        .into_iter()
        .filter(|m| !app.timeline.messages.iter().any(|k| k.id == m.id))
        .collect();
    app.timeline.oldest_reached = page.is_empty() || !more;
    if page.is_empty() {
        return;
    }
    let n = page.len();
    move_unread_marker(app, &page);
    page.append(&mut app.timeline.messages);
    app.timeline.messages = page;
    app.timeline.cursor += n;
    app.timeline.top_line = None;
    app.timeline.trim_messages();
}

/// A newer page goes behind. The last one (the daemon has no newer rows) reaches the newest, so
/// the TUI appends live messages again.
fn append_newer_page(app: &mut App, messages: Vec<Message>, more: bool) {
    app.timeline.loading_newer = false;
    let page: Vec<_> = messages
        .into_iter()
        .filter(|m| !app.timeline.messages.iter().any(|k| k.id == m.id))
        .collect();
    // A page without a new row (every row failed to parse) ends the walk, as at the top.
    app.timeline.newest_reached = page.is_empty() || !more;
    app.timeline.messages.extend(page);
    app.timeline.trim_messages();
    mark_read_if_watching(app);
}

/// While the terminal has focus and no search is open, a page that shows is read. Else
/// `FocusGained` catches up, as for live messages.
fn mark_read_if_watching(app: &mut App) {
    if app.terminal_focused && app.search.is_none() {
        mark_read(app);
    }
}

/// The page that ends at a search hit: the cursor on the hit, and the TUI asks for its newer
/// neighbours right away. If nothing up to the hit is left (deleted since), the newest page
/// comes instead.
fn show_page_around(app: &mut App, messages: Vec<Message>, more: bool) {
    let jump = app.timeline.jump_to.take();
    if messages.is_empty() {
        reopen(app);
        return;
    }
    app.timeline.replace_page(messages, more);
    app.timeline.unread_marker = None;
    app.timeline.unread_beyond = 0;
    app.timeline.cursor_to(jump.as_deref());
    load_newer(app);
}

/// The newest page of a chat that just opened. The cursor goes to the search hit of the jump,
/// else to the first message that was unread (marked "new"), else to the bottom.
fn show_newest_page(app: &mut App, messages: Vec<Message>, more: bool) {
    let pushed = std::mem::take(&mut app.timeline.messages);
    app.timeline.replace_page(messages, more);
    for message in pushed {
        app.timeline.upsert_message(message);
    }
    let jump = app.timeline.jump_to.take();
    app.timeline.unread_marker = jump
        .is_none()
        .then(|| first_unread(&app.timeline.messages, app.timeline.unread_at_open))
        .flatten()
        .map(|m| m.id.clone());
    app.timeline.unread_beyond = if app.timeline.unread_marker.is_some() {
        unread_before(&app.timeline.messages, app.timeline.unread_at_open)
    } else {
        0
    };
    let target = jump.or_else(|| app.timeline.unread_marker.clone());
    app.timeline.cursor_to(target.as_deref());
    mark_read_if_watching(app);
}

/// An older `page` goes in front while the marker is only the oldest loaded message. The marker
/// moves to the first unread one, counted from this page alone. Live messages that arrived
/// since the open shift a count over the whole list.
fn move_unread_marker(app: &mut App, page: &[Message]) {
    if app.timeline.unread_beyond == 0 {
        return;
    }
    if let Some(m) = first_unread(page, app.timeline.unread_beyond) {
        app.timeline.unread_marker = Some(m.id.clone());
    }
    app.timeline.unread_beyond = unread_before(page, app.timeline.unread_beyond);
}

/// A chat is gone (blocked, deleted elsewhere), and its draft with it. If it was open, the chat
/// that is now under the selection opens after the usual debounce. A search keeps the focus.
fn on_conversation_removed(app: &mut App, conv: &ConvId) {
    let was_open = app.open.as_ref() == Some(conv);
    app.update_convs(|convs| convs.retain(|c| &c.id != conv));
    drafts::forget(app, conv);
    if was_open {
        close_open(app);
    }
}

pub(super) fn handle_push(app: &mut App, pushed: Pushed) {
    // Other pushes can read the rows (a message of a new chat, a removal), so the rows of the
    // batch go in first, in push order.
    if !matches!(
        &pushed,
        Pushed::Account(AccountPush {
            push: Push::Conversation(_),
            ..
        })
    ) {
        apply_pushed_rows(app);
    }
    match pushed {
        Pushed::Account(push) => handle_account_push(app, push),
        // The daemon dropped pushes for us: fetch everything again. When the list shows that the
        // open chat still exists, the TUI fetches it (after a logout it can be gone).
        Pushed::Resync => {
            app.reopen_after_reload = true;
            app.reload_again |= app.conversations_refresh_pending;
            reload_conversations(app);
            reload_accounts(app);
            app.status.text = "Resynced with the daemon".into();
        }
    }
}

/// The account list from the daemon replaces ours, and the status line follows each state. An
/// error stays as an alert. A connected account loses its old alerts. A state pushed during the
/// fetch is newer than the list, so it stays.
pub(super) fn apply_accounts(app: &mut App, mut accounts: Vec<Account>) {
    let pushed = app.states_during_reload.take().unwrap_or_default();
    for a in &mut accounts {
        if let Some(state) = pushed.get(&a.id) {
            a.state = state.clone();
        }
    }
    for a in &accounts {
        show_state(app, &a.id, &a.state);
    }
    app.accounts = accounts;
}

/// What a state of `account` changes on the status line.
fn show_state(app: &mut App, account: &str, state: &ConnState) {
    match state {
        ConnState::Error(e) => app.status.alert(format!("{account}: {e}")),
        ConnState::Connected => app.status.clear_account(account),
        _ => {}
    }
}

/// The pushed rows of the batch go into the list with one sort.
fn apply_pushed_rows(app: &mut App) {
    if !app.pushed_rows.is_empty() {
        let rows = std::mem::take(&mut app.pushed_rows);
        app.upsert_convs(rows);
    }
}

/// After a batch of pushes: one read up to the newest message of the open chat, for all
/// messages of the batch that it showed.
pub(super) fn after_pushes(app: &mut App) {
    apply_pushed_rows(app);
    if app
        .read_after_pushes
        .take()
        .is_some_and(|c| app.open.as_ref() == Some(&c))
    {
        mark_read(app);
    }
}

fn handle_account_push(app: &mut App, push: AccountPush) {
    let AccountPush { account, push } = push;
    match push {
        Push::State(state) => {
            if let Some(pushed) = &mut app.states_during_reload {
                pushed.insert(account.clone(), state.clone());
            }
            if let Some(a) = app.accounts.iter_mut().find(|a| a.id == account) {
                a.state = state.clone();
            }
            show_state(app, &account, &state);
        }
        Push::Conversation(c) => {
            keep_for_reload(app, &c.id, Some(&c));
            app.pushed_rows.push(c);
        }
        Push::Message(m) => on_message(app, &m),
        Push::LoginRequired => {
            app.status.alert(format!(
                "{account}: not linked, run `schnattr login {account}`"
            ));
        }
        Push::ConversationRemoved { conv } => {
            keep_for_reload(app, &conv, None);
            on_conversation_removed(app, &conv);
        }
        Push::ConversationMerged { from, into } => {
            keep_for_reload(app, &from, None);
            if !follow_merge(app, &from, &into) {
                on_conversation_removed(app, &from);
            }
        }
        Push::MessageRemoved { conv, message_id } => {
            if app.open.as_ref() == Some(&conv)
                && let Some(i) = app.timeline.messages.iter().position(|m| m.id == message_id)
            {
                app.timeline.messages.remove(i);
                app.timeline.line_cache.remove(&message_id);
                if app.timeline.cursor >= app.timeline.messages.len() {
                    app.timeline.cursor = app.timeline.last_index();
                    app.timeline.top_line = None;
                } else if i < app.timeline.cursor {
                    app.timeline.cursor -= 1;
                }
            }
        }
        Push::OpenChat { conv } => {
            if open_chat(app, &conv) && app.focus_on_open {
                show_this_tui();
            }
        }
        // Log lines stay in daemon.log.
        Push::Log(_)
        // `schnattr login` shows the pairing. The state change of the account follows.
        | Push::LoginCode { .. }
        | Push::Linked
        | Push::LoginFailed(_) => {}
    }
}

/// A new or changed message. When its chat is open, it goes into the timeline. Else it becomes
/// a notification.
fn on_message(app: &mut App, m: &Message) {
    let is_open = app.open.as_ref() == Some(&m.conv);
    // Unread count and ordering arrive with the Conversation push of the daemon that follows
    // every message. A computation of them here is a guess.
    let conv = app.convs.iter().find(|c| c.id == m.conv);
    let muted = conv.is_some_and(|c| c.muted);
    if conv.is_none() {
        reload_conversations(app);
    }
    let now = now_ms();
    // The user saw a changed message at its first arrival.
    let changed = is_open && app.timeline.messages.iter().any(|x| x.id == m.id);
    let in_view = is_open && app.timeline.upsert_message(m.clone());
    // A view away from the newest messages does not show it.
    let shown = in_view && app.timeline.newest_reached;
    if shown && app.terminal_focused && app.search.is_none() {
        app.read_after_pushes.clone_from(&app.open);
    }
    let unseen = !changed && (!shown || !app.terminal_focused);
    // The first push decides: a row pushed again (a reaction, an edit) never notifies.
    let first = app.notified.first(&m.id, m.ts, now);
    if first
        && !app.loading
        && should_notify(m, now, muted, unseen)
        && let Some(notification) = {
            let (title, body) = notification_text(app, m);
            notify::notification(app, &m.conv, &title, &body).map(|n| (n, title, body))
        }
    {
        // In tests, the TUI records the notification and never shows it.
        #[cfg(test)]
        {
            let (_, title, body) = notification;
            app.notified.shown.push((title, body));
        }
        #[cfg(not(test))]
        notify::show(notification.0);
    }
}

/// Only a recent (last minute), unmuted message of someone else that the user did not see yet.
pub(super) const fn should_notify(m: &Message, now: i64, muted: bool, unseen: bool) -> bool {
    let fresh = m.ts > now - NOTIFY_WINDOW_MS;
    !m.from_me && fresh && !muted && unseen
}

/// Title and body of the notification for `m`. The notification names the sender, unless the
/// sender is the chat.
pub(super) fn notification_text(app: &App, m: &Message) -> (String, String) {
    let title = app.conv_title(&m.conv);
    let preview = if !app.cfg.notification_preview {
        "new message".to_owned()
    } else if m.body.is_empty() {
        match m.attachments.first() {
            Some(a) => a.display_name(),
            None => "new message".to_owned(),
        }
    } else {
        m.body.clone()
    };
    let who = if title == m.sender {
        String::new()
    } else {
        format!("{}: ", m.sender)
    };
    (title, format!("{who}{preview}"))
}
