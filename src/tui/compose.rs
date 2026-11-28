//! The edits of the composer: thin calls into the shared text field, which steps over graphemes
//! (a flag or a family emoji is one step and one backspace).

use std::path::Path;

use super::{App, app::ComposerMode};

/// Insert typed or pasted text at the cursor.
pub(super) fn insert(app: &mut App, text: &str) {
    app.composer.field.insert_text(text);
}

/// A line break in the draft: shift+enter or alt+enter.
pub(super) fn newline(app: &mut App) {
    app.composer.field.insert_newline();
}

/// Bracketed paste: a path pasted while attaching is the whole input, not an addition.
pub(super) fn paste(app: &mut App, text: &str) {
    if app.composer.mode == ComposerMode::Attach {
        clear(app);
        insert(app, &dropped_path(text.trim()));
    } else {
        insert(app, text);
    }
}

/// A dropped file as a path: Ghostty escapes a space (`Screen\ Shot.png`), and kitty can quote
/// the path. Only a file that exists after the unescape replaces the text as pasted.
fn dropped_path(text: &str) -> String {
    if Path::new(text).is_file() {
        return text.to_owned();
    }
    let unquoted = ['\'', '"']
        .iter()
        .find_map(|q| text.strip_prefix(*q)?.strip_suffix(*q))
        .unwrap_or(text);
    let mut path = String::with_capacity(unquoted.len());
    let mut chars = unquoted.chars();
    while let Some(c) = chars.next() {
        path.push(if c == '\\' {
            chars.next().unwrap_or(c)
        } else {
            c
        });
    }
    if Path::new(&path).is_file() {
        path
    } else {
        text.to_owned()
    }
}

/// Remove the grapheme before the cursor.
pub(super) fn backspace(app: &mut App) {
    app.composer.field.delete_before();
}

/// Remove the grapheme after the cursor.
pub(super) fn delete(app: &mut App) {
    app.composer.field.delete_under();
}

/// ctrl+w: cut the word before the cursor, including the whitespace that follows it.
pub(super) fn delete_word(app: &mut App) {
    app.composer.field.delete_word_before();
}

pub(super) fn left(app: &mut App) {
    app.composer.field.move_left();
}

pub(super) fn right(app: &mut App) {
    app.composer.field.move_right();
}

pub(super) const fn home(app: &mut App) {
    app.composer.field.move_start();
}

pub(super) fn end(app: &mut App) {
    app.composer.field.move_end();
}

pub(super) fn clear(app: &mut App) {
    app.composer.field.clear();
}
