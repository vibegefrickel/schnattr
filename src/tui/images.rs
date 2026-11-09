//! Pictures in the terminal: the decode of picture files off the render thread, the copies for
//! the boxes of cells, and the placements of each frame for the picture engine of the frame
//! (`frame::kitty`). A miss starts a worker, and the picture shows up a frame later, after the
//! TUI applies its `Msg::ImageReady`. After each draw, `flush` sends the changes to the terminal.

mod copies;
mod corners;
mod decode;
mod stand_in;
#[cfg(test)]
mod tests;

use std::{
    collections::HashMap,
    io,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use image::DynamicImage;
use lru::LruCache;
use ratatui::layout::Rect;
use ratatui_image::{
    FontSize,
    picker::{Picker, ProtocolType},
};
use tokio::sync::mpsc;

use self::copies::{BoxCopy, Kind};
use self::decode::decode;
use super::{frame::kitty, tasks::Msg};
use crate::{
    hash::fnv1a,
    model::{Attachment, ConvId},
};

/// Decoded bitmaps that the cache holds in memory beyond the ones on screen. The cache drops the
/// least recently drawn bitmap first. It never drops a picture drawn in this frame or the last
/// one, so a screen with more pictures holds them all. The list and the header share the entry
/// of a chat picture.
const MAX_ENTRIES: NonZeroUsize = NonZeroUsize::new(48).unwrap();

/// The copies of one picture: the header, the list, the dimmed list, and one more for a box
/// that changed its size. The least recently placed copy goes first.
const MAX_COPIES: usize = 4;

/// Decodes that run at the same time. A photo of 12 megapixels takes about 50 MB while it
/// decodes, and a chat can ask for dozens of pictures in one frame.
const MAX_DECODES: usize = 2;

/// How often the cache compares the file of a drawn avatar with the decoded one.
const AVATAR_STAMP_EVERY: Duration = Duration::from_secs(1);

/// After this time, the cache tries again a file that failed to decode (half-written download,
/// bad data).
const RETRY_FAILED_AFTER: Duration = Duration::from_secs(15);

/// The cache key of the picture of a chat, for the header and the list. Each box gets its own
/// copy with its own Kitty id, because the engine places a copy without a scale.
pub fn avatar_key(conv: &ConvId) -> String {
    format!("{AVATAR_PREFIX}{conv}")
}

/// Avatars keep one fixed path per peer, and their files change in place. So their entries also
/// remember the stamp of the file (see `File`).
const AVATAR_PREFIX: &str = "avatar:";

/// The cache key of the generated picture of a chat without one, for the header and the list.
/// The kind and the hash of the title pick the picture. So a rename gets a new key, and nothing
/// has to forget the old one. Two chats with the same kind and title share the entry, and the
/// engine places it twice.
pub fn stand_in_key(group: bool, title: &str) -> String {
    let kind = if group { "group" } else { "direct" };
    format!("{STAND_IN_PREFIX}{kind}:{:016x}", fnv1a(title.as_bytes()))
}

/// Generated pictures have no file: the UI thread builds them at their first draw.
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
pub const NO_PICTURES: &str =
    "Pictures need a terminal with the Kitty graphics protocol (Ghostty, Kitty, WezTerm).";

/// What a picture file looked like at its decode: modification time and size.
type File = Option<(SystemTime, u64)>;

/// Turns a picture file into a bitmap, with the thumbnail directory as its cache.
type Decoder = fn(&Path, &Path) -> Option<DynamicImage>;

fn file_stamp(path: &Path) -> File {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

pub struct ImageCache {
    /// The answer of the terminal query: the cell size in pixels and the graphics protocol.
    picker: Picker,
    entries: LruCache<String, Slot>,
    /// The pixel size of each message picture after its first decode. The layout reads it, so
    /// only drawing holds or decodes a bitmap. A chat with more pictures than `MAX_ENTRIES` then
    /// decodes each picture once, not in each frame.
    sizes: HashMap<String, (u32, u32)>,
    /// Decodes that wait for a free worker, the newest request last: it runs first.
    queue: Vec<Job>,
    /// Decodes that run now, at most `MAX_DECODES`.
    running: usize,
    /// The number of the current frame, from 1 (`begin_frame`).
    frame: u64,
    /// The last decode number at the time when the cache forgot a key. A new file replaced the
    /// file of that key, so a decode that started before must not land.
    forgotten: HashMap<String, u64>,
    thumb_dir: PathBuf,
    tx: mpsc::UnboundedSender<Msg>,
    /// Numbers the decodes, so a result lands only in the slot that still waits for it.
    decodes: u64,
    /// `decode`, and in tests a decoder that fails on purpose.
    decoder: Decoder,
    /// The Kitty ids of the copies.
    ids: Ids,
    /// The places of the copies in the frame that the TUI draws now.
    placements: kitty::Placements,
    /// What the terminal holds already.
    screen: kitty::Screen,
    /// `take_notice` gave its notice in this run.
    notice_given: bool,
}

/// The Kitty ids of the copies: the last id and the ids of the copies that left the cache. The
/// next flush deletes them in the terminal.
#[derive(Default)]
struct Ids {
    last: u32,
    retired: Vec<u32>,
}

impl Ids {
    /// A new id. The id 0 has no picture in the protocol.
    fn next(&mut self) -> u32 {
        self.last = self.last.wrapping_add(1).max(1);
        self.last
    }

    /// The copies of `slot` leave the cache, so the terminal deletes them at the next flush.
    fn retire(&mut self, slot: Slot) {
        if let State::Ready(entry) = slot.state {
            self.retired.extend(entry.copies.iter().map(|copy| copy.id));
        }
    }
}

/// One decode that waits for a worker.
struct Job {
    key: String,
    path: PathBuf,
    number: u64,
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
    /// The decoded bitmap, without corners. The copies for the boxes come from it.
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
}

impl ImageCache {
    pub fn new(picker: Picker, thumb_dir: PathBuf, tx: mpsc::UnboundedSender<Msg>) -> Self {
        if let Err(e) = std::fs::create_dir_all(&thumb_dir) {
            tracing::warn!("thumbnail dir {}: {e}", thumb_dir.display());
        }
        if picker.protocol_type() != ProtocolType::Kitty {
            tracing::info!(
                "The terminal does not answer for the Kitty graphics protocol, so schnattr \
                 shows no pictures."
            );
        }
        Self {
            picker,
            entries: LruCache::unbounded(),
            sizes: HashMap::new(),
            queue: Vec::new(),
            running: 0,
            frame: 1,
            forgotten: HashMap::new(),
            thumb_dir,
            tx,
            decodes: 0,
            decoder: decode,
            ids: Ids::default(),
            placements: kitty::Placements::default(),
            screen: kitty::Screen::default(),
            notice_given: false,
        }
    }

    /// Whether the terminal can show pictures. The engine speaks only the Kitty graphics
    /// protocol. In another terminal, the cache gives no sizes, and the list and the header
    /// draw no picture box (`frame::Pictures::shows_pictures`).
    pub fn shows_pictures(&self) -> bool {
        self.picker.protocol_type() == ProtocolType::Kitty
    }

    /// The notice for a terminal without pictures, once per run. `None` after the first call
    /// and in a terminal that shows pictures.
    pub fn take_notice(&mut self) -> Option<&'static str> {
        if self.shows_pictures() || self.notice_given {
            return None;
        }
        self.notice_given = true;
        Some(NO_PICTURES)
    }

    /// Cells (cols, rows) for this attachment, fitted into `max_cols`×`max_rows` and never
    /// enlarged. `None` for non-images, for files not on disk, and until the decode ends.
    pub fn size_for(
        &mut self,
        att: &Attachment,
        max_cols: u16,
        max_rows: u16,
    ) -> Option<(u16, u16)> {
        if !att.is_image() {
            return None;
        }
        let path = att.local_path.clone()?;
        self.size_for_path(&att.id, &path, max_cols, max_rows)
    }

    /// Puts the picture of this attachment on `area` in this frame, at the `right` edge of the
    /// box for an own message. Returns `false` while the picture has no bitmap: the caller then
    /// writes a placeholder into the box.
    pub fn place(&mut self, att: &Attachment, area: Rect, right: bool) -> bool {
        let Some(path) = att.local_path.clone() else {
            return false;
        };
        let kind = Kind::Message { right };
        self.place_as(&att.id, &path, (area, false), kind, false)
    }

    /// Puts the middle of the picture of this attachment on the tile `area` in this frame. A
    /// tile `under` is the dimmed ground of the more tile, below the text of its cells. The
    /// first ask starts the decode. Returns `false` while the picture has no bitmap: the caller
    /// then writes a placeholder into the tile.
    pub fn place_tile(&mut self, att: &Attachment, area: Rect, under: bool) -> bool {
        let Some(path) = att.local_path.clone() else {
            return false;
        };
        self.place_as(&att.id, &path, (area, under), Kind::Tile, under)
    }

    /// The pixels of one terminal cell, so the list can make its picture box square.
    pub fn font_size(&self) -> FontSize {
        self.picker.font_size()
    }

    /// A decode for `key` is running. The timeline shows a placeholder in the meantime.
    pub fn is_pending(&self, key: &str) -> bool {
        self.entries
            .peek(key)
            .is_some_and(|s| matches!(s.state, State::Pending(_)))
    }

    /// Like `size_for`, for any picture on disk (avatars). `key` identifies the cache entry.
    pub fn size_for_path(
        &mut self,
        key: &str,
        path: &Path,
        max_cols: u16,
        max_rows: u16,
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
            .load(key, path)
            .map(|entry| (entry.width_px, entry.height_px));
        // The list and the header ask for the size of an avatar that they show. So the avatar
        // stays pinned while it decodes, and the next decode start cannot evict it.
        if key.starts_with(AVATAR_PREFIX) {
            self.mark_drawn(key);
        }
        Some(self.cells(key, size?, max_cols, max_rows))
    }

    /// Like `size_for_path`, for the generated picture of a chat without one. The first ask
    /// builds it: it is small and needs no worker. `key` comes from `stand_in_key` with the
    /// same `group` and `title`.
    pub fn size_for_stand_in(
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
            self.insert_decoded(key.to_owned(), Some(stand_in::picture(group, title)));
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
            w.clamp(1, u32::from(max_cols)) as u16,
            h.clamp(1, u32::from(max_rows)) as u16,
        )
    }

    /// The pixels of one cell, at least 1 x 1.
    fn cell_pixels(&self) -> (u32, u32) {
        let font = self.picker.font_size();
        (u32::from(font.width).max(1), u32::from(font.height).max(1))
    }

    /// Puts the picture of the file `path` under `key` on `cells` in this frame, as the
    /// `dimmed` copy for a list pane without the focus. Returns `false` while the picture has
    /// no bitmap: the caller then places the stand-in.
    pub fn place_path(&mut self, key: &str, path: &Path, cells: Rect, dimmed: bool) -> bool {
        self.place_as(key, path, (cells, dimmed), kind_of(key), false)
    }

    /// Like `place_path`, with the kind of the copy from the caller.
    fn place_as(
        &mut self,
        key: &str,
        path: &Path,
        (cells, dimmed): (Rect, bool),
        kind: Kind,
        under: bool,
    ) -> bool {
        let loaded = self.load(key, path).is_some();
        self.mark_drawn(key);
        loaded && self.put_as(key, (cells, dimmed), kind, under)
    }

    /// Puts the generated picture that `size_for_stand_in` built under `key` on `cells` in this
    /// frame.
    pub fn place_stand_in(&mut self, key: &str, cells: Rect, dimmed: bool) {
        self.mark_drawn(key);
        self.put(key, cells, dimmed);
    }

    /// Puts the copy of the picture under `key` for `cells` into the placements of this frame.
    /// The first place of a box makes its copy. Returns `false` while there is no bitmap.
    fn put(&mut self, key: &str, cells: Rect, dimmed: bool) -> bool {
        self.put_as(key, (cells, dimmed), kind_of(key), false)
    }

    /// Like `put`, with the kind of the copy from the caller. A copy `under` sits below the
    /// text of its cells.
    fn put_as(
        &mut self,
        key: &str,
        (cells, dimmed): (Rect, bool),
        kind: Kind,
        under: bool,
    ) -> bool {
        if cells.is_empty() || !self.shows_pictures() {
            return false;
        }
        let (fw, fh) = self.cell_pixels();
        let size = copies::capped(
            (u32::from(cells.width) * fw, u32::from(cells.height) * fh),
            kind,
        );
        let frame = self.frame;
        let Some(Slot {
            state: State::Ready(entry),
            ..
        }) = self.entries.peek_mut(key)
        else {
            return false;
        };
        let id = entry.copy_for((size, dimmed), kind, frame, &mut self.ids);
        if under {
            self.placements.place_under(id, cells);
        } else {
            self.placements.place(id, cells);
        }
        true
    }

    /// Start a frame of `area`: what the last frame drew stays pinned through this one. A new
    /// size of the screen means a clear, so the next flush sends every picture again.
    pub fn begin_frame(&mut self, area: Rect) {
        self.frame += 1;
        self.placements = kitty::Placements::default();
        self.screen.resized(area.width, area.height);
    }

    /// An overlay covers the screen: this frame shows no picture.
    pub fn hide(&mut self) {
        self.placements.hide();
    }

    /// Sends the placements of the drawn frame, right after the draw. A picture that the frame
    /// did not place loses its placement, and a copy that left the cache leaves the terminal.
    pub fn flush(&mut self, out: &mut impl io::Write) -> io::Result<()> {
        let Self {
            entries,
            placements,
            screen,
            ids,
            ..
        } = self;
        let retired = std::mem::take(&mut ids.retired);
        screen.update(out, placements, &retired, |id| pixels_of(entries, id))
    }

    /// The TUI cleared the screen, and the clear deleted every picture. The next flush sends
    /// every picture again.
    pub fn screen_cleared(&mut self) {
        self.screen.cleared();
    }

    /// The terminal has the focus again and can have dropped pictures. The next flush sends the
    /// pixels of every picture that it places again.
    pub fn focus_gained(&mut self) {
        self.screen.focus_gained();
    }

    /// The terminal keeps a picture until a delete. When the TUI quits, it deletes all of them.
    pub fn delete_all(&mut self, out: &mut impl io::Write) -> io::Result<()> {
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
    pub fn ready(&mut self, key: String, decode: u64, image: Option<DynamicImage>) {
        self.running = self.running.saturating_sub(1);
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
    pub fn insert_decoded(&mut self, key: String, image: Option<DynamicImage>) {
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
    fn load(&mut self, key: &str, path: &Path) -> Option<&Entry> {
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
            self.refresh(key, path);
        }
        let needs_decode = match self.entries.peek(key) {
            None => true,
            Some(s) => {
                matches!(s.state, State::Failed)
                    && now.duration_since(s.last_used) > RETRY_FAILED_AFTER
            }
        };
        if needs_decode {
            self.start_decode(key, path, now);
            return None;
        }
        if !matches!(self.entries.peek(key)?.state, State::Ready(_)) {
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
    fn start_decode(&mut self, key: &str, path: &Path, now: Instant) {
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
        self.queue_decode(key, path, number);
    }

    /// The file behind a drawn picture changed: decode it again. The old picture stays drawn
    /// until the new one lands (a failed slot has nothing to keep and decodes anew).
    fn refresh(&mut self, key: &str, path: &Path) {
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
        self.queue_decode(key, path, number);
    }

    /// The number of the next decode.
    fn next_number(&mut self) -> u64 {
        self.decodes += 1;
        self.decodes
    }

    /// Put decode `number` of `key` in the queue, in place of an older one of the same key.
    /// Then start what the workers can take.
    fn queue_decode(&mut self, key: &str, path: &Path, number: u64) {
        self.queue.retain(|job| job.key != key);
        self.queue.push(Job {
            key: key.to_owned(),
            path: path.to_owned(),
            number,
        });
        self.pump();
    }

    /// Start the newest waiting decodes while fewer than `MAX_DECODES` run. If the cache forgot
    /// or evicted the slot of a job, or the slot waits for a newer decode, the cache drops the
    /// job unstarted.
    fn pump(&mut self) {
        while self.running < MAX_DECODES {
            let Some(job) = self.queue.pop() else {
                return;
            };
            let wanted = self.entries.peek(&job.key).is_some_and(|s| {
                s.refresh == Some(job.number)
                    || matches!(s.state, State::Pending(d) if d == job.number)
            });
            if wanted {
                self.running += 1;
                self.spawn_decode(job);
            }
        }
    }

    /// Run `job` on a blocking worker. The picture arrives as a `Msg`.
    fn spawn_decode(&self, job: Job) {
        let Job { key, path, number } = job;
        let (thumb_dir, tx, decoder) = (self.thumb_dir.clone(), self.tx.clone(), self.decoder);
        let work = move || {
            let image = decode_caught(decoder, &thumb_dir, &path);
            let _ = tx.send(Msg::ImageReady {
                key,
                decode: number,
                image,
            });
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn_blocking(work);
            }
            // Headless renders run without a runtime. A plain thread does the same job.
            Err(_) => {
                std::thread::spawn(work);
            }
        }
    }

    /// Drop the bitmap and the size of `key`: its file is gone or replaced. The next draw
    /// decodes afresh.
    pub fn forget(&mut self, key: &str) {
        self.remove(key);
        self.sizes.remove(key);
        self.forgotten.insert(key.to_owned(), self.decodes);
    }

    /// Whether the cache holds the decoded picture under `key`, for the tests.
    #[cfg(test)]
    pub fn is_ready(&self, key: &str) -> bool {
        self.entries
            .peek(key)
            .is_some_and(|s| matches!(s.state, State::Ready(_)))
    }

    /// Whether the current frame drew `key`, for the render tests.
    #[cfg(test)]
    pub fn drawn_now(&self, key: &str) -> bool {
        self.entries
            .peek(key)
            .is_some_and(|s| s.drawn == self.frame)
    }

    /// The number of decodes that the cache started, for the render tests.
    #[cfg(test)]
    pub fn decodes_started(&self) -> u64 {
        self.decodes
    }

    /// The pictures of the frame that the TUI draws now, for the render tests: the key, the
    /// cells and the copy.
    #[cfg(test)]
    pub fn placed(&self) -> Vec<Placed<'_>> {
        self.placements
            .cells()
            .iter()
            .filter_map(|&(id, cells)| {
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
    pub fn forget_avatar(&mut self, conv: &ConvId) {
        self.forget(&avatar_key(conv));
    }
}

/// One picture of the frame, for the render tests.
#[cfg(test)]
pub struct Placed<'a> {
    pub key: &'a str,
    pub cells: Rect,
    pub dimmed: bool,
    /// The pixels of the copy, as RGBA.
    pub pixels: image::RgbaImage,
    /// The copy has no alpha channel.
    pub rgb: bool,
}

/// The pixels of the copy with the Kitty id `id`, for the engine.
fn pixels_of(entries: &LruCache<String, Slot>, id: u32) -> Option<kitty::Pixels<'_>> {
    let copy = entries.iter().find_map(|(_, slot)| match &slot.state {
        State::Ready(entry) => entry.copies.iter().find(|copy| copy.id == id),
        _ => None,
    })?;
    Some(kitty::Pixels {
        width: copy.pixels.dimensions().0,
        height: copy.pixels.dimensions().1,
        data: copy.pixels.bytes(),
        alpha: copy.pixels.has_alpha(),
    })
}

/// The bitmap of `path`. A decode that panics counts as failed: `Failed` retries later. A
/// `Pending` without its result waits forever.
fn decode_caught(decoder: Decoder, thumb_dir: &Path, path: &Path) -> Option<DynamicImage> {
    std::panic::catch_unwind(|| decoder(thumb_dir, path)).unwrap_or_else(|_| {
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
    (
        (w / f64::from(font.0.max(1))).ceil() as u32,
        (h / f64::from(font.1.max(1))).ceil() as u32,
    )
}
