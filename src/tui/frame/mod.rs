//! The screen frame: the split into a list pane and a main pane, the lines between them, the
//! dim of the pane without the focus, the list entry of two rows, the header, the status bar,
//! the help box, the wait for the next minute of the clock, and the text helpers that they
//! share. The frame knows no data of the app. The caller fills plain view structs and places
//! the pictures through the `Pictures` trait.
//!
//! Two projects share this module. Change it only in the master copy, then run the sync.

mod bar;
mod clock;
mod entry;
mod header;
mod help;
mod lines;
mod pictures;
mod split;
mod style;
mod text;

#[cfg(test)]
mod tests;

pub(crate) use bar::{BarText, BarView, ModeView, SEPARATOR, draw_bar};
pub(crate) use clock::until_next_minute;
#[cfg(test)]
pub(crate) use entry::square_columns;
pub(crate) use entry::{ENTRY_ROWS, EntryView, draw_entry};
pub(crate) use header::{HEADER_ROWS, draw_header};
#[cfg(test)]
pub(crate) use help::column_rows;
pub(crate) use help::{COLUMN_GAP, HelpView, Section, draw_help, help_box};
pub(crate) use lines::{dim_pane, divider};
pub(crate) use pictures::{Pictures, Shade};
pub(crate) use split::split;
pub(crate) use style::{dim, pill, secondary, selection, unfocused_selection};
pub(crate) use text::{display_width, spans_width, spread, truncate_width};
