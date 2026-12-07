//! The tests of the image cache: the decodes, the sizes, the copies for the boxes and the
//! flush to the picture engine.

use super::*;

/// A solid picture of `w`×`h` pixels written to `dir/name`.
pub(super) fn png(dir: &Path, name: &str, w: u32, h: u32) -> PathBuf {
    let path = dir.join(name);
    image::RgbImage::from_pixel(w, h, image::Rgb([1, 2, 3]))
        .save(&path)
        .unwrap();
    path
}

fn cache() -> (ImageCache, mpsc::UnboundedReceiver<Msg>) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        ImageCache::new(
            Start::for_kitty(CellSize {
                width: 10,
                height: 20,
            }),
            tx,
        ),
        rx,
    )
}

/// Wait for the decode worker and hand its result to the cache.
fn finish_decode(cache: &mut ImageCache, rx: &mut mpsc::UnboundedReceiver<Msg>) {
    let Some(Msg::ImageReady { key, decode, image }) = rx.blocking_recv() else {
        panic!("expected a decoded picture");
    };
    cache.ready(key, decode, image);
}

/// The next decode result, as the worker sent it.
fn next_result(rx: &mut mpsc::UnboundedReceiver<Msg>) -> (String, u64, Option<DynamicImage>) {
    let Some(Msg::ImageReady { key, decode, image }) = rx.blocking_recv() else {
        panic!("expected a decoded picture");
    };
    (key, decode, image)
}

/// The bytes of the next flush.
fn flushed(cache: &mut ImageCache) -> String {
    let mut out = Vec::new();
    cache.flush(&mut out).unwrap();
    String::from_utf8(out).unwrap()
}

/// The screen of the tests.
const SCREEN: Rect = Rect::new(0, 0, 80, 24);

/// The pixel size and the dim of each copy under `key`.
fn copies(cache: &ImageCache, key: &str) -> Vec<((u32, u32), bool)> {
    match cache.entries.peek(key) {
        Some(Slot {
            state: State::Ready(entry),
            ..
        }) => entry
            .copies
            .iter()
            .map(|copy| (copy.pixels.dimensions(), copy.dimmed))
            .collect(),
        _ => panic!("no picture under {key}"),
    }
}

/// The alpha of the pixel at `x`, `y` of the copy in the n-th place of this frame.
fn placed_alpha(cache: &ImageCache, place: usize, x: u32, y: u32) -> u8 {
    cache.placed()[place].pixels.get_pixel(x, y).0[3]
}

#[test]
fn a_forgotten_decode_finishing_late_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache();
    let old = png(dir.path(), "old.png", 40, 40);
    assert_eq!(cache.size_for_path("k", &old, 40, 20), None);
    cache.forget("k");
    let (key, decode, image) = next_result(&mut rx);
    cache.ready(key, decode, image);
    assert!(
        !cache.entries.contains("k"),
        "not kept for a picture nobody shows"
    );
}

#[test]
fn an_older_decode_never_replaces_a_newer_one() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache();
    let old = png(dir.path(), "old.png", 40, 40);
    let new = png(dir.path(), "new.png", 400, 100);
    assert_eq!(cache.size_for_path("k", &old, 40, 20), None);
    cache.forget("k");
    assert_eq!(cache.size_for_path("k", &new, 40, 20), None);
    // A key runs one decode at a time: the new file waits for the decode of the old one.
    let (key, decode, image) = next_result(&mut rx);
    assert_eq!(decode, 1, "the decode of the old file");
    cache.ready(key, decode, image);
    assert!(cache.is_pending("k"), "still waiting for the new picture");
    let (key, decode, image) = next_result(&mut rx);
    cache.ready(key, decode, image);
    let Some(Slot {
        state: State::Ready(entry),
        ..
    }) = cache.entries.peek("k")
    else {
        panic!("the new picture is ready");
    };
    assert_eq!(entry.width_px, 400);
}

