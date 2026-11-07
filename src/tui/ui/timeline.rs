//! The message list: measured first (heights, picture sizes), then drawn from a scroll offset
//! that keeps the cursor visible.

use std::path::Path;

use ratatui::{
    Frame,
    layout::{Alignment, Margin, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};

use super::{dim, selection};
use crate::{
    model::{Delivery, Message, MsgKind},
    tui::{
        App, Focus,
        format::{
            clock, day_label, display_width, emoji_style, fmt_when, local_date, local_hour,
            one_line, truncate_width,
        },
        images::ImageCache,
        voice,
    },
};

/// Own messages are right-aligned and use at most this share of the width, as the Signal app does.
const OWN_WIDTH_PERCENT: u16 = 75;

/// Pictures side by side in one row of the grid of a message. Further pictures wrap.
const GRID_COLUMNS: usize = 3;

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

/// A day with more loaded messages than this gets a rule at each hour too.
const BUSY_DAY: usize = 30;

/// The line above or below a loaded window that does not reach that end of the chat.
fn paging_hint(app: &App, kind: &ItemKind) -> &'static str {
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
        ((u32::from(width) * u32::from(OWN_WIDTH_PERCENT) / 100) as u16).max(8)
    } else {
        width
    }
}

/// The items of the timeline in order, with the place of the cursor message among them.
struct Measured {
    items: Vec<Item>,
    cursor_item: usize,
    /// The first item of the cursor message. If the message has a "new" rule, it is that rule.
    cursor_from: usize,
}

pub fn draw(f: &mut Frame<'_>, app: &mut App, area: Rect) {
    let inner = area.inner(Margin::new(1, 0));
    if inner.height == 0 || inner.width < 8 {
        return;
    }
    let measured = measure(app, inner.width, inner.height);
    let (starts, top) = scroll(app, &measured, inner.height as usize);
    render(f, app, &measured.items, &starts, top, inner);
}

