//! The help overlay: the keys (`?`) or the commands (`:help`).

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::tui::{
    app::HelpPage,
    command::COMMANDS,
    frame::{self, COLUMN_GAP, DIALOG_FRAME_COLUMNS, DIALOG_FRAME_ROWS, HelpView, Section},
};

/// Two columns of sections, each at most 20 rows: the whole help fits an 80x26 terminal.
const COLUMNS: [&[Section<'static>]; 2] = [
    &[
        (
            "Move",
            &[
                ("j k g G", "down, up, first, last"),
                ("ctrl+d u", "page down / up"),
                ("tab ctrl+b", "switch / hide the list"),
                ("H L", "previous / next tab"),
                ("u", "next unread chat"),
                ("esc", "back"),
                ("mouse", "click to pick, scroll"),
            ],
        ),
        (
            "Chats",
            &[
                ("enter l", "open the chat"),
                ("i", "open and write"),
                (":", "command line"),
                (":help", "delete block mute pin"),
                ("q ctrl+c", "quit"),
            ],
        ),
        (
            "Search and find",
            &[
                ("/", "search this tab or chat"),
                ("f", "find a chat by name"),
                ("↑ ↓ enter", "pick and open"),
            ],
        ),
    ],
    &[
        (
            "Messages",
            &[
                ("i r", "write / reply"),
                ("a ctrl+a", "attach a file"),
                ("m", "record a voice message"),
                ("o l enter", "open attachment or link"),
                ("S", "save files to Downloads"),
                ("y", "copy the text"),
                ("x", "react: 1–6 or an emoji"),
                ("v", "vote on a poll"),
                ("e", "edit own message"),
                ("s", "resend a failed message"),
            ],
        ),
        (
            "Write",
            &[
                ("enter", "send"),
                ("⇧/⌥+enter", "new line"),
                ("ctrl+u w", "clear line, delete word"),
                ("tab ctrl+g", "complete path / editor"),
            ],
        ),
        ("Layout", &[("B", "minimal / maximal boxes")]),
    ],
];
/// Columns of the key, then of the description.
const KEY_WIDTH: u16 = 11;
const TEXT_WIDTH: u16 = 23;
// Both columns, the gap, the padding and the border fit the room that the box margin leaves at
// 80 columns.
const _: () = assert!(2 * (KEY_WIDTH + TEXT_WIDTH) + COLUMN_GAP + DIALOG_FRAME_COLUMNS <= 80 - 4);

/// The column of the explanations on the commands page.
pub(crate) const COMMAND_TEXT_WIDTH: usize = 58;
/// The column of the command names on the commands page.
const NAME_WIDTH: usize = 11;

pub(super) fn draw(f: &mut Frame<'_>, page: HelpPage) {
    let area = f.area();
    if area.width < 10 || area.height < 4 {
        return;
    }
    match page {
        HelpPage::Keys => draw_keys(f, area),
        HelpPage::Commands => draw_commands(f, area),
    }
}

/// `:help`: every command with what it does, then how `!` and the question work.
fn draw_commands(f: &mut Frame<'_>, area: Rect) {
    let name = Style::default().add_modifier(Modifier::BOLD);
    let mut lines: Vec<Line<'static>> = COMMANDS
        .iter()
        .map(|(n, command)| {
            Line::from(vec![
                Span::styled(format!("{:<NAME_WIDTH$}", format!(":{n}")), name),
                Span::raw(command.about()),
            ])
        })
        .collect();
    lines.extend([
        Line::default(),
        Line::raw(":delete, :block and :logout ask first. Press y to confirm."),
        Line::raw("Any other key cancels."),
        Line::raw("With ! (:delete!, :block!, :logout!), they run at once."),
        Line::raw("tab completes a name, esc closes the command line."),
    ]);
    let width = u16::try_from(NAME_WIDTH + COMMAND_TEXT_WIDTH)
        .unwrap_or(u16::MAX)
        .saturating_add(DIALOG_FRAME_COLUMNS);
    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(DIALOG_FRAME_ROWS);
    let inner = frame::dialog_box(
        f,
        area,
        "schnattr commands",
        (width, height),
        Some("any key closes"),
    );
    f.render_widget(Paragraph::new(lines), inner);
}

/// `?`: the keys in two columns of sections.
fn draw_keys(f: &mut Frame<'_>, area: Rect) {
    let view = HelpView {
        title: "schnattr keys",
        columns: COLUMNS,
        key_width: KEY_WIDTH,
        text_width: TEXT_WIDTH,
    };
    frame::draw_help(f, area, &view);
}

#[cfg(test)]
mod tests {
    use unicode_width::UnicodeWidthStr as _;

    use super::{COLUMNS, KEY_WIDTH, TEXT_WIDTH};
    use crate::tui::frame::column_rows;

    /// The widths are fixed, so the code cuts a longer key or description without a sign.
    #[test]
    fn every_entry_fits_its_column_and_the_box_fits_80x26() {
        for (title, keys) in COLUMNS.iter().flat_map(|c| c.iter()) {
            assert!(
                title.width() <= usize::from(KEY_WIDTH + TEXT_WIDTH),
                "{title}"
            );
            for (key, text) in *keys {
                assert!(key.width() < usize::from(KEY_WIDTH), "{key}");
                assert!(text.width() <= usize::from(TEXT_WIDTH), "{text}");
            }
        }
        // The margin, the border and the padding take 2 rows each.
        assert!(COLUMNS.iter().all(|c| column_rows(c) <= 26 - 6));
    }
}