#[test]
fn an_avatar_rewritten_in_place_is_decoded_again() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache();
    let path = png(dir.path(), "peer.png", 40, 40);
    let key = avatar_key(&ConvId::new("signal", "peer"));
    assert_eq!(cache.size_for_path(&key, &path, 40, 20), None);
    finish_decode(&mut cache, &mut rx);
    assert!(cache.size_for_path(&key, &path, 40, 20).is_some());
    assert!(!cache.is_pending(&key), "unchanged: not decoded again");

    png(dir.path(), "peer.png", 400, 100);
    assert!(cache.size_for_path(&key, &path, 40, 20).is_some());
    assert!(
        cache.entries.peek(&key).unwrap().refresh.is_none(),
        "the file is not compared more than once a second"
    );
    let slot = cache.entries.peek_mut(&key).unwrap();
    slot.stamp_checked = slot.stamp_checked.checked_sub(AVATAR_STAMP_EVERY).unwrap();
    let old = cache.size_for_path(&key, &path, 40, 20);
    assert!(old.is_some(), "the old picture stays drawn meanwhile");
    assert!(
        cache.entries.peek(&key).unwrap().refresh.is_some(),
        "rewritten: decoding again"
    );
    finish_decode(&mut cache, &mut rx);
    let Some(Slot {
        state: State::Ready(entry),
        ..
    }) = cache.entries.peek(&key)
    else {
        panic!("the new picture is ready");
    };
    assert_eq!(entry.width_px, 400);
    assert_ne!(cache.size_for_path(&key, &path, 40, 20), old);
    assert!(cache.entries.peek(&key).unwrap().refresh.is_none());
}

#[test]
fn pictures_are_sized_after_decoding_with_their_aspect_ratio() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache();
    let wide = png(dir.path(), "wide.png", 400, 100);
    assert_eq!(cache.size_for_path("w", &wide, 1, 10), None, "too narrow");
    assert_eq!(cache.size_for_path("w", &wide, 10, 0), None, "no rows");
    assert!(!cache.is_pending("w"), "nothing started for a tiny area");
    assert_eq!(cache.size_for_path("w", &wide, 40, 20), None);
    assert!(cache.is_pending("w"));
    assert_eq!(
        cache.size_for_path("w", &wide, 40, 20),
        None,
        "still pending"
    );
    finish_decode(&mut cache, &mut rx);
    assert!(!cache.is_pending("w"));
    let (cols, rows) = cache.size_for_path("w", &wide, 40, 20).unwrap();
    assert_eq!(cols, 40, "a wide picture fills the width");
    assert!(rows < 20);
    let (cols, rows) = cache.size_for_path("w", &wide, 40, 1).unwrap();
    assert_eq!(rows, 1, "the height cap wins");
    assert!(cols < 40);

    // A big area (large display) reserves no more than the own pixels of the picture.
    let cell = cache.terminal.cell;
    let (fw, fh) = (u32::from(cell.width), u32::from(cell.height));
    let (cols, rows) = cache.size_for_path("w", &wide, 500, 300).unwrap();
    assert_eq!(
        (u32::from(cols), u32::from(rows)),
        (400_u32.div_ceil(fw), 100_u32.div_ceil(fh)),
        "not enlarged"
    );
}

#[test]
fn a_failed_decode_is_retried_only_after_a_while() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache();
    let broken = dir.path().join("broken.png");
    assert_eq!(cache.size_for_path("b", &broken, 40, 20), None);
    finish_decode(&mut cache, &mut rx);
    assert!(matches!(
        cache.entries.peek("b").unwrap().state,
        State::Failed
    ));
    assert_eq!(cache.size_for_path("b", &broken, 40, 20), None);
    assert!(!cache.is_pending("b"), "not retried right away");
    let slot = cache.entries.peek_mut("b").unwrap();
    slot.last_used = Instant::now().checked_sub(RETRY_FAILED_AFTER * 2).unwrap();
    assert_eq!(cache.size_for_path("b", &broken, 40, 20), None);
    assert!(cache.is_pending("b"), "retried");
}

#[test]
fn a_decode_that_panics_fails_and_is_retried_later() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache();
    cache.decoder = |_| panic!("a malformed picture");
    let path = png(dir.path(), "p.png", 4, 4);
    assert_eq!(cache.size_for_path("p", &path, 40, 20), None);
    finish_decode(&mut cache, &mut rx);
    assert!(matches!(
        cache.entries.peek("p").unwrap().state,
        State::Failed
    ));
}

#[test]
fn more_pictures_than_the_cache_holds_are_decoded_once_for_the_layout() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache();
    let count = MAX_ENTRIES.get() + 12;
    let paths: Vec<PathBuf> = (0..count)
        .map(|n| png(dir.path(), &format!("p{n}.png"), 30, 20))
        .collect();
    // Each frame sizes every loaded picture, as the timeline does.
    let frame = |cache: &mut ImageCache| {
        paths
            .iter()
            .enumerate()
            .filter(|(n, path)| {
                cache
                    .size_for_path(&format!("p{n}"), path, 40, 20)
                    .is_some()
            })
            .count()
    };
    let mut decoded = 0;
    while frame(&mut cache) < count {
        assert!(
            cache.jobs.running.len() <= MAX_DECODES,
            "at most {MAX_DECODES} decodes run"
        );
        finish_decode(&mut cache, &mut rx);
        decoded += 1;
        assert!(decoded <= 2 * count, "the decodes never end");
    }
    // Later frames neither decode nor hold a bitmap: the sizes answer the layout.
    for _ in 0..3 {
        assert_eq!(frame(&mut cache), count);
    }
    assert!(cache.jobs.is_idle());
    assert!(rx.try_recv().is_err(), "no decode was started again");
    assert!(cache.entries.len() <= MAX_ENTRIES.get());
}

