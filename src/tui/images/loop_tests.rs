//! The tests of the video stills and of the loops: the first frame as the still, the start of a
//! loop, its stop when its box leaves the screen, the cap of the loops and the one synchronized
//! update of a flush. The fake decoder of the picture module stands in for ffmpeg.

use std::sync::atomic::AtomicBool;

use base64::prelude::*;

use tuilibr::pictures::{
    kitty::screen::BEGIN_SYNC,
    motion::{
        Tools, first_frame::decode_first_frame, frame_box::frame_box, loop_frames::LoopFrames,
        loop_frames::decode_loop,
    },
    test_support::video::{animation_info, clip_info, fake_decoder},
};

use super::{
    loops::{LOOP_TARGET, MAX_LOOPS},
    motion::Source,
    *,
};

/// The cell of the tests: 10 x 20 pixels.
pub(super) const CELL: CellSize = CellSize {
    width: 10,
    height: 20,
};

/// The screen of the tests.
pub(super) const SCREEN: Rect = Rect::new(0, 0, 80, 24);

/// The box of a single message picture.
pub(super) const BOX: Rect = Rect::new(0, 0, 32, 12);

/// The programs that nobody starts, and the loop folder below `dir`.
fn motion(dir: &Path) -> Motion {
    Motion {
        tools: Some(Tools {
            ffmpeg: "/fake/ffmpeg".into(),
            ffprobe: "/fake/ffprobe".into(),
        }),
        cache_dir: dir.join("loops"),
    }
}

/// The first frame of a 640x480 clip from the fake decoder: one grey frame.
fn fake_still(_: &Motion, path: &Path) -> Option<DynamicImage> {
    let fake = fake_decoder(clip_info());
    let (width, height) = frame_box((640, 480), LOOP_TARGET);
    fake.queue_run(vec![vec![128; (width * height * 4) as usize]]);
    let ffmpeg = Path::new("/fake/ffmpeg");
    let timeout = Duration::from_secs(5);
    let frame = decode_first_frame(&*fake, ffmpeg, path, LOOP_TARGET, &[], timeout).ok()?;
    Some(DynamicImage::ImageRgba8(frame))
}

/// Three different frames of a 64x48 animation from the fake decoder.
fn fake_loop(_: &Motion, path: &Path, cancel: &AtomicBool) -> io::Result<LoopFrames> {
    let fake = fake_decoder(animation_info());
    let (width, height) = frame_box((64, 48), (LOOP_TARGET.0 / 2, LOOP_TARGET.1 / 2));
    let frame = |value: u8| vec![value; (width * height * 4) as usize];
    fake.queue_run(vec![frame(30), frame(130), frame(230)]);
    decode_loop(
        &*fake,
        Path::new("/fake/ffmpeg"),
        path,
        LOOP_TARGET,
        &[],
        cancel,
    )
}

impl ImageCache {
    /// The fake programs and the fake decoders of these tests, with the loop folder below
    /// `dir`, for the render tests.
    pub(crate) fn use_fake_motion(&mut self, dir: &Path) {
        self.set_motion(Some(motion(dir)));
        self.video_decoder = fake_still;
        self.loops.decoder = fake_loop;
    }
}

/// A cache with the fake programs and the fake decoders.
fn cache(dir: &Path) -> (ImageCache, mpsc::UnboundedReceiver<Msg>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut cache = ImageCache::new(Start::for_kitty(CELL), tx);
    cache.use_fake_motion(dir);
    (cache, rx)
}

/// A downloaded video under `dir`. Only the fake decoders read it.
fn video(dir: &Path, name: &str) -> Attachment {
    let path = dir.join(name);
    std::fs::write(&path, name.as_bytes()).unwrap();
    let mut att = Attachment::new(format!("m:{name}"), "video/mp4");
    att.local_path = Some(path);
    att
}

/// A downloaded file of `mime` under `dir`: a small PNG for `image/png`, else its name as its
/// bytes.
fn file(dir: &Path, name: &str, mime: &str) -> Attachment {
    let path = if mime == "image/png" {
        tests::png(dir, name, 40, 30)
    } else {
        let path = dir.join(name);
        std::fs::write(&path, name.as_bytes()).unwrap();
        path
    };
    let mut att = Attachment::new(format!("m:{name}"), mime);
    att.local_path = Some(path);
    att
}

