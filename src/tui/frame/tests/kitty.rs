//! The picture engine: the bytes of a send, a place, the diff, the deletes, the resend after a
//! clear, the budget, the pixel format and the synchronized update.

use ratatui::layout::Rect;

use super::super::kitty::{Pixels, Placements, Screen};

const RGB: [u8; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
const BEGIN: &str = "\x1b[?2026h\x1b7";
const END: &str = "\x1b8\x1b[?2026l";

/// The bytes of one update with the RGB picture of 2 x 2 pixels for each id.
fn update(screen: &mut Screen, wanted: &[(u32, Rect)], deleted: &[u32]) -> String {
    update_with(screen, wanted, deleted, &RGB, false)
}

/// The bytes of one update. Each id gets a picture of 2 x 2 pixels with `data`.
fn update_with(
    screen: &mut Screen,
    wanted: &[(u32, Rect)],
    deleted: &[u32],
    data: &[u8],
    alpha: bool,
) -> String {
    let mut frame = Placements::default();
    for &(id, cells) in wanted {
        frame.place(id, cells);
    }
    let mut out = Vec::new();
    screen
        .update(&mut out, &mut frame, deleted, |_| {
            Some(Pixels {
                width: 2,
                height: 2,
                data,
                alpha,
            })
        })
        .unwrap();
    assert!(frame.cells().is_empty(), "the update takes the frame");
    String::from_utf8(out).unwrap()
}

#[test]
fn a_new_picture_goes_out_once_and_gets_its_cells() {
    let mut screen = Screen::default();
    let cells = Rect::new(4, 2, 10, 5);
    let first = update(&mut screen, &[(7, cells)], &[]);
    assert_eq!(
        first,
        format!(
            "{BEGIN}\x1b_Ga=t,f=24,t=d,s=2,v=2,i=7,q=2,m=0;AQIDBAUGBwgJCgsM\x1b\\\
             \x1b[3;5H\x1b_Ga=p,i=7,p=1,c=10,r=5,C=1,q=2\x1b\\{END}"
        ),
        "one send and one place in one synchronized update"
    );
    assert_eq!(
        update(&mut screen, &[(7, cells)], &[]),
        format!("{BEGIN}\x1b[3;5H\x1b_Ga=p,i=7,p=1,c=10,r=5,C=1,q=2\x1b\\{END}"),
        "the same frame places again, without pixels"
    );
    let moved = update(&mut screen, &[(7, Rect::new(4, 9, 10, 5))], &[]);
    assert_eq!(
        moved,
        format!("{BEGIN}\x1b[10;5H\x1b_Ga=p,i=7,p=1,c=10,r=5,C=1,q=2\x1b\\{END}"),
        "a move sends no pixels"
    );
}

#[test]
fn a_picture_off_the_screen_loses_its_placement_and_keeps_its_data() {
    let mut screen = Screen::default();
    update(&mut screen, &[(7, Rect::new(0, 0, 4, 2))], &[]);
    let gone = update(&mut screen, &[], &[]);
    assert_eq!(gone, format!("{BEGIN}\x1b_Ga=d,d=i,i=7,p=1,q=2\x1b\\{END}"));
    let back = update(&mut screen, &[(7, Rect::new(0, 0, 4, 2))], &[]);
    assert!(
        !back.contains("a=t") && back.contains("a=p,i=7"),
        "{back:?}"
    );
}

#[test]
fn a_deleted_picture_goes_out_again_when_it_comes_back() {
    let mut screen = Screen::default();
    update(&mut screen, &[(7, Rect::new(0, 0, 4, 2))], &[]);
    let deleted = update(&mut screen, &[], &[7]);
    assert_eq!(deleted, format!("{BEGIN}\x1b_Ga=d,d=I,i=7,q=2\x1b\\{END}"));
    assert_eq!(screen.stored_bytes(), 0);
    assert_eq!(
        update(&mut screen, &[], &[7]),
        "",
        "a picture that the terminal does not store needs no delete"
    );
    let again = update(&mut screen, &[(7, Rect::new(0, 0, 4, 2))], &[]);
    assert!(again.contains("a=t,") && again.contains("a=p,i=7"));
}

#[test]
fn a_resize_to_a_new_size_sends_every_picture_again() {
    let mut screen = Screen::default();
    let cells = Rect::new(0, 0, 4, 2);
    screen.resized(80, 24);
    update(&mut screen, &[(7, cells)], &[]);
    screen.resized(80, 24);
    assert!(
        !update(&mut screen, &[(7, cells)], &[]).contains("a=t,"),
        "the same size clears nothing"
    );
    screen.resized(100, 24);
    let again = update(&mut screen, &[(7, cells)], &[]);
    assert!(
        again.contains("a=t,") && again.contains("a=p,i=7"),
        "the clear deleted the picture: {again:?}"
    );
    assert!(!again.contains("a=d"), "nothing is left to delete");
    screen.cleared();
    assert!(update(&mut screen, &[(7, cells)], &[]).contains("a=t,"));
}

#[test]
fn a_picture_in_two_places_gets_two_placements() {
    let mut screen = Screen::default();
    let (list, header) = (Rect::new(0, 0, 4, 2), Rect::new(40, 0, 4, 2));
    let both = update(&mut screen, &[(7, list), (7, header)], &[]);
    assert_eq!(both.matches("a=t,").count(), 1, "one send: {both:?}");
    assert!(both.contains("\x1b[1;1H\x1b_Ga=p,i=7,p=1,c=4,r=2"));
    assert!(both.contains("\x1b[1;41H\x1b_Ga=p,i=7,p=2,c=4,r=2"));
    let one = update(&mut screen, &[(7, list)], &[]);
    assert_eq!(
        one,
        format!(
            "{BEGIN}\x1b_Ga=d,d=i,i=7,p=2,q=2\x1b\\\
             \x1b[1;1H\x1b_Ga=p,i=7,p=1,c=4,r=2,C=1,q=2\x1b\\{END}"
        ),
        "the header placement goes, and the list placement comes again"
    );
}

#[test]
fn an_overlay_hides_every_picture_of_the_frame() {
    let mut screen = Screen::default();
    update(&mut screen, &[(7, Rect::new(0, 0, 4, 2))], &[]);
    let mut frame = Placements::default();
    frame.place(7, Rect::new(0, 0, 4, 2));
    frame.hide();
    frame.place(8, Rect::new(0, 2, 4, 2));
    assert!(frame.cells().is_empty(), "no place after the hide either");
    let mut out = Vec::new();
    screen.update(&mut out, &mut frame, &[], |_| None).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!("{BEGIN}\x1b_Ga=d,d=i,i=7,p=1,q=2\x1b\\{END}")
    );
    frame.place(7, Rect::new(0, 0, 4, 2));
    assert_eq!(
        frame.cells().len(),
        1,
        "the next frame shows pictures again"
    );
}

