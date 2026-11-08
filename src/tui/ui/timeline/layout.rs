//! The measure of the timeline: the height of each item, the scroll offset that keeps the cursor
//! in view, and the rows of the pictures.

use ratatui::{
    text::Line,
    widgets::{Paragraph, Wrap},
};

use super::{
    Item, ItemKind, Layout, Measured, Picture,
    message::{reaction_lines, text_lines},
    rules::{DAY_RULE_ROWS, Rules},
    text_width_for,
};
use crate::{
    model::Message,
    tui::{App, images::ImageCache},
};

/// Pictures side by side in one row of the grid of a message. Further pictures wrap.
const GRID_COLUMNS: usize = 3;

/// Every loaded message measured at `width`, between the paging hints, with its "new" rule.
pub(super) fn measure(app: &mut App, width: u16, viewport: u16) -> Measured {
    let mut items: Vec<Item> = Vec::new();
    if !app.timeline.oldest_reached && !app.timeline.messages.is_empty() {
        items.push(Item {
            height: 1,
            kind: ItemKind::LoadMore,
        });
    }
    let mut cursor_item = 0usize;
    let mut cursor_from = 0usize;
    let last = app.timeline.last_index();
    // Measuring borrows `app` mutably (line cache, image cache), so take the messages out.
    let messages = std::mem::take(&mut app.timeline.messages);
    let offset = app.offset;
    let rules = Rules::new(&messages, (app.now)(), offset);
    for (idx, m) in messages.iter().enumerate() {
        let marked = app.timeline.unread_marker.as_deref() == Some(m.id.as_str());
        let rule = rules.before(idx, &messages);
        let tw = text_width_for(m, width);
        let text_lines = app.timeline.text_lines(m, tw, || {
            text_line_count(&text_lines(m, &messages, tw, offset, false), tw)
        });
        let reactions = reaction_lines(m, tw);
        let reaction_rows = rows_of(reactions.len());
        let fixed = text_lines
            .saturating_add(reaction_rows)
            .saturating_add(1 + u16::from(marked))
            .saturating_add(if rule.is_some() { DAY_RULE_ROWS } else { 0 });
        let image_rows = picture_rows(m, viewport, fixed);
        let (pictures, grid_height) = measure_grid(&mut app.images, m, width, image_rows);
        let cards = rows_of(m.attachments.len() - pictures.len());
        let mut h = text_lines
            .saturating_add(grid_height)
            .saturating_add(cards)
            .saturating_add(reaction_rows);
        if idx < last {
            h = h.saturating_add(1); // one empty line between messages
        }
        let ruled = rule.is_some();
        if let Some(label) = rule {
            items.push(Item {
                height: DAY_RULE_ROWS,
                kind: ItemKind::Rule(label),
            });
        }
        if marked {
            items.push(Item {
                height: 1,
                kind: ItemKind::NewMarker,
            });
        }
        if idx == app.timeline.cursor {
            cursor_item = items.len();
            cursor_from = cursor_item - usize::from(marked) - usize::from(ruled);
        }
        items.push(Item {
            height: h,
            kind: ItemKind::Message {
                idx,
                layout: Layout {
                    text_lines,
                    pictures,
                    grid_height,
                    reactions,
                },
            },
        });
    }
    if !app.timeline.newest_reached && !messages.is_empty() {
        items.push(Item {
            height: 1,
            kind: ItemKind::LoadNewer,
        });
    }
    app.timeline.messages = messages;
    Measured {
        items,
        cursor_item,
        cursor_from,
    }
}

