//! The edits of the composer that are no key of the readline map (`keys::handle_composer_key`):
//! typed and pasted text and a clear. The shared text field steps over graphemes.

use std::path::Path;

use super::{App, app::ComposerMode};

/// Insert typed or pasted text at the cursor.
pub(super) fn insert(app: &mut App, text: &str) {
    app.composer.field.insert_text(text);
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

/// Empty the draft: a pasted path replaces the input, and tests start clean.
pub(super) fn clear(app: &mut App) {
    app.composer.field.clear();
}
