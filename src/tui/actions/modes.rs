//! Composer modes (entered from the timeline, left with esc or on completion), the
//! `:delete`, `:block` and `:logout` questions and the chat toggles.

use crate::{
    ipc::{NetworkDelete, Request, Response},
    model::{ConvId, Conversation, MsgKind, Network},
    secrets,
};

use std::time::{Duration, Instant};

use crate::tui::{
    App, Focus,
    app::{Ask, ComposerMode, Question},
    compose, drafts,
    events::CONNECTING,
    tasks::Msg,
};

/// `1`..`6` in react mode.
pub(crate) const QUICK_REACTIONS: [&str; 6] = ["👍", "🤘", "🤗", "😬", "❤️", "🤣"];

/// How long a notice stays in the omnibox and the status bar.
pub(crate) const STATUS_SHOWN_FOR: Duration = Duration::from_secs(10);

/// From the tick: drop a question that is no longer shown, and clear a notice after
/// `STATUS_SHOWN_FOR` (never a question or an alert). When it clears one, it returns true.
pub(crate) fn expire_status(app: &mut App, now: Instant) -> bool {
    drop_hidden_question(app);
    // "Connecting" stays until the first conversation list or its failure replaces it.
    if app.status.alerts_shown()
        || app.status.text.is_empty()
        || app.status.text == CONNECTING
        || app.status.question.is_some()
    {
        app.status.since = None;
        return false;
    }
    match &app.status.since {
        Some((text, since)) if *text == app.status.text => {
            if now.duration_since(*since) < STATUS_SHOWN_FOR {
                return false;
            }
            app.status.text.clear();
            app.status.since = None;
            true
        }
        _ => {
            app.status.since = Some((app.status.text.clone(), now));
            false
        }
    }
}

/// Switch the composer into `mode` with `text` prefilled and the cursor at its end. This saves
/// the draft of plain writing first. When the mode ends, the draft comes back.
pub(super) fn enter_mode(app: &mut App, mode: ComposerMode, text: &str) {
    drafts::save(app);
    app.composer.mode = mode;
    app.composer.reply_to = None;
    compose::clear(app);
    compose::insert(app, text);
    app.focus = Focus::Composer;
}

/// A finished mode action: the draft back in the composer, back to the timeline.
pub(super) fn finish_mode(app: &mut App) {
    app.leave_mode();
    app.focus = Focus::Timeline;
}

/// Esc in the composer: a mode goes away with its text, and the draft comes back. Plain
/// writing keeps its text and drops the reply target.
pub(crate) fn cancel_mode(app: &mut App) {
    if app.composer.mode == ComposerMode::Write {
        app.composer.reply_to = None;
    } else {
        app.leave_mode();
    }
    app.focus = Focus::Timeline;
}

/// `a`: the composer takes a path to a file to send.
pub(crate) fn start_attach(app: &mut App) {
    if let Some(refused) = super::send::refusal(app) {
        app.status.text = refused.into();
        return;
    }
    let Some(conv) = app.open_conv() else { return };
    if app.composer.picker.is_some() {
        // The event loop gives the picker the terminal (`attach::run_pending`).
        app.composer.pending_picker = Some(conv.id.clone());
    } else {
        start_typed_attach(app);
    }
}

/// The typed-path field (Tab completes), without a picker or after one failed.
pub(crate) fn start_typed_attach(app: &mut App) {
    app.composer.completion = None;
    enter_mode(app, ComposerMode::Attach, "");
}

/// `x`: the composer takes an emoji for the selected message.
pub(crate) fn start_react(app: &mut App) {
    let Some(message_id) = app.timeline.selected_message().map(|m| m.id.clone()) else {
        return;
    };
    enter_mode(app, ComposerMode::React { message_id }, "");
}

/// `e`: edit the selected message where the network allows it. Only our own text can change.
pub(crate) fn start_edit(app: &mut App) {
    let Some(network) = app.open_conv().map(|c| c.network) else {
        return;
    };
    let Some(m) = app.timeline.selected_message() else {
        return;
    };
    if !m.from_me || m.kind != MsgKind::Text {
        app.status.text = "Only your own text messages can be edited".into();
        return;
    }
    if !network.can_edit() {
        app.status.text = "This network cannot edit messages".into();
        return;
    }
    let (message_id, body) = (m.id.clone(), m.body.clone());
    enter_mode(app, ComposerMode::Edit { message_id }, &body);
}

