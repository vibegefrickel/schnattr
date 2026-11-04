//! The message composer at the bottom, full width, growing with its text. The terminal cursor
//! marks the edit position. The finder, the search and the command line type in the box in
//! place of the draft. The top border carries the hint of the mode, the bottom border the status
//! line with the mode block at its right edge.

use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Padding, Paragraph, Widget as _, Wrap},
};

use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use super::{border, dim};
use crate::{
    model::SearchScope,
    tui::{
        App, ComposerMode,
        actions::QUICK_REACTIONS,
        app::{Mode, Search},
        command, compose,
        format::{clock, one_line, truncate_width},
    },
};

/// The prompt of the first input row and the indent of the rows below it: caret and a space.
const PROMPT: &str = "❯ ";
const PROMPT_COLS: u16 = 2;

/// Separates the parts of the hint in the top line.
const HINT_SEPARATOR: &str = " · ";

/// Stands in for the cursor while measuring, so a trailing newline still yields its row.
const SENTINEL: &str = "▏";

/// The text as measured: with the cursor cell when the composer is typed in.
fn measured(app: &App) -> String {
    if app.mode().types_in_composer() {
        format!("{}{SENTINEL}", app.composer.text)
    } else {
        app.composer.text.clone()
    }
}

pub fn lines(app: &App, width: u16) -> u16 {
    // The other inputs are one row; the draft waits in its state.
    if app.mode().types_elsewhere() {
        return 1;
    }
    // One column of right padding; the prompt takes the left ones.
    rows(app, width.saturating_sub(1))
}

/// The rows of the composer text in a box `inner_width` columns wide, prompt column included.
fn rows(app: &App, inner_width: u16) -> u16 {
    let text_w = inner_width.saturating_sub(PROMPT_COLS).max(1);
    row_of(wrapped(&measured(app)).line_count(text_w).max(1))
}

fn wrapped(text: &str) -> Paragraph<'_> {
    Paragraph::new(text).wrap(Wrap { trim: false })
}

