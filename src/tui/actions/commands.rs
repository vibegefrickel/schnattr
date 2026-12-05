//! What the `:` commands do. `:delete` and `:block` ask on the status line, `y` confirms, and
//! `!` skips the question. `:help` shows the commands.

use crate::{
    config::Notifications,
    tui::{
        App, Focus,
        app::{Ask, CommandLine, HelpPage, Question},
        command::{COMMANDS, Command},
        frame::{self, ParsedCommand},
    },
};

use super::{
    mark_all_read,
    modes::{ask, block_ask, confirm, delete_ask, delete_conversation_ask, logout_ask},
    reload, toggle_mute, toggle_pin,
};

/// `:` in the list or the chat: the command line takes the omnibox.
pub(crate) fn open_command(app: &mut App) {
    app.command = Some(CommandLine::default());
}

/// Tab on the command line: the name completed as far as it is clear, else the candidates.
pub(crate) fn complete_command(app: &mut App) {
    let Some(line) = app.command.as_mut() else {
        return;
    };
    let (text, candidates) = frame::complete_command(&COMMANDS, line.field.text());
    line.field.set_text(text);
    line.candidates = candidates;
}

/// Enter on the command line: the line closes, and the command runs or the status line says
/// why it did not.
pub(crate) fn run_command(app: &mut App) {
    let Some(line) = app.command.take() else {
        return;
    };
    match frame::parse_command(&COMMANDS, line.field.text()) {
        Ok(Some(parsed)) => run(app, parsed),
        Ok(None) => {}
        Err(e) => app.status.notice(e.to_string()),
    }
}

/// Run the command. `:block` needs the list, because it blocks the selected chat.
fn run(app: &mut App, ParsedCommand { command, bang, .. }: ParsedCommand<'_, Command>) {
    match command {
        Command::Delete | Command::Block if nothing_selected(app) => {
            app.status.notice("Nothing selected");
        }
        Command::Delete if app.focus == Focus::Timeline => dangerous(app, bang, delete_ask),
        Command::Delete => dangerous(app, bang, delete_conversation_ask),
        Command::Block if app.focus == Focus::Sidebar => dangerous(app, bang, block_ask),
        Command::Block => app.status.notice(":block needs the chat list"),
        Command::Mute => toggle_mute(app),
        Command::Notify => toggle_notify(app),
        Command::Pin => toggle_pin(app),
        Command::ReadAll => mark_all_read(app),
        Command::Reload => reload(app),
        Command::Logout => dangerous(app, bang, logout_ask),
        Command::Help => {
            app.help = HelpPage::Commands;
            app.show_help = true;
        }
    }
}

/// `:notify`: the opposite of the config for this run, and back. If the config turns
/// notifications off, it allows them (`auto`). Else it silences them.
fn toggle_notify(app: &mut App) {
    let configured = app.cfg.notifications;
    let (mode, notice) = if app.notifications == Notifications::Off {
        if configured == Notifications::Off {
            (Notifications::Auto, "notifications on until you quit")
        } else {
            (configured, "notifications on")
        }
    } else if configured == Notifications::Off {
        (Notifications::Off, "notifications off")
    } else {
        (Notifications::Off, "notifications off until you quit")
    };
    app.notifications = mode;
    app.status.notice(notice);
}

/// The list or the chat has no row under the cursor (an empty tab, a chat without messages).
/// Then the keys do nothing, but a typed command says so.
fn nothing_selected(app: &App) -> bool {
    match app.focus {
        Focus::Timeline => app.timeline.selected_message().is_none(),
        _ => app.selected_conv().is_none(),
    }
}

/// A command that asks first: `y` confirms it, and with `!` it runs at once.
fn dangerous(app: &mut App, bang: bool, target: fn(&mut App) -> Option<Ask>) {
    let Some(a) = target(app) else { return };
    let q = Question::new(a);
    if bang {
        confirm(app, q);
    } else {
        ask(app, q);
    }
}
