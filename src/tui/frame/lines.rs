//! The lines between the panes and under the header, and the dim of the pane without the focus.

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
};

use super::{split::Split, style::dim};

/// The one line between the list and the main pane: vertical beside it, horizontal above it,
/// down to the status bar, with no joints. With the list hidden, there is none.
pub(crate) fn divider(buffer: &mut Buffer, split: Split) {
    match split {
        Split::Hidden => {}
        Split::Beside(divider) => fill(buffer, divider, "│"),
        Split::Above(line) => fill(buffer, line, "─"),
    }
}

/// The line under a header, across its `row`. It stops at the divider.
pub(crate) fn rule(buffer: &mut Buffer, row: Rect) {
    fill(buffer, row, "─");
}

/// Each cell of `area` gets `symbol` in the dim style.
fn fill(buffer: &mut Buffer, area: Rect, symbol: &str) {
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buffer.cell_mut((x, y)) {
                cell.set_symbol(symbol).set_style(dim());
            }
        }
    }
}

/// The pane without the focus is faint. With the list hidden, there is one pane, and `pane` is
/// `None`. The cells cannot dim a picture, because the terminal draws it over them. So the list
/// draws the dimmed form of its pictures itself (`Shade::Dimmed`).
pub(crate) fn dim_pane(buffer: &mut Buffer, pane: Option<Rect>) {
    let Some(pane) = pane else {
        return;
    };
    let faint = Style::default().add_modifier(Modifier::DIM);
    for y in pane.top()..pane.bottom() {
        for x in pane.left()..pane.right() {
            if let Some(cell) = buffer.cell_mut((x, y)) {
                cell.set_style(faint);
            }
        }
    }
}
