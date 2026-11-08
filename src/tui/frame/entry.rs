//! One entry of the list: two rows, the picture at the left, the name and the pill on the
//! first row, the second row below.

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use super::{
    pictures::{Pictures, Shade, place_centered},
    style::{pill, secondary, selection, unfocused_selection},
    text::spread,
};

/// The picture of an entry: two rows high, four columns for a square one.
const PICTURE_COLUMNS: u16 = 4;
/// The rows of one entry, which are the rows of its picture.
pub(crate) const ENTRY_ROWS: u16 = 2;

/// What one entry shows, filled by the caller.
pub(crate) struct EntryView {
    /// The name on the first row, on one line.
    pub(crate) name: String,
    /// The name in the secondary style, for an entry that is out of date.
    pub(crate) faint: bool,
    /// The number in the pill at the right edge. With 0, there is no pill.
    pub(crate) count: u32,
    /// The second row: the left side gives way first, the right side stays at the edge.
    pub(crate) second_row: (Vec<Span<'static>>, Vec<Span<'static>>),
    /// The entry has the selection.
    pub(crate) selected: bool,
    /// The list pane has the focus. Without it, the pane is dimmed, and the picture shows in
    /// its dark form.
    pub(crate) focused: bool,
}

/// Draws `entry` in `area`, which is `ENTRY_ROWS` high: the picture at the left, the name with
/// the pill, and the second row.
pub(crate) fn draw_entry(
    frame: &mut Frame<'_>,
    picture: &mut dyn Pictures,
    entry: EntryView,
    area: Rect,
) {
    let picture_area = Rect::new(area.x, area.y, PICTURE_COLUMNS.min(area.width), area.height);
    let text = Rect::new(
        area.x + PICTURE_COLUMNS + 1,
        area.y,
        area.width.saturating_sub(PICTURE_COLUMNS + 1),
        area.height,
    );
    let style = if !entry.selected {
        Style::default()
    } else if entry.focused {
        selection()
    } else {
        unfocused_selection()
    };
    let width = usize::from(text.width);
    let title = title(&entry, width);
    frame.render_widget(Paragraph::new("").style(style), text);
    let shade = if entry.focused {
        Shade::Bright
    } else {
        Shade::Dimmed
    };
    place_centered(frame, picture, shade, picture_area);
    frame.render_widget(
        Paragraph::new(title).style(style),
        Rect { height: 1, ..text },
    );
    if text.height > 1 {
        let second_area = Rect {
            y: text.y + 1,
            height: 1,
            ..text
        };
        let (left, right) = entry.second_row;
        frame.render_widget(
            Paragraph::new(spread(left, right, width)).style(style),
            second_area,
        );
    }
}

/// The first row of `entry` in `width`: the name, bold while it has a count or the selection,
/// with the pill at the right edge. The name gets the cut, never the pill.
fn title(entry: &EntryView, width: usize) -> Line<'static> {
    let mut name_style = if entry.faint {
        secondary(entry.selected, entry.focused)
    } else {
        Style::default()
    };
    let mut count = Vec::new();
    if entry.count > 0 {
        count.push(Span::styled(format!(" {} ", entry.count), pill()));
    }
    // The selected name stays bold, so the open entry keeps its weight after its read.
    if entry.count > 0 || entry.selected {
        name_style = name_style.add_modifier(Modifier::BOLD);
    }
    spread(
        vec![Span::styled(entry.name.clone(), name_style)],
        count,
        width,
    )
}