#[test]
fn a_picture_without_data_gets_no_placement() {
    let mut screen = Screen::default();
    let mut frame = Placements::default();
    frame.place(7, Rect::new(0, 0, 4, 2));
    frame.place(8, Rect::new(0, 0, 0, 2));
    let mut out = Vec::new();
    screen.update(&mut out, &mut frame, &[], |_| None).unwrap();
    assert!(out.is_empty(), "no data, and an empty box");
}

#[test]
fn an_opaque_picture_goes_out_as_rgb_and_a_transparent_one_as_rgba() {
    let cells = Rect::new(0, 0, 4, 2);
    let rgb = update_with(&mut Screen::default(), &[(1, cells)], &[], &RGB, false);
    assert!(rgb.contains("a=t,f=24,"), "{rgb:?}");

    let opaque = [9, 9, 9, 255].repeat(4);
    let stripped = update_with(&mut Screen::default(), &[(1, cells)], &[], &opaque, true);
    assert!(
        stripped.contains("a=t,f=24,t=d,s=2,v=2,i=1,q=2,m=0;CQkJCQkJCQkJCQkJ\x1b\\"),
        "RGBA without a transparent pixel goes out as RGB: {stripped:?}"
    );

    let mut corner = opaque;
    corner[3] = 0;
    let rgba = update_with(&mut Screen::default(), &[(1, cells)], &[], &corner, true);
    assert!(
        rgba.contains("a=t,f=32,t=d,s=2,v=2,i=1,q=2,m=0;CQkJAAkJCf8JCQn/CQkJ/w==\x1b\\"),
        "{rgba:?}"
    );
}

#[test]
fn a_large_picture_goes_out_in_chunks() {
    let data = [0; 64 * 64 * 3];
    let mut frame = Placements::default();
    frame.place(3, Rect::new(0, 0, 4, 2));
    let mut out = Vec::new();
    Screen::default()
        .update(&mut out, &mut frame, &[], |_| {
            Some(Pixels {
                width: 64,
                height: 64,
                data: &data,
                alpha: false,
            })
        })
        .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(
        text.matches("\x1b_G").count(),
        5,
        "16 KB of base64 in 4 KB chunks, then the place"
    );
    assert!(text.contains("q=2,m=1;"));
    assert_eq!(
        text.matches("\x1b_Gq=2,m=").count(),
        3,
        "each further chunk stays quiet too"
    );
    assert!(text.contains("\x1b_Gq=2,m=0;"));
    assert_eq!(text.matches("\x1b[?2026h").count(), 1, "one update");
}