#[test]
fn a_full_cache_keeps_the_avatars_that_the_list_asks_for_while_they_decode() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache();
    let shown: Vec<String> = (0..MAX_ENTRIES.get())
        .map(|n| format!("shown{n}"))
        .collect();
    for key in &shown {
        cache.insert_decoded(key.clone(), Some(DynamicImage::new_rgb8(2, 2)));
    }
    let avatars: Vec<(String, PathBuf)> = (0..22)
        .map(|n| {
            let key = avatar_key(&ConvId::new("signal", format!("chat{n}")));
            (key, png(dir.path(), &format!("a{n}.png"), 8, 8))
        })
        .collect();
    // Each frame draws the full cache and asks for the size of each avatar, as the list does.
    let frame = |cache: &mut ImageCache| {
        cache.begin_frame(SCREEN);
        for key in &shown {
            cache.mark_drawn(key);
        }
        avatars
            .iter()
            .filter(|(key, path)| cache.size_for_path(key, path, 4, 2).is_some())
            .count()
    };
    let mut decoded = 0;
    while frame(&mut cache) < avatars.len() {
        finish_decode(&mut cache, &mut rx);
        decoded += 1;
        assert!(decoded <= avatars.len(), "the avatars evict each other");
    }
    assert_eq!(
        cache.decodes_started(),
        avatars.len() as u64,
        "each avatar decodes once"
    );
}

#[test]
fn at_most_two_decodes_run_in_the_order_of_the_screen() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache();
    let paths: Vec<PathBuf> = (0..5)
        .map(|n| png(dir.path(), &format!("q{n}.png"), 4, 4))
        .collect();
    for (n, path) in paths.iter().enumerate() {
        assert_eq!(cache.size_for_path(&format!("q{n}"), path, 40, 20), None);
    }
    let waiting = |cache: &ImageCache| -> Vec<String> {
        cache
            .jobs
            .waiting
            .iter()
            .map(|job| job.key.clone())
            .collect()
    };
    assert_eq!(cache.jobs.running.len(), MAX_DECODES, "q0 and q1 run");
    assert_eq!(waiting(&cache), ["q2", "q3", "q4"]);
    // The next frame asks for q4 first, so its decode goes first.
    cache.begin_frame(SCREEN);
    assert_eq!(cache.size_for_path("q4", &paths[4], 40, 20), None);
    assert_eq!(waiting(&cache), ["q4", "q2", "q3"]);
    finish_decode(&mut cache, &mut rx);
    assert_eq!(cache.jobs.running.len(), MAX_DECODES);
    assert_eq!(
        waiting(&cache),
        ["q2", "q3"],
        "the first ask of the screen took the free worker"
    );
    for _ in 0..4 {
        finish_decode(&mut cache, &mut rx);
    }
    assert!(cache.jobs.is_idle());
    assert!((0..5).all(|n| !cache.is_pending(&format!("q{n}"))));
}

#[test]
fn the_least_recently_used_picture_is_evicted_when_full() {
    let (mut cache, _rx) = cache();
    let img = || Some(DynamicImage::new_rgb8(2, 2));
    cache.insert_decoded("first".into(), img());
    for i in 1..MAX_ENTRIES.get() {
        cache.insert_decoded(format!("k{i}"), img());
    }
    assert_eq!(cache.entries.len(), MAX_ENTRIES.get());
    cache.insert_decoded("first".into(), None);
    assert_eq!(
        cache.entries.len(),
        MAX_ENTRIES.get(),
        "a known key evicts nothing"
    );
    cache.insert_decoded("new".into(), img());
    assert_eq!(cache.entries.len(), MAX_ENTRIES.get());
    assert!(!cache.entries.contains("k1"), "the oldest went");
    assert!(cache.entries.contains("first") && cache.entries.contains("new"));
}

