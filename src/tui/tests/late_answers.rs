//! Terminal answers that come after the start queries: the reader drops them before the keys.

use std::io;

use crossterm::event::Event as CEvent;

use super::*;
use crate::{
    pictures::kitty::{
        answers::ANSWER_WAIT,
        query::{self, StartAnswers},
    },
    tui::{READER_POLL, answers::LateAnswers, app::Mode, on_terminal_event, read_once},
};

/// The OSC 10 answer of the report, with a BEL end.
const OSC_BEL: &str = "\x1b]10;rgb:e6e6/d5d5/c2c2\x07";
/// The same OSC 10 answer with an ST end.
const OSC_ST: &str = "\x1b]10;rgb:e6e6/d5d5/c2c2\x1b\\";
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

/// Feeds `events` at `now` through the filter into the handler of the event loop. Returns the
/// events that reached the handler.
fn feed(app: &mut App, answers: &mut LateAnswers, events: Vec<CEvent>, now: Instant) -> usize {
    let mut passed = 0;
    for event in events {
        for event in answers.read(event, now) {
            passed += 1;
            on_terminal_event(app, event);
        }
    }
    for event in answers.release_stale(now + ANSWER_WAIT) {
        passed += 1;
        on_terminal_event(app, event);
    }
    passed
}

/// The start answers of the report on Ghostty 1.4.0: the cell size and DA1 came in time, the
/// OSC 10 answer and the Kitty answer came after DA1. After DA1, the query counts the missing
/// OSC 10 answer as owed and no Kitty answer (`query::start_answers`, tested in phewr).
fn ghostty_start() -> StartAnswers {
    StartAnswers {
        cell_px: Some((10, 20)),
        probe: None,
        late_answers: owed(true),
        foreground: None,
    }
}

/// The fixture with the omnibox open in INSERT mode.
fn inserting() -> (tempfile::TempDir, App, Fake) {
    let (dir, mut app, fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.focus = Focus::Composer;
    assert_eq!(app.mode(), Mode::Insert);
    (dir, app, fake)
}

#[tokio::test]
async fn late_answers_never_reach_the_omnibox() {
    let cases = [
        (
            query::LateAnswers {
                kitty: 1,
                foreground: false,
            },
            KITTY.to_owned(),
        ),
        (owed(true), OSC_BEL.to_owned()),
        (owed(true), OSC_ST.to_owned()),
        (
            query::LateAnswers {
                kitty: 1,
                foreground: true,
            },
            format!("{OSC_BEL}{KITTY}"),
        ),
        // The answers of the report on Ghostty 1.4.0: the OSC 10 answer, then the Kitty answer.
        (ghostty_start().late_answers, format!("{OSC_BEL}{KITTY}")),
        (ghostty_start().late_answers, format!("{OSC_ST}{KITTY}")),
    ];
    for (owed, answer) in cases {
        let (_dir, mut app, _fake) = inserting();
        let mut answers = LateAnswers::new(owed);
        let passed = feed(&mut app, &mut answers, answer_keys(&answer), Instant::now());
        assert_eq!(passed, 0, "{answer:?}");
        assert_eq!(app.composer.text, "", "{answer:?}");
        assert_eq!(app.mode(), Mode::Insert, "{answer:?}");
        // Each answer came, so the next keys are the keys of the user.
        feed(&mut app, &mut answers, answer_keys("ok"), Instant::now());
        assert_eq!(app.composer.text, "ok", "{answer:?}");
    }
}

#[tokio::test]
async fn late_answers_run_no_key_in_normal_mode() {
    let (_dir, mut app, _fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.focus = Focus::Sidebar;
    let selected = app.sidebar_sel;
    let mut answers = LateAnswers::new(ghostty_start().late_answers);
    let keys = answer_keys(&format!("{OSC_BEL}{KITTY}"));
    assert_eq!(feed(&mut app, &mut answers, keys, Instant::now()), 0);
    assert_eq!(app.mode(), Mode::Normal);
    assert_eq!(app.focus, Focus::Sidebar);
    assert_eq!(app.sidebar_sel, selected);
    assert!(!app.quit);
}

#[tokio::test]
async fn a_kitty_answer_goes_also_when_none_is_owed() {
    let (_dir, mut app, _fake) = inserting();
    let mut answers = LateAnswers::new(owed(false));
    assert_eq!(
        feed(&mut app, &mut answers, answer_keys(KITTY), Instant::now()),
        0
    );
    assert_eq!(app.composer.text, "");
}

#[test]
fn keys_of_the_user_pass_when_nothing_is_owed() {
    let now = Instant::now();
    let mut answers = LateAnswers::new(owed(false));
    assert_eq!(answers.read(alt(']'), now), vec![alt(']')]);
    let underscore = CEvent::Key(key(KeyCode::Char('_')));
    assert_eq!(answers.read(underscore.clone(), now), vec![underscore]);
    // A whole OSC answer is no answer when none is owed.
    let keys = answer_keys(OSC_BEL);
    let passed: Vec<CEvent> = keys
        .iter()
        .flat_map(|event| answers.read(event.clone(), now))
        .collect();
    assert_eq!(passed, keys);
    assert_eq!(answers.wait(now), None);
}

#[test]
fn a_held_alt_underscore_comes_back_after_the_answer_wait() {
    let now = Instant::now();
    let mut answers = LateAnswers::new(owed(false));
    assert_eq!(
        answers.read(alt('_'), now),
        Vec::new(),
        "it can start an answer"
    );
    assert_eq!(answers.wait(now), Some(ANSWER_WAIT));
    assert_eq!(answers.release_stale(now + ANSWER_WAIT / 2), Vec::new());
    assert_eq!(answers.release_stale(now + ANSWER_WAIT), vec![alt('_')]);
    assert_eq!(answers.wait(now + ANSWER_WAIT), None);

    // A key that starts no answer gives the held event back first, in order.
    assert_eq!(answers.read(alt('_'), now), Vec::new());
    let a = CEvent::Key(key(KeyCode::Char('a')));
    assert_eq!(answers.read(a.clone(), now), vec![alt('_'), a]);
}

#[test]
fn a_key_that_fits_no_answer_ends_the_swallow() {
    let now = Instant::now();
    let mut answers = LateAnswers::new(owed(true));
    assert_eq!(answers.read(alt(']'), now), Vec::new());
    let enter = CEvent::Key(key(KeyCode::Enter));
    assert_eq!(answers.read(enter.clone(), now), vec![enter]);
    let x = CEvent::Key(key(KeyCode::Char('x')));
    assert_eq!(answers.read(x.clone(), now), vec![x], "the swallow ended");
}

#[test]
fn an_answer_that_came_is_owed_no_more() {
    let now = Instant::now();
    let mut answers = LateAnswers::new(owed(true));
    for event in answer_keys(OSC_BEL) {
        assert_eq!(answers.read(event, now), Vec::new());
    }
    assert_eq!(answers.read(alt(']'), now), vec![alt(']')]);

    // A Kitty answer pays for no OSC 10 answer.
    let mut answers = LateAnswers::new(query::LateAnswers {
        kitty: 1,
        foreground: true,
    });
    for event in answer_keys(KITTY) {
        assert_eq!(answers.read(event, now), Vec::new());
    }
    assert_eq!(
        answers.read(alt(']'), now),
        Vec::new(),
        "the OSC 10 answer is still owed"
    );
}

#[test]
fn the_reader_drops_a_late_answer_and_keeps_its_errors() {
    let mut answers = LateAnswers::new(query::LateAnswers {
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
    let mut answers = LateAnswers::new(owed(false));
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