#[test]
fn above_the_budget_the_oldest_hidden_pictures_go() {
    // Each picture of 2 x 2 pixels counts 16 bytes, so the budget holds two of them.
    let mut screen = Screen::with_budget(40);
    let cells = |row| Rect::new(0, row, 4, 2);
    update(&mut screen, &[(1, cells(0))], &[]);
    update(&mut screen, &[(2, cells(0))], &[]);
    assert_eq!(screen.stored_bytes(), 32, "both fit");
    let third = update(&mut screen, &[(3, cells(0)), (4, cells(2))], &[]);
    assert!(
        third.ends_with(&format!(
            "\x1b_Ga=d,d=I,i=1,q=2\x1b\\\x1b_Ga=d,d=I,i=2,q=2\x1b\\{END}"
        )),
        "the oldest go first, after the new pictures: {third:?}"
    );
    assert_eq!(screen.stored_bytes(), 32);
    let shown = update(
        &mut screen,
        &[(3, cells(0)), (4, cells(2)), (5, cells(4))],
        &[],
    );
    assert!(
        !shown.contains("a=d,d=I"),
        "a picture on screen stays, also above the budget: {shown:?}"
    );
    assert_eq!(screen.stored_bytes(), 48);
    let back = update(&mut screen, &[(1, cells(0))], &[]);
    assert!(back.contains("a=t,f=24,t=d,s=2,v=2,i=1,"), "sent again");
}

#[test]
fn the_quit_deletes_every_stored_picture() {
    let mut screen = Screen::default();
    update(&mut screen, &[(3, Rect::new(0, 0, 4, 2))], &[]);
    update(&mut screen, &[(17, Rect::new(0, 0, 4, 2))], &[]);
    let mut out = Vec::new();
    screen.delete_all(&mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!("{BEGIN}\x1b_Ga=d,d=I,i=3,q=2\x1b\\\x1b_Ga=d,d=I,i=17,q=2\x1b\\{END}")
    );
    assert_eq!(screen.stored_bytes(), 0);
}

#[test]
fn a_focus_gain_sends_the_pixels_again_and_keeps_the_budget_and_the_placements() {
    // Each picture of 2 x 2 pixels counts 16 bytes, so the budget holds two of them.
    let mut screen = Screen::with_budget(40);
    let cells = |row| Rect::new(0, row, 4, 2);
    update(&mut screen, &[(1, cells(0)), (2, cells(2))], &[]);
    screen.focus_gained();
    let after = update(&mut screen, &[(2, cells(2))], &[]);
    assert!(
        after.contains("a=d,d=i,i=1,p=1,"),
        "nothing cleared the screen, so the old placement needs its delete: {after:?}"
    );
    assert!(
        after.contains("a=t,f=24,t=d,s=2,v=2,i=2,"),
        "2 goes out again"
    );
    assert_eq!(
        screen.stored_bytes(),
        32,
        "a resend replaces, it adds nothing"
    );
    assert!(
        !update(&mut screen, &[(2, cells(2))], &[]).contains("a=t,"),
        "one resend is enough"
    );
    let third = update(&mut screen, &[(2, cells(2)), (3, cells(4))], &[]);
    assert!(
        third.contains("a=d,d=I,i=1,"),
        "1 still counts for the budget, so the trim deletes it: {third:?}"
    );
    assert_eq!(screen.stored_bytes(), 32);
    let back = update(&mut screen, &[(1, cells(0))], &[]);
    assert!(back.contains("a=t,f=24,t=d,s=2,v=2,i=1,"), "sent again");
}

#[test]
fn a_picture_from_before_a_clear_still_gets_its_delete() {
    let mut screen = Screen::default();
    let cells = Rect::new(0, 0, 4, 2);
    update(&mut screen, &[(7, cells), (8, cells)], &[]);
    screen.cleared();
    let after = update(&mut screen, &[(8, cells)], &[7]);
    assert!(
        after.contains("a=d,d=I,i=7,"),
        "the terminal can still hold 7: {after:?}"
    );
    assert!(
        after.contains("a=t,f=24,t=d,s=2,v=2,i=8,"),
        "8 goes out again"
    );
    assert!(
        !update(&mut screen, &[], &[7]).contains("i=7"),
        "one delete is enough"
    );
    screen.cleared();
    let mut out = Vec::new();
    screen.delete_all(&mut out).unwrap();
    let out = String::from_utf8(out).unwrap();
    assert!(
        out.contains("a=d,d=I,i=8,"),
        "the quit deletes it too: {out:?}"
    );
    assert_eq!(out.matches("a=d").count(), 1);
}

#[test]
fn a_picture_under_the_text_gets_a_negative_z() {
    let mut screen = Screen::default();
    let mut frame = Placements::default();
    frame.place_under(7, Rect::new(0, 0, 4, 2));
    frame.place(8, Rect::new(10, 0, 4, 2));
    let mut out = Vec::new();
    screen
        .update(&mut out, &mut frame, &[], |_| {
            Some(Pixels {
                width: 2,
                height: 2,
                data: &[0; 12],
                alpha: false,
            })
        })
        .unwrap();
    let out = String::from_utf8(out).unwrap();
    assert!(
        out.contains("a=p,i=7,p=1,c=4,r=2,C=1,z=-1073741825,q=2"),
        "{out:?}"
    );
    assert!(out.contains("a=p,i=8,p=1,c=4,r=2,C=1,q=2"), "{out:?}");
}
