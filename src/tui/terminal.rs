//! What the terminal answers at the start: the pixel size of a cell, and whether it reads the
//! Kitty graphics protocol. The query of the picture module sends both questions in one write
//! and reads the tty itself, so it runs in raw mode before the reader of the keys starts.

use crate::tui::frame::CellSize;
use tuilibr::pictures::kitty::query::{self, query_cell_size_and_probe, window_cell_pixel_size};

/// The id of the probe. The terminal repeats it in its answer.
const PROBE_ID: &str = "i=31";
/// The Kitty query (`a=q`) of one transparent pixel as direct data. A terminal with the protocol
/// answers `OK` for the id, and stores nothing. A terminal without the protocol answers nothing,
/// and the device attributes answer of the query ends the wait.
const KITTY_PROBE: &[u8] = b"\x1b_Ga=q,i=31,s=1,v=1,f=32;AAAAAA==\x1b\\";

/// The answers of the terminal at the start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TerminalAnswers {
    /// The pixel size of one cell, so a picture box can be square.
    pub(crate) cell: CellSize,
    /// The terminal answered the Kitty probe, so it shows the pictures.
    pub(crate) kitty: bool,
    /// The answers that did not come in time and can still come as key presses.
    pub(crate) late_answers: query::LateAnswers,
}

impl TerminalAnswers {
    /// Asks the tty. Without an answer to the cell size query, the cell comes from the window
    /// size. An answer that comes late reaches the reader of the keys as key presses, and
    /// `answers::LateAnswers` drops it there.
    pub(crate) fn query() -> Self {
        let start = query_cell_size_and_probe(KITTY_PROBE, 1);
        let late_answers = start.late_answers;
        if late_answers != query::LateAnswers::default() {
            tracing::debug!(
                ?late_answers,
                "the terminal owes answers of the start queries"
            );
        }
        let kitty = start.probe.as_deref().is_some_and(kitty_answered);
        let cell = cell_size(start.cell_px.unwrap_or_else(window_cell_pixel_size));
        tracing::info!(kitty, ?cell, "the answers of the terminal");
        Self {
            cell,
            kitty,
            late_answers,
        }
    }

    /// A Kitty terminal with cells of `(width, height)` pixels, for a test without a terminal.
    #[cfg(test)]
    pub(crate) fn kitty((width, height): (u16, u16)) -> Self {
        Self {
            cell: CellSize { width, height },
            kitty: true,
            late_answers: query::LateAnswers::default(),
        }
    }

    /// A terminal without the Kitty graphics protocol, for a test without a terminal.
    #[cfg(test)]
    pub(crate) fn without_kitty() -> Self {
        Self {
            kitty: false,
            ..Self::kitty((10, 20))
        }
    }
}

/// `true` for an `OK` answer to the probe id. Any other answer, for example an error for an
/// unknown key, means that the terminal reads the protocol but not this probe, so no pictures.
fn kitty_answered(answer: &[u8]) -> bool {
    String::from_utf8_lossy(answer)
        .split("\x1b_G")
        .skip(1)
        .any(|answer| {
            answer.split_once(';').is_some_and(|(keys, status)| {
                keys.split(',').any(|key| key == PROBE_ID) && status.starts_with("OK")
            })
        })
}

/// The cell size as the frame takes it. A cell has far fewer than 65535 pixels per side.
fn cell_size((width, height): (u32, u32)) -> CellSize {
    let clamp = |pixels: u32| u16::try_from(pixels).unwrap_or(u16::MAX).max(1);
    CellSize {
        width: clamp(width),
        height: clamp(height),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_ok_for_the_probe_id_means_kitty() {
        assert!(kitty_answered(b"\x1b_Gi=31;OK\x1b\\"));
        assert!(kitty_answered(
            b"\x1b]10;rgb:ffff/ffff/ffff\x07\x1b_Gi=31,q=1;OK\x1b\\"
        ));
        assert!(!kitty_answered(b"\x1b_Gi=31;EINVAL: bad key\x1b\\"));
        assert!(!kitty_answered(b"\x1b_Gi=32;OK\x1b\\"));
        assert!(!kitty_answered(b""));
        assert!(!kitty_answered(b"\x1b[?62;c"));
    }

    #[test]
    fn the_cell_size_stays_a_positive_u16() {
        assert_eq!(
            cell_size((9, 20)),
            CellSize {
                width: 9,
                height: 20
            }
        );
        assert_eq!(
            cell_size((0, 70_000)),
            CellSize {
                width: 1,
                height: u16::MAX
            }
        );
    }
}
