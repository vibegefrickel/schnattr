//! The tests of the frame: plain asserts on the text helpers and on a `TestBackend` buffer.

mod clock;
mod help;
mod kitty;
mod layout;
mod text;
mod widgets;

use ratatui::{Frame, Terminal, backend::TestBackend, buffer::Buffer, layout::Rect};
use ratatui_image::FontSize;

use super::{Pictures, Shade};

/// A picture engine that keeps a log of its calls. It has a picture of `size` cells, or none.
#[derive(Default)]
struct FakePictures {
    size: Option<(u16, u16)>,
    /// `place` returns `false` for the dimmed form, as a picture whose dark form is not ready.
    no_dimmed_form: bool,
    placed: Vec<(&'static str, Shade, Rect)>,
    /// The pixels of one cell. Without it, a cell of 8 x 16, which makes a box of 2 rows 4
    /// columns wide.
    font: Option<FontSize>,
    /// The terminal shows no pictures.
    no_pictures: bool,
}

impl Pictures for FakePictures {
    fn size(&mut self, _shade: Shade, columns: u16, rows: u16) -> Option<(u16, u16)> {
        self.size
            .map(|(width, height)| (width.min(columns), height.min(rows)))
    }

    fn place(&mut self, shade: Shade, cells: Rect) -> bool {
        if self.no_dimmed_form && shade == Shade::Dimmed {
            return false;
        }
        self.placed.push(("picture", shade, cells));
        true
    }

    fn stand_in_size(&mut self, _shade: Shade, columns: u16, rows: u16) -> Option<(u16, u16)> {
        Some((columns.min(4), rows.min(2)))
    }

    fn place_stand_in(&mut self, shade: Shade, cells: Rect) {
        self.placed.push(("stand-in", shade, cells));
    }

    fn font_size(&self) -> FontSize {
        self.font.unwrap_or(FontSize {
            width: 8,
            height: 16,
        })
    }

    fn shows_pictures(&self) -> bool {
        !self.no_pictures
    }
}

/// The buffer after `draw` ran on a terminal of `width` x `height`.
fn drawn(width: u16, height: u16, draw: impl FnOnce(&mut Frame<'_>)) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(draw).unwrap();
    terminal.backend().buffer().clone()
}

/// The text of row `y` of `buffer`.
fn row(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect()
}
