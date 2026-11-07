//! The second row of one chat, which the list and the chat header share. At the left, it has
//! the network and the age of the newest activity (`󰭹  4 days ago`). At the right edge, it has
//! the markers.

use ratatui::{
    style::Style,
    text::{Line, Span},
};

use super::{
    draft_marker, muted_marker, network_color, network_label, pinned_marker, unlisted_marker,
};
use crate::{
    config::Icons,
    model::Conversation,
    tui::format::{age, display_width, truncate_width},
};

/// The second row of a chat, before it is placed: one builder, so the list and the header can
/// never differ.
pub(super) struct SecondRow {
    /// The network and the age, which give way first in a narrow row.
    pub(super) left: Vec<Span<'static>>,
    /// The markers for the right edge with one column of padding. If the chat carries none, the
    /// text is empty.
    pub(super) icons: Vec<Span<'static>>,
}

impl SecondRow {
    /// The texts of the second row of `c` in `style`. Unless `plain` is set, the network glyph
    /// keeps its color. On the gray ground of the selected row, a colored glyph is a colored
    /// block.
    pub(super) fn of(
        icons: Icons,
        c: &Conversation,
        now: time::OffsetDateTime,
        style: Style,
        plain: bool,
    ) -> Self {
        let network = network_label(icons, c.network).trim().to_owned();
        let network_style = if plain {
            style
        } else {
            style.fg(network_color(c.network))
        };
        let left = vec![
            Span::styled(network, network_style),
            Span::styled(format!("  {}", age(c.last_activity, now)), style),
        ];
        let shown = markers(icons, c);
        let icons = match shown.trim_start() {
            "" => Vec::new(),
            // One column of padding, so the last glyph keeps off the divider and the screen
            // edge. Terminals often draw Nerd Font glyphs wider than one cell.
            shown => vec![Span::styled(format!("{shown} "), style)],
        };
        Self { left, icons }
    }
}

/// `left` at the start and `right` at the end of a row of `width`, at least one column apart.
/// The left text gives way first, from its end, so the pill, the details and the icons stay.
pub(super) fn spread(
    left: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
    width: usize,
) -> Line<'static> {
    let right_width = spans_width(&right);
    if right_width == 0 {
        return Line::from(cut(left, width));
    }
    if right_width >= width {
        return Line::from(cut(right, width));
    }
    let mut spans = cut(left, width - right_width - 1);
    let gap = width - right_width - spans_width(&spans);
    spans.push(Span::raw(" ".repeat(gap)));
    spans.extend(right);
    Line::from(spans)
}

/// The spans that fit `room`, the first one that does not cut with `…` and the rest left out.
fn cut(spans: Vec<Span<'static>>, room: usize) -> Vec<Span<'static>> {
    let mut room = room;
    let mut kept = Vec::new();
    for span in spans {
        let width = display_width(&span.content);
        if width <= room {
            room -= width;
            kept.push(span);
            continue;
        }
        if room > 0 {
            kept.push(Span::styled(
                truncate_width(&span.content, room),
                span.style,
            ));
        }
        break;
    }
    kept
}

/// The columns that `spans` take.
pub(super) fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|span| display_width(&span.content)).sum()
}

/// What a chat carries beyond its name: draft, pinned, muted and unlisted markers, in that
/// order, each after a space.
pub(super) fn markers(icons: Icons, c: &Conversation) -> String {
    [
        (c.draft.is_some(), draft_marker(icons)),
        (c.pinned, pinned_marker(icons)),
        (c.muted, muted_marker(icons)),
        (c.unlisted, unlisted_marker(icons)),
    ]
    .into_iter()
    .filter_map(|(on, marker)| on.then_some(marker))
    .collect()
}

#[cfg(test)]
mod tests {
    use ratatui::text::{Line, Span};

    use super::spread;

    /// The text of a placed row.
    fn text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    /// Spans of plain text.
    fn plain(texts: &[&'static str]) -> Vec<Span<'static>> {
        texts.iter().map(|&text| Span::raw(text)).collect()
    }

    #[test]
    fn the_right_side_sits_at_the_edge_and_the_left_gives_way() {
        let row = |width| {
            text(&spread(
                plain(&["signal", "  4 days ago"]),
                plain(&["(draft)"]),
                width,
            ))
        };
        assert_eq!(row(32), "signal  4 days ago       (draft)");
        assert_eq!(row(20), "signal  4 d… (draft)");
        assert_eq!(row(12), "sig… (draft)");
        assert_eq!(
            row(7),
            "(draft)",
            "the icons stay when the left has no room"
        );
        assert_eq!(row(4), "(dr…", "a row narrower than the icons cuts them");
    }

    #[test]
    fn a_row_without_a_right_side_is_the_left_cut() {
        let line = spread(plain(&["via ", "signal"]), Vec::new(), 8);
        assert_eq!(text(&line), "via sig…");
    }
}
