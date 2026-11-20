//! Desktop notifications for messages in chats that are not on screen.

use std::{collections::VecDeque, path::Path};

use crate::{config::Notifications, macos::applescript_string, model::ConvId};

use super::App;

/// A program and its arguments.
type Command = (String, Vec<String>);

/// How long a message counts as fresh enough to notify.
pub(super) const NOTIFY_WINDOW_MS: i64 = 60_000;

/// Even with clocks of senders that run ahead, the TUI remembers at most this many ids.
const NOTIFIED_MAX: usize = 1000;

/// The messages that notified already: a reaction, an edit or a download pushes the same row
/// again, and that push stays quiet.
#[derive(Debug, Default)]
pub(crate) struct Notified {
    /// The message ids with their `ts`, oldest notification first.
    ids: VecDeque<(i64, String)>,
    /// What the fake notifier of the tests showed: the title and the body.
    #[cfg(test)]
    pub shown: Vec<(String, String)>,
}

impl Notified {
    /// Records `id` and tells whether this is its first push. Ids older than the window cannot
    /// notify any more, so the record does not keep them.
    pub(crate) fn first(&mut self, id: &str, ts: i64, now: i64) -> bool {
        if ts <= now - NOTIFY_WINDOW_MS {
            return true;
        }
        self.ids.retain(|(at, _)| *at > now - NOTIFY_WINDOW_MS);
        if self.ids.iter().any(|(_, known)| known == id) {
            return false;
        }
        if self.ids.len() >= NOTIFIED_MAX {
            self.ids.pop_front();
        }
        self.ids.push_back((ts, id.to_owned()));
        true
    }
}

/// Notification text must not carry hidden control sequences. 200 chars are enough.
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(200).collect()
}

/// What a click on a notification does: the terminal app to bring to the front, and the shell
/// command that opens the chat.
struct Click<'a> {
    terminal: Option<&'a str>,
    run: Option<&'a str>,
}

/// What shows the notification for `mode`. When the mode is off, `None`. When `notifier` is the
/// path of terminal-notifier, `auto` takes it, else osascript. macOS files osascript
/// notifications under Script Editor, so a click opens that. terminal-notifier does `click`
/// instead.
fn command(
    mode: Notifications,
    title: &str,
    body: &str,
    notifier: Option<&Path>,
    click: &Click<'_>,
) -> Option<Command> {
    let (title, body) = (clean(title), clean(body));
    match (mode, notifier) {
        (Notifications::Off, _) => None,
        (Notifications::Auto, Some(notifier)) => {
            Some(terminal_notifier(notifier, &title, &body, click))
        }
        (Notifications::Auto | Notifications::Osascript, None | Some(_)) => Some((
            "osascript".to_owned(),
            vec![
                "-e".to_owned(),
                format!(
                    "display notification {} with title {}",
                    applescript_string(&body),
                    applescript_string(&title)
                ),
            ],
        )),
    }
}

/// terminal-notifier reads `-key value` pairs, so a value that starts with `-` gets a space in
/// front. `-activate` names the app that a click brings to the front, `-execute` the shell
/// command that it runs.
fn terminal_notifier(path: &Path, title: &str, body: &str, click: &Click<'_>) -> Command {
    let value = |s: &str| {
        if s.starts_with('-') {
            format!(" {s}")
        } else {
            s.to_owned()
        }
    };
    let mut args = vec![
        "-title".to_owned(),
        value(title),
        "-message".to_owned(),
        value(body),
    ];
    if let Some(bundle) = click.terminal.filter(|b| !b.is_empty()) {
        args.push("-activate".to_owned());
        args.push(bundle.to_owned());
    }
    if let Some(run) = click.run {
        args.push("-execute".to_owned());
        args.push(run.to_owned());
    }
    (path.display().to_string(), args)
}

/// One word for `/bin/sh`, whatever it holds.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The command that a click runs: the `open` of this binary, which reaches this TUI through the
/// daemon (`Request::OpenChat`).
fn open_command(exe: &Path, conv: &ConvId) -> String {
    format!(
        "{} open {}",
        shell_quote(&exe.display().to_string()),
        shell_quote(&conv.to_string())
    )
}

