//! The answers of the terminal that come after the start queries. crossterm reads a late answer
//! as key presses, so the reader of the keys drops it here, before the keys act.
//!
//! A late Kitty answer `ESC _ G i=31;OK ESC \` arrives as Alt+`_`, `G`, `i`, ... and Alt+`\`.
//! A late OSC 10 answer `ESC ] 10;rgb:... BEL` arrives as Alt+`]`, `1`, `0`, ... and Ctrl+`g`
//! (or Alt+`\` for an ST end).

use std::time::{Duration, Instant};

use crossterm::event::{Event as CEvent, KeyCode, KeyEventKind, KeyModifiers};

use tuilibr::pictures::kitty::{answers::AnswerKeys, query};

/// The filter of the terminal events. Every event passes it once, in its order.
///
/// schnattr sends its pictures with `q=2`, so no Kitty answer is due at run time. `AnswerKeys`
/// drops each `ESC _ G` answer, and holds the keys that can start one for at most
/// `ANSWER_WAIT`. The OSC filter drops a late OSC 10 answer while the start queries owe it.
#[derive(Debug, Default)]
pub(crate) struct LateAnswers {
    kitty: AnswerKeys,
    osc: OscAnswers,
}

impl LateAnswers {
    /// A filter for the `owed` late answers of both start queries. `AnswerKeys` drops every
    /// Kitty answer, owed or not, so only the owed OSC 10 answer counts here.
    pub(crate) fn new(owed: query::LateAnswers) -> Self {
        Self {
            kitty: AnswerKeys::default(),
            osc: OscAnswers {
                owed: owed.foreground,
                inside: false,
            },
        }
    }

    /// Reads one event at `now`. Returns the events for the keys, in their order. A held event
    /// comes back with a later event or from `release_stale`.
    pub(crate) fn read(&mut self, event: CEvent, now: Instant) -> Vec<CEvent> {
        // A Kitty answer that came pays for no OSC 10 answer: the counts are apart.
        let read = self.kitty.read(event, now);
        self.pass(read.events)
    }

    /// Gives the held events back when they waited `ANSWER_WAIT` at `now` and no answer ended.
    pub(crate) fn release_stale(&mut self, now: Instant) -> Vec<CEvent> {
        let events = self.kitty.release_stale(now);
        self.pass(events)
    }

    /// Gives every held event back now, before a picker takes the terminal.
    pub(crate) fn release(&mut self) -> Vec<CEvent> {
        let events = self.kitty.release();
        self.pass(events)
    }

    /// The time until the held events come back, or `None` without a held event.
    pub(crate) fn wait(&self, now: Instant) -> Option<Duration> {
        self.kitty.wait(now)
    }

    /// The `events` that are no part of a late OSC answer.
    fn pass(&mut self, events: Vec<CEvent>) -> Vec<CEvent> {
        events
            .into_iter()
            .filter(|event| !self.osc.swallows(event))
            .collect()
    }
}

/// Drops a late OSC answer, as the `LateAnswerFilter` of phewr does. A key that fits no answer
/// ends the swallow, so a real Alt+`]` of the user works when nothing is owed.
#[derive(Debug, Default)]
struct OscAnswers {
    /// The OSC 10 answer can still come late. It ends with Ctrl+`g` or Alt+`\`.
    owed: bool,
    /// True after the Alt+`]` that starts an answer.
    inside: bool,
}

impl OscAnswers {
    /// True when `event` belongs to a late OSC answer.
    fn swallows(&mut self, event: &CEvent) -> bool {
        if !self.owed {
            return false;
        }
        // A resize or a focus report can land between the keys of one answer.
        let CEvent::Key(key) = event else {
            return false;
        };
        if key.kind != KeyEventKind::Press {
            return false;
        }
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char(']') if alt && !self.inside => {
                self.inside = true;
                true
            }
            KeyCode::Char('\\') if alt && self.inside => self.end_answer(),
            KeyCode::Char('g') if ctrl && self.inside => self.end_answer(),
            KeyCode::Char(character)
                if self.inside
                    && !alt
                    && !ctrl
                    && character.is_ascii()
                    && !character.is_ascii_control() =>
            {
                true
            }
            _ => {
                self.inside = false;
                false
            }
        }
    }

    /// The last key of the answer: it is owed no more.
    fn end_answer(&mut self) -> bool {
        self.inside = false;
        self.owed = false;
        true
    }
}
