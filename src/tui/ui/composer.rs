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
    buffer::Buffer,
    layout::{Position, Rect},
    style::{Color, Style},
    text::Span,
    widgets::{Paragraph, Widget as _, Wrap},
};

use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use crate::tui::{
    App,
    app::Mode,
    compose,
    frame::{dim, truncate_width},
};

/// The prompt of the first input row and the indent of the rows below it: caret and a space.
const PROMPT: &str = "❯ ";
const PROMPT_COLS: u16 = 2;

/// Stands in for the cursor while measuring, so a trailing newline still yields its row.
const SENTINEL: &str = "▏";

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

/// The text for the measure. When the composer is typed in, it carries the cursor cell.
fn measured(app: &App) -> String {
    if app.mode().types_in_composer() {
        format!("{}{SENTINEL}", app.composer.text)
    } else {
        app.composer.text.clone()
    }
}

/// The rows that the omnibox needs: one for a typed line or the status text, else the rows
/// of the draft.
pub fn lines(app: &App, width: u16) -> u16 {
    if !matches!(shown(app, app.mode()), Shown::Draft) {
        return 1;
    }
    // One column of right padding. The prompt takes the left ones.
    rows(app, width.saturating_sub(1))
}

/// The rows of the composer text in `inner_width` columns, prompt column included.
fn rows(app: &App, inner_width: u16) -> u16 {
    let text_w = inner_width.saturating_sub(PROMPT_COLS).max(1);
    row_of(wrapped(&measured(app)).line_count(text_w).max(1))
}

fn wrapped(text: &str) -> Paragraph<'_> {
    Paragraph::new(text).wrap(Wrap { trim: false })
}

/// (row, col) of the cursor after word wrapping at `width`. The code renders a sentinel where
/// the cursor is and looks it up, so the result matches what the widget does.
fn cursor_cell(before: &str, after: &str, width: u16) -> (u16, u16) {
    // Inside a word, the word wraps as a whole. The code measures it whole, with the grapheme
    // under the cursor replaced by sentinels of the same width.
    let Some(under) = after
        .graphemes(true)
        .next()
        .filter(|g| !g.chars().any(char::is_whitespace))
    else {
        return cursor_cell_at_word_end(before, width);
    };
    let rest: String = after
        .get(under.len()..)
        .unwrap_or_default()
        .chars()
        .take_while(|c| !c.is_whitespace())
        .collect();
    let sentinels = SENTINEL.repeat(under.width().max(1));
    let text = format!("{before}{sentinels}{rest}");
    sentinel_cell(&wrapped(&text), width, before.matches(SENTINEL).count())
}

/// The cursor behind the text or before a space or line break: nothing after it moves.
fn cursor_cell_at_word_end(before: &str, width: u16) -> (u16, u16) {
    let text = format!("{before}{SENTINEL}");
    let para = wrapped(&text);
    // The sentinel glues to the last word. When that drags the word onto a new row, the text
    // itself still fit, so the cursor belongs at the start of the next row.
    let rows = para.line_count(width);
    let rows_before = wrapped(before).line_count(width).max(1);
    if rows > rows_before {
        return (row_of(rows_before), 0);
    }
    sentinel_cell(&para, width, before.matches(SENTINEL).count())
}

/// (row, col) of the sentinel after `skip` typed ones, `para` rendered at `width`.
fn sentinel_cell(para: &Paragraph<'_>, width: u16, skip: usize) -> (u16, u16) {
    let area = Rect::new(0, 0, width, row_of(para.line_count(width).max(1)));
    let mut buf = Buffer::empty(area);
    para.render(area, &mut buf);
    let (x, y) = buf
        .content
        .iter()
        .enumerate()
        .filter(|(_, c)| c.symbol() == SENTINEL)
        .nth(skip)
        .map_or((0, 0), |(i, _)| buf.pos_of(i));
    (y, x)
}