/// (row, col) of the cursor after word wrapping at `width`: a sentinel is rendered where the
/// cursor is and looked up, so the result matches what the widget does.
fn cursor_cell(before: &str, after: &str, width: u16) -> (u16, u16) {
    // Inside a word, the word wraps as a whole: it is measured whole, the grapheme under the
    // cursor replaced by sentinels of the same width.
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
    // The sentinel glues to the last word; when that drags the word onto a new row the text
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

/// The frame title says what enter will do: the mode, or the message being replied to.
fn title(app: &App) -> String {
    match &app.composer.mode {
        ComposerMode::Attach => {
            "attach: path to a file, tab completes, enter sends, esc cancels".to_owned()
        }
        ComposerMode::React { .. } => format!(
            "react: type an emoji, 1–6 quick picks ({})",
            QUICK_REACTIONS.join(" ")
        ),
        ComposerMode::Edit { .. } => "edit message, enter saves".to_owned(),
        ComposerMode::Vote { message_id } => vote_title(app, message_id),
        // The hint has parts of its own (`hint`).
        ComposerMode::Record { .. } => String::new(),
        ComposerMode::Write => match &app.composer.reply_to {
            Some(reply) => reply_title(app, reply),
            None => String::new(),
        },
    }
}

/// How many characters of the replied-to message the title shows.
const REPLY_PREVIEW_CHARS: usize = 30;

/// The message being replied to; the target of a restored draft can lie outside the loaded
/// page. The reply is sent all the same, so the title is never hidden.
fn reply_title(app: &App, reply: &str) -> String {
    let Some(m) = app.timeline.messages.iter().find(|m| m.id == reply) else {
        return "replying to (not loaded)".to_owned();
    };
    let first_line: String = m
        .body
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(REPLY_PREVIEW_CHARS)
        .collect();
    format!("replying to {}: {first_line}", m.sender)
}

/// The text of the input that takes the box in place of the draft: the command line with its
/// `:`, the finder query or the search query.
fn typed_elsewhere(app: &App, mode: Mode) -> Option<String> {
    match mode {
        Mode::Command => app.command.as_ref().map(|c| format!(":{}", c.text)),
        Mode::Filter => app.find.as_ref().map(|f| f.query.clone()),
        Mode::Search => app.search.as_ref().map(|s| s.query.clone()),
        _ => None,
    }
}

/// The parts of the hint in the top line: what the typed text works on and what enter does.
/// The composer modes have one part, the title.
fn hint(app: &App, mode: Mode) -> Vec<String> {
    match mode {
        Mode::Search => app
            .search
            .as_ref()
            .map_or_else(Vec::new, |s| search_parts(app, s)),
        Mode::Filter => vec![
            format!("{} matches", app.sidebar_items().len()),
            "enter opens".to_owned(),
        ],
        Mode::Command => command_parts(app),
        Mode::Vote => vote_parts(app),
        Mode::Record if stopping(app) => vec!["finishing the recording".to_owned()],
        Mode::Record => vec!["enter sends".to_owned(), "esc cancels".to_owned()],
        _ => Some(title(app))
            .filter(|t| !t.is_empty())
            .into_iter()
            .collect(),
    }
}

/// ffmpeg finishes the file of a recording, and no key acts.
fn stopping(app: &App) -> bool {
    matches!(
        app.composer.mode,
        ComposerMode::Record { stopping: true, .. }
    )
}

/// The poll, the keys, then the options by number; on a short line the last options drop
/// first, so the keys stay in view.
fn vote_parts(app: &App) -> Vec<String> {
    let ComposerMode::Vote { message_id } = &app.composer.mode else {
        return Vec::new();
    };
    let options = app
        .timeline
        .messages
        .iter()
        .find(|m| &m.id == message_id)
        .and_then(|m| m.poll.as_ref())
        .map(|p| p.options.as_slice())
        .unwrap_or_default();
    let numbered = options
        .iter()
        .enumerate()
        .map(|(i, option)| format!("{} {}", i + 1, one_line(option)));
    [
        vote_title(app, message_id),
        "enter votes, empty takes back".to_owned(),
    ]
    .into_iter()
    .chain(numbered)
    .collect()
}

/// The poll that the numbers vote on, and whether it takes one option or several.
fn vote_title(app: &App, message_id: &str) -> String {
    let Some(m) = app.timeline.messages.iter().find(|m| m.id == message_id) else {
        return "vote (poll not loaded)".to_owned();
    };
    let picks = if m.poll.as_ref().is_some_and(|p| p.allow_multiple) {
        "numbers"
    } else {
        "one number"
    };
    let question: String = m
        .body
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(REPLY_PREVIEW_CHARS)
        .collect();
    format!("vote, {picks}: {question}")
}

/// The names Tab listed, else the commands that match what is typed so far.
fn command_parts(app: &App) -> Vec<String> {
    let Some(line) = &app.command else {
        return Vec::new();
    };
    let names = if line.candidates.is_empty() && !line.text.contains([' ', '!']) {
        command::candidates(&line.text)
    } else {
        line.candidates.clone()
    };
    if names.is_empty() {
        Vec::new()
    } else {
        vec![names.join(HINT_SEPARATOR)]
    }
}

/// What is searched, so a scoped search with no hits is not mistaken for none, then the keys.
fn search_parts(app: &App, search: &Search) -> Vec<String> {
    let scope = match &search.scope {
        SearchScope::All => "all chats".to_owned(),
        SearchScope::Network(n) => n.title().to_owned(),
        SearchScope::Conversation(conv) => format!("in {}", app.conv_title(conv)),
    };
    let keys: Vec<String> = if search.editing {
        vec!["enter searches".to_owned(), "esc closes".to_owned()]
    } else {
        vec![
            format!("{} results", search.results.len()),
            "enter opens".to_owned(),
            "/ edits".to_owned(),
            "esc closes".to_owned(),
        ]
    };
    std::iter::once(scope).chain(keys).collect()
}

/// The hint as it fits `room`: the last parts go first, then the rest is cut.
fn fit_hint(parts: &[String], room: usize) -> String {
    let inner = room.saturating_sub(2);
    let mut kept = parts.len();
    while kept > 1 && parts[..kept].join(HINT_SEPARATOR).width() > inner {
        kept -= 1;
    }
    let text = parts[..kept].join(HINT_SEPARATOR);
    if text.is_empty() {
        return text;
    }
    format!(" {} ", truncate_width(&text, inner))
}

/// The color of the mode block.
fn mode_color(mode: Mode) -> Color {
    match mode {
        Mode::Normal => Color::Blue,
        Mode::Insert => Color::Green,
        Mode::Filter | Mode::Search => Color::Yellow,
        Mode::Command => Color::Indexed(208),
        Mode::Edit | Mode::React | Mode::Vote | Mode::Attach => Color::Cyan,
        Mode::Confirm | Mode::Record => Color::Red,
    }
}

/// The mode block: reverse video, one space of padding, one letter on a narrow line. A
/// recording shows its time: `● 0:07`, narrow `●7`. While ffmpeg finishes the file:
/// `■ 0:07 stopping`, narrow `■7`.
fn mode_block(app: &App, mode: Mode, width: u16) -> Span<'static> {
    let narrow = width < super::NARROW_BELOW;
    let recorded = match app.composer.mode {
        ComposerMode::Record { seconds, stopping } if mode == Mode::Record => {
            Some((seconds, stopping))
        }
        _ => None,
    };
    let text = match recorded {
        Some((seconds, false)) if narrow => format!(" ●{seconds} "),
        Some((seconds, true)) if narrow => format!(" ■{seconds} "),
        Some((seconds, false)) => format!(" ● {} ", clock(seconds)),
        Some((seconds, true)) => format!(" ■ {} stopping ", clock(seconds)),
        None if narrow => format!(" {} ", mode.letter()),
        None => format!(" {} ", mode.name()),
    };
    Span::styled(
        text,
        Style::default()
            .fg(mode_color(mode))
            .add_modifier(Modifier::REVERSED),
    )
}

