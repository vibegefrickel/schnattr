//! The help overlay: the keys (`?`) or the commands (`:help`).

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Padding, Paragraph},
};

use super::dim;
use crate::tui::{app::HelpPage, command::COMMANDS};

/// A heading and its keys with what they do.
type Section = (&'static str, &'static [(&'static str, &'static str)]);

/// Two columns of sections, each at most 20 rows: the whole help fits an 80x24 terminal.
const COLUMNS: [&[Section]; 2] = [
    &[
        (
            "Move",
            &[
                ("j k g G", "down / up / first / last"),
                ("ctrl+d u", "page down / up"),
                ("tab ctrl+b", "switch / hide the list"),
                ("H L", "previous / next tab"),
                ("u", "next unread chat"),
                ("esc", "back"),
                ("mouse", "click picks, wheel moves"),
            ],
        ),
        (
            "Chats",
            &[
                ("enter l", "open the chat"),
                ("i", "open and write"),
                (":", "command line"),
                (":help", "delete, block, mute, pin"),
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
                ("y", "copy the text"),
                ("x", "react: 1–6 or an emoji"),
                ("v", "vote on a poll"),
                ("e", "edit own message"),
                ("s", "re-send a failed message"),
            ],
        ),
        (
            "Write",
            &[
                ("enter", "send"),
                ("⇧/⌥+enter", "new line"),
                ("ctrl+u w", "clear line / delete word"),
                ("tab", "complete the file path"),
            ],
        ),
    ],
];
/// Columns of the key, then of the description.
const KEY_WIDTH: u16 = 11;
const TEXT_WIDTH: u16 = 24;
const GAP: u16 = 2;
// Both columns, the gap, padding and border leave a column of margin on each side at 80 wide.
const _: () = assert!(2 * (KEY_WIDTH + TEXT_WIDTH) + GAP + 4 <= 80 - 4);

/// The column of the explanations on the commands page.
pub const COMMAND_TEXT_WIDTH: usize = 58;
/// The column of the command names on the commands page.
const NAME_WIDTH: usize = 11;

pub fn draw(f: &mut Frame<'_>, page: HelpPage) {
    let area = f.area();
    if area.width < 10 || area.height < 4 {
        return;
    }
    match page {
        HelpPage::Keys => draw_keys(f, area),
        HelpPage::Commands => draw_commands(f, area),
    }
}

/// The box of a page, centered in `area`, with its title. It returns the area inside the box.
fn page_box(f: &mut Frame<'_>, area: Rect, title: &str, (width, height): (u16, u16)) -> Rect {
    let rect = area.centered(
        Constraint::Length(width.min(area.width.saturating_sub(4))),
        Constraint::Length(height.min(area.height.saturating_sub(2))),
    );
    f.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .padding(Padding::horizontal(1))
        .title(format!(" {title} "))
        .title_bottom(Line::styled(" any key closes ", dim()).right_aligned());
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    inner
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
    let width = u16::try_from(NAME_WIDTH + COMMAND_TEXT_WIDTH).unwrap_or(u16::MAX) + 4;
    let height = u16::try_from(lines.len()).unwrap_or(u16::MAX) + 2;
    let inner = page_box(f, area, "schnattr commands", (width, height));
    f.render_widget(Paragraph::new(lines), inner);
}

/// `?`: the keys in two columns of sections.
fn draw_keys(f: &mut Frame<'_>, area: Rect) {
    // Both columns, the gap, padding and border. The height is every row plus the border, so a
    // new key cannot push the last rows out unnoticed (a test reads them at 80x24).
    let column = KEY_WIDTH + TEXT_WIDTH;
    let width = 2 * column + GAP + 4;
    let height = COLUMNS.iter().map(|c| rows(c)).max().unwrap_or_default() + 2;
    let inner = page_box(f, area, "schnattr keys", (width, height));
    let [left, _, right] = Layout::horizontal([
        Constraint::Length(column),
        Constraint::Length(GAP),
        Constraint::Length(column),
    ])
    .areas(inner);
    for (sections, area) in COLUMNS.iter().zip([left, right]) {
        f.render_widget(Paragraph::new(lines(sections)), area);
    }
}

/// One column: a heading per section, a key per row, a blank row between sections.
fn lines(sections: &[Section]) -> Vec<Line<'static>> {
    let heading = Style::default()
        .fg(Color::Yellow)
        .add_modifier(Modifier::BOLD);
    let key = Style::default().add_modifier(Modifier::BOLD);
    let mut out = Vec::new();
    for (i, (title, keys)) in sections.iter().enumerate() {
        if i > 0 {
            out.push(Line::default());
        }
        out.push(Line::styled(*title, heading));
        out.extend(keys.iter().map(|(k, text)| {
            Line::from(vec![
                Span::styled(format!("{k:<width$}", width = usize::from(KEY_WIDTH)), key),
                Span::raw(*text),
            ])
        }));
    }
    out
}

/// Rows of one column as `lines` draws it.
fn rows(sections: &[Section]) -> u16 {
    let keys: usize = sections.iter().map(|(_, keys)| keys.len() + 2).sum();
    u16::try_from(keys.saturating_sub(1)).unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests {
    use unicode_width::UnicodeWidthStr as _;

    use super::{COLUMNS, KEY_WIDTH, TEXT_WIDTH, rows};

    /// The widths are fixed, so the code cuts a longer key or description without a sign.
    #[test]
    fn every_entry_fits_its_column_and_the_box_fits_80x24() {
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
        assert!(COLUMNS.iter().all(|c| rows(c) <= 24 - 4));
    }
}