#[test]
fn a_terminal_without_the_kitty_protocol_gets_no_pictures() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut cache = ImageCache::new(Start::without_kitty(), tx);
    assert!(!cache.shows_pictures());
    let path = png(dir.path(), "p.png", 40, 40);
    assert_eq!(cache.size_for_path("p", &path, 40, 20), None);
    assert!(!cache.is_pending("p"), "nothing decodes");
    let key = stand_in_key(false, "Alice");
    assert_eq!(cache.size_for_stand_in(&key, false, "Alice", 8, 4), None);
    assert!(cache.entries.is_empty());
}

#[test]
fn a_chat_picture_fills_its_box_and_the_list_and_the_header_share_one_decode() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache();
    let path = png(dir.path(), "alice.png", 100, 100);
    let conv = ConvId::new("signal", "alice");
    let key = avatar_key(&conv);
    assert_eq!(cache.size_for_path(&key, &path, 12, 4), None);
    finish_decode(&mut cache, &mut rx);
    let (fw, fh) = cache.cell_pixels();
    let (cols, rows) = cache.size_for_path(&key, &path, 12, 4).unwrap();
    assert_eq!(rows, 4, "as tall as the box");
    assert_eq!(
        u32::from(cols),
        (4 * fh).div_ceil(fw),
        "square: as wide as it is tall"
    );
    assert_eq!(
        cache.size_for_path(&key, &path, 4, 2),
        Some((4, 2)),
        "the list asks the same entry"
    );
    assert!(rx.try_recv().is_err(), "one decode for both places");

    cache.begin_frame(SCREEN);
    let header = Rect::new(30, 0, cols, rows);
    assert!(cache.place_path(&key, &path, header, false));
    assert!(cache.place_path(&key, &path, Rect::new(0, 0, 4, 2), false));
    assert_eq!(
        copies(&cache, &key),
        [((80, 80), false), ((40, 40), false)],
        "one copy per box, with the pixel size of the box"
    );
    let bytes = flushed(&mut cache);
    assert_eq!(bytes.matches("a=T,q=2,C=1,f=32,").count(), 2, "{bytes:?}");
    assert!(bytes.contains("\x1b[1;31H\x1b_Ga=T,q=2,C=1,f=32,s=80,v=80,i=1,p=1,c=8,r=4,"));
    assert!(bytes.contains("\x1b[1;1H\x1b_Ga=T,q=2,C=1,f=32,s=40,v=40,i=2,p=1,c=4,r=2,"));

    cache.forget_avatar(&conv);
    cache.begin_frame(SCREEN);
    let bytes = flushed(&mut cache);
    assert!(
        bytes.contains("\x1b_Ga=d,d=I,i=1,q=2") && bytes.contains("\x1b_Ga=d,d=I,i=2,q=2"),
        "the copies of a forgotten picture leave the terminal: {bytes:?}"
    );
    assert_eq!(cache.size_for_path(&key, &path, 12, 4), None);
    assert!(cache.is_pending(&key), "decoded again on its next draw");
}

#[test]
fn a_chat_without_a_picture_gets_a_shared_icon_at_once() {
    let (mut cache, mut rx) = cache();
    let key = stand_in_key(true, "Family");
    assert_ne!(key, stand_in_key(false, "Family"), "the kind picks it");
    assert_ne!(
        key,
        stand_in_key(true, "Family 2"),
        "a rename gets a new one"
    );
    assert_eq!(kind_of(&key), Kind::Chat);
    let (fw, fh) = cache.cell_pixels();
    let square =
        |rows: u32, max_cols: u32| u16::try_from((rows * fh).div_ceil(fw).min(max_cols)).unwrap();
    assert_eq!(
        cache.size_for_stand_in(&key, true, "Family", 8, 4),
        Some((square(4, 8), 4)),
        "rendered on the first ask, square, as tall as the box"
    );
    assert_eq!(
        cache.size_for_stand_in(&key, true, "Family", 4, 2),
        Some((square(2, 4), 2))
    );
    assert!(rx.try_recv().is_err(), "no decode worker");
    assert!(!cache.is_pending(&key));
    cache.begin_frame(SCREEN);
    cache.place_stand_in(&key, Rect::new(0, 0, 4, 2), false);
    cache.place_stand_in(&key, Rect::new(0, 2, 4, 2), false);
    assert_eq!(cache.placed().len(), 2, "two chats with one title");
    assert_eq!(copies(&cache, &key).len(), 1, "one copy in two places");
    assert_eq!(
        placed_alpha(&cache, 0, 0, 0),
        0,
        "the copy has rounded corners"
    );
    assert_eq!(placed_alpha(&cache, 0, 20, 20), 255);
}