/// The selected message as a question. When the message is not ours to delete, a notice. A
/// send that waits in the outbox gets its own question, because the network never sees it.
pub(super) fn delete_ask(app: &mut App) -> Option<Ask> {
    let m = app.timeline.selected_message()?;
    if !m.from_me || m.kind == MsgKind::Deleted {
        app.status.notice("Only your own messages can be deleted");
        return None;
    }
    let id = m.id.clone();
    Some(if m.is_unsent() {
        Ask::DeleteUnsent(id)
    } else {
        Ask::DeleteMessage(id)
    })
}

/// Put a question on the status line. The next key answers it.
pub(super) fn ask(app: &mut App, mut q: Question) {
    q.shown = q.prompt(app);
    app.status.text.clone_from(&q.shown);
    app.status.question = Some(q);
}

/// The `y`: do what the question asked.
pub(crate) fn confirm(app: &App, q: Question) {
    match q.ask {
        Ask::DeleteMessage(message_id) => confirm_delete(app, message_id, "Deleted"),
        Ask::DeleteUnsent(message_id) => confirm_delete(app, message_id, "Deleted before the send"),
        Ask::Block(conv) => confirm_block(app, conv),
        Ask::DeleteConversation(conv) => confirm_delete_conversation(app, conv),
        Ask::Logout { account, .. } => confirm_logout(app, account),
    }
}

/// The account of the chat that `:logout` acts on (the same chat as `:mute`) as a question.
pub(super) fn logout_ask(app: &mut App) -> Option<Ask> {
    let Some(account) = target_conv(app).map(|c| c.id.account.clone()) else {
        app.status.notice("Nothing selected");
        return None;
    };
    Some(Ask::Logout {
        account,
        asked_in: app.focus,
    })
}

/// `y` after `:logout`, as `schnattr logout` does it. The daemon revokes the device where the
/// network can, stops the adapter and removes the chats and files of the account. The TUI
/// deletes the Keychain items here. The config section stays.
fn confirm_logout(app: &App, account: String) {
    let network = app
        .accounts
        .iter()
        .find(|a| a.id == account)
        .map(|a| a.network);
    let req = Request::Logout {
        account: account.clone(),
    };
    let tx = app.tasks.sender();
    app.tasks
        .request_or_report(req, "logout", move |resp| match resp {
            Response::LoggedOut { network: revoked } => {
                // The `security` tool blocks, so it runs off the async workers.
                tokio::task::spawn_blocking(move || {
                    let stayed = network.and_then(|n| secrets::forget(&account, n).stayed_line());
                    #[expect(clippy::let_underscore_must_use, reason = "the event loop drops the receiver only when the TUI quits, and then nobody reads the message")]
                    let _ = tx.send(logged_out(&account, network, &revoked, stayed));
                });
                None
            }
            _ => None,
        });
}

/// The status line after a logout: what the network did, and what is left to do by hand.
/// `stayed` names the Keychain items that stay (`secrets::Forgotten::stayed_line`).
fn logged_out(
    account: &str,
    network: Option<Network>,
    revoked: &Result<String, String>,
    stayed: Option<String>,
) -> Msg {
    let config = format!("Delete [accounts.{account}] from the config or log in again.");
    match (revoked, stayed) {
        (Ok(line), None) => Msg::Status(format!("Logged out of {account}: {line}. {config}")),
        (Err(e), _) => {
            let hint = network
                .and_then(Network::unlink_hint)
                .unwrap_or("nothing to revoke");
            Msg::Error(format!(
                "Logged out of {account} here. The network did not revoke it ({e}). {hint}"
            ))
        }
        (Ok(_), Some(stayed)) => Msg::Error(format!(
            "Logged out of {account}. {stayed}. Run `schnattr logout {account}`."
        )),
    }
}

/// `y` after `:delete` in a chat. `done` is the status line after the answer.
fn confirm_delete(app: &App, message_id: String, done: &'static str) {
    let req = Request::Delete { message_id };
    app.tasks
        .request_or_report(req, "delete", move |_| Some(Msg::Status(done.into())));
}

/// The selected conversation as a block question.
pub(super) fn block_ask(app: &mut App) -> Option<Ask> {
    app.selected_conv().map(|c| Ask::Block(c.id.clone()))
}

/// A notice or alert replaced the question on the status line. No key can answer a question
/// that is not shown, so this function drops it.
pub(crate) fn drop_hidden_question(app: &mut App) {
    if app
        .status
        .question
        .as_ref()
        .is_some_and(|q| q.shown != app.status.text)
    {
        app.status.question = None;
    }
}

/// `y` after `:block`. The daemon removes the conversation and pushes that to every client.
fn confirm_block(app: &App, conv: ConvId) {
    app.tasks
        .request_or_report(Request::Block { conv }, "block", |resp| match resp {
            Response::Blocked { on_network: true } => {
                Some(Msg::Status("Reported, blocked and deleted".into()))
            }
            Response::Blocked { on_network: false } => Some(Msg::Status(
                "The network did not block the chat. The chat is hidden here only.".into(),
            )),
            Response::Blocking => Some(Msg::Status(
                concat!(
                    "Blocking takes longer than usual. ",
                    "The chat stays hidden and the daemon finishes the block in the background."
                )
                .into(),
            )),
            _ => None,
        });
}