/// Every loaded message measured at `width`, between the paging hints, with its "new" rule.
fn measure(app: &mut App, width: u16, viewport: u16) -> Measured {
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
            .saturating_add(1 + u16::from(marked) + u16::from(rule.is_some()));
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
                height: 1,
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
fn scroll(app: &mut App, measured: &Measured, view_h: usize) -> (Vec<usize>, usize) {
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
    let shown = Shown {
        offset: app.offset,
        voice_dir: &voice_dir,
    };
    let total: usize = items.iter().map(|i| i.height as usize).sum();
    let bottom_pad = view_h.saturating_sub(total); // when everything fits, stick to the bottom
    for (i, item) in items.iter().enumerate() {
        let start = starts[i] as i64 - top as i64 + bottom_pad as i64;
        let end = start + i64::from(item.height);
        if end <= 0 || start >= view_h as i64 {
            continue;
        }
        let y = i64::from(inner.y) + start;
        let visible_top = y.max(i64::from(inner.y));
        let visible_bottom = (y + i64::from(item.height)).min(i64::from(inner.y) + view_h as i64);
        if visible_bottom <= visible_top {
            continue;
        }
        let rect = Rect::new(
            inner.x,
            visible_top as u16,
            width,
            (visible_bottom - visible_top) as u16,
        );
        let clip_top = (visible_top - y) as u16;
        match &item.kind {
            ItemKind::LoadMore | ItemKind::LoadNewer => f.render_widget(
                Paragraph::new(paging_hint(app, &item.kind))
                    .alignment(Alignment::Center)
                    .style(dim()),
                rect,
            ),
            ItemKind::NewMarker => f.render_widget(rule(width, " new "), rect),
            ItemKind::Rule(label) => f.render_widget(rule(width, &format!(" {label} ")), rect),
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

/// A dim rule across the timeline with `label` in its middle.
fn rule(width: u16, label: &str) -> Paragraph<'static> {
    let sides = usize::from(width).saturating_sub(display_width(label));
    let (left, right) = ("─".repeat(sides / 2), "─".repeat(sides - sides / 2));
    Paragraph::new(format!("{left}{label}{right}"))
        .alignment(Alignment::Center)
        .style(dim())
}

/// The day of each loaded message and how many messages each day has, for the rules.
struct Rules {
    days: Vec<Option<time::Date>>,
    per_day: std::collections::HashMap<time::Date, usize>,
    now: time::OffsetDateTime,
    offset: time::UtcOffset,
}

impl Rules {
    fn new(messages: &[Message], now: time::OffsetDateTime, offset: time::UtcOffset) -> Self {
        let days: Vec<Option<time::Date>> =
            messages.iter().map(|m| local_date(m.ts, offset)).collect();
        let mut per_day = std::collections::HashMap::new();
        for day in days.iter().flatten() {
            *per_day.entry(*day).or_insert(0) += 1;
        }
        Self {
            days,
            per_day,
            now,
            offset,
        }
    }

    /// The rule above message `idx`. If the message is the first of its day, the rule has the
    /// day. In a busy day, if the message is the first of its hour, the rule also has the hour.
    fn before(&self, idx: usize, messages: &[Message]) -> Option<String> {
        let day = self.days[idx]?;
        let busy = self.per_day.get(&day).is_some_and(|n| *n > BUSY_DAY);
        let hour = local_hour(messages[idx].ts, self.offset);
        let new_day = idx == 0 || self.days[idx - 1] != Some(day);
        let new_hour = busy && (new_day || local_hour(messages[idx - 1].ts, self.offset) != hour);
        if !new_day && !new_hour {
            return None;
        }
        let label = day_label(day, self.now, self.offset)?;
        Some(if busy {
            format!("{label}, {hour:02}:00")
        } else {
            label
        })
    }
}

/// Rows the text block takes at `text_width`, wrapped exactly as `draw_message` wraps it.
fn text_line_count(lines: &[Line<'_>], text_width: u16) -> u16 {
    let lines = Paragraph::new(lines.to_vec())
        .wrap(Wrap { trim: false })
        .line_count(text_width.max(1))
        .max(1);
    rows_of(lines)
}

/// Header, reply quote and body of `m`. The measure and the draw use the same lines, so the
/// measure counts a header that wraps in a narrow own-message column.
fn text_lines<'a>(
    m: &'a Message,
    messages: &[Message],
    tw: u16,
    offset: time::UtcOffset,
    selected: bool,
) -> Vec<Line<'a>> {
    let mut lines: Vec<Line<'_>> = vec![header_line(m, offset, selected)];
    if let Some(reply_id) = &m.reply_to {
        let quoted = messages.iter().find(|x| &x.id == reply_id).map_or_else(
            || "(original message not loaded)".to_owned(),
            |x| {
                format!(
                    "{}: {}",
                    x.sender,
                    x.body.lines().next().unwrap_or_default()
                )
            },
        );
        let quoted = truncate_width(&quoted, tw.saturating_sub(2) as usize);
        lines.push(Line::from(Span::styled(format!("┃ {quoted}"), dim())));
    }
    let italic_grey = Style::default()
        .fg(Color::DarkGray)
        .add_modifier(Modifier::ITALIC);
    match m.kind {
        MsgKind::Deleted => lines.push(Line::from(Span::styled("message deleted", italic_grey))),
        MsgKind::System => lines.push(Line::from(Span::styled(m.body.as_str(), italic_grey))),
        _ => lines.extend(m.body.lines().map(Line::from)),
    }
    if m.kind == MsgKind::Poll {
        lines.extend(poll_lines(m, usize::from(tw)));
    }
    lines
}

/// Under the question: one line per option, then what kind of poll it is, dim.
fn poll_lines(m: &Message, width: usize) -> Vec<Line<'static>> {
    let Some(poll) = &m.poll else {
        return Vec::new();
    };
    let ours = poll
        .own_vote()
        .map(|v| v.options.as_slice())
        .unwrap_or_default();
    let mut lines: Vec<Line<'static>> = (0u32..)
        .zip(&poll.options)
        .map(|(index, option)| {
            let voters: Vec<&str> = poll
                .votes
                .iter()
                .filter(|v| v.options.contains(&index))
                .map(|v| v.sender.as_str())
                .collect();
            let number = u64::from(index) + 1;
            option_line(number, option, &voters, ours.contains(&index), width)
        })
        .collect();
    let mut kind = vec!["poll"];
    if poll.allow_multiple {
        kind.push("multiple choice");
    }
    if poll.closed {
        kind.push("closed");
    }
    lines.push(Line::from(Span::styled(kind.join(" · "), dim())));
    lines
}

/// If fewer cells than this are left for the voters, the option shows only its count.
const MIN_VOTER_ROOM: usize = 6;

/// `✓ 2. text (count) names`: our pick marked and bold. The code cuts the names to the width, so a
/// narrow line wraps only for a long option text.
fn option_line(
    number: u64,
    option: &str,
    voters: &[&str],
    chosen: bool,
    width: usize,
) -> Line<'static> {
    let mark = if chosen { "✓" } else { " " };
    let mut text = format!("{mark} {number}. {} ({})", one_line(option), voters.len());
    let room = width.saturating_sub(display_width(&text) + 1);
    if !voters.is_empty() && room >= MIN_VOTER_ROOM {
        text.push(' ');
        text.push_str(&truncate_width(&one_line(&voters.join(", ")), room));
    }
    let style = if chosen {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    Line::from(Span::styled(text, style))
}

#[expect(
    clippy::too_many_arguments,
    reason = "measured sizes travel with the message"
)]
fn draw_message(
    f: &mut Frame<'_>,
    images: &mut ImageCache,
    messages: &[Message],
    shown: &Shown<'_>,
    idx: usize,
    selected: bool,
    rect: Rect,
    clip_top: u16,
    layout: &Layout,
) {
    let m = &messages[idx];
    let text_h = layout.text_lines;
    let align = if m.from_me {
        Alignment::Right
    } else {
        Alignment::Left
    };
    let tw = text_width_for(m, rect.width);
    // Own messages live in a right-aligned column.
    let col = if m.from_me {
        Rect::new(rect.x + rect.width - tw, rect.y, tw, rect.height)
    } else {
        rect
    };

    let lines = text_lines(m, messages, tw, shown.offset, selected);

    // Text part first, then attachments and reactions below it.
    let mut y = i64::from(rect.y) - i64::from(clip_top);
    let bottom = i64::from(rect.y + rect.height);
    let text_top = y.max(i64::from(rect.y));
    let text_bottom = (y + i64::from(text_h)).min(bottom).max(text_top);
    if text_bottom > text_top {
        let para = Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .alignment(align)
            .scroll(((text_top - y) as u16, 0));
        f.render_widget(
            para,
            Rect::new(
                col.x,
                text_top as u16,
                col.width,
                (text_bottom - text_top) as u16,
            ),
        );
    }
    y += i64::from(text_h);

    // The picture grid uses the full timeline width, also for own messages.
    for row in layout.pictures.chunk_by(|a, b| a.y == b.y) {
        draw_picture_row(f, images, m, row, y + i64::from(row[0].y), rect, align);
    }
    y += i64::from(layout.grid_height);

    // One-row cards for everything that is not drawn as a picture, below the grid.
    for (ai, att) in m.attachments.iter().enumerate() {
        if layout.pictures.iter().any(|p| p.att == ai) {
            continue;
        }
        if y >= i64::from(rect.y) && y < bottom {
            let row = Rect::new(col.x, y as u16, col.width, 1);
            if images.is_pending(&att.id) {
                f.render_widget(
                    Paragraph::new("loading picture…")
                        .alignment(align)
                        .style(dim()),
                    row,
                );
            } else {
                let card = attachment_card(att, m.from_me, shown.voice_dir);
                f.render_widget(card.alignment(align), row);
            }
        }
        y += 1;
    }
    for line in &layout.reactions {
        if y >= i64::from(rect.y) && y < bottom {
            f.render_widget(
                Paragraph::new(line.as_str())
                    .alignment(align)
                    .style(Style::default().fg(Color::Yellow)),
                Rect::new(col.x, y as u16, col.width, 1),
            );
        }
        y += 1;
    }
}

