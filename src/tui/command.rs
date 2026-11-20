//! The command line (`:`): its commands, the parser and Tab completion. It is pure. `keys` runs it
//! and `actions::run_command` does what a parsed command says.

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

impl Command {
    /// What it does, for `:help`: one line that fits the overlay at 80 columns.
    pub(super) const fn about(self) -> &'static str {
        match self {
            Self::Block => "report the chat in the list as spam, block it, delete it",
            Self::Delete => "delete the chat in the list, or your message in a chat",
            Self::Help => "show this list",
            Self::Logout => "log out of the chat's account and remove its data here",
            Self::Mute => "mute or unmute the chat on its network",
            Self::Notify => "silence notifications until you quit, or bring them back",
            Self::Pin => "pin the chat to the top of the list, or unpin it",
            Self::ReadAll => "mark every chat of the tab as read",
            Self::Reload => "load the chat list again",
        }
    }
}

/// Every command by its name, in the order that Tab lists them.
pub(super) const COMMANDS: [(&str, Command); 9] = [
    ("block", Command::Block),
    ("delete", Command::Delete),
    ("help", Command::Help),
    ("logout", Command::Logout),
    ("mute", Command::Mute),
    ("notify", Command::Notify),
    ("pin", Command::Pin),
    ("read-all", Command::ReadAll),
    ("reload", Command::Reload),
];

/// A typed command line, understood.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Parsed {
    pub command: Command,
    /// `!` after the name: a dangerous command runs without its question.
    pub bang: bool,
}

/// Why a line did not run. The status line shows it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum ParseError {
    Unknown(String),
    /// `!` after a command that asks nothing.
    NoBang(&'static str),
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown(text) => write!(f, "unknown command: {text}"),
            Self::NoBang(name) => write!(f, "no ! for :{name}"),
        }
    }
}

/// The line as typed: `Ok(None)` for a blank one, else the command or why it is none. Only
/// `delete`, `block` and `logout` take the `!`, because only they ask.
pub(super) fn parse(line: &str) -> Result<Option<Parsed>, ParseError> {
    let text = line.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let (name, bang) = match text.strip_suffix('!') {
        Some(name) => (name, true),
        None => (text, false),
    };
    let Some(&(name, command)) = COMMANDS.iter().find(|(n, _)| *n == name) else {
        return Err(ParseError::Unknown(text.to_owned()));
    };
    if bang && !matches!(command, Command::Delete | Command::Block | Command::Logout) {
        return Err(ParseError::NoBang(name));
    }
    Ok(Some(Parsed { command, bang }))
}

/// The names that start with `prefix`, in the order of `COMMANDS`.
pub(super) fn candidates(prefix: &str) -> Vec<&'static str> {
    COMMANDS
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| name.starts_with(prefix))
        .collect()
}

/// Tab on `text`: the text completed as far as the matching names agree. When more than one
/// name matches, it also gives the names. A text with a `!` or a space is past the name and stays.
pub(super) fn complete(text: &str) -> (String, Vec<&'static str>) {
    if text.contains(['!', ' ']) {
        return (text.to_owned(), Vec::new());
    }
    let names = candidates(text);
    match names[..] {
        [] => (text.to_owned(), Vec::new()),
        [one] => (one.to_owned(), Vec::new()),
        _ => (shared_prefix(&names), names),
    }
}

/// The longest start that every name shares.
fn shared_prefix(names: &[&str]) -> String {
    let Some(first) = names.first() else {
        return String::new();
    };
    first
        .chars()
        .enumerate()
        .take_while(|&(i, c)| names.iter().all(|n| n.chars().nth(i) == Some(c)))
        .map(|(_, c)| c)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{COMMANDS, Command, ParseError, Parsed, candidates, complete, parse};

    #[test]
    fn no_names_share_no_prefix() {
        assert_eq!(super::shared_prefix(&[]), "");
        assert_eq!(super::shared_prefix(&["reload", "read-all"]), "re");
    }

    #[test]
    fn parses_every_name_and_trims_the_line() {
        for (name, command) in COMMANDS {
            assert_eq!(
                parse(&format!("  {name} ")),
                Ok(Some(Parsed {
                    command,
                    bang: false
                })),
                "{name}"
            );
        }
        assert_eq!(parse(""), Ok(None));
        assert_eq!(parse("   "), Ok(None));
    }

    #[test]
    fn the_bang_belongs_to_the_commands_that_ask() {
        assert_eq!(
            parse("delete!"),
            Ok(Some(Parsed {
                command: Command::Delete,
                bang: true
            }))
        );
        assert_eq!(
            parse("block!"),
            Ok(Some(Parsed {
                command: Command::Block,
                bang: true
            }))
        );
        assert_eq!(
            parse("logout!"),
            Ok(Some(Parsed {
                command: Command::Logout,
                bang: true
            }))
        );
        assert_eq!(parse("mute!"), Err(ParseError::NoBang("mute")));
        assert_eq!(parse("mute!").unwrap_err().to_string(), "no ! for :mute");
    }

    #[test]
    fn every_command_explains_itself_in_one_line_of_the_help() {
        for (name, command) in COMMANDS {
            let about = command.about();
            assert!(
                !about.is_empty() && about.chars().count() <= crate::tui::ui::COMMAND_TEXT_WIDTH,
                "{name}: {about}"
            );
        }
    }

    #[test]
    fn an_unknown_line_is_shown_as_typed() {
        assert_eq!(
            parse(" frob now "),
            Err(ParseError::Unknown("frob now".into()))
        );
        assert_eq!(
            parse("delete it").unwrap_err().to_string(),
            "unknown command: delete it"
        );
        assert_eq!(parse("!"), Err(ParseError::Unknown("!".into())));
        assert_eq!(parse("Pin"), Err(ParseError::Unknown("Pin".into())));
    }

    #[test]
    fn tab_completes_one_match_and_the_shared_start_of_several() {
        assert_eq!(complete("p"), ("pin".into(), vec![]));
        assert_eq!(complete("rel"), ("reload".into(), vec![]));
        assert_eq!(complete("re"), ("re".into(), vec!["read-all", "reload"]));
        assert_eq!(complete("r"), ("re".into(), vec!["read-all", "reload"]));
        assert_eq!(complete(""), (String::new(), candidates("")), "every name");
        assert_eq!(complete("z"), ("z".into(), vec![]));
        assert_eq!(complete("pin"), ("pin".into(), vec![]), "already complete");
        assert_eq!(complete("delete!"), ("delete!".into(), vec![]));
        assert_eq!(complete("pin x"), ("pin x".into(), vec![]));
    }
}
