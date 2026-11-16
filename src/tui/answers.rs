//! The answers of the terminal that come after the start queries. crossterm reads a late answer
//! as key presses, so the reader of the keys drops it here, before the keys act.
//!
//! A late Kitty answer `ESC _ G i=31;OK ESC \` arrives as Alt+`_`, `G`, `i`, ... and Alt+`\`.
//! A late OSC 10 answer `ESC ] 10;rgb:... BEL` arrives as Alt+`]`, `1`, `0`, ... and Ctrl+`g`
//! (or Alt+`\` for an ST end).

use std::time::{Duration, Instant};

use crossterm::event::{Event as CEvent, KeyCode, KeyEventKind, KeyModifiers};

use crate::pictures::kitty::{answers::AnswerKeys, query::StartAnswers};

/// The answers of a start query that can still come late. The query counts none after the DA1
/// answer. Ghostty 1.4.0 sends DA1 before the OSC 10 answer, so a missing OSC 10 answer counts
/// here also after DA1.
pub(crate) fn owed_by(start: &StartAnswers) -> usize {
    start
        .late_answers
        .max(usize::from(start.foreground.is_none()))
}

/// The filter of the terminal events. Every event passes it once, in its order.
///
/// schnattr sends its pictures with `q=2`, so no Kitty answer is due at run time. `AnswerKeys`
/// drops each `ESC _ G` answer, and holds the keys that can start one for at most
/// `ANSWER_WAIT`. The OSC filter drops a late OSC answer while one is owed.
#[derive(Debug, Default)]
pub(crate) struct LateAnswers {
    kitty: AnswerKeys,
    osc: OscAnswers,
}

impl LateAnswers {
    /// A filter for `owed` late answers: the sum of `late_answers` of both start queries.
    pub(crate) fn new(owed: usize) -> Self {
        Self {
            kitty: AnswerKeys::default(),
            osc: OscAnswers {
                owed,
                inside: false,
            },
        }
    }

    /// Reads one event at `now`. Returns the events for the keys, in their order. A held event
    /// comes back with a later event or from `release_stale`.
    pub(crate) fn read(&mut self, event: CEvent, now: Instant) -> Vec<CEvent> {
        let read = self.kitty.read(event, now);
        // A Kitty answer that came is owed no more.
        self.osc.owed = self.osc.owed.saturating_sub(read.ends);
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
    /// The answers that can still come late. Each one ends with Ctrl+`g` or Alt+`\`.
    owed: usize,
    /// True after the Alt+`]` that starts an answer.
    inside: bool,
}

impl OscAnswers {
    /// True when `event` belongs to a late OSC answer.
    fn swallows(&mut self, event: &CEvent) -> bool {
        if self.owed == 0 {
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

    /// The last key of an answer: one answer less is owed.
    fn end_answer(&mut self) -> bool {
        self.inside = false;
        self.owed = self.owed.saturating_sub(1);
        true
    }
}