#[test]
fn the_stand_in_slots_keep_the_order_of_agendr() {
    assert_eq!(
        STAND_IN_SLOTS,
        [
            Color::Blue,
            Color::Magenta,
            Color::Cyan,
            Color::Yellow,
            Color::LightBlue,
            Color::LightMagenta,
            Color::LightCyan,
            Color::LightYellow,
            Color::Green,
            Color::LightGreen,
            Color::Red,
            Color::LightRed,
        ]
    );
}

#[test]
fn stand_ins_are_the_shared_icons_in_the_colour_of_the_title() {
    let (mut cache, _rx) = cache();
    for (group, icon) in [(false, Icon::User), (true, Icon::Users)] {
        let key = stand_in_key(group, "Family");
        assert!(
            cache
                .size_for_stand_in(&key, group, "Family", 8, 4)
                .is_some()
        );
        let expected = icons::render(
            icon,
            Look::badge(stand_in_color("Family")),
            &cache.terminal.palette,
            (STAND_IN_SIZE, STAND_IN_SIZE),
        )
        .unwrap();
        let Some(Slot {
            state: State::Ready(entry),
            ..
        }) = cache.entries.peek(&key)
        else {
            panic!("no rendered stand-in");
        };
        assert_eq!(entry.source.to_rgba8(), expected.to_rgba8());
    }
}

#[test]
fn the_cells_fill_a_side_of_the_box_or_never_grow_a_message_picture() {
    for (fw, fh) in [(8_u32, 16_u32), (10, 21), (17, 36)] {
        for (w, h) in [(96, 96), (40, 30), (640, 640), (333, 777), (1200, 300)] {
            for (cols, rows) in [(12_u32, 4_u32), (4, 2), (8, 4), (120, 40), (37, 50)] {
                let max = (cols * fw, rows * fh);
                let (c, r) = fit_cells((w, h), max, (fw, fh), true);
                assert!(c <= cols && r <= rows, "{w}x{h} in {cols}x{rows}");
                assert!(
                    c == cols || r == rows,
                    "{w}x{h} fills a side of {cols}x{rows}"
                );
                let (c, r) = fit_cells((w, h), max, (fw, fh), false);
                assert!(c <= cols && r <= rows, "{w}x{h} in {cols}x{rows}");
                assert!(
                    c <= w.div_ceil(fw) && r <= h.div_ceil(fh),
                    "{w}x{h} in {cols}x{rows}: never larger than its pixels"
                );
            }
        }
    }
}

#[test]
fn attachments_size_only_local_pictures() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache();
    let pdf = Attachment::new("a".into(), "application/pdf");
    assert_eq!(cache.size_for(&pdf, 40, 20), None);
    let mut pic = Attachment::new("p".into(), "image/png");
    assert_eq!(cache.size_for(&pic, 40, 20), None, "not downloaded");
    pic.local_path = Some(png(dir.path(), "p.png", 10, 10));
    assert_eq!(cache.size_for(&pic, 40, 20), None);
    cache.begin_frame(SCREEN);
    cache.place(&pic, Rect::new(0, 0, 4, 2), false, false);
    assert!(cache.placed().is_empty(), "nothing placed while decoding");
    finish_decode(&mut cache, &mut rx);
    assert!(cache.size_for(&pic, 40, 20).is_some());
    cache.begin_frame(SCREEN);
    cache.place(&pic, Rect::new(0, 0, 4, 2), false, false);
    cache.place(&pdf, Rect::new(0, 0, 4, 2), false, false);
    let placed = cache.placed();
    assert_eq!(placed.len(), 1, "the picture is placed, the PDF is not");
    assert_eq!(placed[0].cells, Rect::new(0, 0, 4, 2));
}