/// One row of the grid, its top at `top` (above `rect` for a clipped row). Kitty cannot clip, so a
/// row that is partly scrolled out shows one full-width label that names its pictures.
fn draw_picture_row(
    f: &mut Frame<'_>,
    images: &mut ImageCache,
    m: &Message,
    row: &[Picture],
    top: i64,
    rect: Rect,
    align: Alignment,
) {
    let height = row.iter().map(|p| p.rows).max().unwrap_or(0);
    let (end, bottom) = (top + i64::from(height), i64::from(rect.y + rect.height));
    if top >= i64::from(rect.y) && end <= bottom {
        for p in row {
            let area = Rect::new(rect.x + p.x, top as u16, p.cols, p.rows);
            images.render(f, &m.attachments[p.att], area);
        }
    } else if end > i64::from(rect.y) && top < bottom {
        let first = top.max(i64::from(rect.y)) as u16;
        let visible = (end.min(bottom) - i64::from(first)).max(1) as u16;
        let names = row
            .iter()
            .map(|p| {
                m.attachments[p.att]
                    .filename
                    .as_deref()
                    .unwrap_or("picture")
            })
            .collect::<Vec<_>>()
            .join(", ");
        let noun = if row.len() == 1 {
            "picture"
        } else {
            "pictures"
        };
        let label = format!("▒ {names}  (scroll here to show the {noun})");
        f.render_widget(
            Paragraph::new(label).alignment(align).style(dim()),
            Rect::new(rect.x, first, rect.width, visible),
        );
    }
}

