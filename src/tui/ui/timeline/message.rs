//! One message on screen: its header line, text, reply quote, poll, pictures, cards and
//! reactions.

use std::path::Path;

use jiff::tz::TimeZone;
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};
use tuilibr::time::{LengthStyle, media_length};

use super::{Layout, Picture, Shows, layout::in_grid, text_width_for, to_cell};
use crate::{
    model::{Attachment, Delivery, Message, MsgKind},
    tui::{
        format::{emoji_style, fmt_when, one_line},
        frame::{alert, byte_size, dim, display_width, selection, truncate_width},
        images::{Cut, ImageCache},
    },
};

/// Header, reply quote and body of `m`. The measure and the draw use the same lines, so the
/// measure counts a header that wraps in a narrow own-message column.
pub(super) fn text_lines<'a>(
    m: &'a Message,
    messages: &[Message],
    tw: u16,
    zone: &TimeZone,
    selected: bool,
) -> Vec<Line<'a>> {
    let mut lines: Vec<Line<'_>> = vec![header_line(m, zone, selected)];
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
    let italic_grey = dim().italic();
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
    let ours = poll.own_vote().map_or_default(|v| v.options.as_slice());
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
pub(super) fn draw_message(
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
    let align = alignment(m);
    let tw = text_width_for(m, rect.width);
    // Own messages live in a right-aligned column.
    let col = if m.from_me {
        Rect::new(rect.x + rect.width - tw, rect.y, tw, rect.height)
    } else {
        rect
    };

    let lines = text_lines(m, messages, tw, shown.zone, selected);

    // Text part first, then attachments and reactions below it.
    let mut y = i64::from(rect.y) - i64::from(clip_top);
    let bottom = i64::from(rect.y + rect.height);
    let text_top = y.max(i64::from(rect.y));
    let text_bottom = (y + i64::from(text_h)).min(bottom).max(text_top);
    if text_bottom > text_top {
        let para = Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .alignment(align)
            .scroll((to_cell(text_top - y), 0));
        f.render_widget(
            para,
            Rect::new(
                col.x,
                to_cell(text_top),
                col.width,
                to_cell(text_bottom - text_top),
            ),
        );
    }
    y += i64::from(text_h);

    // The picture grid uses the full timeline width, also for own messages.
    for row in layout.pictures.chunk_by(|a, b| a.y == b.y) {
        draw_picture_row(
            f,
            images,
            m,
            row,
            y + i64::from(row[0].y),
            rect,
            shown.dimmed,
        );
    }
    y += i64::from(layout.grid_height);

    // One-row cards for everything that is not drawn as a picture, below the grid.
    for (ai, att) in m.attachments.iter().enumerate() {
        if in_grid(images, m, &layout.pictures, ai) {
            continue;
        }
        if y >= i64::from(rect.y) && y < bottom {
            let row = Rect::new(col.x, to_cell(y), col.width, 1);
            images.ask_still(att);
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
                Rect::new(col.x, to_cell(y), col.width, 1),
            );
        }
        y += 1;
    }
}

/// The side of the timeline that a message keeps: own messages at the right.
const fn alignment(m: &Message) -> Alignment {
    if m.from_me {
        Alignment::Right
    } else {
        Alignment::Left
    }
}

/// One row of the grid, its top at `top` (above `rect` for a clipped row). A picture that is
/// partly scrolled out shows the crop of its visible rows. A `dimmed` chat pane places the dimmed
/// copies, because the cells cannot dim a picture.
fn draw_picture_row(
    f: &mut Frame<'_>,
    images: &mut ImageCache,
    m: &Message,
    row: &[Picture],
    top: i64,
    rect: Rect,
    dimmed: bool,
) {
    for p in row {
        let Some(cut) = cut_of(p, top, rect) else {
            continue;
        };
        let att = &m.attachments[p.att];
        let placed = match p.shows {
            Shows::Fitted => images.place(att, cut, m.from_me, dimmed),
            Shows::Tile => images.place_tile(att, cut, false, dimmed),
            Shows::More(count) => {
                draw_more_tile(f, images, att, count, cut);
                true
            }
        };
        if !placed {
            draw_picture_placeholder(f, images, att, cut.shown, alignment(m));
        }
    }
}