#[test]
fn a_tile_decodes_at_its_first_place_and_gets_a_copy_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache();
    let mut pic = Attachment::new("p".into(), "image/png");
    let tile = Rect::new(0, 0, 4, 2);
    cache.begin_frame(SCREEN);
    assert!(
        !cache.place_tile(&pic, tile, false, false),
        "not downloaded"
    );
    pic.local_path = Some(png(dir.path(), "p.png", 120, 40));
    assert!(
        !cache.place_tile(&pic, tile, false, false),
        "the first place starts the decode"
    );
    assert!(cache.is_pending("p"));
    finish_decode(&mut cache, &mut rx);
    cache.begin_frame(SCREEN);
    assert!(cache.place_tile(&pic, tile, false, false));
    cache.place(&pic, tile, false, false);
    let placed = cache.placed();
    assert_eq!(
        placed.len(),
        2,
        "a tile and a fitted picture in boxes of one size"
    );
    // 120×40 px: the tile fills its box less the inset, the fitted copy is 40×13 at the top.
    assert_eq!(placed[0].pixels.dimensions(), (40, 40));
    assert_eq!(
        placed_alpha(&cache, 0, 20, 30),
        255,
        "the tile fills its box"
    );
    assert_eq!(placed_alpha(&cache, 0, 0, 0), 0, "the inset of the tile");
    assert_eq!(
        placed_alpha(&cache, 1, 20, 30),
        0,
        "the fitted copy keeps its aspect"
    );
    assert_eq!(copies(&cache, "p").len(), 2);
}

#[test]
fn chat_pictures_get_rounded_corners_and_message_pictures_keep_theirs() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache();
    let path = png(dir.path(), "alice.png", 100, 100);
    let key = avatar_key(&ConvId::new("signal", "alice"));
    assert_eq!(cache.size_for_path(&key, &path, 4, 2), None);
    finish_decode(&mut cache, &mut rx);
    let message = crate::adapters::common::message_id("signal", "alice", 1);
    let mut photo = Attachment::new(
        crate::adapters::common::attachment_id(&message, 0),
        "image/png",
    );
    photo.local_path = Some(path.clone());
    assert_eq!(cache.size_for(&photo, 40, 20), None);
    // A layout ask starts its decode at the flush after the draw.
    assert_eq!(flushed(&mut cache), "");
    finish_decode(&mut cache, &mut rx);

    cache.begin_frame(SCREEN);
    assert!(cache.place_path(&key, &path, Rect::new(0, 0, 4, 2), false));
    cache.place(&photo, Rect::new(10, 0, 10, 5), false, false);
    assert_eq!(placed_alpha(&cache, 0, 0, 0), 0, "a chat picture");
    assert_eq!(placed_alpha(&cache, 0, 20, 20), 255);
    assert_eq!(placed_alpha(&cache, 1, 0, 0), 255, "a message picture");
    assert!(
        cache.placed()[1].rgb,
        "a message picture that fills its box stays RGB"
    );
    let bytes = flushed(&mut cache);
    assert!(
        bytes.contains("a=T,q=2,C=1,f=32,s=40,v=40,i=1,")
            && bytes.contains("a=T,q=2,C=1,f=24,s=100,v=100,i=2,"),
        "{}",
        bytes.chars().take(200).collect::<String>()
    );
}

#[test]
fn a_focus_change_makes_the_dimmed_copy_from_the_bright_one_without_a_decode() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache();
    let path = png(dir.path(), "alice.png", 100, 100);
    let key = avatar_key(&ConvId::new("signal", "alice"));
    assert_eq!(cache.size_for_path(&key, &path, 4, 2), None);
    finish_decode(&mut cache, &mut rx);
    let list = Rect::new(0, 0, 4, 2);

    cache.begin_frame(SCREEN);
    assert!(cache.place_path(&key, &path, list, true));
    let placed = cache.placed();
    assert!(
        placed.len() == 1 && placed[0].dimmed,
        "the dimmed copy shows"
    );
    assert_eq!(
        placed_alpha(&cache, 0, 0, 0),
        0,
        "the corners stay transparent"
    );
    assert_eq!(placed_alpha(&cache, 0, 10, 10), 128, "the copy is faint");
    assert_eq!(
        copies(&cache, &key),
        [((40, 40), false), ((40, 40), true)],
        "the bright copy came first and stays"
    );
    assert!(cache.drawn_now(&key));

    cache.begin_frame(SCREEN);
    assert!(cache.place_path(&key, &path, list, false));
    assert!(!cache.placed()[0].dimmed);
    assert_eq!(copies(&cache, &key).len(), 2, "no new copy");
    assert_eq!(cache.decodes, 1, "a focus change decodes nothing");
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_picture_that_left_the_screen_keeps_no_second_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, _rx) = cache();
    let mut pic = Attachment::new("p".into(), "image/png");
    pic.local_path = Some(png(dir.path(), "p.png", 100, 100));
    cache.insert_decoded("p".into(), Some(DynamicImage::new_rgb8(100, 100)));
    let area = Rect::new(0, 0, 10, 5);
    // The chat pane changes its focus twice, and the terminal holds both forms.
    for dimmed in [false, true, false] {
        cache.begin_frame(SCREEN);
        assert!(cache.place(&pic, area, false, dimmed));
        flushed(&mut cache);
    }
    assert_eq!(
        copies(&cache, "p"),
        [((100, 100), false), ((100, 100), true)]
    );

    // The picture scrolls out. The frame after its last one still keeps both forms.
    cache.begin_frame(SCREEN);
    assert_eq!(copies(&cache, "p").len(), 2);
    flushed(&mut cache);
    cache.begin_frame(SCREEN);
    assert_eq!(
        copies(&cache, "p"),
        [((100, 100), false)],
        "the form that showed last stays"
    );
    let bytes = flushed(&mut cache);
    assert!(
        bytes.contains("\x1b_Ga=d,d=I,i=2,q=2"),
        "the terminal deletes the dimmed copy: {bytes:?}"
    );

    // Back on screen, the bright copy shows without new pixels.
    cache.begin_frame(SCREEN);
    assert!(cache.place(&pic, area, false, false));
    assert!(!flushed(&mut cache).contains("a=T,"));
}

