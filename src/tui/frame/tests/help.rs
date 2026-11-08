//! The help box in two columns, and in one column on a narrow screen with room for the rows.

use super::super::{HelpView, Section, draw_help};
use super::{drawn, row};

const LEFT: &[Section] = &[("Move", &[("j k", "down / up")])];
const RIGHT: &[Section] = &[("Write", &[("enter", "send the message")])];

/// The help with `LEFT` and `RIGHT`, with key and text columns of 6 and 18 cells.
fn view() -> HelpView<'static> {
    HelpView {
        title: "keys",
        columns: [LEFT, RIGHT],
        key_width: 6,
        text_width: 18,
    }
}

/// The two columns, the gap, padding, border and the margin of the box: below this width, the
/// help is narrow.
const TWO_COLUMNS: u16 = 2 * (6 + 18) + 2 + 4 + 4;

/// The rows of the help box on a screen of `width` x `height` cells, without the spaces at the
/// ends.
fn help_rows(width: u16, height: u16) -> Vec<String> {
    let buffer = drawn(width, height, |frame| {
        draw_help(frame, frame.area(), &view());
    });
    (0..buffer.area.height)
        .map(|y| row(&buffer, y).trim().to_owned())
        .filter(|text| !text.is_empty())
        .collect()
}

#[test]
fn a_wide_screen_gets_two_columns_and_a_narrow_screen_one() {
    let wide = help_rows(TWO_COLUMNS, 12);
    assert_eq!(
        wide[1],
        "│ Move                      Write                    │"
    );
    assert_eq!(
        wide[2],
        "│ j k   down / up           enter send the message   │"
    );
    assert_eq!(wide.len(), 4, "{wide:#?}");

    let narrow = help_rows(TWO_COLUMNS - 1, 12);
    let inside: Vec<&str> = narrow[1..narrow.len() - 1]
        .iter()
        .map(|text| text.trim_matches('│').trim())
        .collect();
    assert_eq!(
        inside,
        [
            "Move",
            "j k   down / up",
            "",
            "Write",
            "enter send the message"
        ]
    );
    assert_eq!(narrow[0].chars().count(), 6 + 18 + 4, "one column wide");
}

#[test]
fn a_narrow_screen_too_low_for_one_column_keeps_the_two() {
    // One column needs 5 rows, the border 2 and the margin 2: 9 rows.
    let rows = help_rows(TWO_COLUMNS - 1, 8);
    assert!(
        rows.iter()
            .any(|row| row.contains("Move") && row.contains("Write")),
        "{rows:#?}"
    );
    let rows = help_rows(TWO_COLUMNS - 1, 9);
    assert!(
        !rows
            .iter()
            .any(|row| row.contains("Move") && row.contains("Write")),
        "{rows:#?}"
    );
}
