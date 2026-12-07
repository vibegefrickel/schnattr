//! Pictures in the terminal: the cache of the decoded pictures, their copies for the boxes of
//! cells, and the placements of each frame. The picture module (`tuilibr::pictures`) decodes,
//! shapes the copies, bounds the decode jobs and writes the Kitty output. A miss queues a decode
//! job, and the picture shows up a frame later, after the TUI applies its `Msg::ImageReady`.
//! After each draw, `flush` sends the changes to the terminal. A video and a TGS sticker show
//! their first frame, and a video, an animation or a sticker loops in its box (`loops`).

#[cfg(test)]
mod loop_tests;
mod loops;
mod motion;
#[cfg(test)]
pub(crate) mod sticker_tests;
#[cfg(test)]
mod tests;

pub(super) use loops::LoopResult;
pub(super) use motion::Motion;

use std::{
    collections::HashMap,
    io,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use image::DynamicImage;
use lru::LruCache;
use ratatui::{layout::Rect, style::Color};
use tokio::sync::mpsc;

use self::{
    loops::{LOOP_IDS_START, LoopKey, Loops},
    motion::{Route, VideoDecoder, is_picture, loop_source, route_of, sticker_still, video_still},
};
use super::{frame::CellSize, tasks::Msg};
use crate::{
    hash::fnv1a,
    model::{Attachment, ConvId},
};
use tuilibr::icons::{self, Icon, Look};
use tuilibr::pictures::{
    decode::{EmbeddedThumbnail, decode_image},
    jobs::{
        pool::{ThumbPhase, spawn_job},
        queue::{JobSlots, Priority, ThumbJob},
    },
    kitty::{
        KittyBackend, Pixels,
        protocol::Crop,
        screen::{Placements, Screen, Update},
    },
    shape::copies::{self, Bitmap, Kind},
};
use tuilibr::terminal::start::Start;

/// Decoded bitmaps that the cache holds in memory beyond the ones on screen. The cache drops the
/// least recently drawn bitmap first. It never drops a picture drawn in this frame or the last
/// one, so a screen with more pictures holds them all. The list and the header share the entry
/// of a chat picture.
const MAX_ENTRIES: NonZeroUsize = NonZeroUsize::new(48).unwrap();

/// The copies of one picture: the header and the list of a chat picture, each bright and
/// dimmed, so a change of the focus finds both forms and sends no pixels again. A message
/// picture needs two. A box that changed its size pushes out the least recently placed copy.
const MAX_COPIES: usize = 4;

/// Decodes that run at the same time. A photo of 12 megapixels takes about 50 MB while it
/// decodes, and a chat can ask for dozens of pictures in one frame.
const MAX_DECODES: usize = 2;

/// The decoder keeps pictures no larger than this edge. A timeline never needs more pixels than
/// that, and a 1200² RGBA bitmap is about 5.5 MB instead of 23 MB at 2400².
const MAX_DECODE_PX: u32 = 1200;

/// How often the cache compares the file of a drawn avatar with the decoded one.
const AVATAR_STAMP_EVERY: Duration = Duration::from_secs(1);

/// After this time, the cache tries again a file that failed to decode (half-written download,
/// bad data).
const RETRY_FAILED_AFTER: Duration = Duration::from_secs(15);

/// A picture box and its part on screen. The copy and its Kitty id come from the full box, so a
/// scroll only moves the crop of one stored copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cut {
    /// The cells of the box that show.
    pub(crate) shown: Rect,
    /// The rows of the full box.
    pub(crate) rows: u16,
    /// The rows of the box above `shown`.
    pub(crate) above: u16,
}

impl Cut {
    /// The full box at the place of `shown`: the copy and the loop take only its size.
    const fn full(self) -> Rect {
        Rect::new(self.shown.x, self.shown.y, self.shown.width, self.rows)
    }

    /// A whole box places without a crop, as before the scroll cut it.
    const fn is_whole(self) -> bool {
        self.above == 0 && self.shown.height == self.rows
    }

    /// The pixel rows of `shown` in a copy of `size`. Kitty cannot clip, so the crop moves in
    /// whole cells.
    fn crop(self, (width, height): (u32, u32)) -> Crop {
        let rows = u32::from(self.rows.max(1));
        Crop {
            x: 0,
            y: height * u32::from(self.above) / rows,
            width,
            height: height * u32::from(self.shown.height) / rows,
        }
    }
}

impl From<Rect> for Cut {
    /// A box that shows in full.
    fn from(cells: Rect) -> Self {
        Self {
            shown: cells,
            rows: cells.height,
            above: 0,
        }
    }
}

/// The cache key of the picture of a chat, for the header and the list. Each box gets its own
/// copy with its own Kitty id, because the engine places a copy without a scale.
pub(super) fn avatar_key(conv: &ConvId) -> String {
    format!("{AVATAR_PREFIX}{conv}")
}

/// Avatars keep one fixed path per peer, and their files change in place. So their entries also
/// remember the stamp of the file (see `File`).
const AVATAR_PREFIX: &str = "avatar:";

/// The cache key of the shared icon of a chat without a picture, for the header and the list.
/// The kind and the hash of the title pick the picture. So a rename gets a new key, and nothing
/// has to forget the old one. Two chats with the same kind and title share the entry, and the
/// engine places it twice.
pub(super) fn stand_in_key(group: bool, title: &str) -> String {
    let kind = if group { "group" } else { "direct" };
    format!("{STAND_IN_PREFIX}{kind}:{:016x}", fnv1a(title.as_bytes()))
}

/// The shared icon of the kind of chat.
pub(super) const fn stand_in_icon(group: bool) -> Icon {
    if group { Icon::Users } else { Icon::User }
}

/// The terminal colour of a title, stable across runs and builds.
pub(super) fn stand_in_color(title: &str) -> Color {
    let slot = usize::try_from(fnv1a(title.as_bytes()) % STAND_IN_SLOTS.len() as u64).unwrap_or(0);
    STAND_IN_SLOTS[slot]
}

/// The edge of the source in pixels. One source serves the list and the header.
const STAND_IN_SIZE: u32 = 128;

/// The twelve chromatic slots in the order of agendr. Red and green come last.
const STAND_IN_SLOTS: [Color; 12] = [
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
];

/// Stand-in icons have no file: the UI thread renders them at their first draw.
const STAND_IN_PREFIX: &str = "stand-in:";

