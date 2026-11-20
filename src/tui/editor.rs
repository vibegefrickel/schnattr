//! Ctrl+G in the composer: the draft goes to the editor of the user (`$VISUAL`, `$EDITOR`, else
//! `nvim`), as in Claude Code. The TUI lends the editor the terminal and takes the result as the
//! new draft. A failed editor keeps the draft and says so on the status row.

use anyhow::Result;
use ratatui::{Terminal, backend::Backend};
use tuilibr::{terminal::repaint_on_next_draw, text_field::editor::edit_text};

use super::{App, app::ComposerMode};

/// After Ctrl+G: `lend` gives the terminal to the editor with the text of the composer, and the
/// next frame paints every cell. The editor drew over the screen, so the next frame also sends
/// every picture.
pub(super) fn run_pending<B: Backend>(
    app: &mut App,
    terminal: &mut Terminal<B>,
    lend: &mut impl FnMut(&mut Terminal<B>, &mut dyn FnMut() -> Result<String>) -> Result<String>,
) {
    run_pending_with(app, terminal, lend, |text, multi_line| {
        Ok(edit_text(text, multi_line)?)
    });
}

/// `run_pending` with the editor as an argument, so that a test starts no real editor.
pub(super) fn run_pending_with<B: Backend>(
    app: &mut App,
    terminal: &mut Terminal<B>,
    lend: &mut impl FnMut(&mut Terminal<B>, &mut dyn FnMut() -> Result<String>) -> Result<String>,
    mut edit: impl FnMut(&str, bool) -> Result<String>,
) {
    if !std::mem::take(&mut app.composer.pending_editor) {
        return;
    }
    let text = app.composer.field.text().to_owned();
    // A path has one line. A draft has many.
    let multi_line = app.composer.mode != ComposerMode::Attach;
    // The work keeps the result of the editor itself, because a failed take-back of the terminal
    // returns only its own error, and the edited text must not get lost.
    let mut edited = None;
    let lent = lend(terminal, &mut || {
        edited = Some(edit(&text, multi_line));
        Ok(String::new())
    });
    // A failed take-back skips the repaint of the loan, so the repaint comes here too.
    repaint_on_next_draw(terminal);
    app.images.screen_cleared();
    match edited {
        Some(Ok(text)) => {
            app.composer.field.set_text(text);
        }
        Some(Err(e)) => app.status.alert(format!("Editor failed: {e:#}")),
        // The terminal did not let go, so the editor did not start.
        None => {}
    }
    if let Err(e) = lent {
        app.status.alert(format!("Editor failed: {e:#}"));
    }
}
