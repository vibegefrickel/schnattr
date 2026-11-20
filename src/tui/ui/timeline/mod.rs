//! The message list: measured first (heights, picture sizes), then drawn from a scroll offset
//! that keeps the cursor visible.

pub(in crate::tui) mod layout;
mod message;
mod rules;

use ratatui::{
    Frame,
    layout::{Alignment, Margin, Rect},
    widgets::Paragraph,
};

use crate::tui::frame::dim;
use crate::{
    model::Message,
    tui::{App, Focus, voice},
};

use layout::{measure, scroll};
use message::{Shown, draw_message};
use rules::draw_rule;

/// Own messages are right-aligned and use at most this share of the width, as the Signal app does.
const OWN_WIDTH_PERCENT: u16 = 75;

struct Item {
    height: u16,
    kind: ItemKind,
}

/// One picture of the grid of a message, measured once, so the draw computes nothing again. It
/// holds its place relative to the left edge of the message and the top of the picture block,
/// and its cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Picture {
    /// Index into the attachments of the message.
    pub att: usize,
    pub x: u16,
    pub y: u16,
    pub cols: u16,
    pub rows: u16,
    pub shows: Shows,
}

/// What one place of the grid shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shows {
    /// The only picture of a message, fitted into its cell with its aspect.
    Fitted,
    /// A square tile with the middle of the picture.
    Tile,
    /// The last tile of a full grid, with the count of the pictures that do not show. Its
    /// `att` is the first of them.
    More(usize),
}

/// The measured parts of a message. The scroll math uses the heights.
struct Layout {
    /// Wrapped rows of header, reply quote and body together.
    text_lines: u16,
    pictures: Vec<Picture>,
    /// Rows of the picture grid (the sum of the heights of its rows).
    grid_height: u16,
    reactions: Vec<String>,
}

enum ItemKind {
    Message {
        idx: usize,
        layout: Layout,
    },
    LoadMore,
    /// Below a window that does not reach the newest message (after a jump to an old hit).
    LoadNewer,
    /// The "new" rule above the first message that was unread when the chat opened.
    NewMarker,
    /// A rule with the day, and the hour in a busy chat, above the first message of it.
    Rule(String),
}

/// The line above or below a loaded window that does not reach that end of the chat.
const fn paging_hint(app: &App, kind: &ItemKind) -> &'static str {
    match (kind, app.timeline.loading_older, app.timeline.loading_newer) {
        (ItemKind::LoadNewer, _, true) => "loading newer messages…",
        (ItemKind::LoadNewer, _, false) => "j: load newer messages · G: the newest",
        (_, true, _) => "loading older messages…",
        _ => "k / g: load older messages",
    }
}

/// Width available for the text of one message. Own messages are narrower and right-aligned.
fn text_width_for(m: &Message, width: u16) -> u16 {
    if m.from_me {
        // In u32: `width * 75` overflows u16 on very wide terminals.
        // The share is at most `width`, so the fallback never applies.
        u16::try_from(u32::from(width) * u32::from(OWN_WIDTH_PERCENT) / 100)
            .unwrap_or(width)
            .max(8)
    } else {
        width
    }
}

/// A row count as the `i64` of the scroll math. A count above `i64::MAX` saturates.
fn signed_rows(rows: usize) -> i64 {
    i64::try_from(rows).unwrap_or(i64::MAX)
}

/// A row of the scroll math as a cell. The callers clip the row to the screen first, so the
/// fallbacks (0 below, `u16::MAX` above) never apply.
fn to_cell(row: i64) -> u16 {
    u16::try_from(row.max(0)).unwrap_or(u16::MAX)
}

/// The items of the timeline in order, with the place of the cursor message among them.
struct Measured {
    items: Vec<Item>,
    cursor_item: usize,
    /// The first item of the cursor message. If the message has a "new" rule, it is that rule.
    cursor_from: usize,
}

pub(crate) fn draw(f: &mut Frame<'_>, app: &mut App, area: Rect) {
    let inner = area.inner(Margin::new(1, 0));
    if inner.height == 0 || inner.width < 8 {
        return;
    }
    let measured = measure(app, inner.width, inner.height);
    let (starts, top) = scroll(app, &measured, inner.height as usize);
    render(f, app, &measured.items, &starts, top, inner);
}

/// Draw the items on screen from line `top`.
fn render(
    f: &mut Frame<'_>,
    app: &mut App,
    items: &[Item],
    starts: &[usize],
    top: usize,
    inner: Rect,
) {
    let focused = app.focus == Focus::Timeline;
    let (width, view_h) = (inner.width, inner.height as usize);
    let voice_dir = voice::dir(&app.paths.cache_dir);
    let zone = app.zone.clone();
    let shown = Shown {
        zone: &zone,
        voice_dir: &voice_dir,
        dimmed: super::chat_dimmed(app),
    };
    let total: usize = items.iter().map(|i| i.height as usize).sum();
    let bottom_pad = view_h.saturating_sub(total); // when everything fits, stick to the bottom
    for (i, item) in items.iter().enumerate() {
        let start = signed_rows(starts[i]) - signed_rows(top) + signed_rows(bottom_pad);
        let end = start + i64::from(item.height);
        if end <= 0 || start >= signed_rows(view_h) {
            continue;
        }
        let y = i64::from(inner.y) + start;
        let visible_top = y.max(i64::from(inner.y));
        let visible_bottom =
            (y + i64::from(item.height)).min(i64::from(inner.y) + signed_rows(view_h));
        if visible_bottom <= visible_top {
            continue;
        }
        let rect = Rect::new(
            inner.x,
            to_cell(visible_top),
            width,
            to_cell(visible_bottom - visible_top),
        );
        let clip_top = to_cell(visible_top - y);
        match &item.kind {
            ItemKind::LoadMore | ItemKind::LoadNewer => f.render_widget(
                Paragraph::new(paging_hint(app, &item.kind))
                    .alignment(Alignment::Center)
                    .style(dim()),
                rect,
            ),
            ItemKind::NewMarker => draw_rule(f, rect, " new ", clip_top),
            ItemKind::Rule(label) => draw_rule(f, rect, &format!(" {label} "), clip_top),
            ItemKind::Message { idx, layout } => {
                let selected = focused && *idx == app.timeline.cursor;
                app.hits.messages.push((rect, *idx));
                draw_message(
                    f,
                    &mut app.images,
                    &app.timeline.messages,
                    &shown,
                    *idx,
                    selected,
                    rect,
                    clip_top,
                    layout,
                );
            }
        }
    }
}