/// Hand the next result of a worker to the cache.
pub(super) fn next_result(cache: &mut ImageCache, rx: &mut mpsc::UnboundedReceiver<Msg>) {
    match rx.blocking_recv() {
        Some(Msg::ImageReady { key, decode, image }) => cache.ready(key, decode, image),
        Some(Msg::LoopReady(result)) => cache.loop_ready(result),
        _ => panic!("expected a still or a loop"),
    }
}

/// The stills of `atts`, decoded.
fn stills(cache: &mut ImageCache, rx: &mut mpsc::UnboundedReceiver<Msg>, atts: &[&Attachment]) {
    for att in atts {
        if att.is_video() {
            // Only the card of a video on screen starts its decode.
            assert_eq!(cache.size_for(att, 32, 12), None);
            assert!(
                !cache.is_pending(&att.id),
                "the layout starts no video decode"
            );
            cache.ask_still(att);
        } else {
            assert_eq!(cache.size_for(att, 32, 12), None, "the still decodes");
        }
    }
    // The layout asks start with the next frame.
    cache.begin_frame(SCREEN);
    for _ in atts {
        next_result(cache, rx);
    }
}

/// The draw of one frame at `tick`: each attachment in its box, as a message picture.
pub(super) fn draw(cache: &mut ImageCache, boxes: &[(&Attachment, Rect)], tick: u64, dimmed: bool) {
    cache.begin_frame(SCREEN);
    cache.loops.pin_tick(tick);
    for (att, area) in boxes {
        assert!(cache.place(att, *area, false, dimmed), "the still is ready");
    }
}

/// The bytes of the flush after a draw.
pub(super) fn flushed(cache: &mut ImageCache) -> String {
    let mut out = Vec::new();
    cache.flush(&mut out).unwrap();
    String::from_utf8(out).unwrap()
}

/// The keys of the stills of this frame.
pub(super) fn still_keys(cache: &ImageCache) -> Vec<&str> {
    cache.placed().iter().map(|placed| placed.key).collect()
}

/// A cache whose loop of `clip` is in the terminal and plays from the next draw on.
fn sent_loop(dir: &Path, clip: &Attachment) -> (ImageCache, mpsc::UnboundedReceiver<Msg>) {
    let (mut cache, mut rx) = cache(dir);
    stills(&mut cache, &mut rx, &[clip]);
    draw(&mut cache, &[(clip, BOX)], 0, false);
    flushed(&mut cache);
    next_result(&mut cache, &mut rx);
    draw(&mut cache, &[(clip, BOX)], 0, false);
    flushed(&mut cache);
    (cache, rx)
}

#[test]
fn a_video_shows_its_first_frame_as_its_still() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache(dir.path());
    let clip = video(dir.path(), "clip.mp4");
    assert!(
        !cache.is_picture(&clip),
        "a card until the first frame is there"
    );
    stills(&mut cache, &mut rx, &[&clip]);
    assert!(cache.is_picture(&clip));
    assert!(cache.size_for(&clip, 32, 12).is_some());
    draw(&mut cache, &[(&clip, BOX)], 0, false);
    assert_eq!(still_keys(&cache), ["m:clip.mp4"]);
    assert_eq!(
        cache.placed()[0].pixels.get_pixel(12, 12).0[..3],
        [128, 128, 128]
    );
}

#[test]
fn a_video_without_ffmpeg_or_its_file_stays_a_card() {
    let dir = tempfile::tempdir().unwrap();
    let clip = video(dir.path(), "clip.mp4");
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut without = ImageCache::new(Start::for_kitty(CELL), tx);
    assert!(!without.is_picture(&clip));
    assert_eq!(without.size_for(&clip, 32, 12), None);
    assert!(!without.place(&clip, BOX, false, false));
    assert_eq!(without.decodes_started(), 0, "no still decodes");

    let (with, _rx) = cache(dir.path());
    let mut remote = clip.clone();
    remote.local_path = None;
    assert!(!with.is_picture(&remote), "a video before its download");
}