#[test]
fn a_picture_keeps_a_few_copies_and_the_oldest_leaves_the_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, _rx) = cache();
    let path = png(dir.path(), "alice.png", 400, 400);
    let key = avatar_key(&ConvId::new("signal", "alice"));
    cache.insert_decoded(key.clone(), Some(DynamicImage::new_rgb8(400, 400)));
    let mut bytes = String::new();
    for width in 1..=u16::try_from(MAX_COPIES).unwrap() + 1 {
        cache.begin_frame(SCREEN);
        assert!(cache.place_path(&key, &path, Rect::new(0, 0, width, width), false));
        bytes = flushed(&mut cache);
    }
    assert_eq!(copies(&cache, &key).len(), MAX_COPIES);
    assert!(
        !copies(&cache, &key).contains(&((10, 20), false)),
        "the oldest copy went"
    );
    assert!(
        bytes.contains("\x1b_Ga=d,d=I,i=1,q=2"),
        "the terminal deletes it: {bytes:?}"
    );
}

#[test]
fn a_resize_sends_the_pictures_again_and_an_overlay_hides_them() {
    let (mut cache, _rx) = cache();
    let key = stand_in_key(false, "Alice");
    let place = |cache: &mut ImageCache, screen: Rect| {
        cache.begin_frame(screen);
        assert!(
            cache
                .size_for_stand_in(&key, false, "Alice", 4, 2)
                .is_some()
        );
        cache.place_stand_in(&key, Rect::new(0, 0, 4, 2), false);
        flushed(cache)
    };
    assert!(place(&mut cache, SCREEN).contains("a=T,"));
    let same = place(&mut cache, SCREEN);
    assert!(
        same.is_empty(),
        "an unchanged placement does not go out again: {same:?}"
    );
    assert!(
        place(&mut cache, Rect::new(0, 0, 100, 30)).contains("a=T,"),
        "the clear of the resize deleted the picture"
    );
    cache.screen_cleared();
    assert!(place(&mut cache, Rect::new(0, 0, 100, 30)).contains("a=T,"));

    cache.begin_frame(Rect::new(0, 0, 100, 30));
    cache.place_stand_in(&key, Rect::new(0, 0, 4, 2), false);
    // Without the ground of the terminal, the cover is a hide.
    let _ground = tuilibr::frame::test_ground(None);
    cache.cover();
    assert!(cache.placed().is_empty());
    assert!(
        flushed(&mut cache).contains("a=d,d=i,i=1,p=1"),
        "the help box covers it"
    );

    let mut out = Vec::new();
    cache.delete_all(&mut out).unwrap();
    assert!(String::from_utf8(out).unwrap().contains("a=d,d=I,i=1,"));
}

#[test]
fn with_the_ground_of_the_terminal_an_overlay_keeps_the_pictures_under_the_cells() {
    let (mut cache, _rx) = cache();
    let key = stand_in_key(false, "Alice");
    let mut place = |cover: bool| {
        cache.begin_frame(SCREEN);
        assert!(
            cache
                .size_for_stand_in(&key, false, "Alice", 4, 2)
                .is_some()
        );
        cache.place_stand_in(&key, Rect::new(0, 0, 4, 2), false);
        if cover {
            cache.cover();
        }
        let placed = cache.placed().len();
        (placed, flushed(&mut cache))
    };
    place(false);
    let ground = tuilibr::frame::test_ground(Some([30, 30, 46]));
    let (placed, bytes) = place(true);
    drop(ground);
    assert_eq!(placed, 1, "the picture stays");
    assert!(!bytes.contains("a=d,"), "nothing leaves: {bytes:?}");
    assert!(
        bytes.contains(&format!(
            "z={}",
            tuilibr::pictures::kitty::BELOW_BACKGROUNDS
        )),
        "the placement moves under the cells: {bytes:?}"
    );
}

