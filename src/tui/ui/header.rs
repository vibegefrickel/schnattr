//! The chat area: header (picture, title, member count, state) above the timeline.

use std::path::PathBuf;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use super::{dim, group_marker, network_color, sidebar, timeline};
use crate::{
    config::Icons,
    model::{ConvKind, Conversation},
    tui::{
        App,
        images::{ImageCache, avatar_key, stand_in_key},
    },
};

/// Chat header rows: four, with the picture or its stand-in at the left; one when the chat
/// area is too narrow for both.
const HEADER_ROWS: u16 = 4;
/// The widest a header picture gets.
const AVATAR_MAX_COLS: u16 = 12;
/// The box of the generated stand-in: a square picture of four rows.
const STAND_IN_COLS: u16 = 8;
/// A picture is shown only with this much room beside it for the title: Kitty cannot clip,
/// so one wider than the header draws over the border and the list.
const TITLE_MIN_COLS: u16 = 10;

/// A header picture: its cache key, file and cells.
type Avatar = (String, PathBuf, u16, u16);

/// The chat header, its rule and the timeline, without a frame: the shared lines in `ui::draw`
/// frame them. Returns the row of the rule, where the divider gets its `├`.
pub fn draw_main(f: &mut Frame<'_>, app: &mut App, area: Rect) {
    let Some(below) = draw_top(f, app, area) else {
        return;
    };
    // One empty row between the last message and the status bar.
    let [timeline, _gap] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(below);
    timeline::draw(f, app, timeline);
}

/// The header and its rule, for the timeline and the search results alike. Returns the area
/// below the rule.
pub fn draw_top(f: &mut Frame<'_>, app: &mut App, area: Rect) -> Option<Rect> {
    if area.height < 3 || area.width < 8 {
        return None;
    }

    // Field by field, so the image cache can be borrowed mutably while the chat is read.
    let conv = app
        .open
        .as_ref()
        .and_then(|id| app.convs.iter().find(|c| &c.id == id));
    let room = conv.is_some() && area.width >= AVATAR_MAX_COLS + 2 + TITLE_MIN_COLS;
    let avatar = conv
        .as_ref()
        .filter(|_| room)
        .and_then(|c| header_avatar(&mut app.images, c));
    let header_h = if room { HEADER_ROWS } else { 1 };
    let [header, rule, timeline] = Layout::vertical([
        Constraint::Length(header_h),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .areas(area);

    let text_area = match &avatar {
        Some(avatar) => draw_avatar(f, &mut app.images, avatar, header),
        None => match conv.filter(|_| room) {
            Some(c) => draw_stand_in(f, &mut app.images, c, header),
            None => header,
        },
    };
    let lines = match &conv {
        Some(c) => header_lines(app.cfg.icons, c, header_h == 1),
        None => vec![Line::from(Span::styled(" no chat selected", dim()))],
    };
    f.render_widget(Paragraph::new(lines), text_area);
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "─".repeat(rule.width as usize),
            dim(),
        ))),
        rule,
    );

    Some(timeline)
}

/// The chat's picture sized for the header, once it is decoded.
fn header_avatar(images: &mut ImageCache, c: &Conversation) -> Option<Avatar> {
    let path = c.avatar.clone()?;
    let key = avatar_key(&c.id);
    let (cols, rows) = images.size_for_path(&key, &path, AVATAR_MAX_COLS, HEADER_ROWS)?;
    Some((key, path, cols, rows))
}

/// The picture at the header's left; returns the rest of the header, for the text.
fn draw_avatar(
    f: &mut Frame<'_>,
    images: &mut ImageCache,
    (key, path, cols, rows): &Avatar,
    header: Rect,
) -> Rect {
    images.render_path(
        f,
        key,
        path,
        Rect::new(header.x + 1, header.y, *cols, *rows),
    );
    let used = cols + 2;
    Rect::new(
        header.x + used,
        header.y,
        header.width.saturating_sub(used),
        header.height,
    )
}

/// The generated picture where the real one would be, centered in its box; returns the rest
/// of the header, for the text.
fn draw_stand_in(
    f: &mut Frame<'_>,
    images: &mut ImageCache,
    c: &Conversation,
    header: Rect,
) -> Rect {
    let group = c.kind == ConvKind::Group;
    let key = stand_in_key(group, &c.title);
    let area = Rect::new(header.x + 1, header.y, STAND_IN_COLS, header.height);
    if let Some((cols, rows)) =
        images.size_for_stand_in(&key, group, &c.title, area.width, area.height)
    {
        images.render_stand_in(f, &key, sidebar::centered(area, cols, rows));
    }
    let used = STAND_IN_COLS + 2;
    Rect::new(
        header.x + used,
        header.y,
        header.width.saturating_sub(used),
        header.height,
    )
}

/// Title and details on one line, or the details below the title beside a picture.
fn header_lines(icons: Icons, c: &Conversation, one_line: bool) -> Vec<Line<'static>> {
    let details = details(c);
    let title = title_line(icons, c);
    if one_line {
        let mut spans = title.spans;
        if !details.is_empty() {
            spans.push(separator());
            spans.extend(details);
        }
        vec![Line::from(spans)]
    } else {
        let mut details_line = vec![Span::raw(" ")];
        details_line.extend(details);
        vec![title, Line::from(details_line)]
    }
}

/// The member count of a group, whether the chat is read-only and whether the network still
/// lists it.
fn details(c: &Conversation) -> Vec<Span<'static>> {
    let count = c
        .participants_count
        .map_or(c.participants.len(), |n| n as usize);
    let mut details = Vec::new();
    if c.kind == ConvKind::Group && count > 0 {
        push_detail(
            &mut details,
            Span::styled(format!("{count} participants"), dim()),
        );
    }
    if !c.can_send {
        push_detail(
            &mut details,
            Span::styled("read-only", Style::default().fg(Color::Red)),
        );
    }
    if c.unlisted {
        push_detail(
            &mut details,
            Span::styled(
                format!("not on {} any more", c.network.title()),
                Style::default().fg(Color::Red),
            ),
        );
    }
    details
}

/// Same shape as the sidebar entry: network marker, group marker, title.
fn title_line(icons: Icons, c: &Conversation) -> Line<'static> {
    let marker = if icons == Icons::Nerd {
        c.network.icon()
    } else {
        c.network.name()
    };
    let group = if c.kind == ConvKind::Group {
        group_marker(icons)
    } else {
        ""
    };
    Line::from(vec![
        Span::styled(
            format!(" {marker} "),
            Style::default().fg(network_color(c.network)),
        ),
        Span::raw(group),
        Span::styled(
            c.title.clone(),
            Style::default().add_modifier(Modifier::BOLD),
        ),
    ])
}

fn separator() -> Span<'static> {
    Span::styled("  ·  ", dim())
}

/// Details are separated by a dot; the first one stands alone.
fn push_detail<'a>(details: &mut Vec<Span<'a>>, span: Span<'a>) {
    if !details.is_empty() {
        details.push(separator());
    }
    details.push(span);
}
