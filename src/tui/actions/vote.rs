//! Votes on polls: `v` opens VOTE on the selected poll, enter sends the typed option numbers.

use crate::{ipc::Request, model::MsgKind};

use super::modes::{enter_mode, finish_mode};
use crate::tui::{App, app::ComposerMode, tasks::Msg};

/// `v`: the composer takes the option numbers of the selected poll, with our vote prefilled, so
/// the user can change or clear it.
pub(crate) fn start_vote(app: &mut App) {
    let Some(m) = app.timeline.selected_message() else {
        return;
    };
    let Some(poll) = m.poll.as_ref().filter(|_| m.kind == MsgKind::Poll) else {
        app.status.notice("Only polls take votes");
        return;
    };
    if poll.closed {
        app.status.notice("This poll is closed");
        return;
    }
    let ours = poll
        .own_vote()
        .map_or_default(|v| option_numbers(&v.options));
    let message_id = m.id.clone();
    enter_mode(app, ComposerMode::Vote { message_id }, &ours);
}

/// Enter in vote mode: the typed numbers become the vote. An empty input takes our vote back. A
/// typo keeps the mode open, so the user can fix the numbers. A poll that closed while the mode
/// was open ends the mode with the same text as `v`.
pub(super) fn send_vote(app: &mut App, message_id: String) {
    let poll = app
        .timeline
        .messages
        .iter()
        .find(|m| m.id == message_id)
        .and_then(|m| m.poll.as_ref());
    let Some(poll) = poll else {
        finish_mode(app);
        app.status.notice("The poll is no longer loaded");
        return;
    };
    if poll.closed {
        finish_mode(app);
        app.status.notice("This poll is closed");
        return;
    }
    let options = match parse_choice(
        app.composer.field.text(),
        poll.options.len(),
        poll.allow_multiple,
    ) {
        Ok(options) => options,
        Err(refused) => {
            app.status.notice(refused);
            return;
        }
    };
    finish_mode(app);
    let status = if options.is_empty() {
        "Vote removed"
    } else {
        "Voted"
    };
    let req = Request::Vote {
        message_id,
        options,
    };
    app.tasks
        .request_or_report(req, "vote", move |_| Some(Msg::Status(status.into())));
}

/// Option indexes as the 1-based numbers that the user types.
fn option_numbers(indexes: &[u32]) -> String {
    indexes
        .iter()
        .map(|i| (u64::from(*i) + 1).to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The typed numbers (spaces or commas between them) as sorted indexes into `count` options,
/// or the reason why the daemon refuses them.
fn parse_choice(text: &str, count: usize, allow_multiple: bool) -> Result<Vec<u32>, String> {
    let mut picked = Vec::new();
    for word in text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|w| !w.is_empty())
    {
        let index = word
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=count).contains(n))
            .and_then(|n| u32::try_from(n - 1).ok())
            .ok_or_else(|| format!("No option {word}: the options are 1–{count}"))?;
        picked.push(index);
    }
    picked.sort_unstable();
    picked.dedup();
    if picked.len() > 1 && !allow_multiple {
        return Err("This poll takes one option".to_owned());
    }
    Ok(picked)
}