/// A row count as a terminal row, saturating.
fn row_of(rows: usize) -> u16 {
    u16::try_from(rows).unwrap_or(u16::MAX)
}

/// The last graphemes of `s` that fit `max` cells.
fn tail_width(s: &str, max: usize) -> String {
    let mut used = 0;
    let mut kept: Vec<&str> = s
        .graphemes(true)
        .rev()
        .take_while(|g| {
            used += g.width();
            used <= max
        })
        .collect();
    kept.reverse();
    kept.concat()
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

/// The status text: a notice or a question in gray, the alerts in red, cut to the row.
fn draw_status(f: &mut Frame<'_>, app: &App, inner: Rect) {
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

/// The area right of the prompt column, where the text and its wrapped rows go.
fn text_area(inner: Rect) -> Rect {
    Rect::new(
        inner.x + PROMPT_COLS.min(inner.width),
        inner.y,
        inner.width.saturating_sub(PROMPT_COLS),
        inner.height,
    )
}

/// The prompt on the first row of the omnibox, or on `row` after the text scrolled.
fn draw_prompt(f: &mut Frame<'_>, inner: Rect, row: Option<u16>, style: Style) {
    if let Some(row) = row.filter(|r| *r < inner.height) {
        let area = Rect::new(inner.x, inner.y + row, PROMPT_COLS.min(inner.width), 1);
        f.render_widget(Paragraph::new(Span::styled(PROMPT, style)), area);
    }
}

/// Whether the typed row takes keys as text: a search with results in view moves through them.
fn takes_text(app: &App, mode: Mode) -> bool {
    mode != Mode::Search || app.search.as_ref().is_some_and(|s| s.editing)
}

/// One input row, with its end in view. When it takes text, the cursor sits behind it.
fn draw_typed(f: &mut Frame<'_>, text: &str, inner: Rect, cursor: bool) {
    draw_prompt(f, inner, Some(0), Style::default());
    let area = text_area(inner);
    if area.width == 0 {
        return;
    }
    let shown = tail_width(text, usize::from(area.width - 1));
    let col = u16::try_from(shown.width()).unwrap_or(u16::MAX);
    f.render_widget(Paragraph::new(shown), area);
    if cursor {
        f.set_cursor_position(Position::new(area.x + col.min(area.width - 1), area.y));
    }
}

/// The composer text, wrapped. The cursor shows only where the composer is typed in. Only the first
/// row of the message has the prompt, dimmed while the composer is not typed in.
fn draw_draft(f: &mut Frame<'_>, app: &App, mode: Mode, inner: Rect) {
    let area = text_area(inner);
    if area.width == 0 {
        return;
    }
    // When the text exceeds the rows, keep its end visible, unless the cursor is above.
    let mut scroll = rows(app, inner.width).saturating_sub(inner.height);
    let cursor = mode.types_in_composer().then(|| {
        let after = app
            .composer
            .text
            .get(app.composer.cursor..)
            .unwrap_or_default();
        cursor_cell(compose::before_cursor(app), after, area.width)
    });
    if let Some((row, _)) = cursor
        && row < scroll
    {
        scroll = row;
    }
    let style = if mode.types_in_composer() {
        Style::default()
    } else {
        dim()
    };
    draw_prompt(f, inner, 0u16.checked_sub(scroll), style);
    f.render_widget(wrapped(&app.composer.text).scroll((scroll, 0)), area);
    if let Some((row, col)) = cursor
        && (scroll..scroll.saturating_add(area.height)).contains(&row)
    {
        f.set_cursor_position(Position::new(
            area.x + col.min(area.width - 1),
            area.y + row - scroll,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::tail_width;

    #[test]
    fn the_tail_keeps_the_last_cells_whole() {
        assert_eq!(tail_width(":abcdef", 3), "def");
        assert_eq!(tail_width("日本語", 3), "語");
        assert_eq!(tail_width("ab", 5), "ab");
    }
}
