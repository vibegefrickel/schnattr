//! The split, the divider and the dim of the pane without the focus.

use ratatui::{
    layout::Rect,
    style::{Color, Modifier},
};

use super::super::{
    dim_pane, divider,
    split::{Split, list_width},
};
use super::{drawn, row};

#[test]
fn the_list_takes_three_tenths_and_yields_to_the_main_pane_on_narrow_terminals() {
    for (total, list) in [
        (u16::MAX, 19_660),
        (220, 66),
        (160, 48),
        (120, 36),
        (100, 36),
        (80, 36),
        (72, 36),
        (60, 30),
        (50, 25),
        (40, 20),
        (20, 10),
        (1, 0),
    ] {
        assert_eq!(list_width(total), list, "{total} columns");
        assert!(list <= total - list, "never wider than the main pane");
    }
}

#[test]
fn the_list_sits_beside_from_60_columns_and_above_below_them() {
    let (list, split, main) = super::super::split(Rect::new(0, 0, 100, 30), true);
    assert_eq!(list, Rect::new(0, 0, 36, 30));
    assert_eq!(split, Split::Beside(Rect::new(36, 0, 1, 30)));
    assert_eq!(main, Rect::new(37, 0, 63, 30));
    let (list, split, main) = super::super::split(Rect::new(0, 0, 59, 30), true);
    assert_eq!(list, Rect::new(0, 0, 59, 10));
    assert_eq!(split, Split::Above(Rect::new(0, 10, 59, 1)));
    assert_eq!(main, Rect::new(0, 11, 59, 19));
    let area = Rect::new(0, 0, 100, 30);
    assert_eq!(
        super::super::split(area, false),
        (Rect::default(), Split::Hidden, area)
    );
}

#[test]
fn the_divider_is_one_dark_gray_line_and_the_pane_without_the_focus_is_dim() {
    let buffer = drawn(5, 3, |frame| {
        divider(frame.buffer_mut(), Split::Beside(Rect::new(2, 0, 1, 3)));
        dim_pane(frame.buffer_mut(), Some(Rect::new(3, 0, 2, 3)));
    });
    for y in 0..3 {
        assert_eq!(row(&buffer, y), "  │  ");
        assert_eq!(buffer[(2, y)].fg, Color::DarkGray);
        assert!(buffer[(4, y)].modifier.contains(Modifier::DIM));
        assert!(!buffer[(0, y)].modifier.contains(Modifier::DIM));
    }
    let hidden = drawn(5, 1, |frame| {
        divider(frame.buffer_mut(), Split::Hidden);
        dim_pane(frame.buffer_mut(), None);
    });
    assert_eq!(row(&hidden, 0), "     ");
    assert!(!hidden[(0, 0)].modifier.contains(Modifier::DIM));
}
