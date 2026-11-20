//! The terminal backend: crossterm, with the trailing cells of wide characters written before
//! the character instead of after it.
//!
//! ratatui 0.30 (ratatui-core 0.1.2, ratatui-crossterm 0.1.2) writes the trailing cell of a
//! VS16 emoji (`❤️`) after it without a cursor move. A terminal that draws the emoji two cells
//! wide then smears the rest of the row. See AGENTS.md, Gotchas, TUI, "Wide emoji".
//!
//! When `crossterm_alone_shifts_the_cells_after_a_heart_that_replaces_text` fails after a
//! ratatui update, delete this module and build the terminal with `ratatui::init` again.

use ratatui::{
    backend::{Backend, ClearType, WindowSize},
    buffer::{Cell, CellWidth as _},
    layout::{Position, Size},
};

/// A backend that writes the trailing cells of a wide character first, then the character. A
/// terminal that draws it wide covers them. A terminal that draws it narrow keeps the blanks.
/// The cell after it always gets its own cursor move.
pub(super) struct WideCells<B>(pub B);

impl<B: Backend> Backend for WideCells<B> {
    type Error = B::Error;

    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let mut cells: Vec<_> = content.collect();
        trailing_first(&mut cells);
        self.0.draw(cells.into_iter())
    }

    fn append_lines(&mut self, n: u16) -> Result<(), Self::Error> {
        self.0.append_lines(n)
    }

    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.0.hide_cursor()
    }

    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.0.show_cursor()
    }

    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        self.0.get_cursor_position()
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), Self::Error> {
        self.0.set_cursor_position(position)
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        self.0.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
        self.0.clear_region(clear_type)
    }

    fn size(&self) -> Result<Size, Self::Error> {
        self.0.size()
    }

    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        self.0.window_size()
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        self.0.flush()
    }
}

/// Move the trailing cells that follow a wide cell in `cells` in front of it. Then nothing
/// goes where the cursor of the terminal after the wide cell is uncertain.
fn trailing_first(cells: &mut [(u16, u16, &Cell)]) {
    let mut i = 0;
    while i < cells.len() {
        let (x, y, cell) = cells[i];
        let end = x.saturating_add(cell.cell_width());
        let trailing = cells[i + 1..]
            .iter()
            .take_while(|&&(tx, ty, _)| ty == y && tx > x && tx < end)
            .count();
        cells[i..=i + trailing].rotate_left(1);
        i += trailing + 1;
    }
}

/// The output of the picture engine. It writes the Kitty commands of a frame right after
/// ratatui wrote the cells of the frame, through the same writer.
pub(super) trait PictureOutput {
    /// Writes the bytes of the picture engine and flushes them.
    fn write_pictures(&mut self, bytes: &[u8]) -> std::io::Result<()>;
}

impl<W: std::io::Write> PictureOutput for WideCells<ratatui::backend::CrosstermBackend<W>> {
    fn write_pictures(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        if bytes.is_empty() {
            return Ok(());
        }
        self.0.write_all(bytes)?;
        Write::flush(&mut self.0)
    }
}

