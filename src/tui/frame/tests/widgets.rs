//! The list entry, the header and the status bar on a `TestBackend` buffer.

use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::Span,
};

use super::super::{
    BarText, BarView, EntryView, ModeView, Pictures, Shade, draw_bar, draw_entry, draw_header,
};
use super::{FakePictures, drawn, row};

/// An entry named `Ada` with `count`, a second row, the given selection and focus.
fn entry(count: u32, selected: bool, focused: bool) -> EntryView {
    EntryView {
        name: "Ada".to_owned(),
        faint: false,
        count,
        second_row: (vec![Span::raw("2 days")], vec![Span::raw("x ")]),
        selected,
        focused,
    }
}

#[test]
fn an_entry_has_the_picture_the_name_with_the_pill_and_the_second_row() {
    let mut pictures = FakePictures {
        size: Some((4, 2)),
        ..FakePictures::default()
    };
    let buffer = drawn(20, 2, |frame| {
        draw_entry(frame, &mut pictures, entry(3, true, true), frame.area());
    });
    assert_eq!(row(&buffer, 0), "     Ada          3 ");
    assert_eq!(row(&buffer, 1), "     2 days       x ");
    assert_eq!(
        pictures.placed,
        vec![("picture", Shade::Bright, Rect::new(0, 0, 4, 2))]
    );
    assert_eq!(buffer[(5, 0)].bg, Color::Gray, "the selection");
    assert_eq!(buffer[(5, 0)].fg, Color::Black);
    assert!(buffer[(5, 0)].modifier.contains(Modifier::BOLD));
    assert_eq!(buffer[(18, 0)].bg, Color::Yellow, "the pill");
    assert_eq!(buffer[(19, 1)].bg, Color::Gray);
}

#[test]
fn a_dimmed_entry_without_the_dark_form_shows_the_dimmed_stand_in() {
    let mut pictures = FakePictures {
        size: Some((4, 2)),
        no_dimmed_form: true,
        ..FakePictures::default()
    };
    let buffer = drawn(20, 2, |frame| {
        draw_entry(frame, &mut pictures, entry(0, false, false), frame.area());
    });
    assert_eq!(row(&buffer, 0), "     Ada            ");
    assert_eq!(
        pictures.placed,
        vec![("stand-in", Shade::Dimmed, Rect::new(0, 0, 4, 2))]
    );
    assert_eq!(buffer[(5, 0)].bg, Color::Reset, "no selection");
    assert!(!buffer[(5, 0)].modifier.contains(Modifier::BOLD));
}

#[test]
fn a_faint_name_takes_the_secondary_style() {
    let mut pictures = FakePictures::default();
    let faint = EntryView {
        faint: true,
        ..entry(0, false, true)
    };
    let buffer = drawn(20, 2, |frame| {
        draw_entry(frame, &mut pictures, faint, frame.area());
    });
    assert_eq!(buffer[(5, 0)].fg, Color::DarkGray);
}

#[test]
fn the_header_puts_the_picture_at_the_left_and_the_rule_below_four_rows() {
    let mut pictures = FakePictures {
        size: Some((6, 4)),
        ..FakePictures::default()
    };
    let mut areas = None;
    let buffer = drawn(40, 10, |frame| {
        let picture: &mut dyn Pictures = &mut pictures;
        areas = draw_header(frame, Some(picture), frame.area(), 6);
    });
    let areas = areas.unwrap();
    assert_eq!(areas.text, Rect::new(8, 0, 32, 4));
    assert!(!areas.single_row);
    assert_eq!(areas.below, Rect::new(0, 5, 40, 5));
    assert_eq!(
        pictures.placed,
        vec![("picture", Shade::Header, Rect::new(1, 0, 6, 4))]
    );
    assert_eq!(row(&buffer, 4), "─".repeat(40));
    assert_eq!(buffer[(0, 4)].fg, Color::DarkGray);
}

#[test]
fn the_header_centers_the_stand_in_in_its_box_while_there_is_no_picture() {
    let mut pictures = FakePictures::default();
    let mut areas = None;
    drawn(40, 10, |frame| {
        let picture: &mut dyn Pictures = &mut pictures;
        areas = draw_header(frame, Some(picture), frame.area(), 6);
    });
    assert_eq!(areas.unwrap().text, Rect::new(10, 0, 30, 4));
    assert_eq!(
        pictures.placed,
        vec![("stand-in", Shade::Header, Rect::new(3, 1, 4, 2))]
    );
}

#[test]
fn a_low_header_or_one_without_a_picture_has_one_row() {
    let mut pictures = FakePictures {
        size: Some((6, 4)),
        ..FakePictures::default()
    };
    let mut low = None;
    let buffer = drawn(40, 5, |frame| {
        let picture: &mut dyn Pictures = &mut pictures;
        low = draw_header(frame, Some(picture), frame.area(), 6);
    });
    let low = low.unwrap();
    assert!(low.single_row);
    assert_eq!(low.text, Rect::new(0, 0, 40, 1));
    assert_eq!(low.below, Rect::new(0, 2, 40, 3));
    assert_eq!(row(&buffer, 1), "─".repeat(40));
    assert!(pictures.placed.is_empty(), "Kitty cannot clip");
    let mut without = None;
    drawn(40, 10, |frame| {
        without = draw_header(frame, None, frame.area(), 6);
    });
    assert!(without.unwrap().single_row);
    let mut tiny = None;
    drawn(7, 10, |frame| {
        tiny = draw_header(frame, None, frame.area(), 6);
    });
    assert!(tiny.is_none(), "nothing below 8 x 3");
}

/// A bar with two parts in the left group, a hint, one group before the time and an icon.
fn bar() -> BarView {
    BarView {
        mode: ModeView {
            name: "NORMAL".to_owned(),
            short_name: "N".to_owned(),
            color: Color::Red,
        },
        left: vec![Span::raw(" a "), Span::raw(" bb ")],
        middle: vec![BarText {
            parts: vec!["enter opens".to_owned()],
            style: Style::default(),
        }],
        right: vec!["2 unread".to_owned()],
        time: "Thu 16 Nov 22:13".to_owned(),
        icons: vec![Span::raw(" x ")],
    }
}

#[test]
fn the_bar_returns_where_each_left_part_landed() {
    let mut places = Vec::new();
    let buffer = drawn(80, 1, |frame| places = draw_bar(frame, bar(), frame.area()));
    let text = row(&buffer, 0);
    assert!(text.starts_with(" NORMAL  a  bb "), "{text}");
    assert!(text.contains(" enter opens "), "{text}");
    assert!(text.ends_with(" 2 unread  Thu 16 Nov 22:13  x "), "{text}");
    assert_eq!(places, vec![Rect::new(8, 0, 3, 1), Rect::new(11, 0, 4, 1)]);
    assert_eq!(buffer[(1, 0)].fg, Color::Red, "the mode block");
    assert!(buffer[(1, 0)].modifier.contains(Modifier::REVERSED));
    assert_eq!(buffer[(20, 0)].bg, Color::Black, "the ground of the bar");
}

#[test]
fn on_a_narrow_bar_the_left_group_gives_way_to_the_time_and_the_icons() {
    let mut places = Vec::new();
    let buffer = drawn(30, 1, |frame| places = draw_bar(frame, bar(), frame.area()));
    assert_eq!(row(&buffer, 0), " N  a  …  Thu 16 Nov 22:13  x ");
    assert_eq!(places, vec![Rect::new(3, 0, 3, 1)]);
}