#[test]
fn svg_and_pdf_are_pictures_in_the_timeline_only() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, _rx) = cache(dir.path());
    let svg = file(dir.path(), "drawing.svg", "image/svg+xml");
    let pdf = file(dir.path(), "invoice.pdf", "application/pdf");
    for att in [&svg, &pdf] {
        assert!(is_picture(att, false), "{} can show as a picture", att.mime);
        assert!(!att.is_image(), "the gallery does not take {}", att.mime);
        assert!(!cache.is_picture(att), "a card until its still is there");
        cache.sizes.insert(att.id.clone(), (40, 30));
        assert!(cache.is_picture(att), "{} shows as a picture", att.mime);
    }
    let mut remote = pdf;
    remote.local_path = None;
    assert!(!is_picture(&remote, true), "a PDF before its download");
    let mut photo = Attachment::new("m:photo".into(), "image/jpeg");
    assert!(
        cache.is_picture(&photo),
        "a photo keeps its tile before its download"
    );
    photo.mime = "text/plain".into();
    assert!(!cache.is_picture(&photo));
}

/// The centre pixel of the decoded still of an SVG that draws the image `href` over green.
fn svg_centre(dir: &Path, name: &str, href: &str) -> [u8; 3] {
    let path = dir.join(name);
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="100" height="100"><rect width="100" height="100" fill="#00ff00"/><image width="100" height="100" href="{href}" xlink:href="{href}"/></svg>"##
    );
    std::fs::write(&path, svg).unwrap();
    let mut att = Attachment::new(format!("m:{name}"), "image/svg+xml");
    att.local_path = Some(path);
    let (mut cache, mut rx) = cache(dir);
    stills(&mut cache, &mut rx, &[&att]);
    draw(&mut cache, &[(&att, BOX)], 0, false);
    let pixels = &cache.placed()[0].pixels;
    let centre = pixels.get_pixel(pixels.width() / 2, pixels.height() / 2).0;
    [centre[0], centre[1], centre[2]]
}

#[test]
fn sips_draws_no_file_that_an_svg_names() {
    let dir = tempfile::tempdir().unwrap();
    let blue = dir.path().join("blue.png");
    image::RgbImage::from_pixel(100, 100, image::Rgb([0, 0, 255]))
        .save(&blue)
        .unwrap();
    let inline = format!(
        "data:image/png;base64,{}",
        BASE64_STANDARD.encode(std::fs::read(&blue).unwrap())
    );
    assert_eq!(
        svg_centre(dir.path(), "inline.svg", &inline),
        [0, 0, 255],
        "an inline image shows"
    );
    for (name, href) in [
        ("absolute.svg", format!("file://{}", blue.display())),
        ("relative.svg", "blue.png".to_owned()),
    ] {
        let [_, _, blue_channel] = svg_centre(dir.path(), name, &href);
        assert!(blue_channel < 128, "{name} draws no pixel of the file");
    }
}

