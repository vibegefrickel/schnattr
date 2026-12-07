//! Line prompts for the login commands.

#![expect(clippy::print_stdout, reason = "interactive prompts")]

use std::io::{self, BufRead, IsTerminal as _, Write};

use anyhow::{Result, bail};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};

/// Print `label` and read one trimmed line.
pub(crate) fn prompt(label: &str) -> Result<String> {
    prompt_from(io::stdin().lock(), io::stdout(), label)
}

/// [`prompt`] on any reader and writer, so that tests can examine the question and the answer.
fn prompt_from(mut input: impl BufRead, mut out: impl Write, label: &str) -> Result<String> {
    write!(out, "{label}")?;
    out.flush()?;
    let mut line = String::new();
    if input.read_line(&mut line)? == 0 {
        bail!("input closed");
    }
    Ok(line.trim().to_owned())
}

/// A yes/no question with no as the default: `true` only on `y` or `yes`.
pub(crate) fn confirm(question: &str) -> Result<bool> {
    confirm_from(io::stdin().lock(), io::stdout(), question)
}

/// [`confirm`] on any reader and writer.
fn confirm_from(input: impl BufRead, out: impl Write, question: &str) -> Result<bool> {
    Ok(is_yes(&prompt_from(
        input,
        out,
        &format!("{question} [y/N] "),
    )?))
}

/// What counts as a yes answer to [`confirm`].
fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Print `hint`, then `payload` as a terminal QR code. When the terminal cannot draw one, the
/// payload follows as plain text, so that the user can still type or copy it.
pub(crate) fn show_qr(hint: &str, payload: &str) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a stdout that refuses writes cannot show the code in any form"
    )]
    let _ = show_qr_to(&mut io::stdout(), hint, payload);
}

/// [`show_qr`] on any writer, so that tests can examine the fallback text.
fn show_qr_to(out: &mut impl Write, hint: &str, payload: &str) -> io::Result<()> {
    writeln!(out, "{hint}")?;
    if let Ok(qr) = qr2term::generate_qr_string(payload) {
        return write!(out, "{qr}");
    }
    writeln!(
        out,
        "schnattr cannot draw the QR code. This is its content:"
    )?;
    writeln!(out, "{payload}")
}

/// Like `prompt`, with terminal echo off (passwords, API hashes). The function reads a piped
/// input as it is.
pub(crate) fn prompt_hidden(label: &str) -> Result<String> {
    if !io::stdin().is_terminal() {
        return prompt(label);
    }
    print!("{label}");
    io::stdout().flush()?;
    let line = {
        let _raw = RawMode::enable()?;
        read_hidden_line(crossterm::event::read)
    };
    println!();
    line
}

/// Raw mode for the hidden prompt: no echo, and Ctrl-C arrives as a key instead of a signal
/// that ends the process. Bracketed paste makes a pasted token one event, also with its
/// trailing newline. Drop leaves both on each path out, so echo always comes back.
struct RawMode;

impl RawMode {
    fn enable() -> Result<Self> {
        crossterm::terminal::enable_raw_mode()?;
        let raw = Self;
        crossterm::execute!(io::stdout(), crossterm::event::EnableBracketedPaste)?;
        Ok(raw)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a drop cannot report a failure, and the process has no other way to restore the terminal"
        )]
        let _ = crossterm::execute!(io::stdout(), crossterm::event::DisableBracketedPaste);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a drop cannot report a failure, and the process has no other way to restore the terminal"
        )]
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

