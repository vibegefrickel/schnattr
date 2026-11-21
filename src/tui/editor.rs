//! Ctrl+G in the composer: the draft goes to the editor of the user (`$VISUAL`, `$EDITOR`, else
//! `nvim`), as in Claude Code. The TUI lends the editor the terminal and takes the result as the
//! new draft. A failed editor keeps the draft and says so on the status row.

use ratatui::{Terminal, backend::Backend};
use tuilibr::text_field::editor::{Edited, edit_field, edit_text};

use super::{App, Lend, app::ComposerMode};

/// After Ctrl+G: `lend` gives the terminal to the editor with the text of the composer, and the
/// next frame paints every cell. The editor drew over the screen, so the next frame also sends
/// every picture.
pub(super) fn run_pending<B: Backend>(
    app: &mut App,
    terminal: &mut Terminal<B>,
    lend: &mut impl Lend<B>,
) {
    run_pending_with(app, terminal, lend, edit_text);
}

/// `run_pending` with the editor as an argument, so that a test starts no real editor.
pub(super) fn run_pending_with<B: Backend>(
    app: &mut App,
    terminal: &mut Terminal<B>,
    lend: &mut impl Lend<B>,
    edit: impl FnMut(&str, bool) -> Edited,
) {
    if !std::mem::take(&mut app.composer.pending_editor) {
        return;
    }
    // A path has one line. A draft has many.
    let multi_line = app.composer.mode != ComposerMode::Attach;
    let edited = edit_field(
        terminal,
        |terminal, run| lend.lend(terminal, run),
        edit,
        &mut app.composer.field,
        multi_line,
    );
    app.images.screen_cleared();
    if let Some(error) = edited.error {
        app.status.alert(error);
    }
}