/// The tests draw cells only: a test terminal shows no pictures.
#[cfg(test)]
impl PictureOutput for ratatui::backend::TestBackend {
    fn write_pictures(&mut self, _bytes: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{
        Terminal,
        backend::{CrosstermBackend, TestBackend},
        buffer::Buffer,
        layout::Rect,
    };
    use unicode_segmentation::UnicodeSegmentation as _;
    use unicode_width::UnicodeWidthStr as _;

    use super::*;
    use crate::{
        ipc::{AccountPush, Push, Pushed},
        model::{Account, ConnState, ConvKind, Conversation, Network, Reaction, fixtures},
        tui::{App, events::handle_push, ui},
    };

    /// A terminal as Kitty and Ghostty behave. A grapheme takes its unicode width (`❤️`
    /// is two cells), and the cursor moves past it. A write into half of a wide character
    /// blanks all of it. It reads cursor moves (`CSI row;col H`) and ignores other sequences.
    struct Screen {
        rows: Vec<Vec<String>>,
        cursor: (usize, usize),
    }

    impl Screen {
        fn new(width: u16, height: u16) -> Self {
            Self {
                rows: vec![vec![" ".to_owned(); width.into()]; height.into()],
                cursor: (0, 0),
            }
        }

        fn feed(&mut self, bytes: &[u8]) {
            let text = std::str::from_utf8(bytes).unwrap();
            for (i, chunk) in text.split('\x1b').enumerate() {
                let printable = if i == 0 {
                    chunk
                } else {
                    let sequence = chunk.strip_prefix('[').unwrap();
                    let end = sequence.find(|c: char| ('@'..='~').contains(&c)).unwrap();
                    let (parameters, rest) = sequence.split_at(end);
                    let mut rest = rest.chars();
                    if rest.next() == Some('H') {
                        let (row, col) = parameters.split_once(';').unwrap();
                        self.cursor = (
                            col.parse::<usize>().unwrap() - 1,
                            row.parse::<usize>().unwrap() - 1,
                        );
                    }
                    rest.as_str()
                };
                for grapheme in printable.graphemes(true) {
                    self.print(grapheme);
                }
            }
        }

        fn print(&mut self, grapheme: &str) {
            let width = grapheme.width().max(1);
            let (x, y) = self.cursor;
            let row = &mut self.rows[y];
            for col in x..(x + width).min(row.len()) {
                self.blank_wide_at(col);
            }
            let row = &mut self.rows[y];
            if x < row.len() {
                row[x] = grapheme.to_owned();
                for cell in row.iter_mut().take(x + width).skip(x + 1) {
                    cell.clear();
                }
            }
            self.cursor.0 = x + width;
        }

        /// The wide character that covers column `col` of the row of the cursor, blanked.
        fn blank_wide_at(&mut self, col: usize) {
            let row = &mut self.rows[self.cursor.1];
            let mut head = col;
            while head > 0 && row[head].is_empty() {
                head -= 1;
            }
            let mut end = head + 1;
            while end < row.len() && row[end].is_empty() {
                end += 1;
            }
            if end - head > 1 || head != col {
                for cell in &mut row[head..end] {
                    " ".clone_into(cell);
                }
            }
        }

        fn text(&self) -> Vec<String> {
            self.rows.iter().map(|row| row.concat()).collect()
        }
    }

    /// The rows of `buffer` as a terminal shows them: a wide cell hides the cells that it covers.
    fn text_of(buffer: &Buffer) -> Vec<String> {
        (0..buffer.area.height)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < buffer.area.width {
                    let cell = &buffer[(x, y)];
                    row.push_str(cell.symbol());
                    x += cell.cell_width().max(1);
                }
                row
            })
            .collect()
    }

    /// What the terminal shows after the test draws `frames` one after the other, as
    /// `Terminal::draw` does it. Each frame is the diff to the one before.
    fn shown(frames: &[Buffer], wide_cells: bool) -> Vec<String> {
        let area = frames[0].area;
        let mut screen = Screen::new(area.width, area.height);
        let mut before = Buffer::empty(area);
        for frame in frames {
            let mut bytes = Vec::new();
            let mut crossterm = CrosstermBackend::new(&mut bytes);
            let diff = before.diff(frame).into_iter();
            if wide_cells {
                WideCells(crossterm).draw(diff).unwrap();
            } else {
                crossterm.draw(diff).unwrap();
            }
            screen.feed(&bytes);
            before = frame.clone();
        }
        screen.text()
    }

    fn line(text: &str) -> Buffer {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 12, 1));
        buffer.set_string(0, 0, text, ratatui::style::Style::default());
        buffer
    }

    #[test]
    fn crossterm_alone_shifts_the_cells_after_a_heart_that_replaces_text() {
        let frames = [line("Alice  12:03"), line("❤️ me")];
        // When ratatui fixes its diff, this fails. Then delete `WideCells`.
        assert_ne!(shown(&frames, false), text_of(&frames[1]));
    }

    #[test]
    fn a_heart_that_replaces_text_leaves_the_row_as_drawn() {
        let frames = [line("Alice  12:03"), line("❤️ me"), line("Bob ❤️ hey")];
        assert_eq!(shown(&frames[..2], true), text_of(&frames[1]));
        assert_eq!(shown(&frames, true), text_of(&frames[2]));
    }

    #[test]
    fn wide_characters_without_a_selector_draw_as_before() {
        let frames = [line("abcdefghijkl"), line("a👍b日本c")];
        assert_eq!(shown(&frames, true), text_of(&frames[1]));
        assert_eq!(shown(&frames, false), text_of(&frames[1]));
    }

    /// Our heart on the message that the cursor is on.
    const OURS: usize = 2;

    /// A Telegram group of many short messages with hearts, scrolled to the top. Message
    /// `OURS` carries our own heart only. When we take it back, its reaction line goes, and the
    /// rows below it move up by one.
    fn group_with_hearts() -> (tempfile::TempDir, App) {
        let (dir, mut app) = crate::tui::tests::fixture();
        app.accounts = vec![Account {
            id: "telegram".into(),
            network: Network::Telegram,
            label: "telegram".into(),
            state: ConnState::Connected,
        }];
        let conv = "telegram:g1";
        app.convs = vec![Conversation::new(
            conv.parse().unwrap(),
            Network::Telegram,
            ConvKind::Group,
            "Friends",
        )];
        app.open = Some(conv.parse().unwrap());
        let heart = |sender: &str, ts| Reaction {
            emoji: "❤".into(),
            sender: sender.into(),
            sender_id: sender.into(),
            ts,
        };
        app.timeline.messages = (0..12)
            .map(|i| {
                let ts = 1_700_000_000_000 + i * 60_000;
                let mut m = fixtures::message(&format!("m{i}"), conv, ts, false, "see you later");
                m.reactions.push(heart("Bob", ts));
                m
            })
            .collect();
        app.timeline.messages[OURS].reactions = vec![heart(crate::model::ME, 1)];
        app.timeline.cursor = OURS;
        app.timeline.top_line = Some(0);
        (dir, app)
    }

    fn frame(app: &mut App) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| ui::draw(f, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    #[test]
    fn taking_our_heart_back_redraws_the_timeline_as_drawn() {
        let (_dir, mut app) = group_with_hearts();
        let before = frame(&mut app);
        let mut m = app.timeline.messages[OURS].clone();
        m.reactions.retain(|r| r.sender_id != crate::model::ME);
        handle_push(
            &mut app,
            Pushed::Account(AccountPush {
                account: "telegram".into(),
                push: Push::Message(m),
            }),
        );
        let after = frame(&mut app);
        let frames = [before, after];
        assert_ne!(
            text_of(&frames[0]),
            text_of(&frames[1]),
            "the rows moved by one"
        );
        assert_ne!(
            shown(&frames, false),
            text_of(&frames[1]),
            "crossterm alone smears the hearts"
        );
        assert_eq!(shown(&frames, true), text_of(&frames[1]));
    }

    #[test]
    fn the_wrapper_forwards_every_call_to_the_inner_backend() {
        let mut backend = WideCells(TestBackend::new(6, 3));
        assert_eq!(backend.size().unwrap(), Size::new(6, 3));
        assert_eq!(backend.window_size().unwrap().columns_rows, Size::new(6, 3));
        backend.set_cursor_position(Position::new(2, 1)).unwrap();
        assert_eq!(backend.get_cursor_position().unwrap(), Position::new(2, 1));
        backend.hide_cursor().unwrap();
        backend.show_cursor().unwrap();
        backend.flush().unwrap();

        let cell = Cell::new("x");
        backend.draw(std::iter::once((0, 0, &cell))).unwrap();
        backend
            .0
            .assert_buffer_lines(["x     ", "      ", "      "]);
        backend.clear_region(ClearType::All).unwrap();
        backend
            .0
            .assert_buffer_lines(["      ", "      ", "      "]);
        backend.draw(std::iter::once((1, 1, &cell))).unwrap();
        backend.clear().unwrap();
        backend
            .0
            .assert_buffer_lines(["      ", "      ", "      "]);
        backend.draw(std::iter::once((0, 2, &cell))).unwrap();
        backend.set_cursor_position(Position::new(0, 2)).unwrap();
        backend.append_lines(1).unwrap();
        backend
            .0
            .assert_buffer_lines(["      ", "x     ", "      "]);
    }
}