/// The part of the picture `p` in `rect`, with its row top at `top`. `None` off screen, so the
/// row draws nothing there.
fn cut_of(p: &Picture, top: i64, rect: Rect) -> Option<Cut> {
    let first = top.max(i64::from(rect.y));
    let end = (top + i64::from(p.rows)).min(i64::from(rect.bottom()));
    (end > first).then(|| Cut {
        shown: Rect::new(rect.x + p.x, to_cell(first), p.cols, to_cell(end - first)),
        rows: p.rows,
        above: to_cell(first - top),
    })
}

/// The text in a picture box or a tile while its picture has no bitmap: the loading line of a
/// decode, else the card of the picture (not downloaded, or a failed decode).
fn draw_picture_placeholder(
    f: &mut Frame<'_>,
    images: &ImageCache,
    att: &Attachment,
    area: Rect,
    align: Alignment,
) {
    let placeholder = if att.local_path.is_some() && images.is_pending(&att.id) {
        Paragraph::new("loading picture…").style(dim())
    } else {
        Paragraph::new(card_text(&att.display_name(), att)).style(card_style())
    };
    f.render_widget(placeholder.wrap(Wrap { trim: true }).alignment(align), area);
}

/// The last tile of a full grid: the sixth picture dimmed under the cells, a border, and the
/// count of the other pictures on a black ground, so the count stays readable.
fn draw_more_tile(
    f: &mut Frame<'_>,
    images: &mut ImageCache,
    att: &Attachment,
    count: usize,
    cut: Cut,
) {
    // The sixth picture sits dimmed under the text, as an inactive list picture does
    // (`DIMMED_ALPHA`), and the count stays on top.
    images.place_tile(att, cut, true, true);
    draw_more_count(f, count, cut);
}

/// The centered count of the more tile, without a border: the dimmed picture marks the tile. The
/// count clips as any text, so a cut tile shows it only when its middle row is on screen.
fn draw_more_count(f: &mut Frame<'_>, count: usize, cut: Cut) {
    let Some(row) = (cut.rows.saturating_sub(1) / 2)
        .checked_sub(cut.above)
        .filter(|row| *row < cut.shown.height)
    else {
        return;
    };
    let area = cut.shown;
    let middle = Rect::new(area.x, area.y + row, area.width, 1);
    f.render_widget(
        // The count sits on a black ground, so it stays readable over the dimmed picture.
        Paragraph::new(Line::from(Span::styled(
            more_text(count, area.width),
            Style::default()
                .fg(Color::White)
                .bg(Color::Black)
                .add_modifier(Modifier::BOLD),
        )))
        .alignment(Alignment::Center),
        middle,
    );
}

/// The text of the more tile with a space at each end for its ground: the count of the pictures
/// that do not show. A narrower tile shows only the count, and the narrowest drops the spaces.
fn more_text(count: usize, width: u16) -> String {
    [format!(" +{count} more "), format!(" +{count} ")]
        .into_iter()
        .find(|text| display_width(text) <= usize::from(width))
        .unwrap_or_else(|| format!("+{count}"))
}

/// What each message draws with besides itself: the time zone, and where our recordings lie.
pub(super) struct Shown<'a> {
    pub(super) zone: &'a TimeZone,
    pub(super) voice_dir: &'a Path,
    /// The chat pane is dimmed, so the pictures show their dimmed copies.
    pub(super) dimmed: bool,
}

/// One-row card for an attachment that is not shown as a picture.
fn attachment_card(att: &Attachment, from_me: bool, voice_dir: &Path) -> Paragraph<'static> {
    let name = card_name(att, from_me, voice_dir);
    Paragraph::new(card_text(&name, att)).style(card_style())
}

