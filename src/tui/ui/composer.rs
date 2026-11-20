//! The omnibox: the last rows of the screen, under the status bar, as the command line of vim.
//! It shows one thing at a time, in this order:
//! - a question
//! - the input of the finder, the search or the command line
//! - the status text while nothing is typed
//! - else the draft
//!
//! The draft grows with its text, and the terminal cursor marks the edit position. This file
//! makes the choice, and `frame::draw_omnibox` draws it.

use ratatui::{Frame, layout::Rect, text::Span};

use tuilibr::text_field::TextField;

use crate::tui::{
    App,
    app::{CANCEL, Mode},
    frame::{self, OmniboxView, QuestionView, Tone},
};

/// The prompt of the first input row and the indent of the rows below it: caret and a space.
const PROMPT: &str = "❯ ";

/// What the omnibox shows.
enum Shown {
    /// A question with its answers.
    Question([(char, &'static str); 1]),
    /// The input of the finder, the search or the command line.
    Typed(TextField),
    /// The status text: a notice or the alerts.
    Status,
    /// The draft of the open chat.
    Draft,
}

/// The one thing that the omnibox shows. In this order, it is a question, a typed line, the
/// status text while the composer is not typed in, or else the draft.
fn shown(app: &App, mode: Mode) -> Shown {
    if mode == Mode::Confirm {
        return status(app);
    }
    if let Some(field) = typed_elsewhere(app, mode) {
        return Shown::Typed(field);
    }
    if !app.status.text.is_empty() && !mode.types_in_composer() {
        return status(app);
    }
    Shown::Draft
}

/// The status text, as a question when it asks one.
fn status(app: &App) -> Shown {
    app.status
        .question
        .as_ref()
        .map_or(Shown::Status, |q| Shown::Question(q.answers()))
}

/// Whether the status text is in the omnibox. Else the status bar carries it.
pub(super) fn shows_status(app: &App) -> bool {
    matches!(shown(app, app.mode()), Shown::Question(_) | Shown::Status)
}

/// The input that takes the omnibox in place of the draft. It is the command line with its
/// `:`, the finder query or the search query.
fn typed_elsewhere(app: &App, mode: Mode) -> Option<TextField> {
    match mode {
        Mode::Command => app.command.as_ref().map(|c| with_colon(&c.field)),
        Mode::Filter => app.find.as_ref().map(|f| f.query.clone()),
        Mode::Search => app.search.as_ref().map(|s| s.query.clone()),
        _ => None,
    }
}

/// The command line as the omnibox shows it: a `:` before the text, and the cursor at the same
/// place in the text.
fn with_colon(field: &TextField) -> TextField {
    let before = field.text_before_cursor();
    let mut shown = TextField::from(field.text().get(before.len()..).unwrap_or_default());
    shown.move_start();
    shown.insert_text(&format!(":{before}"));
    shown
}

/// Whether the typed row takes keys as text: a search with results in view moves through them.
fn takes_text(app: &App, mode: Mode) -> bool {
    mode != Mode::Search || app.search.as_ref().is_some_and(|s| s.editing)
}

/// The frame view of the choice, so the crate draws it and counts its rows.
fn view<'a>(app: &'a App, mode: Mode, shown: &'a Shown) -> OmniboxView<'a> {
    match shown {
        Shown::Question(answers) => OmniboxView::Question(QuestionView {
            text: &app.status.text,
            answers,
            cancel: CANCEL,
        }),
        Shown::Typed(field) => OmniboxView::Typed {
            prompt: Span::raw(PROMPT),
            field,
            right: None,
            cursor: takes_text(app, mode),
        },
        Shown::Status => OmniboxView::Status {
            text: &app.status.text,
            tone: if app.status.alerts_shown() {
                Tone::Alert
            } else {
                Tone::Note
            },
            keep_end: false,
        },
        Shown::Draft => OmniboxView::Draft {
            prompt: Span::raw(PROMPT),
            field: &app.composer.field,
            cursor: mode.types_in_composer(),
        },
    }
}

/// The rows that the omnibox needs: one for a typed line or the status text, else the rows
/// of the draft.
pub(super) fn lines(app: &App, width: u16) -> u16 {
    let mode = app.mode();
    let shown = shown(app, mode);
    frame::omnibox_rows(&view(app, mode, &shown), width)
}

/// Draws the choice. The crate keeps the column of right padding and places the cursor.
pub(super) fn draw(f: &mut Frame<'_>, app: &App, area: Rect) {
    let mode = app.mode();
    let shown = shown(app, mode);
    frame::draw_omnibox(f, area, &view(app, mode, &shown));
}
