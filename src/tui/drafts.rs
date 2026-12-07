//! Per-chat drafts: the composer text and reply target of plain writing, kept by the daemon.
//! A switch of chats saves the draft of the chat that the user leaves and restores the draft of
//! the chat that opens. While the user types, the TUI saves the draft after the keys rest. It
//! saves an emptied composer at once. Other modes (attach, react, edit) are no drafts: they hold
//! the composer. When they end, plain writing gets the draft back.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use crate::{
    ipc::Request,
    model::{ConvId, Draft},
};

use super::{App, ComposerMode, tasks::Msg};

/// When no key changed a changed draft for this long, the TUI saves it.
pub(super) const DRAFT_DEBOUNCE: Duration = Duration::from_secs(1);
/// Quitting waits this long at most for the daemon to take the last draft.
const QUIT_SAVE_TIMEOUT: Duration = Duration::from_secs(1);

/// The draft of the composer and what the daemon has of it.
#[derive(Default, Debug)]
pub(crate) struct Drafts {
    /// The chat that the draft of the composer belongs to. `App::open` alone is not enough,
    /// because a search jump clears it before it opens the next chat.
    pub conv: Option<ConvId>,
    /// The draft as the daemon has it for `conv`, as far as this client knows.
    pub saved: Draft,
    /// The unsaved draft as the tick last saw it, and since when.
    pub seen: Option<(Draft, Instant)>,
    /// The saves of any chat that the daemon did not confirm yet. A reload sends them again, so
    /// a save that failed while the daemon was down does not lose the text.
    pub unconfirmed: HashMap<ConvId, Draft>,
}

/// The draft in the composer: the text of plain writing, or the saved one while a mode holds it.
fn current(app: &App) -> Draft {
    if app.composer.mode == ComposerMode::Write {
        Draft {
            body: app.composer.field.text().to_owned(),
            reply_to: app.composer.reply_to.clone(),
        }
    } else {
        app.drafts.saved.clone()
    }
}

/// The draft that brings the daemon up to date. It marks the draft saved. When the daemon is up
/// to date, it returns `None`.
fn take_unsaved(app: &mut App) -> Option<(ConvId, Draft)> {
    let conv = app.drafts.conv.clone()?;
    let draft = current(app);
    app.drafts.seen = None;
    if draft == app.drafts.saved {
        return None;
    }
    app.drafts.saved = draft.clone();
    mirror(app, &conv, &draft);
    Some((conv, draft))
}

/// The one request shape of a draft save.
fn set_draft(conv: ConvId, draft: Draft) -> Request {
    Request::SetDraft {
        conv,
        body: draft.body,
        reply_to: draft.reply_to,
    }
}

/// The list shows the own text of the user at once, not after the push of the daemon. A quick
/// switch back finds it there. The push that follows says the same.
fn mirror(app: &mut App, conv: &ConvId, draft: &Draft) {
    app.update_convs(|convs| {
        if let Some(c) = convs.iter_mut().find(|c| &c.id == conv) {
            c.draft = (!draft.is_empty()).then(|| draft.clone());
        }
    });
}

/// The user sent a text from the composer, and the daemon drops the draft with it.
pub(super) fn sent(app: &mut App) {
    app.drafts.saved = Draft::default();
    app.drafts.seen = None;
    if let Some(conv) = app.drafts.conv.clone() {
        app.drafts.unconfirmed.remove(&conv);
        mirror(app, &conv, &Draft::default());
    }
}

/// Draft writes share the request order of their chat, so a text send cannot overtake them. The
/// draft stays unconfirmed until the daemon answers `Ok`.
fn save_in_order(app: &mut App, conv: ConvId, draft: Draft) {
    app.drafts.unconfirmed.insert(conv.clone(), draft.clone());
    let req = set_draft(conv.clone(), draft.clone());
    let saved = conv.clone();
    app.tasks.request_in_order(
        conv,
        vec![(req, move |res: anyhow::Result<_>| match res {
            Ok(_) => Some(Msg::DraftSaved { conv: saved, draft }),
            Err(e) => {
                // At a quit, nobody reads the alert: the log keeps the failure.
                tracing::warn!("saving the draft failed: {e:#}");
                Some(super::tasks::failed("saving the draft", &e))
            }
        })],
    );
}

/// The daemon took a save. A newer save of the chat stays unconfirmed.
pub(super) fn confirmed(app: &mut App, conv: &ConvId, draft: &Draft) {
    if app.drafts.unconfirmed.get(conv) == Some(draft) {
        app.drafts.unconfirmed.remove(conv);
    }
}

/// If the draft of the composer changed, send it to the daemon. When it sends, it returns true.
pub(super) fn save(app: &mut App) -> bool {
    let Some((conv, draft)) = take_unsaved(app) else {
        return false;
    };
    save_in_order(app, conv, draft);
    true
}

