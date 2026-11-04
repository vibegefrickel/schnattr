//! Editing the composer text around a cursor. The cursor is a byte offset that always sits on
//! a char boundary; movement and deletion work in graphemes, so a flag or a family emoji is
//! one step and one backspace.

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
            Self::Backspace => text.truncate(prev_boundary(text, text.len())),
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
    let at = app.composer.cursor.min(app.composer.text.len());
    app.composer.text.insert_str(at, text);
    app.composer.cursor = at + text.len();
}

/// Bracketed paste: a path pasted while attaching is the whole input, not an addition.
pub fn paste(app: &mut App, text: &str) {
    // Bracketed paste carries line breaks as `\r` in many terminals.
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    if app.composer.mode == ComposerMode::Attach {
        clear(app);
        insert(app, text.trim());
    } else {
        insert(app, &text);
    }
}

/// Remove the grapheme before the cursor.
pub fn backspace(app: &mut App) {
    let start = prev_boundary(&app.composer.text, app.composer.cursor);
    app.composer
        .text
        .replace_range(start..app.composer.cursor, "");
    app.composer.cursor = start;
}

/// Remove the grapheme after the cursor.
pub fn delete(app: &mut App) {
    let end = next_boundary(&app.composer.text, app.composer.cursor);
    app.composer
        .text
        .replace_range(app.composer.cursor..end, "");
}

/// ctrl+w: cut the word before the cursor, including the whitespace that follows it.
pub fn delete_word(app: &mut App) {
    let before = app
        .composer
        .text
        .get(..app.composer.cursor)
        .unwrap_or_default();
    let word_end = before.trim_end().len();
    let start = before
        .get(..word_end)
        .unwrap_or_default()
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(i, c)| i + c.len_utf8());
    app.composer
        .text
        .replace_range(start..app.composer.cursor, "");
    app.composer.cursor = start;
}

pub fn left(app: &mut App) {
    app.composer.cursor = prev_boundary(&app.composer.text, app.composer.cursor);
}

pub fn right(app: &mut App) {
    app.composer.cursor = next_boundary(&app.composer.text, app.composer.cursor);
}

pub fn home(app: &mut App) {
    app.composer.cursor = 0;
}

pub fn end(app: &mut App) {
    app.composer.cursor = app.composer.text.len();
}

pub fn clear(app: &mut App) {
    app.composer.text.clear();
    app.composer.cursor = 0;
}

/// Text before the cursor, for placing the terminal cursor after wrapping.
pub fn before_cursor(app: &App) -> &str {
    app.composer
        .text
        .get(..app.composer.cursor)
        .unwrap_or(&app.composer.text)
}

fn prev_boundary(s: &str, cursor: usize) -> usize {
    s.grapheme_indices(true)
        .map(|(i, _)| i)
        .take_while(|&i| i < cursor)
        .last()
        .unwrap_or(0)
}

fn next_boundary(s: &str, cursor: usize) -> usize {
    s.grapheme_indices(true)
        .map(|(i, _)| i)
        .find(|&i| i > cursor)
        .unwrap_or(s.len())
}
