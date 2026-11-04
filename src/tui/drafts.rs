//! Per-chat drafts: the composer text and reply target of plain writing, kept by the daemon.
//! Switching chats saves the one left and restores the one opened; while typing it is saved
//! once the keys rest, an emptied composer at once. Other modes (attach, react, edit) are no
//! drafts: they hold the composer, and plain writing gets the draft back when they end.

use std::time::{Duration, Instant};

use crate::{
    ipc::Request,
    model::{ConvId, Draft},
};

use super::{App, ComposerMode};

/// A changed draft is saved once no key changed it for this long.
pub const DRAFT_DEBOUNCE: Duration = Duration::from_secs(1);
/// Quitting waits this long at most for the daemon to take the last draft.
const QUIT_SAVE_TIMEOUT: Duration = Duration::from_secs(1);

/// The composer's draft and what the daemon has of it.
#[derive(Default, Debug)]
pub struct Drafts {
    /// The chat the composer's draft belongs to; `App::open` alone is not enough, a search jump
    /// clears it before opening the next chat.
    pub conv: Option<ConvId>,
    /// The draft as the daemon has it for `conv`, as far as this client knows.
    pub saved: Draft,
    /// The unsaved draft as the tick last saw it, and since when.
    pub seen: Option<(Draft, Instant)>,
}

/// The draft in the composer: plain writing's text, or the saved one while a mode holds it.
fn current(app: &App) -> Draft {
    if app.composer.mode == ComposerMode::Write {
        Draft {
            body: app.composer.text.clone(),
            reply_to: app.composer.reply_to.clone(),
        }
    } else {
        app.drafts.saved.clone()
    }
}

/// The request that brings the daemon up to date, marking the draft saved; `None` when it is.
fn take_unsaved(app: &mut App) -> Option<Request> {
    let conv = app.drafts.conv.clone()?;
    let draft = current(app);
    app.drafts.seen = None;
    if draft == app.drafts.saved {
        return None;
    }
    app.drafts.saved = draft.clone();
    mirror(app, &conv, &draft);
    Some(Request::SetDraft {
        conv,
        body: draft.body,
        reply_to: draft.reply_to,
    })
}

/// The user's own text is shown in the list at once instead of after the daemon's push, and
/// a quick switch back finds it there; the push that follows says the same.
fn mirror(app: &mut App, conv: &ConvId, draft: &Draft) {
    app.update_convs(|convs| {
        if let Some(c) = convs.iter_mut().find(|c| &c.id == conv) {
            c.draft = (!draft.is_empty()).then(|| draft.clone());
        }
    });
}

/// A text was sent from the composer, and the daemon drops the draft with it.
pub fn sent(app: &mut App) {
    app.drafts.saved = Draft::default();
    app.drafts.seen = None;
    if let Some(conv) = app.drafts.conv.clone() {
        mirror(app, &conv, &Draft::default());
    }
}

/// Send the composer's draft to the daemon if it changed; true when it did.
pub fn save(app: &mut App) -> bool {
    let Some(req) = take_unsaved(app) else {
        return false;
    };
    app.tasks
        .request_or_report(req, "saving the draft", |_| None);
    true
}

/// Opening `next`: the draft of the chat left is saved, `next`'s comes back into plain
/// writing. Opening the same chat again (a reload) keeps the composer as it is.
pub fn switch(app: &mut App, next: &ConvId) {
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

/// After a full reload: a row without the draft this client counts as saved gets it again, because
/// a save sent while the daemon was down failed, and a switch back restores the old text.
pub fn resync(app: &mut App) {
    let Some(conv) = app.drafts.conv.clone() else {
        return;
    };
    let Some(row) = app.convs.iter().find(|c| c.id == conv) else {
        return;
    };
    if row.draft.clone().unwrap_or_default() == app.drafts.saved {
        return;
    }
    let draft = app.drafts.saved.clone();
    mirror(app, &conv, &draft);
    app.tasks.request_or_report(
        Request::SetDraft {
            conv,
            body: draft.body,
            reply_to: draft.reply_to,
        },
        "saving the draft",
        |_| None,
    );
}

/// The composer's chat joined `into`, and the daemon merged its saved draft there: that one
/// comes back, unless the composer holds unsaved text, which is saved to `into` as usual.
pub fn follow(app: &mut App, from: &ConvId, into: &ConvId) {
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

/// The composer's chat is gone, and the daemon dropped its draft with it: nothing to save.
pub fn forget(app: &mut App, conv: &ConvId) {
    if app.drafts.conv.as_ref() == Some(conv) {
        app.drafts = Drafts::default();
        app.leave_mode();
    }
}

/// From the tick: an emptied draft is saved at once (no stale marker), any other change once
/// it rested for `DRAFT_DEBOUNCE`; true when it saved.
pub fn flush(app: &mut App, now: Instant) -> bool {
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

/// Quitting: the runtime ends with the event loop, so the last draft is sent and waited for.
pub async fn save_before_quit(app: &mut App) {
    let Some(req) = take_unsaved(app) else {
        return;
    };
    match tokio::time::timeout(QUIT_SAVE_TIMEOUT, app.tasks.call(req)).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::warn!("saving the draft failed: {e:#}"),
        Err(_) => tracing::warn!("saving the draft timed out"),
    }
}
