//! Sending text, files, reactions and edits.

use crate::{
    ipc::{Request, Response},
    model::{ConvId, Delivery, ME},
    paths::expand_tilde,
};

use std::path::PathBuf;

use super::{
    modes::{enter_mode, finish_mode},
    reopen,
};
use crate::tui::{
    App, Focus,
    app::{ComposerMode, Mode},
    compose, drafts,
    format::emoji_style,
    tasks::{Msg, Unsent},
};

/// Enter in the composer: what the text means depends on the mode.
pub(crate) fn submit_composer(app: &mut App) {
    match app.composer.mode.clone() {
        ComposerMode::Write => send_composer(app),
        ComposerMode::Attach => send_attachment(app),
        ComposerMode::React { message_id } => {
            let emoji = app.composer.field.text().trim().to_owned();
            if !emoji.is_empty() {
                send_reaction(app, &message_id, emoji);
            }
        }
        ComposerMode::Vote { message_id } => super::vote::send_vote(app, message_id),
        ComposerMode::Edit { message_id } => send_edit(app, message_id),
        ComposerMode::Record { .. } => super::record::send_recording(app),
    }
}

pub(crate) fn send_composer(app: &mut App) {
    let body = app.composer.field.text().trim().to_owned();
    let Some(conv) = app.open.clone() else { return };
    if body.is_empty() {
        return;
    }
    if let Some(refused) = refusal(app) {
        app.status.text = refused.into();
        return;
    }
    let reply_to = app.composer.reply_to.take();
    compose::clear(app);
    drafts::sent(app);
    app.status.text = "Sending…".into();
    let unsent = Unsent {
        conv: conv.clone(),
        left: app.composer.field.text().to_owned(),
        body: body.clone(),
        reply_to: reply_to.clone(),
    };
    let req = Request::SendText {
        conv: conv.clone(),
        body,
        reply_to,
    };
    app.tasks.request_in_order(conv, vec![(req, sent(unsent))]);
    show_newest_after_send(app);
    // Sent means done writing: the timeline of this chat takes the focus, as after an
    // attachment or an edit (`i` returns to the composer).
    app.focus = Focus::Timeline;
}

/// What the status line says for an open chat that takes no send. The chat is read-only, or
/// gone on the network, where a send fails on each try. When a send can go, it returns `None`.
pub(super) fn refusal(app: &App) -> Option<&'static str> {
    let conv = app.open_conv()?;
    if !conv.can_send {
        Some("This chat is read-only")
    } else if conv.unlisted {
        Some("This chat is gone on the network. Unpin it or clear the draft to let it go.")
    } else {
        None
    }
}

/// Our message lands at the newest end: a view of older history jumps there to show it.
pub(super) fn show_newest_after_send(app: &mut App) {
    if !app.timeline.newest_reached {
        reopen(app);
    }
}

/// Enter in attach mode. The path test runs here, so a typo never reaches the outbox.
fn send_attachment(app: &mut App) {
    let Some(conv) = app.open.clone() else { return };
    let typed = app.composer.field.text().trim();
    if typed.is_empty() {
        return;
    }
    // Attach mode stays across a switch, and the switch can go to a read-only chat.
    if let Some(refused) = refusal(app) {
        app.status.text = refused.into();
        return;
    }
    let Ok(path) = expand_tilde(typed) else {
        app.status.text = format!("Not a file: {typed}");
        return;
    };
    if !path.is_file() {
        app.status.text = format!("Not a file: {}", path.display());
        return;
    }
    // Attach mode put the draft aside, with its reply target. The file answers that target, as a
    // file from the picker does. The text of the draft comes back without the target.
    let reply_to = app.drafts.saved.reply_to.clone();
    finish_mode(app);
    app.composer.reply_to = None;
    app.status.text = "Sending…".into();
    app.composer.last_attach_dir = path.parent().map(std::path::Path::to_path_buf);
    send_files(app, &conv, vec![path], reply_to.as_deref());
}

