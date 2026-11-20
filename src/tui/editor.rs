//! Ctrl+G in the composer: the draft goes to the editor of the user (`$VISUAL`, `$EDITOR`, else
//! `nvim`), as in Claude Code. The TUI lends the editor the terminal and takes the result as the
//! new draft. A failed editor keeps the draft and says so on the status row.

use anyhow::Result;
use ratatui::{Terminal, backend::Backend};
use tuilibr::{terminal::repaint_on_next_draw, text_field::editor::edit_text};

use super::{App, app::ComposerMode};

/// After Ctrl+G: `lend` gives the terminal to the editor with the text of the composer. The
/// editor drew over the screen, so the next frame paints every cell and sends every picture.
pub(super) fn run_pending<B: Backend>(
    app: &mut App,
    terminal: &mut Terminal<B>,
    lend: &mut impl FnMut(&mut dyn FnMut() -> Result<String>) -> Result<String>,
) {
    if !std::mem::take(&mut app.composer.pending_editor) {
        return;
    }
    let text = app.composer.field.text().to_owned();
    // A path has one line. A draft has many.
    let multi_line = app.composer.mode != ComposerMode::Attach;
    let edited = lend(&mut || edit_text(&text, multi_line).map_err(anyhow::Error::from));
    repaint_on_next_draw(terminal);
    app.images.screen_cleared();
    match edited {
        Ok(text) => {
            app.composer.field.set_text(text);
        }
        Err(e) => app.status.alert(format!("Editor failed: {e:#}")),
    }
}