#[test]
fn a_loop_starts_after_the_still_and_plays_on_the_ticks() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache(dir.path());
    let clip = video(dir.path(), "clip.mp4");
    stills(&mut cache, &mut rx, &[&clip]);

    draw(&mut cache, &[(&clip, BOX)], 0, false);
    assert_eq!(
        still_keys(&cache),
        ["m:clip.mp4"],
        "the still waits for the loop"
    );
    flushed(&mut cache);
    assert_eq!(cache.loops.decoding(), ["m:clip.mp4"]);
    next_result(&mut cache, &mut rx);
    assert_eq!(cache.loops.held(), ["m:clip.mp4"]);
    assert!(
        dir.path()
            .join("loops")
            .read_dir()
            .unwrap()
            .next()
            .is_some(),
        "the loop file is in the loop folder"
    );

    // The frames go out without a place, and the still shows until the terminal holds them.
    draw(&mut cache, &[(&clip, BOX)], 0, false);
    assert!(cache.loops.playing().is_empty());
    assert_eq!(still_keys(&cache), ["m:clip.mp4"]);
    flushed(&mut cache);
    let ids = cache.loops.ids_of("m:clip.mp4");
    assert_eq!(ids.len(), 3);
    assert!(
        ids.iter()
            .all(|&id| cache.screen.stores(id) && id >= LOOP_IDS_START)
    );

    draw(&mut cache, &[(&clip, BOX)], 0, false);
    assert_eq!(cache.loops.playing(), ["m:clip.mp4"]);
    assert!(
        still_keys(&cache).is_empty(),
        "the loop shows in place of the still"
    );
    assert_eq!(cache.placements.cells(), [(ids[0], BOX)]);
    flushed(&mut cache);

    let later = (1..24).find_map(|tick| {
        draw(&mut cache, &[(&clip, BOX)], tick, false);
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
}

#[test]
fn a_loop_leaves_with_its_box() {
    let dir = tempfile::tempdir().unwrap();
    let clip = video(dir.path(), "clip.mp4");
    let (mut cache, _rx) = sent_loop(dir.path(), &clip);
    let ids = cache.loops.ids_of("m:clip.mp4");
    draw(&mut cache, &[(&clip, BOX)], 0, false);
    assert_eq!(cache.loops.playing(), ["m:clip.mp4"]);
    flushed(&mut cache);

    draw(&mut cache, &[], 0, false);
    let out = flushed(&mut cache);
    assert!(cache.loops.held().is_empty());
    for id in ids {
        assert!(
            out.contains(&format!("a=d,d=I,i={id},")),
            "frame {id} leaves"
        );
        assert!(!cache.screen.stores(id));
    }
}

#[test]
fn a_job_stops_when_its_box_leaves() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache(dir.path());
    let clip = video(dir.path(), "clip.mp4");
    stills(&mut cache, &mut rx, &[&clip]);
    draw(&mut cache, &[(&clip, BOX)], 0, false);
    flushed(&mut cache);
    assert_eq!(cache.loops.decoding(), ["m:clip.mp4"]);
    draw(&mut cache, &[], 0, false);
    flushed(&mut cache);
    assert!(
        cache.loops.player.pending(),
        "the cancelled job holds its slot"
    );
    next_result(&mut cache, &mut rx);
    assert!(!cache.loops.player.pending());
    assert!(cache.loops.held().is_empty(), "a late loop does not land");
}

#[test]
fn at_most_four_loops_play_or_decode() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache(dir.path());
    let clips: Vec<Attachment> = (0..6)
        .map(|n| video(dir.path(), &format!("clip{n}.mp4")))
        .collect();
    let refs: Vec<&Attachment> = clips.iter().collect();
    stills(&mut cache, &mut rx, &refs);
    let boxes: Vec<(&Attachment, Rect)> = clips
        .iter()
        .zip(0u16..)
        .map(|(clip, n)| (clip, Rect::new(n * 12, 0, 12, 6)))
        .collect();
    draw(&mut cache, &boxes, 0, false);
    flushed(&mut cache);
    assert_eq!(MAX_LOOPS, 4);
    assert_eq!(
        cache.loops.started(),
        ["m:clip0.mp4", "m:clip1.mp4", "m:clip2.mp4", "m:clip3.mp4"],
        "the first boxes in the order of the screen"
    );
    for _ in 0..MAX_LOOPS {
        next_result(&mut cache, &mut rx);
    }
    draw(&mut cache, &boxes, 0, false);
    flushed(&mut cache);
    assert_eq!(cache.loops.held().len(), MAX_LOOPS);
    assert!(!cache.loops.player.pending(), "no fifth job");
    assert_eq!(cache.loops.started().len(), MAX_LOOPS);
}

#[test]
fn a_dimmed_pane_shows_the_still() {
    let dir = tempfile::tempdir().unwrap();
    let clip = video(dir.path(), "clip.mp4");
    let (mut cache, _rx) = sent_loop(dir.path(), &clip);
    draw(&mut cache, &[(&clip, BOX)], 0, true);
    assert!(cache.loops.playing().is_empty());
    assert_eq!(still_keys(&cache), ["m:clip.mp4"]);
    assert!(cache.placed()[0].dimmed);
    flushed(&mut cache);
    assert_eq!(
        cache.loops.held(),
        ["m:clip.mp4"],
        "the loop waits for the focus"
    );
}