/// Each file to the outbox in its order, without a caption. Each one answers `reply_to` where
/// the network can. Each refusal gets its own status line.
pub(crate) fn send_files(
    app: &mut App,
    conv: &ConvId,
    paths: Vec<PathBuf>,
    reply_to: Option<&str>,
) {
    let requests = paths
        .into_iter()
        .map(|path| {
            // A file takes no text: only the reply target can go back.
            let unsent = Unsent {
                conv: conv.clone(),
                left: app.composer.field.text().to_owned(),
                body: app.composer.field.text().to_owned(),
                reply_to: reply_to.map(str::to_owned),
            };
            let req = Request::SendFile {
                conv: conv.clone(),
                path,
                caption: None,
                reply_to: reply_to.map(str::to_owned),
                voice: false,
            };
            (req, sent(unsent))
        })
        .collect();
    // The daemon keys the outbox by the enqueue time, so separate requests can swap two files.
    app.tasks.request_in_order(conv.clone(), requests);
    show_newest_after_send(app);
}

/// The answer to a send: queued, or refused with what goes back into the composer.
fn sent(unsent: Unsent) -> impl FnOnce(anyhow::Result<Response>) -> Option<Msg> + Send {
    move |res| {
        Some(Msg::Sent {
            result: res.map(|_| ()),
            unsent,
        })
    }
}

/// A refused action can restore text only over the same untouched draft of its chat.
fn untouched(app: &App, conv: &ConvId, left: &str) -> bool {
    app.open.as_ref() == Some(conv)
        && app.composer.mode == ComposerMode::Write
        && app.composer.field.text() == left
        && app.composer.reply_to.is_none()
}

/// A refused send gives its text and its reply target back to the composer. When the user
/// typed since, set another reply target or left the chat, the composer stays as it is.
pub(crate) fn restore_unsent(app: &mut App, unsent: Unsent) {
    if !untouched(app, &unsent.conv, &unsent.left) {
        return;
    }
    app.composer.field.set_text(unsent.body);
    app.composer.reply_to = unsent.reply_to;
}

/// React with `emoji`. The same emoji again takes our reaction back.
pub(crate) fn send_reaction(app: &mut App, message_id: &str, emoji: String) {
    let remove = app
        .timeline
        .messages
        .iter()
        .find(|m| m.id == message_id)
        .is_some_and(|m| {
            m.reactions
                .iter()
                .any(|r| r.sender_id == ME && emoji_style(&r.emoji) == emoji_style(&emoji))
        });
    finish_mode(app);
    let status = if remove {
        "Reaction removed"
    } else {
        "Reacted"
    };
    let req = Request::React {
        message_id: message_id.to_owned(),
        emoji,
        remove,
    };
    app.tasks
        .request_or_report(req, "react", move |_| Some(Msg::Status(status.into())));
}

/// Enter in edit mode: the composer text replaces the message body.
fn send_edit(app: &mut App, message_id: String) {
    let body = app.composer.field.text().trim().to_owned();
    if body.is_empty() {
        app.status.text = "An edit needs text. Use :delete to delete the message.".into();
        return;
    }
    let Some(conv) = app.open.clone() else {
        return;
    };
    finish_mode(app);
    let left = app.composer.field.text().to_owned();
    let req = Request::Edit {
        message_id: message_id.clone(),
        body: body.clone(),
    };
    app.tasks.request(req, move |res| {
        Some(Msg::Edited {
            result: res.map(|_| ()),
            conv,
            message_id,
            left,
            body,
        })
    });
}

/// A refused edit restores its mode only while normal mode still points at its message.
pub(crate) fn restore_edit(
    app: &mut App,
    conv: &ConvId,
    message_id: String,
    left: &str,
    body: &str,
) {
    if !untouched(app, conv, left)
        || app.mode() != Mode::Normal
        || app
            .timeline
            .selected_message()
            .is_none_or(|m| m.id != message_id)
    {
        return;
    }
    enter_mode(app, ComposerMode::Edit { message_id }, body);
}

/// `s` on a failed message re-queues it.
pub(crate) fn retry_send(app: &mut App) {
    let Some(m) = app.timeline.messages.get(app.timeline.cursor) else {
        return;
    };
    if !matches!(m.delivery, Delivery::Failed(_)) {
        app.status.text = "Only failed messages can be re-sent".into();
        return;
    }
    let message_id = m.id.clone();
    app.tasks
        .request_or_report(Request::Retry { message_id }, "retry", |_| {
            Some(Msg::Status("Re-queued".into()))
        });
}