/// Where each item starts and the first line shown: the cursor item stays visible, and the
/// bottom is the default. A cursor item taller than the view keeps the view inside it. From
/// above, the view shows its start. From below, it shows its end. `j` / `k` scroll the rest.
pub(super) fn scroll(app: &mut App, measured: &Measured, view_h: usize) -> (Vec<usize>, usize) {
    let (items, cursor_item, cursor_from) =
        (&measured.items, measured.cursor_item, measured.cursor_from);
    let total: usize = items.iter().map(|i| i.height as usize).sum();
    let starts: Vec<usize> = items
        .iter()
        .scan(0usize, |acc, it| {
            let s = *acc;
            *acc += it.height as usize;
            Some(s)
        })
        .collect();
    let wanted = app
        .timeline
        .top_line
        .unwrap_or(total.saturating_sub(view_h));
    let span = starts
        .get(cursor_from)
        .zip(starts.get(cursor_item))
        .map(|(&start, &item_start)| (start, item_start + items[cursor_item].height as usize));
    let top = keep_in_view(wanted, span, view_h).min(total.saturating_sub(view_h));
    let hidden = span.map_or((0, 0), |(start, end)| {
        (top.saturating_sub(start), end.saturating_sub(top + view_h))
    });
    app.timeline.top_line = Some(top);
    app.timeline.hidden_rows = hidden;
    app.timeline.view_rows = view_h;
    (starts, top)
}

/// The first line shown, so that the rows `[start, end)` of the cursor stay in view. Rows taller
/// than the view keep the view inside them, wherever `top` was in them.
fn keep_in_view(top: usize, span: Option<(usize, usize)>, view_h: usize) -> usize {
    let Some((start, end)) = span else {
        return top;
    };
    if end - start > view_h {
        return top.clamp(start, end - view_h);
    }
    let top = if end > top + view_h {
        end - view_h
    } else {
        top
    };
    top.min(start)
}

/// The rows that each picture row of `m` can take. The timeline draws pictures only fully on
/// screen, so the whole message must fit the viewport. None takes over two thirds of it, so
/// neighbours stay in view.
fn picture_rows(m: &Message, viewport: u16, fixed: u16) -> u16 {
    let pictures = m
        .attachments
        .iter()
        .filter(|a| a.is_image() && a.local_path.is_some())
        .count();
    let cards = rows_of(m.attachments.len() - pictures);
    let rows = rows_of(pictures.div_ceil(GRID_COLUMNS).max(1));
    let per_row = viewport.saturating_sub(fixed.saturating_add(cards)) / rows;
    per_row.min(viewport * 2 / 3).max(2)
}

/// The pictures of `m` in rows of up to `GRID_COLUMNS` cells, each fitted into its cell (never
/// above its pixels), own rows packed right. It returns them and the height of the grid.
pub(crate) fn measure_grid(
    images: &mut ImageCache,
    m: &Message,
    width: u16,
    max_rows: u16,
) -> (Vec<Picture>, u16) {
    let drawable: Vec<usize> = m
        .attachments
        .iter()
        .enumerate()
        .filter(|(_, att)| images.size_for(att, width, max_rows).is_some())
        .map(|(ai, _)| ai)
        .collect();
    let mut pictures = Vec::new();
    let mut y = 0u16;
    for row in drawable.chunks(GRID_COLUMNS) {
        let n = row.len() as u16;
        let cell = width.saturating_sub(n - 1) / n;
        let sized: Vec<(usize, u16, u16)> = row
            .iter()
            .filter_map(|&ai| {
                let (cols, rows) = images.size_for(&m.attachments[ai], cell, max_rows)?;
                Some((ai, cols, rows))
            })
            .collect();
        let row_height = sized.iter().map(|&(_, _, rows)| rows).max().unwrap_or(0);
        let row_width = sized.iter().map(|&(_, cols, _)| cols).sum::<u16>()
            + sized.len().saturating_sub(1) as u16;
        let mut x = if m.from_me {
            width.saturating_sub(row_width)
        } else {
            0
        };
        for (att, cols, rows) in sized {
            pictures.push(Picture {
                att,
                x,
                y,
                cols,
                rows,
            });
            x += cols + 1;
        }
        y = y.saturating_add(row_height);
    }
    (pictures, y)
}

/// Rows the text block takes at `text_width`, wrapped exactly as `draw_message` wraps it.
fn text_line_count(lines: &[Line<'_>], text_width: u16) -> u16 {
    let lines = Paragraph::new(lines.to_vec())
        .wrap(Wrap { trim: false })
        .line_count(text_width.max(1))
        .max(1);
    rows_of(lines)
}

/// A count of rows as a terminal height: content beyond 65 535 rows saturates instead of
/// wrapping (or overflowing the sums it goes into).
fn rows_of(n: usize) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX)
}
