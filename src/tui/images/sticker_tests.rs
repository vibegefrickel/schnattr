//! The tests of the TGS stickers of Telegram: the first frame as the still, the loop on screen
//! without ffmpeg, a broken file and an animation of one frame. Each test builds its sticker: a
//! small Lottie animation in gzip.

use std::io::Write;

use flate2::{Compression, write::GzEncoder};

use super::{
    loop_tests::{BOX, CELL, SCREEN, draw, flushed, next_result, still_keys},
    motion::Source,
    *,
};

/// The type of a TGS sticker.
const TGS: &str = "application/x-tgsticker";

/// A 64 x 64 Lottie animation of `frames` frames at 3 fps: a red 16 x 16 square moves from x 16
/// to x 48 over the first three frames and then stays.
pub(crate) fn moving_square(frames: u32) -> String {
    format!(
        r#"{{"v":"5.7.4","fr":3,"ip":0,"op":{frames},"w":64,"h":64,"layers":[
          {{"ty":4,"ind":1,"ip":0,"op":{frames},"st":0,"sr":1,"ks":{{
            "o":{{"a":0,"k":100}},"r":{{"a":0,"k":0}},"a":{{"a":0,"k":[0,0,0]}},
            "s":{{"a":0,"k":[100,100,100]}},
            "p":{{"a":1,"k":[
              {{"t":0,"s":[16,32,0],"e":[48,32,0],"i":{{"x":[1],"y":[1]}},"o":{{"x":[0],"y":[0]}}}},
              {{"t":2,"s":[48,32,0]}}]}}}},
            "shapes":[
              {{"ty":"rc","d":1,"p":{{"a":0,"k":[0,0]}},"s":{{"a":0,"k":[16,16]}},"r":{{"a":0,"k":0}}}},
              {{"ty":"fl","c":{{"a":0,"k":[1,0,0,1]}},"o":{{"a":0,"k":100}}}}]}}]}}"#
    )
}

/// `data` in gzip, as a TGS file holds its JSON.
pub(crate) fn gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

/// A downloaded sticker `name` of `mime` with the bytes `data` under `dir`.
pub(crate) fn sticker(dir: &Path, name: &str, mime: &str, data: &[u8]) -> Attachment {
    let path = dir.join(name);
    std::fs::write(&path, data).unwrap();
    let mut att = Attachment::new(format!("m:{name}"), mime);
    att.local_path = Some(path);
    att.animated = true;
    att
}

/// A cache without ffmpeg, with the loop folder below `dir`.
fn cache_without_ffmpeg(dir: &Path) -> (ImageCache, mpsc::UnboundedReceiver<Msg>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut cache = ImageCache::new(Start::for_kitty(CELL), tx);
    cache.set_motion(Some(Motion {
        tools: None,
        cache_dir: dir.join("loops"),
    }));
    (cache, rx)
}

/// The still of `att` from its card on screen. The layout starts no decode.
fn still(cache: &mut ImageCache, rx: &mut mpsc::UnboundedReceiver<Msg>, att: &Attachment) {
    assert!(
        !cache.is_picture(att),
        "a card until the first frame is there"
    );
    assert_eq!(cache.size_for(att, 32, 12), None);
    assert!(
        !cache.is_pending(&att.id),
        "the layout starts no sticker decode"
    );
    cache.begin_frame(SCREEN);
    cache.ask_still(att);
    assert!(cache.is_pending(&att.id), "the card on screen starts it");
    next_result(cache, rx);
}

#[test]
fn a_tgs_sticker_is_routed_by_its_type_or_its_extension() {
    let dir = tempfile::tempdir().unwrap();
    let typed = sticker(dir.path(), "a.bin", TGS, b"");
    let named = sticker(dir.path(), "b.tgs", "application/octet-stream", b"");
    for att in [&typed, &named] {
        assert_eq!(route_of(att), Some(Route::Lottie), "{}", att.id);
        assert!(is_picture(att, false), "a sticker needs no ffmpeg");
        let path = att.local_path.clone().unwrap();
        assert_eq!(loop_source(att), Some((path, Source::Lottie)));
    }
    let mut remote = typed;
    remote.local_path = None;
    assert!(!is_picture(&remote, true), "a sticker before its download");
}

#[test]
fn a_tgs_sticker_shows_its_first_frame_without_ffmpeg() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache_without_ffmpeg(dir.path());
    let data = gzip(moving_square(3).as_bytes());
    let att = sticker(dir.path(), "square.tgs", TGS, &data);
    still(&mut cache, &mut rx, &att);
    assert!(cache.is_picture(&att));
    assert_eq!(
        cache.size_for(&att, 32, 12),
        Some((7, 4)),
        "64 x 64 px never grows: 7 x 4 cells of 10 x 20 px"
    );
    draw(&mut cache, &[(&att, BOX)], 0, false);
    assert_eq!(still_keys(&cache), ["m:square.tgs"]);
    let placed = cache.placed();
    assert!(
        placed[0]
            .pixels
            .pixels()
            .any(|pixel| pixel.0 == [255, 0, 0, 255]),
        "the red square of the first frame"
    );
    assert!(!placed[0].rgb, "a sticker keeps its alpha");
}