/// The notification in the way of this run (`App::notifications`), ready for `show`. A click
/// opens `conv`. `None` while the run shows none.
pub(super) fn notification(app: &App, conv: &ConvId, title: &str, body: &str) -> Option<Command> {
    // The terminal app that started the TUI, as macOS tells GUI-launched processes.
    let terminal = std::env::var("__CFBundleIdentifier").ok();
    let run = std::env::current_exe()
        .ok()
        .map(|exe| open_command(&exe, conv));
    let click = Click {
        terminal: terminal.as_deref(),
        run: run.as_deref(),
    };
    command(
        app.notifications,
        title,
        body,
        app.notifier.as_deref(),
        &click,
    )
}

/// Shows a notification. Tests never call it: `events::on_message` records the notification.
#[cfg(not(test))]
pub(super) fn show(notification: Command) {
    spawn_all(vec![notification]);
}

/// The herdr commands that show the workspace and the tab of this TUI, from its environment.
/// Outside herdr, none.
fn herdr_focus(env: impl Fn(&str) -> Option<String>) -> Vec<Command> {
    if env("HERDR_ENV").as_deref() != Some("1") {
        return Vec::new();
    }
    let herdr = env("HERDR_BIN_PATH").unwrap_or_else(|| "herdr".to_owned());
    [("workspace", "HERDR_WORKSPACE_ID"), ("tab", "HERDR_TAB_ID")]
        .into_iter()
        .filter_map(|(kind, key)| {
            let id = env(key).filter(|id| !id.is_empty())?;
            Some((herdr.clone(), vec![kind.to_owned(), "focus".to_owned(), id]))
        })
        .collect()
}

/// A click on a notification opened a chat here: inside herdr, show the workspace and the
/// tab of this TUI. terminal-notifier already brought the terminal app to the front.
pub(super) fn show_this_tui() {
    spawn_all(herdr_focus(|key| std::env::var(key).ok()));
}