/// Opening `next`: the TUI saves the draft of the chat that the user leaves, and the draft of
/// `next` comes back into plain writing. Opening the same chat again (a reload) keeps the
/// composer as it is.
pub(super) fn switch(app: &mut App, next: &ConvId) {
    if app.drafts.conv.as_ref() == Some(next) {
        return;
    }
    save(app);
    app.drafts.conv = Some(next.clone());
    app.drafts.saved = app
        .convs
        .iter()
        .find(|c| &c.id == next)
        .and_then(|c| c.draft.clone())
        .unwrap_or_default();
    if app.composer.mode == ComposerMode::Write {
        app.restore_draft();
    }
}

/// After a full reload: each row without its unconfirmed draft gets it again, in any chat. The
/// reason is that a save sent while the daemon was down failed, and the reloaded row holds the
/// old text that a switch back restores.
pub(super) fn resync(app: &mut App) {
    let due: Vec<(ConvId, Draft)> = app
        .drafts
        .unconfirmed
        .iter()
        .map(|(conv, draft)| (conv.clone(), draft.clone()))
        .collect();
    for (conv, draft) in due {
        let Some(row) = app.convs.iter().find(|c| c.id == conv) else {
            app.drafts.unconfirmed.remove(&conv);
            continue;
        };
        if row.draft.clone().unwrap_or_default() == draft {
            app.drafts.unconfirmed.remove(&conv);
            continue;
        }
        mirror(app, &conv, &draft);
        save_in_order(app, conv, draft);
    }
}

/// The chat of the composer joined `into`, and the daemon merged its saved draft there. That
/// draft comes back, unless the composer holds unsaved text. The TUI saves that text to `into`
/// as usual.
pub(super) fn follow(app: &mut App, from: &ConvId, into: &ConvId) {
    if app.drafts.conv.as_ref() != Some(from) {
        return;
    }
    let unsaved = current(app) != app.drafts.saved;
    app.drafts.conv = Some(into.clone());
    app.drafts.saved = app
        .convs
        .iter()
        .find(|c| &c.id == into)
        .and_then(|c| c.draft.clone())
        .unwrap_or_default();
    if !unsaved && app.composer.mode == ComposerMode::Write {
        app.restore_draft();
    }
}

/// The chat of the composer is gone, and the daemon dropped its draft with it: nothing to save.
pub(super) fn forget(app: &mut App, conv: &ConvId) {
    // The drop ends ffmpeg and deletes the file. Else the tick enters Record mode again.
    if app
        .voice
        .recording
        .as_ref()
        .is_some_and(|r| &r.conv == conv)
    {
        app.voice.recording = None;
        app.composer.mode = ComposerMode::Write;
    }
    app.drafts.unconfirmed.remove(conv);
    if app.drafts.conv.as_ref() == Some(conv) {
        app.drafts.conv = None;
        app.drafts.saved = Draft::default();
        app.drafts.seen = None;
        app.leave_mode();
    }
}

/// From the tick: save an emptied draft at once (no stale marker). Save any other change after
/// it rested for `DRAFT_DEBOUNCE`. When it saves, it returns true.
pub(super) fn flush(app: &mut App, now: Instant) -> bool {
    let draft = current(app);
    if draft == app.drafts.saved {
        app.drafts.seen = None;
        return false;
    }
    let rested = match &app.drafts.seen {
        Some((seen, since)) if *seen == draft => now.duration_since(*since) >= DRAFT_DEBOUNCE,
        _ => {
            app.drafts.seen = Some((draft.clone(), now));
            false
        }
    };
    (rested || draft.is_empty()) && save(app)
}

/// Quitting: the runtime ends with the event loop, so the TUI sends the last draft and every
/// unconfirmed one, in the order of their chats, and waits for them all within one timeout.
pub(super) async fn save_before_quit(app: &mut App) {
    let fresh = take_unsaved(app);
    let mut due: Vec<(ConvId, Draft)> = app
        .drafts
        .unconfirmed
        .iter()
        .filter(|(conv, _)| fresh.as_ref().is_none_or(|(saved, _)| saved != *conv))
        .map(|(conv, draft)| (conv.clone(), draft.clone()))
        .collect();
    due.extend(fresh);
    let convs: Vec<ConvId> = due.iter().map(|(conv, _)| conv.clone()).collect();
    for (conv, draft) in due {
        save_in_order(app, conv, draft);
    }
    let done = app.tasks.ordered_done(&convs);
    if tokio::time::timeout(QUIT_SAVE_TIMEOUT, done).await.is_err() {
        tracing::warn!("saving the drafts timed out");
    }
}