/// What each message draws with besides itself: the time zone, and where our recordings lie.
struct Shown<'a> {
    offset: time::UtcOffset,
    voice_dir: &'a Path,
}

/// One-row card for an attachment that is not shown as a picture.
fn attachment_card(
    att: &crate::model::Attachment,
    from_me: bool,
    voice_dir: &Path,
) -> Paragraph<'static> {
    let size = att.size.map(crate::model::human_size).unwrap_or_default();
    let state = if att.local_path.is_some() {
        ""
    } else {
        " (not downloaded)"
    };
    let name = card_name(att, from_me, voice_dir);
    Paragraph::new(format!("▣ {name} {size}{state}")).style(Style::default().fg(Color::Magenta))
}

/// Audio with a known length is a voice message: the length says more than a file name. Our
/// own recording before its echo has no length yet, but its file lies in `voice_dir`.
fn card_name(att: &crate::model::Attachment, from_me: bool, voice_dir: &Path) -> String {
    match att.duration_ms {
        Some(ms) if att.mime.starts_with("audio/") => {
            format!("voice message {}", clock(u64::from(ms) / 1000))
        }
        None if from_me
            && att
                .local_path
                .as_ref()
                .is_some_and(|p| p.starts_with(voice_dir)) =>
        {
            "voice message".to_owned()
        }
        _ => att.display_name(),
    }
}

/// Reactions as "emoji name" chunks packed into lines no wider than `width`, so nothing is
/// cut off on narrow terminals.
fn reaction_lines(m: &Message, width: u16) -> Vec<String> {
    let width = usize::from(width.max(8));
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for r in &m.reactions {
        let chunk = format!("{} {}", emoji_style(&r.emoji), r.sender);
        let len = display_width;
        if cur.is_empty() {
            cur = chunk;
        } else if len(&cur) + 3 + len(&chunk) <= width {
            cur.push_str("   ");
            cur.push_str(&chunk);
        } else {
            lines.push(std::mem::replace(&mut cur, chunk));
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// First row of a message: sender, time, edited mark, and for own messages the delivery mark.
fn header_line(m: &Message, offset: time::UtcOffset, selected: bool) -> Line<'static> {
    let when = Span::styled(fmt_when(m.ts, offset), dim());
    let mut header: Vec<Span<'_>> = Vec::new();
    if m.from_me {
        let (mark, style) = match &m.delivery {
            Delivery::Pending => ("○", dim()),
            Delivery::Sent => ("✓", dim()),
            Delivery::Delivered => ("✓✓", dim()),
            Delivery::Read => ("✓✓", Style::default().fg(Color::Blue)),
            Delivery::Failed(_) => ("✗ failed", Style::default().fg(Color::Red)),
        };
        if m.edited_at.is_some() {
            header.push(Span::styled("(edited)  ", dim()));
        }
        header.push(Span::styled(format!("{mark}  "), style));
        header.push(when);
    } else {
        header.push(Span::styled(
            m.sender.clone(),
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ));
        header.push(Span::raw("  "));
        header.push(when);
        if m.edited_at.is_some() {
            header.push(Span::styled("  (edited)", dim()));
        }
    }
    let mut header_line = Line::from(header);
    if selected {
        header_line = header_line.style(selection());
    }
    header_line
}

/// A count of rows as a terminal height: content beyond 65 535 rows saturates instead of
/// wrapping (or overflowing the sums it goes into).
fn rows_of(n: usize) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX)
}