/// A chat picture and its stand-in fill their box, even from a file smaller than the box (a
/// `WhatsApp` preview is 96 px), and get rounded corners. A message picture never grows and
/// keeps its hard corners.
fn kind_of(key: &str) -> Kind {
    if key.starts_with(AVATAR_PREFIX) || key.starts_with(STAND_IN_PREFIX) {
        Kind::Chat
    } else {
        Kind::Message { right: false }
    }
}

/// The status line in a terminal without the Kitty graphics protocol.
pub(super) const NO_PICTURES: &str =
    "Pictures need a terminal with the Kitty graphics protocol (Ghostty, Kitty, WezTerm).";

/// What a picture file looked like at its decode: modification time and size.
type File = Option<(SystemTime, u64)>;

/// Turns a picture file into a bitmap.
type Decoder = fn(&Path) -> Option<DynamicImage>;

/// Read, turn upright and fit one picture into `MAX_DECODE_PX`, in sRGB. An opaque picture
/// stays RGB, so its copies go out as RGB and take 3 bytes per pixel.
fn decode(path: &Path) -> Option<DynamicImage> {
    let edge = (MAX_DECODE_PX, MAX_DECODE_PX);
    let decoded = decode_image(path, Some(edge), EmbeddedThumbnail::Deny).ok()?;
    let opaque = decoded.opaque || !decoded.image.color().has_alpha();
    let fitted = DynamicImage::ImageRgba8(decoded.fit_within(MAX_DECODE_PX, MAX_DECODE_PX));
    Some(if opaque {
        DynamicImage::ImageRgb8(fitted.into_rgb8())
    } else {
        fitted
    })
}

fn file_stamp(path: &Path) -> File {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

pub(crate) struct ImageCache {
    /// The answers of the terminal at the start: the cell size in pixels and the graphics
    /// protocol.
    terminal: Start,
    entries: LruCache<String, Slot>,
    /// The pixel size of each message picture after its first decode. The layout reads it, so
    /// only drawing holds or decodes a bitmap. A chat with more pictures than `MAX_ENTRIES` then
    /// decodes each picture once, not in each frame.
    sizes: HashMap<String, (u32, u32)>,
    /// The decodes that run, at most `MAX_DECODES`, and the waiting ones in the order of the
    /// screen. A key runs one decode at a time.
    jobs: JobSlots<String>,
    /// The file and the number of each waiting decode.
    waiting: HashMap<String, Job>,
    /// The draw asks of this frame so far: the place of the next one in the order of the screen.
    asks: usize,
    /// The layout asks of this frame so far (`rank`).
    layout_asks: usize,
    /// The number of the current frame, from 1 (`begin_frame`).
    frame: u64,
    /// The last decode number at the time when the cache forgot a key. A new file replaced the
    /// file of that key, so a decode that started before must not land.
    forgotten: HashMap<String, u64>,
    tx: mpsc::UnboundedSender<Msg>,
    /// Numbers the decodes, so a result lands only in the slot that still waits for it.
    decodes: u64,
    /// `decode`, and in tests a decoder that fails on purpose.
    decoder: Decoder,
    /// `video_still`, and in tests a fake decoder.
    video_decoder: VideoDecoder,
    /// The keys whose still is the first frame of a video or of a sticker, and their route.
    still_routes: HashMap<String, Route>,
    /// The loops of the videos, the animations and the stickers on screen, and the programs of
    /// the stills.
    loops: Loops,
    /// The Kitty ids of the copies.
    ids: Ids,
    /// The transfer medium of the terminal, from the probe at the start.
    backend: KittyBackend,
    /// The places of the copies in the frame that the TUI draws now.
    placements: Placements,
    /// What the terminal holds already.
    screen: Screen,
    /// `take_notice` gave its notice in this run.
    notice_given: bool,
}

/// The Kitty ids of the copies: the last id and the ids of the copies that left the cache. The
/// next flush deletes them in the terminal. The copies take the ids below `LOOP_IDS_START`, and
/// the loop frames take the ids from it (`loops::Loops`).
#[derive(Default)]
struct Ids {
    last: u32,
    retired: Vec<u32>,
}

impl Ids {
    /// A new id below the loop ids. The id 0 has no picture in the protocol.
    const fn next(&mut self) -> u32 {
        self.last = if self.last.saturating_add(1) >= LOOP_IDS_START {
            1
        } else {
            self.last + 1
        };
        self.last
    }

    /// The copies of `slot` leave the cache, so the terminal deletes them at the next flush.
    fn retire(&mut self, slot: Slot) {
        if let State::Ready(entry) = slot.state {
            self.retired.extend(entry.copies.iter().map(|copy| copy.id));
        }
    }
}

/// What asks for a picture: the layout measures the whole loaded window, the draw only what
/// the screen shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ask {
    Layout,
    Draw,
}

/// The rank of the first layout ask of a frame: far behind every draw ask, and before the
/// decodes of older frames (`demote_waiting`).
const LAYOUT_RANKS: usize = usize::MAX / 2;

/// One decode that waits for a worker.
struct Job {
    path: PathBuf,
    number: u64,
    /// The still of a video or a sticker is its first frame.
    route: Route,
}

/// One copy of a picture under its own Kitty id.
struct BoxCopy {
    /// The pixel size of the box.
    size: (u32, u32),
    /// One attachment can show as a picture and as a tile in boxes of one size.
    kind: Kind,
    dimmed: bool,
    id: u32,
    pixels: Bitmap,
    /// The frame that placed the copy last.
    used: u64,
}

struct Slot {
    state: State,
    last_used: Instant,
    /// The file as it was when the decode of this slot started. The cache compares only avatars
    /// with it. A slot made without a decode has none, so the cache compares the file of an
    /// avatar with it anew.
    file: File,
    /// The time when the cache last compared the file of an avatar with `file`. The header draws
    /// it every frame, and a `stat` on each of them blocks the UI thread.
    stamp_checked: Instant,
    /// A second decode, started because the file changed while the old picture stays drawn.
    refresh: Option<u64>,
    /// The frame that last drew this picture, 0 for never: `trim` keeps what is on screen.
    drawn: u64,
}

enum State {
    /// Waiting for the decode with this number.
    Pending(u64),
    Failed,
    /// Boxed: the bitmap and its copies are large next to the two marker variants.
    Ready(Box<Entry>),
}

struct Entry {
    width_px: u32,
    height_px: u32,
    /// The decoded bitmap, or the rendered icon of a stand-in. The copies for the boxes come from it.
    source: DynamicImage,
    /// The copies for the boxes that show the picture, each under its own Kitty id.
    copies: Vec<BoxCopy>,
}

