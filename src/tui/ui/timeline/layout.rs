//! The measure of the timeline: the height of each item, the scroll offset that keeps the cursor
//! in view, and the rows of the pictures.

use ratatui::{
    text::Line,
    widgets::{Paragraph, Wrap},
};

use super::{
    Item, ItemKind, Layout, Measured, Picture, Shows,
    message::{reaction_lines, text_lines},
    rules::{DAY_RULE_ROWS, Rules},
    text_width_for,
};
use crate::{
    model::Message,
    tui::{
        App,
        frame::{CellSize, square_columns},
        images::ImageCache,
    },
};

/// Tiles side by side in one row of the grid of a message. Further tiles wrap.
const GRID_COLUMNS: u16 = 3;

/// Rows of tiles in the grid of a message, at most.
const GRID_ROWS: u16 = 2;

/// Tiles in the grid of a message, at most. With more pictures, the last tile is the more tile.
const MAX_TILES: usize = (GRID_COLUMNS * GRID_ROWS) as usize;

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
    let zone = app.zone.clone();
    let rules = Rules::new(&messages, (app.now)(), &zone);
    for (idx, m) in messages.iter().enumerate() {
        let marked = app.timeline.unread_marker.as_deref() == Some(m.id.as_str());
        let rule = rules.before(idx, &messages);
        let tw = text_width_for(m, width);
        let text_lines = app.timeline.text_lines(m, tw, || {
            text_line_count(&text_lines(m, &messages, tw, &zone, false), tw)
        });
        let reactions = reaction_lines(m, tw);
        let reaction_rows = rows_of(reactions.len());
        let fixed = text_lines
            .saturating_add(reaction_rows)
            .saturating_add(1 + u16::from(marked))
            .saturating_add(if rule.is_some() { DAY_RULE_ROWS } else { 0 });
        let image_rows = picture_rows(&app.images, m, viewport, fixed);
        let (pictures, grid_height) = measure_grid(&mut app.images, m, width, image_rows);
        let cards = rows_of(
            (0..m.attachments.len())
                .filter(|&ai| !in_grid(&app.images, m, &pictures, ai))
                .count(),
        );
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
        .unwrap_or_else(|| total.saturating_sub(view_h));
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
fn picture_rows(images: &ImageCache, m: &Message, viewport: u16, fixed: u16) -> u16 {
    let count = picture_count(images, m);
    let (pictures, rows) = if count >= 2 {
        (
            count,
            count.min(MAX_TILES).div_ceil(usize::from(GRID_COLUMNS)),
        )
    } else {
        let downloaded = m
            .attachments
            .iter()
            .filter(|a| images.is_picture(a) && a.local_path.is_some())
            .count();
        (downloaded, 1)
    };
    let cards = rows_of(m.attachments.len() - pictures);
    let per_row = viewport.saturating_sub(fixed.saturating_add(cards)) / rows_of(rows);
    per_row.min(viewport * 2 / 3).max(2)
}

/// The attachments of `m` that are pictures (`ImageCache::is_picture`).
fn picture_count(images: &ImageCache, m: &Message) -> usize {
    m.attachments
        .iter()
        .filter(|a| images.is_picture(a))
        .count()
}

/// Whether the grid of `m` shows the attachment `ai`: as a picture, as a tile, or behind the
/// more tile. Each other attachment is a card under the grid.
pub(super) fn in_grid(images: &ImageCache, m: &Message, pictures: &[Picture], ai: usize) -> bool {
    let tiled = pictures.iter().any(|p| p.shows != Shows::Fitted);
    pictures.iter().any(|p| p.att == ai)
        || (tiled && m.attachments.get(ai).is_some_and(|a| images.is_picture(a)))
}

/// The pictures of `m` and the height of their grid. Two or more pictures make square tiles. One
/// picture keeps its aspect and fits into the full width, never above its pixels.
pub(crate) fn measure_grid(
    images: &mut ImageCache,
    m: &Message,
    width: u16,
    max_rows: u16,
) -> (Vec<Picture>, u16) {
    // An SVG, a PDF, a TGS sticker and a video count as pictures after their first decode. The
    // ask starts the decode of an SVG or a PDF. A video and a sticker wait for their card on
    // screen (`ImageCache::ask_still`).
    for attachment in m.attachments.iter().filter(|a| !a.is_image()) {
        images.size_for(attachment, width, max_rows);
    }
    if images.shows_pictures() && picture_count(images, m) >= 2 {
        return measure_tiles(images, m, width, max_rows);
    }
    let fitted = m
        .attachments
        .iter()
        .enumerate()
        .find_map(|(att, attachment)| {
            let (cols, rows) = images.size_for(attachment, width, max_rows)?;
            let x = if m.from_me {
                width.saturating_sub(cols)
            } else {
                0
            };
            Some(Picture {
                att,
                x,
                y: 0,
                cols,
                rows,
                shows: Shows::Fitted,
            })
        });
    let height = fitted.as_ref().map_or(0, |p| p.rows);
    (fitted.into_iter().collect(), height)
}

/// Up to `MAX_TILES` square tiles in rows of `GRID_COLUMNS`, own rows packed right. The tiles
/// touch, because each tile copy has a transparent inset (`copies::TILE_INSET`). With more
/// pictures, the last tile is the more tile. A picture that is not downloaded gets a tile too.
fn measure_tiles(
    images: &ImageCache,
    m: &Message,
    width: u16,
    max_rows: u16,
) -> (Vec<Picture>, u16) {
    let shown: Vec<usize> = m
        .attachments
        .iter()
        .enumerate()
        .filter(|(_, att)| images.is_picture(att))
        .map(|(ai, _)| ai)
        .collect();
    let (cols, rows) = tile_size(images.font_size(), width, max_rows);
    let count = shown.len().min(MAX_TILES);
    let mut pictures = Vec::with_capacity(count);
    for (row, places) in shown[..count].chunks(usize::from(GRID_COLUMNS)).enumerate() {
        let n = rows_of(places.len());
        let row_width = n * cols;
        let mut x = if m.from_me {
            width.saturating_sub(row_width)
        } else {
            0
        };
        for (column, &att) in places.iter().enumerate() {
            let index = row * usize::from(GRID_COLUMNS) + column;
            let shows = if shown.len() > MAX_TILES && index == MAX_TILES - 1 {
                Shows::More(shown.len() - index)
            } else {
                Shows::Tile
            };
            pictures.push(Picture {
                att,
                x,
                y: rows_of(row).saturating_mul(rows),
                cols,
                rows,
                shows,
            });
            x += cols;
        }
    }
    let height = rows_of(count.div_ceil(usize::from(GRID_COLUMNS))).saturating_mul(rows);
    (pictures, height)
}

/// The columns and the rows of one square tile: a third of `width`. A tile taller than
/// `max_rows` gets fewer columns and stays square.
pub(crate) fn tile_size(font: CellSize, width: u16, max_rows: u16) -> (u16, u16) {
    let cols = (width / GRID_COLUMNS).max(1);
    let rows = square_rows(font, cols);
    if rows <= max_rows {
        return (cols, rows);
    }
    let rows = max_rows.max(1);
    (square_columns(font, rows).min(cols), rows)
}

/// The rows that make a box of `columns` columns square in cells of `font`. A cell of 1:2 gives
/// one row per two columns. At least 1.
fn square_rows(font: CellSize, columns: u16) -> u16 {
    let (width, height) = (u32::from(font.width.max(1)), u32::from(font.height.max(1)));
    let rows = (u32::from(columns) * width + height / 2) / height;
    u16::try_from(rows).unwrap_or(u16::MAX).max(1)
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
