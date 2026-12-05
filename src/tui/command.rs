//! The command line (`:`): its commands in one table. It is pure. `keys` runs it, the parser and
//! Tab completion of `frame` read the table, and `actions::run_command` does what a command says.

use crate::tui::frame::CommandSpec;

/// What a command line can run: the rare and the dangerous actions. A command exists only where
/// no usable key does the same.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Command {
    /// The chat in the list, the own message in the chat.
    Delete,
    Block,
    Help,
    /// The account of the chat: revoked on the network, removed here.
    Logout,
    Mute,
    /// Silence the notifications for this run, or bring them back.
    Notify,
    Pin,
    ReadAll,
    Reload,
}

/// One row of the table. No schnattr command takes arguments, so the rows do not repeat it.
const fn row(
    name: &'static str,
    about: &'static str,
    asks: bool,
    command: Command,
) -> CommandSpec<'static, Command> {
    CommandSpec {
        name,
        about,
        asks,
        takes_args: false,
        command,
    }
}

/// Every command in the order that Tab lists them. `about` is one line of `:help` at 80 columns.
/// Only the commands that ask take a `!`.
pub(super) const COMMANDS: [CommandSpec<'static, Command>; 9] = [
    row(
        "block",
        "report the chat in the list as spam, block it, delete it",
        true,
        Command::Block,
    ),
    row(
        "delete",
        "delete the chat in the list, or your message in a chat",
        true,
        Command::Delete,
    ),
    row("help", "show this list", false, Command::Help),
    row(
        "logout",
        "log out of the chat's account and remove its data here",
        true,
        Command::Logout,
    ),
    row(
        "mute",
        "mute or unmute the chat on its network",
        false,
        Command::Mute,
    ),
    row(
        "notify",
        "silence notifications until you quit, or bring them back",
        false,
        Command::Notify,
    ),
    row(
        "pin",
        "pin the chat to the top of the list, or unpin it",
        false,
        Command::Pin,
    ),
    row(
        "read-all",
        "mark every chat of the tab as read",
        false,
        Command::ReadAll,
    ),
    row("reload", "load the chat list again", false, Command::Reload),
];

#[cfg(test)]
mod tests {
    use super::{COMMANDS, Command};
    use crate::tui::frame::{CommandError, complete_command, parse_command};

    /// The command and the bang of a line, without the lifetime of the line.
    fn parse(line: &str) -> Result<Option<(Command, bool)>, CommandError> {
        parse_command(&COMMANDS, line).map(|p| p.map(|p| (p.command, p.bang)))
    }

    #[test]
    fn parses_every_name_and_trims_the_line() {
        for spec in COMMANDS {
            assert_eq!(
                parse(&format!("  {} ", spec.name)),
                Ok(Some((spec.command, false)))
            );
        }
    }

    #[test]
    fn the_bang_belongs_to_the_commands_that_ask() {
        assert_eq!(parse("delete!"), Ok(Some((Command::Delete, true))));
        assert_eq!(parse("block!"), Ok(Some((Command::Block, true))));
        assert_eq!(parse("logout!"), Ok(Some((Command::Logout, true))));
        assert_eq!(parse("mute!").unwrap_err().to_string(), "no ! for :mute");
    }

    #[test]
    fn every_command_explains_itself_in_one_line_of_the_help() {
        for spec in COMMANDS {
            assert!(
                !spec.about.is_empty()
                    && spec.about.chars().count() <= crate::tui::ui::COMMAND_TEXT_WIDTH,
                "{}: {}",
                spec.name,
                spec.about
            );
        }
    }

    #[test]
    fn an_unknown_line_is_shown_as_typed() {
        assert_eq!(
            parse("pin x").unwrap_err().to_string(),
            "unknown command: pin x"
        );
        assert_eq!(
            parse("Pin").unwrap_err().to_string(),
            "unknown command: Pin"
        );
    }

    #[test]
    fn tab_completes_one_match_and_the_shared_start_of_several() {
        let complete = |text| complete_command(&COMMANDS, text);
        assert_eq!(complete("p"), ("pin".into(), vec![]));
        assert_eq!(complete("re"), ("re".into(), vec!["read-all", "reload"]));
        assert_eq!(complete("r"), ("re".into(), vec!["read-all", "reload"]));
        assert_eq!(complete("delete!"), ("delete!".into(), vec![]));
    }
}