impl Entry {
    /// A picture without copies yet.
    fn new(source: DynamicImage) -> Self {
        Self {
            width_px: source.width(),
            height_px: source.height(),
            source,
            copies: Vec::new(),
        }
    }

    /// The Kitty id of the copy for a box of `size` pixels. The first ask makes the copy. A
    /// dimmed copy comes from the bright copy of the same box, and the bright copy stays for
    /// the next change of the focus.
    fn copy_for(
        &mut self,
        (size, dimmed): ((u32, u32), bool),
        kind: Kind,
        frame: u64,
        ids: &mut Ids,
    ) -> u32 {
        if let Some(copy) = self
            .copies
            .iter_mut()
            .find(|copy| copy.size == size && copy.kind == kind && copy.dimmed == dimmed)
        {
            copy.used = frame;
            return copy.id;
        }
        let pixels = if dimmed {
            let bright = self.copy_for((size, false), kind, frame, ids);
            let faint = self
                .copies
                .iter()
                .find(|copy| copy.id == bright)
                .map(|copy| copies::dimmed(&copy.pixels));
            faint.unwrap_or_else(|| copies::dimmed(&copies::boxed(&self.source, size, kind)))
        } else {
            copies::boxed(&self.source, size, kind)
        };
        let id = ids.next();
        self.copies.push(BoxCopy {
            size,
            kind,
            dimmed,
            id,
            pixels,
            used: frame,
        });
        self.trim_copies(frame, ids);
        id
    }

    /// Drops the least recently placed copies beyond `MAX_COPIES`. A copy of this frame stays.
    fn trim_copies(&mut self, frame: u64, ids: &mut Ids) {
        while self.copies.len() > MAX_COPIES {
            let Some(oldest) = self
                .copies
                .iter()
                .enumerate()
                .filter(|(_, copy)| copy.used != frame)
                .min_by_key(|(_, copy)| copy.used)
                .map(|(index, _)| index)
            else {
                return;
            };
            ids.retired.push(self.copies.swap_remove(oldest).id);
        }
    }

    /// Drops the copies that the last draw of this picture did not place. A picture off the
    /// screen then keeps one form of each box, not a bright and a dimmed copy of up to 4 MB.
    fn keep_last_copies(&mut self, ids: &mut Ids) {
        let Some(last) = self.copies.iter().map(|copy| copy.used).max() else {
            return;
        };
        self.copies.retain(|copy| {
            let keep = copy.used == last;
            if !keep {
                ids.retired.push(copy.id);
            }
            keep
        });
    }
}

impl ImageCache {
    /// A cache for the terminal that `terminal` describes, with the transfer medium that its
    /// probe picked.
    pub(crate) fn new(terminal: Start, tx: mpsc::UnboundedSender<Msg>) -> Self {
        if !terminal.kitty {
            tracing::info!(
                "The terminal does not answer for the Kitty graphics protocol, so schnattr \
                 shows no pictures."
            );
        }
        Self {
            terminal,
            entries: LruCache::unbounded(),
            sizes: HashMap::new(),
            jobs: JobSlots::new(MAX_DECODES),
            waiting: HashMap::new(),
            asks: 0,
            layout_asks: 0,
            frame: 1,
            forgotten: HashMap::new(),
            tx,
            decodes: 0,
            decoder: decode,
            video_decoder: video_still,
            still_routes: HashMap::new(),
            loops: Loops::new(),
            ids: Ids::default(),
            backend: terminal.backend,
            placements: Placements::default(),
            screen: Screen::default(),
            notice_given: false,
        }
    }

    /// Whether the terminal can show pictures. The engine speaks only the Kitty graphics
    /// protocol. In another terminal, the cache gives no sizes, and the list and the header
    /// draw no picture box (`frame::Pictures::shows_pictures`).
    pub(crate) const fn shows_pictures(&self) -> bool {
        self.terminal.kitty
    }