#[test]
fn a_flush_with_a_loop_and_a_still_is_one_synchronized_update() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache(dir.path());
    let clip = video(dir.path(), "clip.mp4");
    let photo = file(dir.path(), "photo.png", "image/png");
    stills(&mut cache, &mut rx, &[&clip, &photo]);
    draw(&mut cache, &[(&clip, BOX)], 0, false);
    flushed(&mut cache);
    next_result(&mut cache, &mut rx);

    // The loop frames and the first still of the photo go out in this flush.
    let photo_box = Rect::new(40, 0, 4, 2);
    draw(&mut cache, &[(&clip, BOX), (&photo, photo_box)], 0, false);
    let out = flushed(&mut cache);
    let ids = cache.loops.ids_of("m:clip.mp4");
    assert!(ids.iter().all(|&id| cache.screen.stores(id)));
    assert!(out.contains("a=T"), "the still of the photo goes out");
    let begin = String::from_utf8(BEGIN_SYNC.to_vec()).unwrap();
    assert_eq!(out.matches(&begin).count(), 1, "one sync start");
    assert_eq!(out.matches("\x1b7").count(), 1, "one cursor save");
    assert_eq!(out.matches("\x1b8").count(), 1, "one cursor restore");
    assert!(
        out.find("\x1b7") < out.find("a=t"),
        "the cursor save comes before the loop frames"
    );
}

/// A Live Photo under `dir`: a still of `image/heic` (a PNG file stands in for the HEIC file)
/// and the cached copy of its video as the motion.
fn live_photo(dir: &Path) -> Attachment {
    let mut photo = file(dir, "live.png", "image/png");
    photo.mime = "image/heic".into();
    let motion = dir.join("live.mov");
    std::fs::write(&motion, b"motion").unwrap();
    photo.motion = Some(motion);
    photo
}

#[test]
fn a_live_photo_shows_its_still_first_and_then_loops_its_motion() {
    let dir = tempfile::tempdir().unwrap();
    let photo = live_photo(dir.path());
    assert_eq!(
        loop_source(&photo),
        Some((dir.path().join("live.mov"), Source::Video)),
        "the motion loops as a video"
    );
    let (mut cache, mut rx) = cache(dir.path());
    assert!(cache.is_picture(&photo), "the still is a picture");
    stills(&mut cache, &mut rx, &[&photo]);
    draw(&mut cache, &[(&photo, BOX)], 0, false);
    assert_eq!(still_keys(&cache), ["m:live.png"], "the still shows first");
    flushed(&mut cache);
    assert_eq!(cache.loops.decoding(), ["m:live.png"]);
    next_result(&mut cache, &mut rx);
    draw(&mut cache, &[(&photo, BOX)], 0, false);
    flushed(&mut cache);

    draw(&mut cache, &[(&photo, BOX)], 0, false);
    assert_eq!(cache.loops.playing(), ["m:live.png"]);
    assert!(
        still_keys(&cache).is_empty(),
        "the motion shows in place of the still"
    );
    flushed(&mut cache);

    draw(&mut cache, &[(&photo, BOX)], 0, true);
    assert!(cache.loops.playing().is_empty());
    assert_eq!(
        still_keys(&cache),
        ["m:live.png"],
        "a dimmed pane shows the still"
    );
}

#[test]
fn a_live_photo_without_its_motion_file_stays_a_still() {
    let dir = tempfile::tempdir().unwrap();
    let photo = live_photo(dir.path());
    std::fs::remove_file(dir.path().join("live.mov")).unwrap();
    assert_eq!(
        loop_source(&photo),
        photo
            .local_path
            .clone()
            .map(|still| (still, Source::Animation)),
        "only the still is left, and it is no video"
    );
    let (mut cache, mut rx) = cache(dir.path());
    stills(&mut cache, &mut rx, &[&photo]);
    draw(&mut cache, &[(&photo, BOX)], 0, false);
    flushed(&mut cache);
    next_result(&mut cache, &mut rx);
    draw(&mut cache, &[(&photo, BOX)], 0, false);
    assert!(cache.loops.held().is_empty(), "the still has no animation");
    assert!(cache.loops.playing().is_empty());
    assert_eq!(still_keys(&cache), ["m:live.png"]);
}

#[test]
fn a_new_motion_drops_the_jobs_of_the_old_one() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache(dir.path());
    let clip = video(dir.path(), "clip.mp4");
    stills(&mut cache, &mut rx, &[&clip]);
    draw(&mut cache, &[(&clip, BOX)], 0, false);
    flushed(&mut cache);
    assert!(cache.loops.player.pending());

    cache.set_motion(Some(motion(dir.path())));
    assert!(
        cache.loops.player.pending(),
        "the cancelled job holds its slot"
    );
    next_result(&mut cache, &mut rx);
    assert!(!cache.loops.player.pending());
    assert!(
        cache.loops.held().is_empty(),
        "the result of the old job goes away"
    );
    draw(&mut cache, &[(&clip, BOX)], 0, false);
    flushed(&mut cache);
    assert_eq!(
        cache.loops.started(),
        ["m:clip.mp4", "m:clip.mp4"],
        "the box starts a new job"
    );
}

