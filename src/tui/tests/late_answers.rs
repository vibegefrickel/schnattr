//! Terminal answers that come after the start query: the reader of schnattr drops them before
//! the keys. The filter itself has its tests in the crate.

use std::io;

use crossterm::event::Event as CEvent;

use super::*;
use crate::tui::{READER_POLL, read_once};
use tuilibr::{
    pictures::kitty::{answers::ANSWER_WAIT, query},
    terminal::answers::LateAnswerFilter,
};

/// The answer of the Kitty probe of the start.
const KITTY: &str = "\x1b_Gi=31;OK\x1b\\";

/// The key events that crossterm reads from `answer`: `ESC` and a key give Alt and the key, BEL
/// gives Ctrl+`g`.
fn answer_keys(answer: &str) -> Vec<CEvent> {
    let mut keys = Vec::new();
    let mut alt = false;
    for character in answer.chars() {
        let key = match character {
            '\x1b' => {
                alt = true;
                continue;
            }
            '\x07' => KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
            _ if alt => KeyEvent::new(KeyCode::Char(character), KeyModifiers::ALT),
            _ if character.is_ascii_uppercase() => {
                KeyEvent::new(KeyCode::Char(character), KeyModifiers::SHIFT)
            }
            _ => key(KeyCode::Char(character)),
        };
        keys.push(CEvent::Key(key));
        alt = false;
    }
    keys
}

/// The owed answers of a start: no Kitty answer, and the OSC 10 answer with `foreground`.
fn owed(foreground: bool) -> query::LateAnswers {
    query::LateAnswers {
        kitty: 0,
        foreground,
    }
}

fn alt(character: char) -> CEvent {
    CEvent::Key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::ALT))
}
#[test]
fn the_reader_drops_a_late_answer_and_keeps_its_errors() {
    let mut answers = LateAnswerFilter::new(query::LateAnswers {
        kitty: 1,
        foreground: false,
    });
    let mut passed = Vec::new();
    for event in answer_keys(KITTY) {
        let reads = read_once(&mut answers, |_| Ok(Some(event)));
        passed.extend(reads.into_iter().map(Result::unwrap));
    }
    passed.extend(
        read_once(&mut answers, |_| Ok(None))
            .into_iter()
            .map(Result::unwrap),
    );
    assert_eq!(passed, Vec::new());

    let reads = read_once(&mut answers, |_| Err(io::Error::other("closed")));
    assert!(matches!(reads.as_slice(), [Err(_)]));
}

#[test]
fn the_reader_waits_no_longer_than_a_held_event() {
    let mut answers = LateAnswerFilter::new(owed(false));
    let reads = read_once(&mut answers, |timeout| {
        assert_eq!(timeout, READER_POLL);
        Ok(Some(alt('_')))
    });
    assert!(reads.is_empty());
    let reads = read_once(&mut answers, |timeout| {
        assert!(timeout <= ANSWER_WAIT);
        std::thread::sleep(timeout);
        Ok(None)
    });
    let events: Vec<CEvent> = reads.into_iter().map(Result::unwrap).collect();
    assert_eq!(events, vec![alt('_')]);
}
