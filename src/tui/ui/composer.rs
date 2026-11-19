//! The omnibox: the last rows of the screen, under the status bar, as the command line of vim.
//! It shows one thing at a time, in this order:
//! - a question
//! - the input of the finder, the search or the command line
//! - the status text while nothing is typed
//! - else the draft
//!
//! The draft grows with its text, and the terminal cursor marks the edit position.

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style},
    text::Span,
    widgets::Paragraph,
};

use tuilibr::text_field::TextField;

use crate::tui::{
    App,
    app::{CANCEL, Mode},
    frame::{self, QuestionView, Rows, TextFieldView, dim, truncate_width},
};

/// The prompt of the first input row and the indent of the rows below it: caret and a space.
const PROMPT: &str = "❯ ";

/// What the omnibox shows.
enum Shown {
    /// The input of the finder, the search or the command line, with its prompt.
    Typed(String),
    /// The status text: a question, a notice or the alerts.
    Status,
    /// The draft of the open chat.
    Draft,
}

/// The one thing that the omnibox shows. In this order, it is a question, a typed line, the
/// status text while the composer is not typed in, or else the draft.
fn shown(app: &App, mode: Mode) -> Shown {
    if mode == Mode::Confirm {
        return Shown::Status;
    }
    if let Some(text) = typed_elsewhere(app, mode) {
        return Shown::Typed(text);
    }
    if !app.status.text.is_empty() && !mode.types_in_composer() {
        return Shown::Status;
    }
    Shown::Draft
}

/// Whether the status text is in the omnibox. Else the status bar carries it.
pub fn shows_status(app: &App) -> bool {
    matches!(shown(app, app.mode()), Shown::Status)
}

/// The text of the input that takes the omnibox in place of the draft. It is the command line
/// with its `:`, the finder query or the search query.
fn typed_elsewhere(app: &App, mode: Mode) -> Option<String> {
    match mode {
        Mode::Command => app.command.as_ref().map(|c| format!(":{}", c.text)),
        Mode::Filter => app.find.as_ref().map(|f| f.query.clone()),
        Mode::Search => app.search.as_ref().map(|s| s.query.clone()),
        _ => None,
    }
}

/// The rows that the omnibox needs: one for a typed line or the status text, else the rows
/// of the draft.
pub fn lines(app: &App, width: u16) -> u16 {
    if !matches!(shown(app, app.mode()), Shown::Draft) {
        return 1;
    }
    // One column of right padding. The prompt takes the left ones.
    let inner = Rect::new(0, 0, width.saturating_sub(1), 1);
    let text_width = frame::text_field_width(inner, &Span::raw(PROMPT)).max(1);
    row_of(app.composer.field.wrap(text_width).rows.len().max(1))
}

/// A row count as a terminal row, saturating.
fn row_of(rows: usize) -> u16 {
    u16::try_from(rows).unwrap_or(u16::MAX)
}

pub fn draw(f: &mut Frame<'_>, app: &App, area: Rect) {
    // One column of right padding, no frame.
    let inner = Rect::new(area.x, area.y, area.width.saturating_sub(1), area.height);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let mode = app.mode();
    match shown(app, mode) {
        Shown::Typed(text) => draw_typed(f, &text, inner, takes_text(app, mode)),
        Shown::Status => draw_status(f, app, inner),
        Shown::Draft => draw_draft(f, app, mode, inner),
    }
}

/// The status text: a question with its answers, a notice in gray, the alerts in red, cut to the
/// row.
fn draw_status(f: &mut Frame<'_>, app: &App, inner: Rect) {
    if let Some(q) = &app.status.question {
        let answers = q.answers();
        let view = QuestionView {
            text: &app.status.text,
            answers: &answers,
            cancel: CANCEL,
        };
        frame::draw_question(f, inner, &view);
        return;
    }
    let color = if app.status.alerts_shown() {
        Color::Red
    } else {
        Color::Gray
    };
    let text = truncate_width(&app.status.text, usize::from(inner.width));
    f.render_widget(
        Paragraph::new(Span::styled(text, Style::default().fg(color))),
        inner,
    );
}

/// Whether the typed row takes keys as text: a search with results in view moves through them.
fn takes_text(app: &App, mode: Mode) -> bool {
    mode != Mode::Search || app.search.as_ref().is_some_and(|s| s.editing)
}

/// One input row, with its end in view. When it takes text, the cursor sits behind it.
fn draw_typed(f: &mut Frame<'_>, text: &str, inner: Rect, cursor: bool) {
    let field = TextField::from(text);
    let view = TextFieldView {
        field: &field,
        prefix: Span::raw(PROMPT),
        suffix: Span::raw(""),
        style: Style::default(),
        cursor,
        rows: Rows::One,
    };
    frame::draw_text_field(f, inner, &view);
}

/// The composer text, wrapped. The cursor shows only where the composer is typed in. Only the
/// first row of the message has the prompt, dimmed while the composer is not typed in.
fn draw_draft(f: &mut Frame<'_>, app: &App, mode: Mode, inner: Rect) {
    let typing = mode.types_in_composer();
    let prompt = if typing {
        Span::raw(PROMPT)
    } else {
        Span::styled(PROMPT, dim())
    };
    let view = TextFieldView {
        field: &app.composer.field,
        prefix: prompt,
        suffix: Span::raw(""),
        style: Style::default(),
        cursor: typing,
        rows: Rows::Wrapped,
    };
    frame::draw_text_field(f, inner, &view);
}