    /// The notice for a terminal without pictures, once per run. `None` after the first call
    /// and in a terminal that shows pictures.
    pub(crate) const fn take_notice(&mut self) -> Option<&'static str> {
        if self.shows_pictures() || self.notice_given {
            return None;
        }
        self.notice_given = true;
        Some(NO_PICTURES)
    }

    /// Cells (cols, rows) for this attachment, fitted into `max_cols`×`max_rows` and never
    /// enlarged. `None` for an attachment that is no picture (`is_picture`), for files not on
    /// disk, and until the decode ends. The layout ask never starts the decode of a video or a
    /// sticker: only its card on screen does (`ask_still`).
    pub(crate) fn size_for(
        &mut self,
        att: &Attachment,
        max_cols: u16,
        max_rows: u16,
    ) -> Option<(u16, u16)> {
        if !is_picture(att, self.has_videos()) {
            return None;
        }
        if route_of(att).is_some_and(Route::waits_for_card) && !self.sizes.contains_key(&att.id) {
            return None;
        }
        let path = self.still_path(att)?;
        self.size_as(&att.id, &path, (max_cols, max_rows), Ask::Layout)
    }

    /// Whether the timeline shows `att` as a picture or a tile: an image, and an SVG, a PDF, a
    /// TGS sticker or a video (with ffmpeg) after its still decoded. Before that, and after a
    /// failed decode, such a file stays a card. `size_for` or `ask_still` starts the decode.
    /// `Attachment::is_image` stays the test of the gallery.
    pub(crate) fn is_picture(&self, att: &Attachment) -> bool {
        is_picture(att, self.has_videos()) && (att.is_image() || self.sizes.contains_key(&att.id))
    }

    /// The card of `att` is on screen in this frame. A video or a sticker without its first
    /// frame starts the decode now, so ffmpeg and the Lottie renderer read only a file that the
    /// user scrolls to. The box takes the height of the still after the decode.
    pub(crate) fn ask_still(&mut self, att: &Attachment) {
        if !route_of(att).is_some_and(Route::waits_for_card)
            || !is_picture(att, self.has_videos())
            || self.sizes.contains_key(&att.id)
            || !self.shows_pictures()
        {
            return;
        }
        let Some(path) = self.still_path(att) else {
            return;
        };
        self.load(&att.id, &path, Ask::Draw);
        self.mark_drawn(&att.id);
    }

    /// The programs of the video stills and of the loops, and the folder of the loop files.
    /// Without programs, a video stays a card. Without a folder, nothing loops.
    pub(crate) fn set_motion(&mut self, motion: Option<Motion>) {
        self.loops.motion = motion;
        // The results of the jobs on the old programs go away.
        self.loops.player.clear();
    }

    /// Whether the cache has ffmpeg and ffprobe for the stills of the videos.
    fn has_videos(&self) -> bool {
        self.loops
            .motion
            .as_ref()
            .is_some_and(|motion| motion.tools.is_some())
    }

    /// The file of the still of `att`. A video or a sticker marks its key, so the decode takes
    /// its first frame.
    fn still_path(&mut self, att: &Attachment) -> Option<PathBuf> {
        let path = att.local_path.clone()?;
        match route_of(att) {
            Some(Route::Video) if !self.has_videos() => return None,
            Some(route @ (Route::Video | Route::Lottie)) => {
                self.still_routes.insert(att.id.clone(), route);
            }
            _ => {}
        }
        Some(path)
    }

    /// Puts the picture of this attachment on `area` in this frame, at the `right` edge of the
    /// box for an own message, as the `dimmed` copy for a chat pane without the focus. A video,
    /// an animation, a sticker or the motion of a Live Photo plays its loop there when its
    /// frames are ready. A box that is partly on screen shows the crop of its still. Returns
    /// `false` while the picture has no bitmap: the caller then writes a placeholder into the box.
    pub(crate) fn place(
        &mut self,
        att: &Attachment,
        area: impl Into<Cut>,
        right: bool,
        dimmed: bool,
    ) -> bool {
        let Some(path) = self.still_path(att) else {
            return false;
        };
        self.place_picture(att, &path, (area.into(), dimmed), Kind::Message { right })
    }

    /// Puts the middle of the picture of this attachment on the tile `area` in this frame, as
    /// the `dimmed` copy for a chat pane without the focus. A tile `under` is the dimmed ground
    /// of the more tile, below the text of its cells, and it never loops. The first ask starts
    /// the decode. Returns `false` while the picture has no bitmap: the caller then writes a
    /// placeholder into the tile.
    pub(crate) fn place_tile(
        &mut self,
        att: &Attachment,
        area: impl Into<Cut>,
        under: bool,
        dimmed: bool,
    ) -> bool {
        let Some(path) = self.still_path(att) else {
            return false;
        };
        if under {
            return self.place_as(&att.id, &path, (area.into(), true), Kind::Tile, true);
        }
        self.place_picture(att, &path, (area.into(), dimmed), Kind::Tile)
    }

    /// Puts the loop of `att` on `cells` when the terminal holds its frames, else the still. The
    /// still stays in the terminal under a playing loop, so a dim or a lost frame shows it at
    /// once.
    fn place_picture(
        &mut self,
        att: &Attachment,
        path: &Path,
        (cut, dimmed): (Cut, bool),
        kind: Kind,
    ) -> bool {
        let loaded = self.load(&att.id, path, Ask::Draw).is_some();
        self.mark_drawn(&att.id);
        if !loaded {
            return false;
        }
        if !self.play_loop(att, (cut, dimmed), kind) {
            return self.put_as(&att.id, (cut, dimmed), kind, false);
        }
        if let Some(id) = self.copy_id(&att.id, (cut, dimmed), kind) {
            self.placements.keep(id);
        }
        true
    }

    /// Asks for the loop of `att` in the box `cells`. Returns true when a loop frame shows
    /// there. A dimmed pane and a box that is partly on screen keep the loop and show the still.
    fn play_loop(&mut self, att: &Attachment, (cut, dimmed): (Cut, bool), kind: Kind) -> bool {
        if cut.shown.is_empty() || !self.shows_pictures() {
            return false;
        }
        let Some((path, source)) = loop_source(att) else {
            return false;
        };
        let cells = cut.full();
        let key = LoopKey::new(att.id.clone(), self.copy_size(cells, kind), kind);
        self.loops.ask(
            (key, path, source),
            (cells, !dimmed && cut.is_whole()),
            &self.screen,
            &mut self.placements,
        )
    }

    /// The pixels of one terminal cell, so the list can make its picture box square.
    pub(crate) const fn font_size(&self) -> CellSize {
        self.terminal.cell
    }

    /// A decode for `key` is running. The timeline shows a placeholder in the meantime.
    pub(crate) fn is_pending(&self, key: &str) -> bool {
        self.entries
            .peek(key)
            .is_some_and(|s| matches!(s.state, State::Pending(_)))
    }

    /// Like `size_for`, for any picture on disk (avatars). `key` identifies the cache entry.
    /// The list and the header ask right before they place the picture, so the ask counts as a
    /// draw.
    pub(crate) fn size_for_path(
        &mut self,
        key: &str,
        path: &Path,
        max_cols: u16,
        max_rows: u16,
    ) -> Option<(u16, u16)> {
        self.size_as(key, path, (max_cols, max_rows), Ask::Draw)
    }

    /// The cells of the picture under `key` in a box of `max_cols` x `max_rows`, for `ask`.
    fn size_as(
        &mut self,
        key: &str,
        path: &Path,
        (max_cols, max_rows): (u16, u16),
        ask: Ask,
    ) -> Option<(u16, u16)> {
        if max_cols < 2 || max_rows < 1 || !self.shows_pictures() {
            return None;
        }
        // The file of an avatar changes in place, so it goes through `load`, which compares it.
        if !key.starts_with(AVATAR_PREFIX)
            && let Some(size) = self.sizes.get(key).copied()
        {
            return Some(self.cells(key, size, max_cols, max_rows));
        }
        let size = self
            .load(key, path, ask)
            .map(|entry| (entry.width_px, entry.height_px));
        // The list and the header ask for the size of an avatar that they show. So the avatar
        // stays pinned while it decodes, and the next decode start cannot evict it.
        if key.starts_with(AVATAR_PREFIX) {
            self.mark_drawn(key);
        }
        Some(self.cells(key, size?, max_cols, max_rows))
    }

    /// Like `size_for_path`, for the shared icon of a chat without a picture. The first ask
    /// renders it: it is small and needs no worker. `key` comes from `stand_in_key` with the
    /// same `group` and `title`.
    pub(crate) fn size_for_stand_in(
        &mut self,
        key: &str,
        group: bool,
        title: &str,
        max_cols: u16,
        max_rows: u16,
    ) -> Option<(u16, u16)> {
        if max_cols < 2 || max_rows < 1 || !self.shows_pictures() {
            return None;
        }
        if !self.entries.contains(key) {
            let picture = icons::render(
                stand_in_icon(group),
                Look::badge(stand_in_color(title)),
                &self.terminal.palette,
                (STAND_IN_SIZE, STAND_IN_SIZE),
            )
            .map(|bitmap| match bitmap {
                Bitmap::Rgb(pixels) => DynamicImage::ImageRgb8(pixels),
                Bitmap::Rgba(pixels) => DynamicImage::ImageRgba8(pixels),
            });
            self.insert_decoded(key.to_owned(), picture);
        }
        let slot = self.entries.get_mut(key)?;
        slot.last_used = Instant::now();
        let State::Ready(entry) = &slot.state else {
            return None;
        };
        let size = (entry.width_px, entry.height_px);
        Some(self.cells(key, size, max_cols, max_rows))
    }

    /// The cells a picture of `size` pixels under `key` takes in `max_cols`×`max_rows`.
    fn cells(&self, key: &str, size: (u32, u32), max_cols: u16, max_rows: u16) -> (u16, u16) {
        let (fw, fh) = self.cell_pixels();
        let (w, h) = fit_cells(
            size,
            (u32::from(max_cols) * fw, u32::from(max_rows) * fh),
            (fw, fh),
            kind_of(key) == Kind::Chat,
        );
        (
            u16::try_from(w.clamp(1, u32::from(max_cols))).unwrap_or(max_cols),
            u16::try_from(h.clamp(1, u32::from(max_rows))).unwrap_or(max_rows),
        )
    }

    /// The pixels of one cell, at least 1 x 1.
    fn cell_pixels(&self) -> (u32, u32) {
        let cell = self.terminal.cell;
        (u32::from(cell.width).max(1), u32::from(cell.height).max(1))
    }

    /// Puts the picture of the file `path` under `key` on `cells` in this frame, as the
    /// `dimmed` copy for a pane without the focus. Returns `false` while the picture has
    /// no bitmap: the caller then places the stand-in.
    pub(crate) fn place_path(&mut self, key: &str, path: &Path, cells: Rect, dimmed: bool) -> bool {
        self.place_as(key, path, (cells.into(), dimmed), kind_of(key), false)
    }

    /// Like `place_path`, with the kind of the copy from the caller.
    fn place_as(
        &mut self,
        key: &str,
        path: &Path,
        (cut, dimmed): (Cut, bool),
        kind: Kind,
        under: bool,
    ) -> bool {
        let loaded = self.load(key, path, Ask::Draw).is_some();
        self.mark_drawn(key);
        loaded && self.put_as(key, (cut, dimmed), kind, under)
    }

    /// Puts the shared icon that `size_for_stand_in` rendered under `key` on `cells` in this
    /// frame.
    pub(crate) fn place_stand_in(&mut self, key: &str, cells: Rect, dimmed: bool) {
        self.mark_drawn(key);
        self.put(key, cells, dimmed);
    }

    /// Puts the copy of the picture under `key` for `cells` into the placements of this frame.
    /// The first place of a box makes its copy. Returns `false` while there is no bitmap.
    fn put(&mut self, key: &str, cells: Rect, dimmed: bool) -> bool {
        self.put_as(key, (cells.into(), dimmed), kind_of(key), false)
    }

    /// Like `put`, with the kind of the copy from the caller. A copy `under` sits below the
    /// text of its cells. A box that is partly on screen places the crop of its full copy.
    fn put_as(&mut self, key: &str, (cut, dimmed): (Cut, bool), kind: Kind, under: bool) -> bool {
        let Some(id) = self.copy_id(key, (cut, dimmed), kind) else {
            return false;
        };
        let cells = cut.shown;
        let crop = (!cut.is_whole()).then(|| cut.crop(self.copy_size(cut.full(), kind)));
        match (crop, under) {
            (None, false) => self.placements.place(id, cells),
            (None, true) => self.placements.place_under(id, cells),
            (Some(crop), false) => self.placements.place_crop(id, cells, crop),
            (Some(crop), true) => self.placements.place_crop_under(id, cells, crop),
        }
        true
    }

    /// The Kitty id of the copy of the picture under `key` for the full box of `cut`. The first
    /// ask of a box makes its copy. `None` while there is no bitmap.
    fn copy_id(&mut self, key: &str, (cut, dimmed): (Cut, bool), kind: Kind) -> Option<u32> {
        if cut.shown.is_empty() || !self.shows_pictures() {
            return None;
        }
        let size = self.copy_size(cut.full(), kind);
        let frame = self.frame;
        let Some(Slot {
            state: State::Ready(entry),
            ..
        }) = self.entries.peek_mut(key)
        else {
            return None;
        };
        Some(entry.copy_for((size, dimmed), kind, frame, &mut self.ids))
    }

    /// The pixel size of the copy of `kind` for `cells`.
    fn copy_size(&self, cells: Rect, kind: Kind) -> (u32, u32) {
        let (fw, fh) = self.cell_pixels();
        copies::capped(
            (u32::from(cells.width) * fw, u32::from(cells.height) * fh),
            kind,
        )
    }

    /// Start a frame of `area`: what the last frame drew stays pinned through this one. A new
    /// size of the screen means a clear, so the next flush sends every picture again.
    pub(crate) fn begin_frame(&mut self, area: Rect) {
        self.frame += 1;
        self.trim_hidden_copies();
        self.asks = 0;
        self.layout_asks = 0;
        self.demote_waiting();
        // The layout asks of the last frame start now, behind its draw asks.
        self.pump();
        self.placements = Placements::default();
        self.screen.resized(area.width, area.height);
        self.loops.begin_frame(Instant::now());
    }

    /// The waiting decodes go behind the asks of the new frame, in their order. An ask of this
    /// frame puts its decode back in the order of the screen (`rank`).
    fn demote_waiting(&mut self) {
        let mut jobs = Vec::new();
        while let Some(job) = self.jobs.waiting.pop_front() {
            jobs.push(job);
        }
        for job in jobs {
            self.jobs.waiting.push(ThumbJob {
                priority: Priority::on_screen(usize::MAX, None),
                ..job
            });
        }
    }

    /// The rank of this ask of `key`. A draw ask gets the next place in the order of the screen.
    /// A layout ask goes behind every draw ask, and a later layout ask goes first, because the
    /// layout measures the loaded window from the top, and a chat opens at the bottom. A
    /// waiting decode of `key` moves up to this rank, never down.
    fn rank(&mut self, key: &str, ask: Ask) -> Priority {
        let priority = match ask {
            Ask::Draw => {
                self.asks += 1;
                Priority::on_screen(self.asks - 1, None)
            }
            Ask::Layout => {
                self.layout_asks += 1;
                Priority::on_screen(LAYOUT_RANKS.saturating_sub(self.layout_asks), None)
            }
        };
        let waiting = self.jobs.waiting.iter().find(|job| job.key == key);
        if waiting.is_some_and(|job| job.priority > priority) {
            self.jobs.waiting.remove_key(key);
            self.jobs.waiting.push(ThumbJob {
                key: key.to_owned(),
                rect: Rect::default(),
                priority,
            });
        }
        priority
    }

    /// Whether pictures of the last flush wait for a later pass, or a loop on screen waits for
    /// its first frame or its next one. The TUI then draws again.
    pub(crate) fn pictures_wait(&self) -> bool {
        let now = Instant::now();
        !self.screen.waiting().is_empty()
            || self.loops.player.needs_send()
            || self.loops.player.due(now)
    }

    /// The time from `now` to the next draw that a loop on screen needs, so a loop plays at its
    /// own pace. `None` when no loop plays. While stills of the last pass wait, the player holds
    /// the loops back and gives the next tick of its clock, not zero.
    pub(crate) fn loop_wake(&self, now: Instant) -> Option<Duration> {
        self.loops.player.next_wake(now)
    }

    /// An overlay box covers a part of the screen: each picture of this frame goes under the
    /// cells, so the box covers the pictures under it and the others stay. Without the ground
    /// of the terminal (no OSC 11 answer), the frame shows no picture.
    pub(crate) fn cover(&mut self) {
        self.placements.cover();
    }

    /// Sends the placements of the drawn frame, right after the draw. A picture that the frame
    /// did not place loses its placement, and a copy that left the cache leaves the terminal.
    /// The new loop frames go first, in the same synchronized update, and their bytes count for
    /// the byte cap of the pass. A loop whose box left the screen leaves the terminal.
    pub(crate) fn flush(&mut self, out: &mut impl io::Write) -> io::Result<()> {
        // The layout asks of this frame start now, behind its draw asks.
        self.pump();
        self.loops.player.drop_hidden();
        self.loops.start_jobs(&self.tx, self.jobs.is_idle());
        let mut retired = std::mem::take(&mut self.ids.retired);
        let kept = self.bytes_on_screen();
        let Self {
            entries,
            placements,
            screen,
            backend,
            loops,
            ..
        } = self;
        let mut update = Update::new(out);
        let player = &mut loops.player;
        player.send_frames(&mut update, screen, *backend, placements, kept)?;
        retired.extend(player.take_stale());
        screen.write_frame(&mut update, *backend, placements, &retired, |id| {
            pixels_of(entries, id).or_else(|| player.pixels_of(id))
        })?;
        update.finish()
    }

    /// The bytes that the terminal stores for the copies of this frame: 4 per pixel.
    fn bytes_on_screen(&self) -> usize {
        self.entries
            .iter()
            .filter_map(|(_, slot)| match &slot.state {
                State::Ready(entry) => Some(&entry.copies),
                _ => None,
            })
            .flatten()
            .filter(|copy| copy.used == self.frame)
            .map(|copy| {
                let (width, height) = copy.pixels.dimensions();
                usize::try_from(u64::from(width) * u64::from(height) * 4).unwrap_or(usize::MAX)
            })
            .sum()
    }

    /// The frames of a loop job, kept while the job still runs and its box is on screen.
    pub(crate) fn loop_ready(&mut self, result: LoopResult) {
        self.loops.player.ready(result, self.backend.loops());
    }

    /// The TUI cleared the screen, and the clear deleted every picture. The next flush sends
    /// every picture again.
    pub(crate) fn screen_cleared(&mut self) {
        self.screen.cleared();
        self.loops.player.forget_placements();
    }

    /// The terminal has the focus again and can have dropped pictures. The next flush sends the
    /// pixels of every picture that it places again.
    pub(crate) fn focus_gained(&mut self) {
        self.screen.focus_gained();
        self.loops.player.focus_gained(&mut self.screen);
    }

    /// The terminal keeps a picture until a delete. When the TUI quits, it deletes all of them.
    pub(crate) fn delete_all(&mut self, out: &mut impl io::Write) -> io::Result<()> {
        self.screen.delete_all(out)
    }

    /// Pin `key` for this frame, also while its decode runs.
    fn mark_drawn(&mut self, key: &str) {
        let frame = self.frame;
        if let Some(slot) = self.entries.peek_mut(key) {
            slot.drawn = frame;
        }
    }

    /// Drop the least recently used pictures beyond `MAX_ENTRIES` that are not on screen. The
    /// newest entry stays, because the draw asks for it now and its frame has no mark yet. So a
    /// full screen keeps each new slot until its decode lands.
    fn trim(&mut self) {
        let excess = self.entries.len().saturating_sub(MAX_ENTRIES.get());
        if excess == 0 {
            return;
        }
        let newest = self.entries.peek_mru().map(|(key, _)| key.clone());
        let victims: Vec<String> = self
            .entries
            .iter()
            .rev()
            .filter(|(key, _)| !self.pinned(key, newest.as_deref()))
            .take(excess)
            .map(|(key, _)| key.clone())
            .collect();
        for key in victims {
            self.remove(&key);
        }
    }

    /// Drops the second form of each picture that the last frame did not draw. Only a picture
    /// on screen keeps its bright and its dimmed copy, so a change of the focus sends no pixels.
    /// `trim` runs only for a full cache, so this runs at the start of each frame.
    fn trim_hidden_copies(&mut self) {
        let last_frame = self.frame.saturating_sub(1);
        for (_, slot) in &mut self.entries {
            if slot.drawn >= last_frame {
                continue;
            }
            if let State::Ready(entry) = &mut slot.state {
                entry.keep_last_copies(&mut self.ids);
            }
        }
    }

    /// Whether `trim` keeps `key`: the newest entry or a picture that this frame or the last one
    /// drew.
    fn pinned(&self, key: &str, newest: Option<&str>) -> bool {
        Some(key) == newest
            || self
                .entries
                .peek(key)
                .is_some_and(|slot| slot.drawn != 0 && slot.drawn + 1 >= self.frame)
    }

    /// Drops the slot of `key`. Its copies leave the terminal at the next flush.
    fn remove(&mut self, key: &str) {
        if let Some(slot) = self.entries.pop(key) {
            self.ids.retire(slot);
        }
    }

    /// Puts `slot` under `key`. The copies of an older slot leave the terminal at the next
    /// flush.
    fn push(&mut self, key: String, slot: Slot) {
        if let Some((_, old)) = self.entries.push(key, slot) {
            self.ids.retire(old);
        }
    }

    /// The result of the worker, kept only while its slot still waits for this decode. A slot
    /// that the cache forgot or evicted in the meantime decodes again on its next draw. An older
    /// decode that finishes late never replaces a newer one.
    pub(crate) fn ready(&mut self, key: String, decode: u64, image: Option<DynamicImage>) {
        self.jobs.running.remove(&key);
        self.settle(key, decode, image);
        self.pump();
    }

    /// Keep the result of decode `decode` of `key`, as `ready` describes. A message picture
    /// is a file that never changes, so any decode of it is good. A slot that was evicted and
    /// asked for again under a newer number takes it. The cache then drops the newer decode
    /// unstarted. So a slot that the cache evicts during its decode still gets a result. An
    /// avatar file changes in place, so an avatar takes only its own decode.
    fn settle(&mut self, key: String, decode: u64, image: Option<DynamicImage>) {
        if self.forgotten.get(&key).is_some_and(|&last| decode <= last) {
            return;
        }
        let fixed_file = !key.starts_with(AVATAR_PREFIX);
        if fixed_file && let Some(img) = &image {
            self.sizes.insert(key.clone(), (img.width(), img.height()));
        }
        let Some(slot) = self.entries.peek_mut(&key) else {
            return;
        };
        if slot.refresh == Some(decode) {
            slot.refresh = None;
            // A failed refresh keeps the picture that we have and does not blank the header.
            if image.is_some() {
                self.insert_decoded(key, image);
            }
        } else if matches!(slot.state, State::Pending(d) if d == decode || fixed_file) {
            self.insert_decoded(key, image);
        }
    }

    /// Store a decoded picture under `key` as a new slot that keeps the file stamp and the draw
    /// mark of the old slot. The copies for the boxes come at the first place.
    pub(crate) fn insert_decoded(&mut self, key: String, image: Option<DynamicImage>) {
        let state = image.map_or(State::Failed, |img| State::Ready(Box::new(Entry::new(img))));
        let file = self.entries.peek(&key).and_then(|s| s.file);
        let drawn = self.entries.peek(&key).map_or(0, |s| s.drawn);
        self.push(
            key,
            Slot {
                state,
                last_used: Instant::now(),
                file,
                stamp_checked: Instant::now(),
                refresh: None,
                drawn,
            },
        );
        self.trim();
    }

    /// If there is a decoded entry, it returns that entry. Else it starts (or retries) the
    /// decode.
    fn load(&mut self, key: &str, path: &Path, ask: Ask) -> Option<&Entry> {
        let now = Instant::now();
        let changed = key.starts_with(AVATAR_PREFIX)
            && self.entries.peek_mut(key).is_some_and(|s| {
                if matches!(s.state, State::Pending(_))
                    || now.duration_since(s.stamp_checked) < AVATAR_STAMP_EVERY
                {
                    return false;
                }
                s.stamp_checked = now;
                s.file != file_stamp(path)
            });
        if changed {
            self.refresh(key, path, ask);
        }
        let needs_decode = match self.entries.peek(key) {
            None => true,
            Some(s) => {
                matches!(s.state, State::Failed)
                    && now.duration_since(s.last_used) > RETRY_FAILED_AFTER
            }
        };
        if needs_decode {
            self.start_decode(key, path, now, ask);
            return None;
        }
        if !matches!(self.entries.peek(key)?.state, State::Ready(_)) {
            // A waiting decode moves up to the rank of this ask.
            self.rank(key, ask);
            return None;
        }
        let slot = self.entries.get_mut(key)?;
        let State::Ready(entry) = &slot.state else {
            return None;
        };
        slot.last_used = now;
        Some(entry)
    }

    /// Register `key` as pending and decode on a blocking worker. The picture arrives as a
    /// `Msg`.
    fn start_decode(&mut self, key: &str, path: &Path, now: Instant, ask: Ask) {
        let number = self.next_number();
        self.push(
            key.to_owned(),
            Slot {
                state: State::Pending(number),
                last_used: now,
                file: file_stamp(path),
                stamp_checked: now,
                refresh: None,
                drawn: 0,
            },
        );
        self.trim();
        self.queue_decode(key, path, number, ask);
    }

    /// The file behind a drawn picture changed: decode it again. The old picture stays drawn
    /// until the new one lands (a failed slot has nothing to keep and decodes anew).
    fn refresh(&mut self, key: &str, path: &Path, ask: Ask) {
        let number = self.next_number();
        let Some(slot) = self.entries.peek_mut(key) else {
            return;
        };
        slot.file = file_stamp(path);
        if matches!(slot.state, State::Failed) {
            slot.state = State::Pending(number);
        } else {
            slot.refresh = Some(number);
        }
        self.queue_decode(key, path, number, ask);
    }

    /// The number of the next decode.
    const fn next_number(&mut self) -> u64 {
        self.decodes += 1;
        self.decodes
    }

    /// Put decode `number` of `key` in the queue, in place of an older one of the same key, at
    /// the rank of this ask. A draw ask then starts what the workers can take. A layout ask
    /// waits for the draw asks of its frame: the next draw, flush or frame starts it.
    fn queue_decode(&mut self, key: &str, path: &Path, number: u64, ask: Ask) {
        self.jobs.waiting.remove_key(key);
        let priority = self.rank(key, ask);
        self.jobs.waiting.push(ThumbJob {
            key: key.to_owned(),
            rect: Rect::default(),
            priority,
        });
        self.waiting.insert(
            key.to_owned(),
            Job {
                path: path.to_owned(),
                number,
                route: self
                    .still_routes
                    .get(key)
                    .copied()
                    .unwrap_or(Route::Picture),
            },
        );
        if ask == Ask::Draw {
            self.pump();
        }
    }

    /// Start the first waiting decodes in the order of the screen while fewer than
    /// `MAX_DECODES` run. A key with a running decode waits for it. If the cache forgot or
    /// evicted the slot of a job, or the slot waits for a newer decode, the cache drops the job
    /// unstarted.
    fn pump(&mut self) {
        while self.jobs.has_free_slot() {
            let Some(position) = self
                .jobs
                .waiting
                .iter()
                .position(|job| !self.jobs.running.contains(&job.key))
            else {
                return;
            };
            let Some(ThumbJob { key, .. }) = self.jobs.waiting.remove(position) else {
                return;
            };
            let Some(job) = self.waiting.remove(&key) else {
                continue;
            };
            let wanted = self.entries.peek(&key).is_some_and(|s| {
                s.refresh == Some(job.number)
                    || matches!(s.state, State::Pending(d) if d == job.number)
            });
            if wanted {
                self.jobs.running.insert(key.clone());
                self.spawn_decode(key, job);
            }
        }
    }

    /// Run `job` on the decode pool of the picture module. The picture arrives as a `Msg`.
    fn spawn_decode(&self, key: String, job: Job) {
        let Job {
            path,
            number,
            route,
        } = job;
        let (tx, decoder, video_decoder) = (self.tx.clone(), self.decoder, self.video_decoder);
        let motion = self.loops.motion.clone();
        spawn_job(ThumbPhase::Sharp, move || {
            let image = decode_caught(|| match route {
                Route::Video => video_decoder(motion.as_ref()?, &path),
                Route::Lottie => sticker_still(&path),
                Route::Picture => decoder(&path),
            });
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the event loop drops the receiver only when the TUI quits, and then nobody reads the message"
            )]
            let _ = tx.send(Msg::ImageReady {
                key,
                decode: number,
                image,
            });
        });
    }

    /// Drop the bitmap and the size of `key`: its file is gone or replaced. The next draw
    /// decodes afresh.
    pub(crate) fn forget(&mut self, key: &str) {
        self.remove(key);
        self.sizes.remove(key);
        self.loops.forget(key);
        self.forgotten.insert(key.to_owned(), self.decodes);
    }

    /// Whether the cache holds the decoded picture under `key`, for the tests.
    #[cfg(test)]
    pub(crate) fn is_ready(&self, key: &str) -> bool {
        self.entries
            .peek(key)
            .is_some_and(|s| matches!(s.state, State::Ready(_)))
    }

    /// Whether the current frame drew `key`, for the render tests.
    #[cfg(test)]
    pub(crate) fn drawn_now(&self, key: &str) -> bool {
        self.entries
            .peek(key)
            .is_some_and(|s| s.drawn == self.frame)
    }

    /// The cache with the transfer medium of `backend`, for the tests of the output.
    #[cfg(test)]
    pub(crate) const fn set_backend(&mut self, backend: KittyBackend) {
        self.backend = backend;
    }

    /// The keys of the decodes that run now, sorted, for the tests of the order.
    #[cfg(test)]
    pub(crate) fn decoding(&self) -> Vec<&str> {
        let mut keys: Vec<&str> = self.jobs.running.iter().map(String::as_str).collect();
        keys.sort_unstable();
        keys
    }

    /// The number of decodes that the cache started, for the render tests.
    #[cfg(test)]
    pub(crate) const fn decodes_started(&self) -> u64 {
        self.decodes
    }

    /// The pictures of the frame that the TUI draws now, for the render tests: the key, the
    /// cells, the crop, the layer and the copy.
    #[cfg(test)]
    pub(crate) fn placed(&self) -> Vec<Placed<'_>> {
        self.placements
            .places()
            .into_iter()
            .filter_map(|(id, cells, crop, layer)| {
                self.entries
                    .iter()
                    .find_map(|(key, slot)| match &slot.state {
                        State::Ready(entry) => {
                            entry
                                .copies
                                .iter()
                                .find(|copy| copy.id == id)
                                .map(|copy| Placed {
                                    key,
                                    cells,
                                    crop,
                                    under: layer
                                        == tuilibr::pictures::kitty::screen::Layer::UnderCells,
                                    dimmed: copy.dimmed,
                                    pixels: copy.pixels.to_rgba8(),
                                    rgb: !copy.pixels.has_alpha(),
                                })
                        }
                        _ => None,
                    })
            })
            .collect()
    }

    /// Drop the picture of a chat: its file is gone or replaced.
    pub(crate) fn forget_avatar(&mut self, conv: &ConvId) {
        self.forget(&avatar_key(conv));
    }
}

