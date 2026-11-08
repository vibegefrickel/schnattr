//! The help box: a box in the middle of the screen, with a title and the keys in columns of
//! sections.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Padding, Paragraph},
};

use super::style::dim;

/// A heading and its keys with what they do.
pub(crate) type Section = (&'static str, &'static [(&'static str, &'static str)]);

/// The columns between two columns of sections.
pub(crate) const COLUMN_GAP: u16 = 2;

/// What the help box with the keys shows, filled by the caller.
pub(crate) struct HelpView<'a> {
    /// The title in the top border.
    pub(crate) title: &'a str,
    /// The two columns of sections. A narrow screen with room for the rows shows the second
    /// below the first.
    pub(crate) columns: [&'a [Section]; 2],
    /// The cells of the key column.
    pub(crate) key_width: u16,
    /// The cells of the description column.
    pub(crate) text_width: u16,
}

/// The box of a page, centered in `area`, with its title. It returns the area inside the box.
pub(crate) fn help_box(
    frame: &mut Frame<'_>,
    area: Rect,
    title: &str,
    (width, height): (u16, u16),
) -> Rect {
    let rect = area.centered(
        Constraint::Length(width.min(area.width.saturating_sub(4))),
        Constraint::Length(height.min(area.height.saturating_sub(2))),
    );
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .padding(Padding::horizontal(1))
        .title(format!(" {title} "))
        .title_bottom(Line::styled(" any key closes ", dim()).right_aligned());
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    inner
}

/// The keys in two columns of sections, in a box in the middle of `area`. When the screen is
/// too narrow for two columns and one column fits its height, the second column goes below the
/// first. The box has no scroll, so a low screen keeps the two columns and cuts text, not keys.
pub(crate) fn draw_help(frame: &mut Frame<'_>, area: Rect, view: &HelpView<'_>) {
    // The columns, the gap, padding and border. The height is every row plus the border, so a
    // new key cannot push the last rows out unnoticed. `help_box` keeps a margin of 4 columns
    // and 2 rows.
    let column = view.key_width + view.text_width;
    let width = 2 * column + COLUMN_GAP + 4;
    let sections = view.columns.concat();
    let one_column_height = column_rows(&sections) + 2;
    if area.width < width + 4 && one_column_height <= area.height.saturating_sub(2) {
        let inner = help_box(frame, area, view.title, (column + 4, one_column_height));
        frame.render_widget(Paragraph::new(lines(&sections, view.key_width)), inner);
        return;
    }
    let width = 2 * column + COLUMN_GAP + 4;
    let height = view
        .columns
        .iter()
        .map(|sections| column_rows(sections))
        .max()
        .unwrap_or_default()
        + 2;
    let inner = help_box(frame, area, view.title, (width, height));
    let [left, _, right] = Layout::horizontal([
        Constraint::Length(column),
        Constraint::Length(COLUMN_GAP),
        Constraint::Length(column),
    ])
    .areas(inner);
    for (sections, area) in view.columns.iter().zip([left, right]) {
        frame.render_widget(Paragraph::new(lines(sections, view.key_width)), area);
    }
}

/// One column: a heading per section, a key per row, a blank row between sections.
fn lines(sections: &[Section], key_width: u16) -> Vec<Line<'static>> {
    let heading = Style::default()
        .fg(Color::Yellow)
        .add_modifier(Modifier::BOLD);
    let key = Style::default().add_modifier(Modifier::BOLD);
    let mut out = Vec::new();
    for (index, (title, keys)) in sections.iter().enumerate() {
        if index > 0 {
            out.push(Line::default());
        }
        out.push(Line::styled(*title, heading));
        out.extend(keys.iter().map(|(name, text)| {
            Line::from(vec![
                Span::styled(
                    format!("{name:<width$}", width = usize::from(key_width)),
                    key,
                ),
                Span::raw(*text),
            ])
        }));
    }
    out
}

/// The rows of one column as `draw_help` draws it.
pub(crate) fn column_rows(sections: &[Section]) -> u16 {
    let keys: usize = sections.iter().map(|(_, keys)| keys.len() + 2).sum();
    u16::try_from(keys.saturating_sub(1)).unwrap_or(u16::MAX)
}