#[test]
fn a_tgs_sticker_loops_on_screen_and_plays_on_the_ticks() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache_without_ffmpeg(dir.path());
    let data = gzip(moving_square(3).as_bytes());
    let att = sticker(dir.path(), "square.tgs", TGS, &data);
    still(&mut cache, &mut rx, &att);

    draw(&mut cache, &[(&att, BOX)], 0, false);
    assert_eq!(
        still_keys(&cache),
        ["m:square.tgs"],
        "the still waits for the loop"
    );
    flushed(&mut cache);
    assert_eq!(cache.loops.started(), ["m:square.tgs"]);
    assert!(cache.loops.player.pending());
    next_result(&mut cache, &mut rx);
    assert_eq!(cache.loops.held(), ["m:square.tgs"]);
    assert!(
        dir.path()
            .join("loops")
            .read_dir()
            .unwrap()
            .next()
            .is_some(),
        "the loop file is in the loop folder"
    );

    draw(&mut cache, &[(&att, BOX)], 0, false);
    flushed(&mut cache);
    let ids = cache.loops.ids_of("m:square.tgs");
    assert_eq!(ids.len(), 3, "three different frames");

    draw(&mut cache, &[(&att, BOX)], 0, false);
    assert_eq!(cache.loops.playing(), ["m:square.tgs"]);
    assert!(
        still_keys(&cache).is_empty(),
        "the loop shows in place of the still"
    );
    flushed(&mut cache);
    let later = (1..24).find_map(|tick| {
        draw(&mut cache, &[(&att, BOX)], tick, false);
        let placed = cache.placements.cells();
        flushed(&mut cache);
        placed
            .first()
            .filter(|(id, _)| *id != ids[0])
            .map(|&(id, _)| id)
    });
    assert!(
        later.is_some_and(|id| ids.contains(&id)),
        "a later tick shows another frame"
    );

    draw(&mut cache, &[(&att, BOX)], 0, true);
    assert!(cache.loops.playing().is_empty());
    assert_eq!(
        still_keys(&cache),
        ["m:square.tgs"],
        "a dimmed pane shows the still"
    );
    flushed(&mut cache);

    // The box leaves the screen, and so does the loop.
    draw(&mut cache, &[], 0, false);
    flushed(&mut cache);
    assert!(cache.loops.held().is_empty());
}

#[test]
fn a_broken_sticker_stays_a_card() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache_without_ffmpeg(dir.path());
    let att = sticker(dir.path(), "broken.tgs", TGS, b"not lottie");
    still(&mut cache, &mut rx, &att);
    assert!(!cache.is_picture(&att));
    assert_eq!(cache.size_for(&att, 32, 12), None);
    assert!(!cache.is_ready(&att.id));
    cache.begin_frame(SCREEN);
    assert!(!cache.place(&att, BOX, false, false), "no still to place");
    flushed(&mut cache);
    assert!(cache.loops.started().is_empty(), "nothing loops");
}

#[test]
fn a_sticker_of_one_frame_keeps_its_still() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache_without_ffmpeg(dir.path());
    let att = sticker(dir.path(), "still.json", TGS, moving_square(1).as_bytes());
    still(&mut cache, &mut rx, &att);
    assert!(cache.is_picture(&att), "plain Lottie JSON shows too");
    draw(&mut cache, &[(&att, BOX)], 0, false);
    flushed(&mut cache);
    assert_eq!(cache.loops.started(), ["m:still.json"]);
    next_result(&mut cache, &mut rx);
    assert!(cache.loops.held().is_empty(), "one frame is no loop");

    draw(&mut cache, &[(&att, BOX)], 4, false);
    assert_eq!(still_keys(&cache), ["m:still.json"]);
    flushed(&mut cache);
    assert_eq!(
        cache.loops.started(),
        ["m:still.json"],
        "no second loop job"
    );
    assert!(!cache.loops.player.pending());
}

#[test]
fn a_failed_loop_tries_once_in_another_box_size() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache_without_ffmpeg(dir.path());
    let att = sticker(dir.path(), "still.json", TGS, moving_square(1).as_bytes());
    still(&mut cache, &mut rx, &att);
    draw(&mut cache, &[(&att, BOX)], 0, false);
    flushed(&mut cache);
    next_result(&mut cache, &mut rx);

    // The failure marks the one box, so the other size of the sticker tries once.
    let small = Rect::new(0, 0, 16, 6);
    for _ in 0..2 {
        draw(&mut cache, &[(&att, BOX), (&att, small)], 0, false);
        flushed(&mut cache);
        if cache.loops.player.pending() {
            next_result(&mut cache, &mut rx);
        }
    }
    assert_eq!(cache.loops.started(), ["m:still.json", "m:still.json"]);
    assert!(cache.loops.held().is_empty());
}