/// One picture of the frame, for the render tests.
#[cfg(test)]
pub(crate) struct Placed<'a> {
    pub key: &'a str,
    pub cells: Rect,
    /// The part of the copy that shows: `x`, `y`, width and height in its pixels.
    pub crop: Option<Crop>,
    /// The picture sits under the text of its cells.
    pub under: bool,
    pub dimmed: bool,
    /// The pixels of the copy, as RGBA.
    pub pixels: image::RgbaImage,
    /// The copy has no alpha channel.
    pub rgb: bool,
}

/// The pixels of the copy with the Kitty id `id`, for the engine.
fn pixels_of(entries: &LruCache<String, Slot>, id: u32) -> Option<Pixels<'_>> {
    let copy = entries.iter().find_map(|(_, slot)| match &slot.state {
        State::Ready(entry) => entry.copies.iter().find(|copy| copy.id == id),
        _ => None,
    })?;
    Some(Pixels {
        width: copy.pixels.dimensions().0,
        height: copy.pixels.dimensions().1,
        data: copy.pixels.bytes(),
        alpha: copy.pixels.has_alpha(),
        keep_alpha: false,
    })
}

/// The result of `decode` on a worker of the pool. A decode that panics counts as failed:
/// `Failed` retries later. A `Pending` without its result waits forever, and the decode pool
/// ends the process on a panic.
fn decode_caught<T>(decode: impl FnOnce() -> Option<T> + std::panic::UnwindSafe) -> Option<T> {
    std::panic::catch_unwind(decode).unwrap_or_else(|_| {
        tracing::warn!("A picture decode panicked. The picture counts as failed.");
        None
    })
}

/// The cells that a `width`×`height` picture takes in a box of `max` pixels, rounded up, so own
/// pictures sit flush right. A message picture never grows (`enlarge` false). A chat picture
/// fills the box (`enlarge` true).
fn fit_cells(
    (width, height): (u32, u32),
    max: (u32, u32),
    font: (u32, u32),
    enlarge: bool,
) -> (u32, u32) {
    let (width, height) = (width.max(1), height.max(1));
    let (max_w, max_h) = if enlarge {
        max
    } else {
        (max.0.min(width), max.1.min(height))
    };
    let ratio = (f64::from(max_w) / f64::from(width)).min(f64::from(max_h) / f64::from(height));
    let w = (f64::from(width) * ratio).round().max(1.0);
    let h = (f64::from(height) * ratio).round().max(1.0);
    (cells_up(w, font.0), cells_up(h, font.1))
}

/// A length of `pixels` in cells of `cell` pixels, rounded up.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the length is at least one pixel, and the float cast saturates"
)]
fn cells_up(pixels: f64, cell: u32) -> u32 {
    (pixels / f64::from(cell.max(1))).ceil() as u32
}