/// Run `commands` one after the other, off the UI thread. The TUI does not need their output.
fn spawn_all(commands: Vec<Command>) {
    if commands.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        for (program, args) in commands {
            if let Err(e) = std::process::Command::new(&program).args(args).output() {
                tracing::debug!("{program}: {e}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const NO_CLICK: Click<'static> = Click {
        terminal: None,
        run: None,
    };

    #[test]
    fn clean_strips_control_characters() {
        assert_eq!(
            clean("Al\x1bice\x07 says\nhi\r\tthere"),
            "Alice sayshithere"
        );
        assert_eq!(clean("ümlaut 👍 stays"), "ümlaut 👍 stays");
    }

    #[test]
    fn clean_caps_at_two_hundred_characters() {
        let long = "ä".repeat(500);
        let cleaned = clean(&long);
        assert_eq!(cleaned.chars().count(), 200);
        assert!(cleaned.chars().all(|c| c == 'ä'));
        assert_eq!(clean("").len(), 0);
    }

    #[test]
    fn command_follows_the_configured_mode() {
        let notifier = PathBuf::from("/opt/homebrew/bin/terminal-notifier");
        assert_eq!(
            command(
                Notifications::Off,
                "Alice",
                "hi",
                Some(&notifier),
                &NO_CLICK
            ),
            None
        );
        let osascript = Some((
            "osascript".to_owned(),
            vec![
                "-e".to_owned(),
                "display notification \"say \\\"hi\\\"\" with title \"Alice\"".to_owned(),
            ],
        ));
        assert_eq!(
            command(
                Notifications::Osascript,
                "Al\x1bice",
                "say \"hi\"",
                Some(&notifier),
                &Click {
                    terminal: Some("com.mitchellh.ghostty"),
                    run: Some("schnattr open x"),
                }
            ),
            osascript,
            "osascript when asked for, with or without terminal-notifier"
        );
        assert_eq!(
            command(
                Notifications::Auto,
                "Al\x1bice",
                "say \"hi\"",
                None,
                &NO_CLICK
            ),
            osascript,
            "auto without terminal-notifier"
        );
    }

    #[test]
    fn auto_takes_terminal_notifier_and_a_click_brings_the_terminal_to_the_front() {
        let notifier = PathBuf::from("/opt/homebrew/bin/terminal-notifier");
        let args = |title: &str, body: &str, terminal: Option<&str>| {
            let click = Click {
                terminal,
                run: None,
            };
            command(Notifications::Auto, title, body, Some(&notifier), &click).unwrap()
        };
        assert_eq!(
            args("Alice", "hi", Some("com.mitchellh.ghostty")),
            (
                "/opt/homebrew/bin/terminal-notifier".to_owned(),
                vec![
                    "-title".to_owned(),
                    "Alice".to_owned(),
                    "-message".to_owned(),
                    "hi".to_owned(),
                    "-activate".to_owned(),
                    "com.mitchellh.ghostty".to_owned(),
                ]
            )
        );
        // Without a terminal app (a plain tty), the TUI activates nothing.
        assert!(
            !args("Alice", "hi", None)
                .1
                .contains(&"-activate".to_owned())
        );
        assert!(
            !args("Alice", "hi", Some(""))
                .1
                .contains(&"-activate".to_owned())
        );
        // A text that starts with `-` reads as an option.
        assert_eq!(args("-Alice", "-hi", None).1[1], " -Alice");
        assert_eq!(args("-Alice", "-hi", None).1[3], " -hi");
    }

    #[test]
    fn a_click_runs_open_with_the_chat_quoted_for_the_shell() {
        let notifier = PathBuf::from("/opt/homebrew/bin/terminal-notifier");
        let conv = ConvId::new("slack.acme", "C1");
        let run = open_command(Path::new("/Users/o'brien/bin/schnattr"), &conv);
        assert_eq!(
            run,
            r"'/Users/o'\''brien/bin/schnattr' open 'slack.acme:C1'"
        );
        let click = Click {
            terminal: Some("com.mitchellh.ghostty"),
            run: Some(&run),
        };
        let (_, args) = command(Notifications::Auto, "A", "b", Some(&notifier), &click).unwrap();
        assert_eq!(
            args[4..],
            [
                "-activate".to_owned(),
                "com.mitchellh.ghostty".to_owned(),
                "-execute".to_owned(),
                run.clone(),
            ]
        );
        let shell = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                &format!("printf '%s|' {}", run.replace(" open ", " ")),
            ])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(shell.stdout).unwrap(),
            "/Users/o'brien/bin/schnattr|slack.acme:C1|",
            "the shell reads two words back"
        );
    }

    #[test]
    fn inside_herdr_the_workspace_and_the_tab_of_the_tui_are_focused() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| (*v).to_owned())
            }
        };
        assert_eq!(
            herdr_focus(env(&[
                ("HERDR_ENV", "1"),
                ("HERDR_BIN_PATH", "/opt/homebrew/bin/herdr"),
                ("HERDR_WORKSPACE_ID", "w18"),
                ("HERDR_TAB_ID", "w18:t1"),
            ])),
            vec![
                (
                    "/opt/homebrew/bin/herdr".to_owned(),
                    vec!["workspace".to_owned(), "focus".to_owned(), "w18".to_owned()]
                ),
                (
                    "/opt/homebrew/bin/herdr".to_owned(),
                    vec!["tab".to_owned(), "focus".to_owned(), "w18:t1".to_owned()]
                ),
            ]
        );
        assert_eq!(
            herdr_focus(env(&[("HERDR_ENV", "1"), ("HERDR_TAB_ID", "w1:t2")])),
            vec![(
                "herdr".to_owned(),
                vec!["tab".to_owned(), "focus".to_owned(), "w1:t2".to_owned()]
            )],
            "herdr from PATH, and only the ids that are set"
        );
        assert!(
            herdr_focus(env(&[("HERDR_TAB_ID", "w1:t2")])).is_empty(),
            "outside herdr"
        );
    }
}