/// The trimmed line from terminal events: enter ends it, backspace removes a character, Ctrl-C
/// cancels and Ctrl-D on an empty line is a closed input.
fn read_hidden_line(mut next: impl FnMut() -> io::Result<Event>) -> Result<String> {
    let mut line = String::new();
    loop {
        let key = match next()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => key,
            Event::Paste(text) => {
                line.push_str(&text);
                continue;
            }
            _ => continue,
        };
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Enter => break,
            KeyCode::Char('c') if control => bail!("cancelled"),
            KeyCode::Char('d') if control && line.is_empty() => break,
            KeyCode::Backspace => {
                line.pop();
            }
            KeyCode::Char(c) if !control => line.push(c),
            _ => {}
        }
    }
    Ok(line.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_clear_yes_confirms() {
        for yes in ["y", "Y", "yes", " Yes "] {
            assert!(is_yes(yes), "{yes:?}");
        }
        for no in ["", "n", "no", "yes please", "j"] {
            assert!(!is_yes(no), "{no:?}");
        }
    }

    #[test]
    fn a_prompt_shows_its_label_and_returns_the_trimmed_line() {
        let mut out = Vec::new();
        let answer = prompt_from(&b"  +49 123 \nnext\n"[..], &mut out, "Phone: ").unwrap();
        assert_eq!(answer, "+49 123");
        assert_eq!(String::from_utf8(out).unwrap(), "Phone: ");
    }

    #[test]
    fn a_closed_input_is_an_error() {
        let err = prompt_from(&b""[..], Vec::new(), "x: ").unwrap_err();
        assert_eq!(err.to_string(), "input closed");
        let err = confirm_from(&b""[..], Vec::new(), "Log out?").unwrap_err();
        assert_eq!(err.to_string(), "input closed");
    }

    #[test]
    fn a_hidden_prompt_reads_keys_until_enter_or_ctrl_c() {
        use crossterm::event::KeyEvent;
        let read = |keys: Vec<Event>| {
            let mut keys = keys.into_iter();
            read_hidden_line(|| Ok(keys.next().expect("the line ends before the keys")))
        };
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        let control = |c| Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
        let typed = vec![
            key(KeyCode::Char('a')),
            key(KeyCode::Char('x')),
            key(KeyCode::Backspace),
            Event::Paste("b c\n".into()),
            Event::FocusLost,
            key(KeyCode::Enter),
        ];
        assert_eq!(read(typed).unwrap(), "ab c");
        let err = read(vec![key(KeyCode::Char('a')), control('c')]).unwrap_err();
        assert_eq!(err.to_string(), "cancelled");
        assert_eq!(
            read(vec![control('d')]).unwrap(),
            "",
            "Ctrl-D is a closed input"
        );
    }

    #[test]
    fn a_question_defaults_to_no() {
        let ask = |input: &str| {
            let mut out = Vec::new();
            let yes = confirm_from(input.as_bytes(), &mut out, "Log out?").unwrap();
            assert_eq!(String::from_utf8(out).unwrap(), "Log out? [y/N] ");
            yes
        };
        assert!(ask("y\n"));
        assert!(ask("YES\n"));
        assert!(!ask("\n"));
        assert!(!ask("nope\n"));
    }

    #[test]
    fn a_hidden_prompt_skips_releases_and_other_control_keys() {
        use crossterm::event::{KeyEvent, KeyEventState};
        let mut keys = vec![
            Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
            Event::Key(KeyEvent::new_with_kind_and_state(
                KeyCode::Char('b'),
                KeyModifiers::NONE,
                KeyEventKind::Release,
                KeyEventState::NONE,
            )),
            Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
            Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)),
            Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        ]
        .into_iter();
        let line = read_hidden_line(|| Ok(keys.next().expect("the line ends before the keys")));
        assert_eq!(
            line.unwrap(),
            "a",
            "Ctrl-D after text does not end the line"
        );
        let err = read_hidden_line(|| Err(io::Error::other("terminal gone"))).unwrap_err();
        assert_eq!(err.to_string(), "terminal gone");
    }

    #[test]
    fn a_question_that_cannot_be_shown_is_an_error() {
        prompt_from(&b"y\n"[..], &mut [0_u8; 0][..], "x: ").unwrap_err();
        confirm_from(&b"y\n"[..], &mut [0_u8; 0][..], "Log out?").unwrap_err();
    }

    #[test]
    fn a_payload_too_long_for_a_qr_code_falls_back_to_text() {
        let payload = "x".repeat(4000);
        let mut out = Vec::new();
        show_qr_to(&mut out, "Scan this:", &payload).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!(
                "Scan this:\nschnattr cannot draw the QR code. This is its content:\n{payload}\n"
            )
        );
    }

    #[test]
    fn a_short_payload_is_drawn_as_a_qr_code() {
        let mut out = Vec::new();
        show_qr_to(&mut out, "Scan this:", "https://example.org").unwrap();
        let text = String::from_utf8(out).unwrap();
        let qr = text
            .strip_prefix("Scan this:\n")
            .expect("the hint comes first");
        assert_eq!(
            qr,
            qr2term::generate_qr_string("https://example.org").unwrap()
        );
    }
}