/// The bottom line: the status text right-aligned, cut first when the line is narrow, then
/// the mode block at the right edge, always whole.
fn status_line(app: &App, mode: Mode, width: u16) -> Line<'static> {
    let block = mode_block(app, mode, width);
    let room = usize::from(width).saturating_sub(block.width() + 2);
    let mut spans = Vec::with_capacity(2);
    if !app.status.text.is_empty() && room > 0 {
        let color = if app.status.alerts_shown() {
            Color::Red
        } else {
            Color::Gray
        };
        spans.push(Span::styled(
            format!(" {} ", truncate_width(&app.status.text, room)),
            Style::default().fg(color),
        ));
    }
    spans.push(block);
    Line::from(spans).right_aligned()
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
    let mode = app.mode();
    let focused = mode.holds_the_box();
    // The full width between two lines: the top one meets the divider (`┴`) and carries the
    // hint of the mode, right-aligned over the chat, cut before the joint. The bottom one is
    // the status line.
    let hint_room = usize::from(
        area.width
            .saturating_sub(super::list_width(app, area.width))
            .saturating_sub(3),
    );
    let block = Block::default()
        .borders(Borders::TOP | Borders::BOTTOM)
        .border_style(border(focused))
        .padding(Padding::right(1))
        .title_top(Line::from(fit_hint(&hint(app, mode), hint_room)).right_aligned())
        .title_bottom(status_line(app, mode, area.width));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    match typed_elsewhere(app, mode) {
        Some(text) => draw_typed(f, &text, inner, takes_text(app, mode)),
        None => draw_draft(f, app, mode, inner),
    }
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

/// The prompt on the first row of the box, or on `row` when the text scrolled.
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

/// One input row, its end in view, with the cursor behind it when it takes text.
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

/// The composer text, wrapped; the cursor only where the composer is typed in. Only the first
/// row of the message has the prompt, dimmed while the composer is not typed in.
fn draw_draft(f: &mut Frame<'_>, app: &App, mode: Mode, inner: Rect) {
    let area = text_area(inner);
    if area.width == 0 {
        return;
    }
    // Keep the end of the text visible when it exceeds the box, unless the cursor is above.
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
