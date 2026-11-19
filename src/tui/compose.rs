//! The edits of the composer: thin calls into the shared text field, which steps over graphemes
//! (a flag or a family emoji is one step and one backspace), plus the edits of the one-line
//! inputs, which keep their cursor at the end.

use unicode_segmentation::UnicodeSegmentation as _;

use crossterm::event::KeyCode;

use super::{App, app::ComposerMode};

/// An edit of a one-line input: the command line, the finder and the search query.
#[derive(Clone, Copy)]
pub enum LineEdit {
    Push(char),
    /// Remove the last grapheme.
    Backspace,
    Clear,
    /// Remove the last word and the whitespace after it.
    DeleteWord,
}

impl LineEdit {
    /// The edit that a key makes: text, Backspace, ctrl+u or ctrl+w.
    pub fn from_key(code: KeyCode, ctrl: bool) -> Option<Self> {
        match code {
            KeyCode::Backspace => Some(Self::Backspace),
            KeyCode::Char('u') if ctrl => Some(Self::Clear),
            KeyCode::Char('w') if ctrl => Some(Self::DeleteWord),
            KeyCode::Char(c) if !ctrl => Some(Self::Push(c)),
            _ => None,
        }
    }

    pub fn apply(self, text: &mut String) {
        match self {
            Self::Push(c) => text.push(c),
            Self::Backspace => text.truncate(prev_boundary(text)),
            Self::Clear => text.clear(),
            Self::DeleteWord => {
                let kept = text
                    .trim_end()
                    .trim_end_matches(|c: char| !c.is_whitespace())
                    .len();
                text.truncate(kept);
            }
        }
    }
}

/// Insert typed or pasted text at the cursor.
pub fn insert(app: &mut App, text: &str) {
    app.composer.field.insert_text(text);
}

/// A line break in the draft: shift+enter or alt+enter.
pub fn newline(app: &mut App) {
    app.composer.field.insert_newline();
}

/// Bracketed paste: a path pasted while attaching is the whole input, not an addition.
pub fn paste(app: &mut App, text: &str) {
    if app.composer.mode == ComposerMode::Attach {
        clear(app);
        insert(app, text.trim());
    } else {
        insert(app, text);
    }
}

/// Remove the grapheme before the cursor.
pub fn backspace(app: &mut App) {
    app.composer.field.delete_before();
}

/// Remove the grapheme after the cursor.
pub fn delete(app: &mut App) {
    app.composer.field.delete_under();
}

/// ctrl+w: cut the word before the cursor, including the whitespace that follows it.
pub fn delete_word(app: &mut App) {
    app.composer.field.delete_word_before();
}

pub fn left(app: &mut App) {
    app.composer.field.move_left();
}

pub fn right(app: &mut App) {
    app.composer.field.move_right();
}

pub fn home(app: &mut App) {
    app.composer.field.move_start();
}

pub fn end(app: &mut App) {
    app.composer.field.move_end();
}

pub fn clear(app: &mut App) {
    app.composer.field.clear();
}

/// The byte offset of the last grapheme of `s`, for the Backspace of a one-line input.
fn prev_boundary(s: &str) -> usize {
    s.grapheme_indices(true).next_back().map_or(0, |(i, _)| i)
}