#[test]
fn a_loop_wakes_the_event_loop_at_its_next_frame() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache(dir.path());
    let clip = video(dir.path(), "clip.mp4");
    stills(&mut cache, &mut rx, &[&clip]);
    let start = cache.loops.clock.instant_of(0);
    draw(&mut cache, &[(&clip, BOX)], 0, false);
    assert_eq!(cache.loop_wake(start), None, "no loop yet");
    flushed(&mut cache);
    next_result(&mut cache, &mut rx);
    draw(&mut cache, &[(&clip, BOX)], 0, false);
    assert_eq!(
        cache.loop_wake(start),
        Some(Duration::ZERO),
        "the frames wait for their transfer"
    );
    flushed(&mut cache);

    draw(&mut cache, &[(&clip, BOX)], 0, false);
    assert_eq!(cache.loops.playing(), ["m:clip.mp4"]);
    let wake = cache.loop_wake(start).unwrap();
    assert!(
        !wake.is_zero() && wake < Duration::from_secs(1),
        "the next frame change, not the tick: {wake:?}"
    );
    draw(&mut cache, &[(&clip, BOX)], 0, true);
    assert_eq!(cache.loop_wake(start), None, "a dimmed pane needs no wake");
}

/// A cache on a terminal that plays the Kitty animations itself, with the loop of `clip` sent
/// and placed.
fn animated_loop(dir: &Path, clip: &Attachment) -> (ImageCache, mpsc::UnboundedReceiver<Msg>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut start = Start::for_kitty(CELL);
    start.backend = start
        .backend
        .with_loops(tuilibr::pictures::kitty::Loops::Animation);
    let mut cache = ImageCache::new(start, tx);
    cache.use_fake_motion(dir);
    stills(&mut cache, &mut rx, &[clip]);
    draw(&mut cache, &[(clip, BOX)], 0, false);
    flushed(&mut cache);
    next_result(&mut cache, &mut rx);
    draw(&mut cache, &[(clip, BOX)], 0, false);
    flushed(&mut cache);
    draw(&mut cache, &[(clip, BOX)], 0, false);
    (cache, rx)
}

#[test]
fn a_terminal_with_kitty_animations_plays_each_loop_under_one_id() {
    let dir = tempfile::tempdir().unwrap();
    let clip = video(dir.path(), "clip.mp4");
    let (cache, _rx) = animated_loop(dir.path(), &clip);
    let ids = cache.loops.ids_of("m:clip.mp4");
    assert_eq!(ids.len(), 1, "one id for every frame");
    assert_eq!(cache.loops.playing(), ["m:clip.mp4"]);
    assert_eq!(cache.placements.cells(), [(ids[0], BOX)]);
    assert_eq!(
        cache.loop_wake(Instant::now()),
        None,
        "the terminal plays the frames"
    );
}

#[test]
fn a_focus_gain_sends_an_animation_again() {
    let dir = tempfile::tempdir().unwrap();
    let clip = video(dir.path(), "clip.mp4");
    let (mut cache, _rx) = animated_loop(dir.path(), &clip);
    let id = cache.loops.ids_of("m:clip.mp4")[0];
    assert!(!flushed(&mut cache).contains("a=a"), "the animation runs");

    cache.focus_gained();
    let mut out = String::new();
    for _ in 0..2 {
        draw(&mut cache, &[(&clip, BOX)], 0, false);
        out.push_str(&flushed(&mut cache));
    }
    assert!(
        out.contains(&format!("a=a,q=2,i={id},")),
        "the animation goes out whole"
    );
}