/// The text of a card: the name, the size, and a note when the file is not on disk.
fn card_text(name: &str, att: &Attachment) -> String {
    let size = att.size.map_or_default(byte_size);
    let state = if att.local_path.is_some() {
        ""
    } else {
        " (not downloaded)"
    };
    format!("▣ {name} {size}{state}")
}

/// The color of the cards, also in a tile without its picture.
fn card_style() -> Style {
    Style::default().fg(Color::Magenta)
}

/// Audio with a known length is a voice message: the length says more than a file name. Our
/// own recording before its echo has no length yet, but its file lies in `voice_dir`.
fn card_name(att: &Attachment, from_me: bool, voice_dir: &Path) -> String {
    match att.duration_ms {
        Some(ms) if att.mime.starts_with("audio/") => {
            format!(
                "voice message {}",
                media_length(u64::from(ms) / 1000, LengthStyle::Minutes)
            )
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

/// Reactions as "emoji name" chunks packed into lines no wider than `width`, so a narrow
/// terminal cuts nothing off.
pub(super) fn reaction_lines(m: &Message, width: u16) -> Vec<String> {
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
fn header_line(m: &Message, zone: &TimeZone, selected: bool) -> Line<'static> {
    let when = Span::styled(fmt_when(m.ts, zone), dim());
    let mut header: Vec<Span<'_>> = Vec::new();
    if m.from_me {
        let (mark, style) = match &m.delivery {
            Delivery::Pending => ("○", dim()),
            Delivery::Sent => ("✓", dim()),
            Delivery::Delivered => ("✓✓", dim()),
            Delivery::Read => ("✓✓", Style::default().fg(Color::Blue)),
            Delivery::Failed(_) => ("✗ failed", alert()),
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
    if !selected {
        return Line::from(header);
    }
    // A span color wins over the line style. A green name or a dim time on the gray ground is
    // unreadable, so each span takes the dark text of the selection and keeps its weight.
    let dark = selection().fg.unwrap_or(Color::Black);
    for span in &mut header {
        span.style = span.style.fg(dark);
    }
    Line::from(header).style(selection())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows of a more tile of `width`×`height` cells with `count` pictures behind it.
    fn more_tile(count: usize, width: u16, height: u16) -> Vec<String> {
        let buffer = crate::tui::frame::buffer::drawn(width, height, |f| {
            draw_more_count(f, count, Rect::new(0, 0, width, height).into());
        });
        crate::tui::frame::buffer::rows(&buffer)
    }

    #[test]
    fn the_more_tile_centers_its_text_and_drops_the_word_when_narrow() {
        assert_eq!(
            more_tile(15, 12, 5),
            [
                "            ",
                "            ",
                "  +15 more  ",
                "            ",
                "            "
            ]
        );
        assert_eq!(
            more_tile(15, 6, 3),
            ["      ", "  +15 ", "      "],
            "a narrow tile drops the word"
        );
        assert_eq!(more_text(2, 1), "+2");
    }

    #[test]
    fn a_cut_names_the_rows_above_and_the_rows_on_screen() {
        let rect = Rect::new(0, 10, 40, 6);
        let picture = Picture {
            att: 0,
            x: 4,
            y: 0,
            cols: 8,
            rows: 5,
            shows: Shows::Fitted,
        };
        let cut = |top: i64| cut_of(&picture, top, rect);

        // Cut at the top: 2 rows out above, the 3 lower rows show at the top of `rect`.
        let top = cut(8).unwrap();
        assert_eq!(top.shown, Rect::new(4, 10, 8, 3));
        assert_eq!((top.rows, top.above), (5, 2));

        // Cut at the bottom: the 3 upper rows show, 2 rows end below `rect`.
        let bottom = cut(13).unwrap();
        assert_eq!(bottom.shown, Rect::new(4, 13, 8, 3));
        assert_eq!((bottom.rows, bottom.above), (5, 0));

        assert_eq!(cut(11).unwrap().shown.height, 5, "a whole picture");
        assert_eq!(cut(5), None, "off screen above");
        assert_eq!(cut(16), None, "off screen below");
    }
}