#[test]
fn a_heic_photo_under_another_extension_decodes_through_sips() {
    use libheif_rs::{CompressionFormat, ImageOrientation};
    let dir = tempfile::tempdir().unwrap();
    let photo = dir.path().join("contact-0123.img");
    tuilibr::pictures::test_support::write_heif(
        &photo,
        CompressionFormat::Hevc,
        ImageOrientation::Normal,
        None,
    );
    let image = decode(&photo).unwrap();
    assert_eq!((image.width(), image.height()), (256, 128));
}

/// The box of 10 x 5 cells of the crop tests with `above` rows out at the top and `shown` rows
/// on screen.
fn cut(above: u16, shown: u16) -> Cut {
    Cut {
        shown: Rect::new(0, 0, 10, shown),
        rows: 5,
        above,
    }
}

/// A cache with the decoded 100 x 100 picture `p` of a message.
fn crop_cache(dir: &Path) -> (ImageCache, mpsc::UnboundedReceiver<Msg>, Attachment) {
    let (mut cache, rx) = cache();
    let mut pic = Attachment::new("p".into(), "image/png");
    pic.local_path = Some(png(dir, "p.png", 100, 100));
    cache.insert_decoded("p".into(), Some(DynamicImage::new_rgb8(100, 100)));
    (cache, rx, pic)
}

#[test]
fn a_cut_picture_places_the_crop_of_its_visible_rows() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, _rx, pic) = crop_cache(dir.path());
    // Cut at the top: the 3 lower rows of 5 show, the pixel rows 40 to 100 of the copy.
    cache.begin_frame(SCREEN);
    assert!(cache.place(&pic, cut(2, 3), false, false));
    assert_eq!(cache.placed()[0].cells, Rect::new(0, 0, 10, 3));
    assert_eq!(copies(&cache, "p"), [((100, 100), false)], "the full box");
    let bytes = flushed(&mut cache);
    assert!(bytes.contains(",c=10,r=3,x=0,y=40,w=100,h=60"), "{bytes:?}");

    // Cut at the bottom: the 2 upper rows show.
    cache.begin_frame(SCREEN);
    assert!(cache.place(&pic, cut(0, 2), false, false));
    let bytes = flushed(&mut cache);
    assert!(bytes.contains(",c=10,r=2,x=0,y=0,w=100,h=40"), "{bytes:?}");

    // A whole box places without a crop.
    cache.begin_frame(SCREEN);
    assert!(cache.place(&pic, cut(0, 5), false, false));
    let bytes = flushed(&mut cache);
    assert!(
        bytes.contains(",c=10,r=5") && !bytes.contains(",x="),
        "{bytes:?}"
    );
}

#[test]
fn a_scroll_by_one_row_keeps_the_kitty_id_and_moves_the_crop() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, _rx, pic) = crop_cache(dir.path());
    cache.begin_frame(SCREEN);
    assert!(cache.place(&pic, cut(2, 3), false, false));
    let id = cache.placements.cells()[0].0;
    assert!(
        flushed(&mut cache).contains("a=t,"),
        "the first frame stores the pixels"
    );

    cache.begin_frame(SCREEN);
    assert!(cache.place(&pic, cut(1, 4), false, false));
    assert_eq!(cache.placements.cells(), [(id, Rect::new(0, 0, 10, 4))]);
    let bytes = flushed(&mut cache);
    assert!(!bytes.contains("a=t,"), "no new pixels: {bytes:?}");
    assert!(
        bytes.contains(&format!("a=p,q=2,C=1,i={id},")) && bytes.contains(",y=20,w=100,h=80"),
        "{bytes:?}"
    );
    assert_eq!(copies(&cache, "p").len(), 1);
}

#[test]
fn the_ground_of_a_cut_more_tile_is_a_crop_under_the_text() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, _rx, pic) = crop_cache(dir.path());
    cache.begin_frame(SCREEN);
    assert!(cache.place_tile(&pic, cut(2, 3), true, true));
    assert!(cache.placed()[0].dimmed);
    let bytes = flushed(&mut cache);
    assert!(
        bytes.contains(&format!(
            ",x=0,y=40,w=100,h=60,z={}",
            tuilibr::pictures::kitty::BELOW_BACKGROUNDS
        )),
        "{bytes:?}"
    );
}