#[test]
fn a_loop_behind_waiting_stills_wakes_on_the_tick() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache(dir.path());
    let clip = video(dir.path(), "clip.mp4");
    let big: Vec<Attachment> = (0..4)
        .map(|n| {
            let name = format!("big{n}.png");
            let mut att = Attachment::new(format!("m:{name}"), "image/png");
            att.local_path = Some(tests::png(dir.path(), &name, 1600, 1000));
            att
        })
        .collect();
    let mut atts = vec![&clip];
    atts.extend(&big);
    stills(&mut cache, &mut rx, &atts);
    let mut boxes = vec![(&clip, BOX)];
    boxes.extend(big.iter().map(|att| (att, SCREEN)));

    // The stills fill more than the byte cap of one pass, and the loop lands after it.
    draw(&mut cache, &boxes, 0, false);
    flushed(&mut cache);
    assert!(!cache.screen.waiting().is_empty(), "stills wait");
    // A PNG can be an APNG, so each big still has a loop job too, and each fails.
    while cache.loops.player.pending() {
        next_result(&mut cache, &mut rx);
    }
    assert_eq!(cache.loops.held(), ["m:clip.mp4"]);
    draw(&mut cache, &boxes, 0, false);
    assert!(cache.loops.player.needs_send());
    assert!(cache.pictures_wait(), "the tick draws again");
    // The flush finds stills that wait, so the player holds the loop back.
    flushed(&mut cache);
    assert!(cache.loops.playing().is_empty(), "the loop waits");
    let wake = cache.loop_wake(Instant::now());
    assert!(
        wake.is_some_and(|wake| wake > Duration::ZERO),
        "the next tick of the clock keeps the pace of the drain, not a wake at once: {wake:?}"
    );

    for _ in 0..10 {
        if cache.screen.waiting().is_empty() {
            break;
        }
        draw(&mut cache, &boxes, 0, false);
        flushed(&mut cache);
    }
    draw(&mut cache, &boxes, 0, false);
    assert!(cache.loops.player.needs_send());
    assert_eq!(
        cache.loop_wake(Instant::now()),
        Some(Duration::ZERO),
        "after the drain, the loop goes out at once"
    );
}

#[test]
fn a_failed_loop_starts_no_second_job_while_its_box_stays() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cache, mut rx) = cache(dir.path());
    // A Live Photo without its motion file: the still has no animation, so the job fails.
    let photo = live_photo(dir.path());
    std::fs::remove_file(dir.path().join("live.mov")).unwrap();
    stills(&mut cache, &mut rx, &[&photo]);
    draw(&mut cache, &[(&photo, BOX)], 0, false);
    flushed(&mut cache);
    next_result(&mut cache, &mut rx);
    for tick in 1..4 {
        draw(&mut cache, &[(&photo, BOX)], tick, false);
        flushed(&mut cache);
    }
    assert_eq!(cache.loops.started(), ["m:live.png"], "one job");
    assert!(!cache.loops.player.pending());

    // The failure lasts one visit: the box leaves, comes back and tries once more.
    draw(&mut cache, &[], 0, false);
    flushed(&mut cache);
    draw(&mut cache, &[(&photo, BOX)], 0, false);
    flushed(&mut cache);
    assert_eq!(cache.loops.started(), ["m:live.png", "m:live.png"]);
}

#[test]
fn a_loop_that_is_partly_on_screen_shows_the_crop_of_its_still() {
    let dir = tempfile::tempdir().unwrap();
    let clip = video(dir.path(), "clip.mp4");
    let (mut cache, _rx) = sent_loop(dir.path(), &clip);
    let cut = Cut {
        shown: Rect::new(0, 0, 32, 8),
        rows: BOX.height,
        above: 4,
    };
    cache.begin_frame(SCREEN);
    cache.loops.pin_tick(0);
    assert!(cache.place(&clip, cut, false, false));
    assert!(cache.loops.playing().is_empty());
    assert_eq!(still_keys(&cache), ["m:clip.mp4"]);
    assert_eq!(cache.placed()[0].cells, cut.shown);
    let (width, height) = cache.placed()[0].pixels.dimensions();
    assert_eq!(
        cache.placed()[0].crop,
        Some(Crop {
            x: 0,
            y: height / 3,
            width,
            height: height * 2 / 3,
        })
    );
    assert_eq!(
        cache.loops.held(),
        ["m:clip.mp4"],
        "the player keeps the loop"
    );

    // The whole box plays the loop again.
    draw(&mut cache, &[(&clip, BOX)], 0, false);
    assert_eq!(cache.loops.playing(), ["m:clip.mp4"]);
}
