//! Terminal answers that come after the start query: the reader of schnattr drops them before
//! the keys. The tests pass each read through the filter and `forward_events`, as the reader
//! thread does. The filter, the poll and the pause have their tests in the crate.

use std::io;

use crossterm::event::Event as CEvent;
use tokio::sync::mpsc;

use super::*;
use crate::tui::forward_events;
use tuilibr::{
    pictures::kitty::{answers::ANSWER_WAIT, query},
    terminal::answers::{Filtered, LateAnswerFilter},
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
    let (key_tx, mut key_rx) = mpsc::unbounded_channel();
    let mut forward = forward_events(key_tx);
    for event in answer_keys(KITTY) {
        assert!(forward(Ok(answers.read(event, Instant::now()))));
    }
    assert!(forward(Ok(answers.release_stale(Instant::now()))));
    assert!(key_rx.try_recv().is_err(), "no key of the answer passed");

    assert!(forward(Err(io::Error::other("closed"))));
    assert!(matches!(key_rx.try_recv(), Ok(Err(_))));
    drop(key_rx);
    let events = Filtered {
        events: vec![alt('x')],
        answers: Vec::new(),
    };
    assert!(!forward(Ok(events)), "the reader ends after the loop");
}

#[test]
fn a_held_event_reaches_the_keys_after_the_answer_wait() {
    let mut answers = LateAnswerFilter::new(owed(false));
    let (key_tx, mut key_rx) = mpsc::unbounded_channel();
    let mut forward = forward_events(key_tx);
    let start = Instant::now();
    assert!(forward(Ok(answers.read(alt('_'), start))));
    assert!(key_rx.try_recv().is_err(), "held: it can start an answer");
    assert!(forward(Ok(answers.release_stale(start + 2 * ANSWER_WAIT))));
    assert_eq!(key_rx.try_recv().unwrap().unwrap(), alt('_'));
}