/// The selected conversation as a delete question. When its network keeps chats, a notice.
pub(super) fn delete_conversation_ask(app: &mut App) -> Option<Ask> {
    let c = app.selected_conv()?;
    if !c.network.can_delete_chats() {
        app.status.notice(crate::model::CANNOT_DELETE_CHATS);
        return None;
    }
    Some(Ask::DeleteConversation(c.id.clone()))
}

/// `y` after `:delete` in the list. The daemon removes the conversation and pushes that to every
/// client. The status line says what the network did.
fn confirm_delete_conversation(app: &App, conv: ConvId) {
    let account = conv.account.clone();
    let req = Request::DeleteConversation { conv };
    app.tasks
        .request_or_report(req, "delete chat", move |resp| match resp {
            Response::ConversationDeleted { network } => {
                Some(conversation_deleted(&account, network))
            }
            _ => None,
        });
}

/// The status line after a chat delete. A failed network delete stays as an alert.
fn conversation_deleted(account: &str, network: NetworkDelete) -> Msg {
    match network {
        NetworkDelete::Done => Msg::Status(format!("Chat deleted, here and on {account}")),
        NetworkDelete::Unsupported => Msg::Status(format!(
            "Chat deleted here only. The network of {account} cannot delete it, \
             so your other devices keep it."
        )),
        NetworkDelete::Pending => Msg::Status(format!(
            "Chat deleted here. The network of {account} takes longer, \
             and the daemon finishes it in the background."
        )),
        NetworkDelete::Failed(e) => {
            Msg::Error(format!("Chat deleted here, but not on {account}: {e}"))
        }
    }
}

/// What `:mute` and `:pin` act on: the selected chat in the list, else the open one.
fn target_conv(app: &App) -> Option<&Conversation> {
    if app.focus == Focus::Sidebar {
        app.selected_conv()
    } else {
        app.open_conv()
    }
}

/// `:mute`: mute or unmute the selected (sidebar) or open (timeline) conversation on its network.
/// When the network takes it, the daemon pushes the row back. Else the refusal becomes the status.
pub(crate) fn toggle_mute(app: &App) {
    let Some(c) = target_conv(app) else { return };
    let (conv, muted) = (c.id.clone(), !c.muted);
    let (what, status) = if muted {
        ("mute", "muted")
    } else {
        ("unmute", "unmuted")
    };
    app.tasks
        .request_or_report(Request::SetMuted { conv, muted }, what, move |_| {
            Some(Msg::Status(status.into()))
        });
}

/// `:pin`: pin or unpin, as `:mute` mutes. The daemon stores it, and the pushed row moves in the
/// list.
pub(crate) fn toggle_pin(app: &App) {
    let Some(c) = target_conv(app) else { return };
    let (conv, pinned) = (c.id.clone(), !c.pinned);
    let status = if pinned { "pinned" } else { "unpinned" };
    app.tasks
        .request_or_report(Request::SetPinned { conv, pinned }, "pin", move |_| {
            Some(Msg::Status(status.into()))
        });
}

/// `:read-all`: mark every conversation of the current tab read, locally only. No receipts go
/// out.
pub(crate) fn mark_all_read(app: &App) {
    let accounts: Vec<Option<String>> = match app.tab {
        None => vec![None],
        Some(network) => app
            .accounts
            .iter()
            .filter(|a| a.network == network)
            .map(|a| Some(a.id.clone()))
            .collect(),
    };
    for account in accounts {
        let req = Request::MarkAllRead { account };
        app.tasks
            .request_or_report(req, "mark all read", |resp| match resp {
                Response::Count(n) => Some(Msg::Status(format!("{n} chats marked read"))),
                _ => None,
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_logout_that_keeps_the_keychain_items_names_each_one_and_the_way_out() {
        let locked = |_: &str| anyhow::bail!("locked");
        let stayed = secrets::forget_with("telegram", Network::Telegram, locked).stayed_line();
        let msg = logged_out(
            "telegram",
            Some(Network::Telegram),
            &Ok("signed out".into()),
            stayed,
        );
        let Msg::Error(text) = msg else {
            panic!("a kept Keychain item is an alert")
        };
        assert_eq!(
            text,
            "Logged out of telegram. Keychain items schnattr/telegram.api_id, \
             schnattr/telegram.api_hash stay (locked). Run `schnattr logout telegram`."
        );
    }
}
