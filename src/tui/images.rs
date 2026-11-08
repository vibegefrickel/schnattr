//! Inline image thumbnails for the timeline through the Kitty graphics protocol (ratatui-image).
//! Decoding happens off the render thread: a miss starts a worker, and the picture shows up a
//! frame later, after the TUI applies its `Msg::ImageReady`.

mod corners;
mod decode;
mod stand_in;

use std::{
    collections::HashMap,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use image::DynamicImage;
use image::imageops::FilterType;
use lru::LruCache;
use ratatui::layout::Rect;
use ratatui_image::{FontSize, Resize, StatefulImage, picker::Picker, protocol::StatefulProtocol};
use tokio::sync::mpsc;

use self::corners::round_corners;
use self::decode::decode;
use super::tasks::Msg;
use crate::{
    adapters::common::fnv1a,
    model::{Attachment, ConvId},
};

/// Decoded bitmaps that the cache holds in memory beyond the ones on screen. The cache drops the
/// least recently drawn bitmap first. It never drops a picture drawn in this frame or the last
/// one, so a screen with more pictures holds them all.
const MAX_ENTRIES: NonZeroUsize = NonZeroUsize::new(48).unwrap();

/// Decodes that run at the same time. A photo of 12 megapixels takes about 50 MB while it
/// decodes, and a chat can ask for dozens of pictures in one frame.
const MAX_DECODES: usize = 2;

/// How often the cache compares the file of a drawn avatar with the decoded one.
const AVATAR_STAMP_EVERY: Duration = Duration::from_secs(1);

/// After this time, the cache tries again a file that failed to decode (half-written download,
/// bad data).
const RETRY_FAILED_AFTER: Duration = Duration::from_secs(15);

/// The cache key of the picture of a chat in the header.
pub fn avatar_key(conv: &ConvId) -> String {
    format!("{AVATAR_PREFIX}{conv}")
}

/// The cache key of the picture of a chat in the list. The list and the header draw the picture
/// at different sizes in one frame. One Kitty image cannot be placed at two sizes. Each
/// draw at another size transmits it again under the same id, and only the last placement
/// shows. So each place keeps its own entry, with its own id.
pub fn list_avatar_key(conv: &ConvId) -> String {
    format!("{LIST_AVATAR_PREFIX}{conv}")
}

/// The cache key of the dimmed picture of a chat in the list, for the time when the list pane
/// is dimmed. It is its own entry, so each Kitty image keeps one place and one size. The decode
/// of `list_avatar_key` makes both entries (`insert_decoded`).
pub fn dimmed_list_avatar_key(conv: &ConvId) -> String {
    format!("{DIMMED_LIST_AVATAR_PREFIX}{conv}")
}

/// Avatars keep one fixed path per peer, and their files change in place. So their entries also
/// remember the stamp of the file (see `File`).
const AVATAR_PREFIX: &str = "avatar:";

/// The start of `list_avatar_key`, inside `AVATAR_PREFIX`.
const LIST_AVATAR_PREFIX: &str = "avatar:list:";

/// The start of `dimmed_list_avatar_key`, inside `AVATAR_PREFIX`.
const DIMMED_LIST_AVATAR_PREFIX: &str = "avatar:list-dimmed:";

/// The other form of a list avatar: the dimmed key for the normal key, and the normal key for
/// the dimmed key. One decode makes both, so they stay in the cache and leave it together.
fn twin(key: &str) -> Option<String> {
    if let Some(conv) = key.strip_prefix(LIST_AVATAR_PREFIX) {
        return Some(format!("{DIMMED_LIST_AVATAR_PREFIX}{conv}"));
    }
    key.strip_prefix(DIMMED_LIST_AVATAR_PREFIX)
        .map(|conv| format!("{LIST_AVATAR_PREFIX}{conv}"))
}

/// The factor for the alpha of each pixel of a dimmed list picture. The picture then blends
/// into the background of the terminal, in a dark and in a light theme.
const DIMMED_ALPHA: f32 = 0.5;

/// The longest side of a dimmed list avatar, as large as the generated stand-in. The list box
/// is about 40x40 px, and `Resize::Scale` fills it, so a full decode of 1200 px costs memory
/// for no gain.
const DIMMED_MAX_PX: u32 = stand_in::SIZE;

/// `image` scaled down to fit `DIMMED_MAX_PX` with its aspect ratio. A smaller image stays as
/// it is.
fn smaller(image: &DynamicImage) -> DynamicImage {
    if image.width() > DIMMED_MAX_PX || image.height() > DIMMED_MAX_PX {
        image.thumbnail(DIMMED_MAX_PX, DIMMED_MAX_PX)
    } else {
        image.clone()
    }
}

/// The dimmed list form of a decoded chat picture: small, then faint. The decode worker gave it
/// its rounded corners before, so the transparent corners stay transparent.
fn dimmed_form(image: &DynamicImage) -> DynamicImage {
    dimmed(&smaller(image))
}

/// A copy of `image` with the alpha of each pixel multiplied by `DIMMED_ALPHA`. A transparent
/// pixel stays transparent.
fn dimmed(image: &DynamicImage) -> DynamicImage {
    let mut pixels = image.to_rgba8();
    for pixel in pixels.pixels_mut() {
        pixel.0[3] = (f32::from(pixel.0[3]) * DIMMED_ALPHA).round() as u8;
    }
    DynamicImage::ImageRgba8(pixels)
}

/// The bitmap that the cache keeps under `key`. A chat picture gets rounded corners, as the
/// generated stand-in has them. A message picture keeps its hard corners. The decode worker
/// calls it, and the dimmed copy takes the corners from its result.
fn shaped(key: &str, image: DynamicImage) -> DynamicImage {
    if key.starts_with(AVATAR_PREFIX) {
        round_corners(image)
    } else {
        image
    }
}

/// The cache key of the generated picture of a chat without one, in the header. The kind and
/// the hash of the title pick the picture. So a rename gets a new key, and nothing has to
/// forget the old one.
pub fn stand_in_key(group: bool, title: &str) -> String {
    format!("{STAND_IN_PREFIX}{}", stand_in_name(group, title))
}

/// The cache key of the generated picture in the list: its own entry, for the reason of
/// `list_avatar_key`.
pub fn list_stand_in_key(group: bool, title: &str) -> String {
    format!("{STAND_IN_PREFIX}list:{}", stand_in_name(group, title))
}

/// The cache key of the dimmed generated picture in the list, for the time when the list pane
/// is dimmed. It is its own entry, for the reason of `dimmed_list_avatar_key`.
pub fn dimmed_list_stand_in_key(group: bool, title: &str) -> String {
    format!("{DIMMED_STAND_IN_PREFIX}{}", stand_in_name(group, title))
}

/// The part of a stand-in key that names the picture: the kind and the hash of the title.
fn stand_in_name(group: bool, title: &str) -> String {
    let kind = if group { "group" } else { "direct" };
    format!("{kind}:{:016x}", fnv1a(title.as_bytes()))
}

/// Generated pictures have no file: the UI thread builds them at their first draw.
const STAND_IN_PREFIX: &str = "stand-in:";

/// The start of `dimmed_list_stand_in_key`, inside `STAND_IN_PREFIX`.
const DIMMED_STAND_IN_PREFIX: &str = "stand-in:list-dimmed:";

/// A chat picture fills its box, even from a file smaller than the box (a `WhatsApp`
/// preview is 96 px). Its generated stand-in fills its box too. A message picture never grows.
fn resize_of(key: &str) -> Resize {
    if key.starts_with(AVATAR_PREFIX) || key.starts_with(STAND_IN_PREFIX) {
        Resize::Scale(Some(FilterType::Triangle))
    } else {
        Resize::Fit(None)
    }
}

/// What a picture file looked like at its decode: modification time and size.
type File = Option<(SystemTime, u64)>;

/// Turns a picture file into a bitmap, with the thumbnail directory as its cache.
type Decoder = fn(&Path, &Path) -> Option<DynamicImage>;

fn file_stamp(path: &Path) -> File {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

pub struct ImageCache {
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
    /// Boxed: the protocol state is large next to the two marker variants.
    Ready(Box<Entry>),
}

struct Entry {
    proto: StatefulProtocol,
    width_px: u32,
    height_px: u32,
    /// The bitmap behind `proto`, so a test can read its pixels.
    #[cfg(test)]
    bitmap: DynamicImage,
}

impl ImageCache {
    pub fn new(picker: Picker, thumb_dir: PathBuf, tx: mpsc::UnboundedSender<Msg>) -> Self {
        if let Err(e) = std::fs::create_dir_all(&thumb_dir) {
            tracing::warn!("thumbnail dir {}: {e}", thumb_dir.display());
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
        }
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

    pub fn render(&mut self, frame: &mut ratatui::Frame<'_>, att: &Attachment, area: Rect) {
        if let Some(path) = att.local_path.clone() {
            self.render_path(frame, &att.id, &path, area);
        }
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
        if max_cols < 2 || max_rows < 1 {
            return None;
        }
        // The file of an avatar changes in place, so it goes through `load`, which compares it.
        if !key.starts_with(AVATAR_PREFIX)
            && let Some(size) = self.sizes.get(key).copied()
        {
            return Some(self.cells(key, size, max_cols, max_rows));
        }
        let entry = self.load(key, path)?;
        let size = (entry.width_px, entry.height_px);
        Some(self.cells(key, size, max_cols, max_rows))
    }

    /// Like `size_for_path`, for the generated picture of a chat without one. The first ask
    /// builds it: it is small and needs no worker. `key` comes from `stand_in_key` or
    /// `list_stand_in_key` or `dimmed_list_stand_in_key` with the same `group` and `title`.
    pub fn size_for_stand_in(
        &mut self,
        key: &str,
        group: bool,
        title: &str,
        max_cols: u16,
        max_rows: u16,
    ) -> Option<(u16, u16)> {
        if max_cols < 2 || max_rows < 1 {
            return None;
        }
        if !self.entries.contains(key) {
            let picture = stand_in::picture(group, title);
            let picture = if key.starts_with(DIMMED_STAND_IN_PREFIX) {
                dimmed(&picture)
            } else {
                picture
            };
            self.insert_decoded(key.to_owned(), Some(picture));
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
        let font = self.picker.font_size();
        let (fw, fh) = (u32::from(font.width).max(1), u32::from(font.height).max(1));
        let (w, h) = fit_cells(
            size,
            (u32::from(max_cols) * fw, u32::from(max_rows) * fh),
            (fw, fh),
            matches!(resize_of(key), Resize::Scale(_)),
        );
        (
            w.clamp(1, u32::from(max_cols)) as u16,
            h.clamp(1, u32::from(max_rows)) as u16,
        )
    }

    pub fn render_path(
        &mut self,
        frame: &mut ratatui::Frame<'_>,
        key: &str,
        path: &Path,
        area: Rect,
    ) {
        let loaded = self.load(key, path).is_some();
        self.mark_drawn(key);
        if loaded {
            self.draw(frame, key, area);
        }
    }

    /// Like `render_path` for a `list_avatar_key`, but it draws the dimmed form of the same
    /// decode. The normal entry still compares the file and starts the decode. If there is no
    /// dimmed form, it draws nothing and returns false: the list then draws the dimmed stand-in.
    pub fn render_path_dimmed(
        &mut self,
        frame: &mut ratatui::Frame<'_>,
        key: &str,
        path: &Path,
        area: Rect,
    ) -> bool {
        let loaded = self.load(key, path).is_some();
        let Some(dimmed) = twin(key).filter(|dimmed| loaded && self.is_ready(dimmed)) else {
            // The normal slot stays pinned while its decode runs or its dimmed form is missing.
            self.mark_drawn(key);
            return false;
        };
        self.mark_drawn(&dimmed);
        self.draw(frame, &dimmed, area);
        true
    }

    /// Start a frame: what the last frame drew stays pinned through this one.
    pub fn begin_frame(&mut self) {
        self.frame += 1;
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
    /// full screen keeps each new slot until its decode lands. A list avatar and its dimmed
    /// form stay and go together, so a focus change finds the other form without a decode. The
    /// two forms count as one entry, so a tall list does not push out the message pictures.
    fn trim(&mut self) {
        let paired = self
            .entries
            .iter()
            .filter(|(key, _)| self.is_paired_dimmed(key))
            .count();
        let excess = (self.entries.len() - paired).saturating_sub(MAX_ENTRIES.get());
        if excess == 0 {
            return;
        }
        let newest = self.entries.peek_mru().map(|(key, _)| key.clone());
        let victims: Vec<String> = self
            .entries
            .iter()
            .rev()
            .filter(|(key, _)| !self.pinned(key, newest.as_deref()))
            .filter(|(key, _)| !self.is_paired_dimmed(key))
            .take(excess)
            .map(|(key, _)| key.clone())
            .collect();
        for key in victims {
            let _ = self.entries.pop(&key);
            if let Some(twin) = twin(&key) {
                let _ = self.entries.pop(&twin);
            }
        }
    }

    /// Whether `key` is the dimmed form of a list avatar whose normal form is in the cache too.
    /// `trim` counts and evicts the pair through the normal form.
    fn is_paired_dimmed(&self, key: &str) -> bool {
        key.starts_with(DIMMED_LIST_AVATAR_PREFIX)
            && twin(key).is_some_and(|normal| self.entries.contains(&normal))
    }

    /// Whether `trim` keeps `key`: the newest entry or a picture that this frame or the last one
    /// drew. A list avatar counts as pinned also while its other form is.
    fn pinned(&self, key: &str, newest: Option<&str>) -> bool {
        let held = |key: &str| {
            Some(key) == newest
                || self
                    .entries
                    .peek(key)
                    .is_some_and(|slot| slot.drawn != 0 && slot.drawn + 1 >= self.frame)
        };
        held(key) || twin(key).is_some_and(|twin| held(&twin))
    }

    /// Draw the generated picture that `size_for_stand_in` built under `key`.
    pub fn render_stand_in(&mut self, frame: &mut ratatui::Frame<'_>, key: &str, area: Rect) {
        self.mark_drawn(key);
        self.draw(frame, key, area);
    }

    /// If there is a decoded picture under `key`, draw it.
    fn draw(&mut self, frame: &mut ratatui::Frame<'_>, key: &str, area: Rect) {
        if let Some(Slot {
            state: State::Ready(entry),
            ..
        }) = self.entries.peek_mut(key)
        {
            frame.render_stateful_widget(
                StatefulImage::new().resize(resize_of(key)),
                area,
                &mut entry.proto,
            );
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

    /// Store a decoded picture under `key`: build the terminal protocol here, on the UI thread.
    /// A list avatar also gets its dimmed form from the same bitmap, so no file decodes twice.
    /// The worker already gave a chat picture its rounded corners (`shaped`), so the dimmed form
    /// keeps them.
    pub fn insert_decoded(&mut self, key: String, image: Option<DynamicImage>) {
        if key.starts_with(LIST_AVATAR_PREFIX)
            && let Some(dimmed_key) = twin(&key)
        {
            match &image {
                Some(img) => self.store(dimmed_key, Some(dimmed_form(img))),
                None => {
                    let _ = self.entries.pop(&dimmed_key);
                }
            }
        }
        self.store(key, image);
    }

    /// Put `image` under `key` as a new slot that keeps the file stamp and the draw mark of
    /// the old slot.
    fn store(&mut self, key: String, image: Option<DynamicImage>) {
        let state = image.map_or(State::Failed, |img| {
            State::Ready(Box::new(Entry {
                width_px: img.width(),
                height_px: img.height(),
                #[cfg(test)]
                bitmap: img.clone(),
                proto: self.picker.new_resize_protocol(img),
            }))
        });
        let file = self.entries.peek(&key).and_then(|s| s.file);
        let drawn = self.entries.peek(&key).map_or(0, |s| s.drawn);
        let _ = self.entries.push(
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
        let _ = self.entries.push(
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
            let image = decode_caught(decoder, &thumb_dir, &path, &key);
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
        let _ = self.entries.pop(key);
        self.sizes.remove(key);
        self.forgotten.insert(key.to_owned(), self.decodes);
    }

    /// Whether the cache holds the decoded picture under `key`.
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

    /// Drop the picture of a chat in both places, and the dimmed form of the list.
    pub fn forget_avatar(&mut self, conv: &ConvId) {
        self.forget(&avatar_key(conv));
        self.forget(&list_avatar_key(conv));
        self.forget(&dimmed_list_avatar_key(conv));
    }
}

/// The bitmap of `path` for `key`, shaped on the worker, so the UI thread does not copy a large
/// bitmap. A decode that panics counts as failed: `Failed` retries later. A `Pending` without
/// its result waits forever.
fn decode_caught(
    decoder: Decoder,
    thumb_dir: &Path,
    path: &Path,
    key: &str,
) -> Option<DynamicImage> {
    std::panic::catch_unwind(|| decoder(thumb_dir, path).map(|image| shaped(key, image)))
        .unwrap_or_else(|_| {
            tracing::warn!("A picture decode panicked. The picture counts as failed.");
            None
        })
}

/// The cells that a `width`×`height` picture takes in a draw into `max` pixels, computed as
/// ratatui-image does (rounded up), so own pictures sit flush right. `Resize::Fit` never
/// enlarges (`enlarge` false). `Resize::Scale` fills the box (`enlarge` true).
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A solid picture of `w`×`h` pixels written to `dir/name`.
    pub(super) fn png(dir: &Path, name: &str, w: u32, h: u32) -> PathBuf {
        let path = dir.join(name);
        image::RgbImage::from_pixel(w, h, image::Rgb([1, 2, 3]))
            .save(&path)
            .unwrap();
        path
    }

    fn cache(dir: &Path) -> (ImageCache, mpsc::UnboundedReceiver<Msg>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            ImageCache::new(Picker::halfblocks(), dir.join("thumbs"), tx),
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

    #[test]
    fn a_forgotten_decode_finishing_late_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let (mut cache, mut rx) = cache(dir.path());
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
        let (mut cache, mut rx) = cache(dir.path());
        let old = png(dir.path(), "old.png", 40, 40);
        let new = png(dir.path(), "new.png", 400, 100);
        assert_eq!(cache.size_for_path("k", &old, 40, 20), None);
        cache.forget("k");
        assert_eq!(cache.size_for_path("k", &new, 40, 20), None);
        let mut results = [next_result(&mut rx), next_result(&mut rx)];
        results.sort_by_key(|(_, decode, _)| *decode);
        let [(key, decode, image), newer] = results;
        cache.ready(key, decode, image);
        assert!(cache.is_pending("k"), "still waiting for the new picture");
        let (key, decode, image) = newer;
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
        let (mut cache, mut rx) = cache(dir.path());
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
        let (mut cache, mut rx) = cache(dir.path());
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
        let font = cache.picker.font_size();
        let (fw, fh) = (u32::from(font.width), u32::from(font.height));
        let (cols, rows) = cache.size_for_path("w", &wide, 500, 300).unwrap();
        assert_eq!(
            (u32::from(cols), u32::from(rows)),
            (400_u32.div_ceil(fw), 100_u32.div_ceil(fh)),
            "not enlarged"
        );
    }

    #[test]
    fn a_chat_picture_fills_its_box_and_the_list_and_the_header_keep_their_own() {
        let dir = tempfile::tempdir().unwrap();
        let (mut cache, mut rx) = cache(dir.path());
        let small = png(dir.path(), "small.png", 8, 8);
        let conv = ConvId::new("signal", "alice");
        let (header, list) = (avatar_key(&conv), list_avatar_key(&conv));
        assert_eq!(cache.size_for_path(&header, &small, 12, 4), None);
        finish_decode(&mut cache, &mut rx);
        let font = cache.picker.font_size();
        let (fw, fh) = (u32::from(font.width), u32::from(font.height));
        let (cols, rows) = cache.size_for_path(&header, &small, 12, 4).unwrap();
        assert_eq!(rows, 4, "enlarged to the height of the box");
        assert_eq!(
            u32::from(cols),
            (4 * fh).div_ceil(fw),
            "square: as wide as it is tall"
        );
        // The same picture in the list is a second entry, so each place keeps its own
        // Kitty id and size.
        assert_eq!(cache.size_for_path(&list, &small, 4, 2), None);
        assert!(cache.is_pending(&list));
        finish_decode(&mut cache, &mut rx);
        assert_eq!(cache.size_for_path(&list, &small, 4, 2), Some((4, 2)));
        cache.forget_avatar(&conv);
        assert_eq!(
            cache.size_for_path(&header, &small, 12, 4),
            None,
            "forgotten"
        );
        assert!(cache.is_pending(&header), "decoded again on its next draw");
        assert!(!cache.is_pending(&list), "gone until the list asks again");
        assert_eq!(cache.size_for_path(&list, &small, 4, 2), None);
        assert!(cache.is_pending(&list));
    }

    #[test]
    fn a_chat_without_a_picture_gets_a_generated_one_in_each_place_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let (mut cache, mut rx) = cache(dir.path());
        let (header, list) = (
            stand_in_key(true, "Family"),
            list_stand_in_key(true, "Family"),
        );
        assert_ne!(header, list, "each place keeps its own Kitty id");
        assert_ne!(header, stand_in_key(false, "Family"), "the kind picks it");
        assert_ne!(
            header,
            stand_in_key(true, "Family 2"),
            "a rename gets a new one"
        );
        assert!(matches!(resize_of(&header), Resize::Scale(_)));
        assert!(matches!(resize_of(&list), Resize::Scale(_)));
        let font = cache.picker.font_size();
        let (fw, fh) = (u32::from(font.width), u32::from(font.height));
        let square = |rows: u32, max_cols: u32| ((rows * fh).div_ceil(fw).min(max_cols)) as u16;
        assert_eq!(
            cache.size_for_stand_in(&header, true, "Family", 8, 4),
            Some((square(4, 8), 4)),
            "built on the first ask, square, as tall as the box"
        );
        assert_eq!(
            cache.size_for_stand_in(&list, true, "Family", 4, 2),
            Some((square(2, 4), 2))
        );
        assert!(rx.try_recv().is_err(), "no decode worker");
        assert!(!cache.is_pending(&header) && !cache.is_pending(&list));
    }

    #[test]
    fn the_scaled_box_is_exactly_what_ratatui_image_draws() {
        let scale = Resize::Scale(None);
        for (fw, fh) in [(8_u16, 16_u16), (10, 21), (17, 36)] {
            let font = FontSize {
                width: fw,
                height: fh,
            };
            for (w, h) in [(96, 96), (40, 30), (640, 640), (333, 777)] {
                let img = DynamicImage::new_rgb8(w, h);
                for (cols, rows) in [(12_u16, 4_u16), (4, 2), (8, 4)] {
                    let max = (
                        u32::from(cols) * u32::from(fw),
                        u32::from(rows) * u32::from(fh),
                    );
                    let (c, r) = fit_cells((w, h), max, (fw.into(), fh.into()), true);
                    assert!(
                        c <= cols.into() && r <= rows.into(),
                        "{w}x{h} in {cols}x{rows}"
                    );
                    let box_ = ratatui::layout::Size::new(c as u16, r as u16);
                    assert_eq!(
                        scale.size_for(&img, font, box_),
                        box_,
                        "{w}x{h} in {cols}x{rows}, font {fw}x{fh}: drawn fills the box"
                    );
                }
            }
        }
    }

    #[test]
    fn the_reserved_box_is_exactly_what_ratatui_image_draws() {
        let fit = Resize::Fit(None);
        for (fw, fh) in [(8_u16, 16_u16), (10, 21), (17, 36)] {
            let font = FontSize {
                width: fw,
                height: fh,
            };
            for (w, h) in [(1200, 900), (900, 1200), (1200, 300), (333, 777), (40, 30)] {
                let img = DynamicImage::new_rgb8(w, h);
                for (cols, rows) in [(120_u16, 40_u16), (60, 13), (37, 50), (200, 7), (500, 300)] {
                    let max = (
                        u32::from(cols) * u32::from(fw),
                        u32::from(rows) * u32::from(fh),
                    );
                    let (c, r) = fit_cells((w, h), max, (fw.into(), fh.into()), false);
                    assert!(
                        c <= cols.into() && r <= rows.into(),
                        "{w}x{h} in {cols}x{rows}"
                    );
                    let box_ = ratatui::layout::Size::new(c as u16, r as u16);
                    assert_eq!(
                        fit.size_for(&img, font, box_),
                        box_,
                        "{w}x{h} in {cols}x{rows}, font {fw}x{fh}: drawn fills the box"
                    );
                }
            }
        }
    }

    #[test]
    fn attachments_size_only_local_pictures() {
        let dir = tempfile::tempdir().unwrap();
        let (mut cache, mut rx) = cache(dir.path());
        let pdf = Attachment::new("a".into(), "application/pdf");
        assert_eq!(cache.size_for(&pdf, 40, 20), None);
        let mut pic = Attachment::new("p".into(), "image/png");
        assert_eq!(cache.size_for(&pic, 40, 20), None, "not downloaded");
        pic.local_path = Some(png(dir.path(), "p.png", 10, 10));
        assert_eq!(cache.size_for(&pic, 40, 20), None);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 10)).unwrap();
        terminal
            .draw(|f| cache.render(f, &pic, Rect::new(0, 0, 4, 2)))
            .unwrap();
        let blank = (0..4).all(|x| terminal.backend().buffer()[(x, 0)].symbol() == " ");
        assert!(blank, "nothing drawn while decoding");
        finish_decode(&mut cache, &mut rx);
        assert!(cache.size_for(&pic, 40, 20).is_some());
        terminal
            .draw(|f| {
                cache.render(f, &pic, Rect::new(0, 0, 4, 2));
                cache.render(f, &pdf, Rect::new(0, 0, 4, 2));
            })
            .unwrap();
        let drawn = (0..4).any(|x| terminal.backend().buffer()[(x, 0)].symbol() != " ");
        assert!(drawn, "the picture is drawn into its area");
    }

    #[test]
    fn an_unusable_thumbnail_dir_is_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, b"").unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        let cache = ImageCache::new(Picker::halfblocks(), file.join("thumbs"), tx);
        assert!(cache.entries.is_empty());
    }

    #[test]
    fn a_failed_decode_is_retried_only_after_a_while() {
        let dir = tempfile::tempdir().unwrap();
        let (mut cache, mut rx) = cache(dir.path());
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
        let (mut cache, mut rx) = cache(dir.path());
        cache.decoder = |_, _| panic!("a malformed picture");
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
        let (mut cache, mut rx) = cache(dir.path());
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
                cache.running <= MAX_DECODES,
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
        assert_eq!(cache.running, 0);
        assert!(rx.try_recv().is_err(), "no decode was started again");
        assert!(cache.entries.len() <= MAX_ENTRIES.get());
    }

    #[test]
    fn at_most_two_decodes_run_and_the_newest_request_goes_first() {
        let dir = tempfile::tempdir().unwrap();
        let (mut cache, mut rx) = cache(dir.path());
        for n in 0..5 {
            let path = png(dir.path(), &format!("q{n}.png"), 4, 4);
            assert_eq!(cache.size_for_path(&format!("q{n}"), &path, 40, 20), None);
        }
        let waiting = |cache: &ImageCache| -> Vec<String> {
            cache.queue.iter().map(|job| job.key.clone()).collect()
        };
        assert_eq!(cache.running, MAX_DECODES, "q0 and q1 run");
        assert_eq!(waiting(&cache), ["q2", "q3", "q4"]);
        finish_decode(&mut cache, &mut rx);
        assert_eq!(cache.running, MAX_DECODES);
        assert_eq!(
            waiting(&cache),
            ["q2", "q3"],
            "the newest request took the free worker"
        );
        for _ in 0..4 {
            finish_decode(&mut cache, &mut rx);
        }
        assert_eq!(cache.running, 0);
        assert!(cache.queue.is_empty());
        assert!((0..5).all(|n| !cache.is_pending(&format!("q{n}"))));
    }

    #[test]
    fn the_least_recently_used_picture_is_evicted_when_full() {
        let dir = tempfile::tempdir().unwrap();
        let (mut cache, _rx) = cache(dir.path());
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
    fn a_dimmed_picture_keeps_its_size_and_halves_the_alpha() {
        let mut source = image::RgbaImage::from_pixel(30, 20, image::Rgba([200, 100, 50, 255]));
        source.put_pixel(0, 0, image::Rgba([9, 9, 9, 0]));
        source.put_pixel(1, 0, image::Rgba([9, 9, 9, 101]));
        let out = dimmed(&DynamicImage::ImageRgba8(source)).to_rgba8();
        assert_eq!(out.dimensions(), (30, 20), "the same size");
        assert_eq!(
            out.get_pixel(5, 5).0,
            [200, 100, 50, 128],
            "the color stays"
        );
        assert_eq!(out.get_pixel(0, 0).0[3], 0, "transparent stays transparent");
        assert_eq!(out.get_pixel(1, 0).0[3], 51);
        let opaque = dimmed(&DynamicImage::new_rgb8(4, 4)).to_rgba8();
        assert!(
            opaque.pixels().all(|pixel| pixel.0[3] == 128),
            "a decode without alpha gets half"
        );

        let picture = stand_in::picture(true, "Family").to_rgba8();
        let faint = dimmed(&DynamicImage::ImageRgba8(picture.clone())).to_rgba8();
        assert_eq!(picture.get_pixel(0, 0).0[3], 0);
        assert_eq!(
            faint.get_pixel(0, 0).0[3],
            0,
            "the corners stay transparent"
        );
        let middle = stand_in::SIZE / 2;
        assert_eq!(picture.get_pixel(middle, middle).0[3], 255);
        assert_eq!(faint.get_pixel(middle, middle).0[3], 128);
    }

    /// The bitmap that the cache holds under `key`, as the terminal protocol got it.
    fn bitmap(cache: &ImageCache, key: &str) -> image::RgbaImage {
        match cache.entries.peek(key) {
            Some(Slot {
                state: State::Ready(entry),
                ..
            }) => entry.bitmap.to_rgba8(),
            _ => panic!("no picture under {key}"),
        }
    }

    #[test]
    fn chat_pictures_get_rounded_corners_and_message_pictures_keep_theirs() {
        let dir = tempfile::tempdir().unwrap();
        let (mut cache, mut rx) = cache(dir.path());
        let path = png(dir.path(), "alice.png", 100, 100);
        let conv = ConvId::new("signal", "alice");
        let corner = |image: &image::RgbaImage| image.get_pixel(0, 0).0[3];
        let middle = |image: &image::RgbaImage| {
            let (width, height) = image.dimensions();
            image.get_pixel(width / 2, height / 2).0[3]
        };
        for key in [avatar_key(&conv), list_avatar_key(&conv)] {
            assert_eq!(cache.size_for_path(&key, &path, 4, 2), None);
            finish_decode(&mut cache, &mut rx);
            assert_eq!(corner(&bitmap(&cache, &key)), 0, "{key}");
            assert_eq!(middle(&bitmap(&cache, &key)), 255, "{key}");
        }
        let faint = bitmap(&cache, &dimmed_list_avatar_key(&conv));
        assert_eq!(corner(&faint), 0, "the dimmed form keeps the corners");
        assert_eq!(middle(&faint), 128, "the dimmed form is faint");

        let message = crate::adapters::common::message_id("signal", "alice", 1);
        let mut photo = Attachment::new(
            crate::adapters::common::attachment_id(&message, 0),
            "image/png",
        );
        photo.local_path = Some(path);
        assert_eq!(cache.size_for(&photo, 40, 20), None);
        finish_decode(&mut cache, &mut rx);
        assert_eq!(corner(&bitmap(&cache, &photo.id)), 255, "a message picture");
    }

    #[test]
    fn the_filter_of_a_chat_picture_keeps_the_scaled_corner_soft() {
        let conv = ConvId::new("signal", "alice");
        let Resize::Scale(Some(filter)) = resize_of(&list_avatar_key(&conv)) else {
            panic!("a chat picture scales with a filter");
        };
        let large = round_corners(DynamicImage::new_rgb8(1200, 1200));
        let small = large.resize_exact(40, 40, filter).to_rgba8();
        let soft = (0..6)
            .flat_map(|y| (0..6).map(move |x| (x, y)))
            .filter(|&(x, y)| (1..255).contains(&small.get_pixel(x, y).0[3]))
            .count();
        assert!(soft >= 3, "{soft} partly transparent pixels on the arc");
        assert_eq!(small.get_pixel(20, 20).0[3], 255, "the middle stays opaque");
    }

    #[test]
    fn one_decode_of_a_list_avatar_makes_both_forms_and_forget_drops_both() {
        let dir = tempfile::tempdir().unwrap();
        let (mut cache, mut rx) = cache(dir.path());
        let path = png(dir.path(), "alice.png", 30, 20);
        let conv = ConvId::new("signal", "alice");
        let (list, faint) = (list_avatar_key(&conv), dimmed_list_avatar_key(&conv));
        assert_ne!(list, faint, "each form keeps its own Kitty id");
        assert!(matches!(resize_of(&faint), Resize::Scale(_)));
        assert_eq!(twin(&list), Some(faint.clone()));
        assert_eq!(twin(&faint), Some(list.clone()));
        assert_eq!(
            twin(&avatar_key(&conv)),
            None,
            "the header has no dimmed form"
        );

        assert_eq!(cache.size_for_path(&list, &path, 4, 2), None);
        finish_decode(&mut cache, &mut rx);
        let size = |cache: &ImageCache, key: &str| match cache.entries.peek(key) {
            Some(Slot {
                state: State::Ready(entry),
                ..
            }) => Some((entry.width_px, entry.height_px)),
            _ => None,
        };
        assert_eq!(size(&cache, &list), Some((30, 20)));
        assert_eq!(
            size(&cache, &faint),
            Some((30, 20)),
            "a small decode keeps its size"
        );
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(10, 4)).unwrap();
        terminal
            .draw(|f| assert!(cache.render_path_dimmed(f, &list, &path, Rect::new(0, 0, 4, 2))))
            .unwrap();
        assert_eq!(cache.decodes, 1, "the dimmed form decodes nothing");
        assert!(rx.try_recv().is_err());
        assert_eq!(cache.entries.peek(&faint).unwrap().drawn, cache.frame);
        assert_eq!(cache.entries.peek(&list).unwrap().drawn, 0, "not on screen");

        cache.forget_avatar(&conv);
        assert!(!cache.entries.contains(&list) && !cache.entries.contains(&faint));
        cache.insert_decoded(list.clone(), None);
        assert!(
            !cache.entries.contains(&faint),
            "a failed decode has no dimmed form"
        );
    }

    #[test]
    fn a_list_avatar_and_its_dimmed_form_stay_and_go_together() {
        let dir = tempfile::tempdir().unwrap();
        let (mut cache, _rx) = cache(dir.path());
        let img = || Some(DynamicImage::new_rgb8(2, 2));
        let conv = ConvId::new("signal", "alice");
        let (list, faint) = (list_avatar_key(&conv), dimmed_list_avatar_key(&conv));
        cache.insert_decoded(list.clone(), img());
        cache.mark_drawn(&faint);
        for i in 0..MAX_ENTRIES.get() {
            cache.insert_decoded(format!("k{i}"), img());
        }
        assert!(
            cache.entries.contains(&list) && cache.entries.contains(&faint),
            "the dimmed form on screen keeps the normal form"
        );
        cache.begin_frame();
        cache.begin_frame();
        cache.insert_decoded("last".into(), img());
        assert!(
            !cache.entries.contains(&list) && !cache.entries.contains(&faint),
            "off screen, both go together"
        );
        assert_eq!(cache.entries.len(), MAX_ENTRIES.get());
    }

    #[test]
    fn a_tall_list_counts_each_avatar_once_and_keeps_the_message_pictures() {
        let dir = tempfile::tempdir().unwrap();
        let (mut cache, _rx) = cache(dir.path());
        let img = || Some(DynamicImage::new_rgb8(2, 2));
        let rows = MAX_ENTRIES.get() / 2 + 6;
        let convs: Vec<ConvId> = (0..rows)
            .map(|n| ConvId::new("signal", format!("peer{n}")))
            .collect();
        for conv in &convs {
            cache.insert_decoded(list_avatar_key(conv), img());
            cache.mark_drawn(&dimmed_list_avatar_key(conv));
        }
        let pictures = MAX_ENTRIES.get() - rows;
        for i in 0..pictures {
            cache.insert_decoded(format!("m{i}"), img());
        }
        assert_eq!(cache.entries.len(), 2 * rows + pictures, "nothing went");
        assert!(
            (0..pictures).all(|i| cache.entries.contains(&format!("m{i}"))),
            "the message pictures stay off screen"
        );
        cache.insert_decoded("one more".into(), img());
        assert!(
            !cache.entries.contains("m0"),
            "only the oldest picture goes"
        );
        assert!((1..pictures).all(|i| cache.entries.contains(&format!("m{i}"))));
        assert!(convs.iter().all(|conv| {
            cache.entries.contains(&list_avatar_key(conv))
                && cache.entries.contains(&dimmed_list_avatar_key(conv))
        }));
    }

    #[test]
    fn a_list_avatar_without_its_dimmed_form_draws_nothing_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let (mut cache, _rx) = cache(dir.path());
        let path = png(dir.path(), "alice.png", 30, 20);
        let conv = ConvId::new("signal", "alice");
        let (list, faint) = (list_avatar_key(&conv), dimmed_list_avatar_key(&conv));
        cache.insert_decoded(list.clone(), Some(DynamicImage::new_rgb8(30, 20)));
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(10, 4)).unwrap();
        let mut drawn = false;
        terminal
            .draw(|f| drawn = cache.render_path_dimmed(f, &list, &path, Rect::new(0, 0, 4, 2)))
            .unwrap();
        assert!(drawn && cache.drawn_now(&faint));

        cache.forget(&faint);
        cache.begin_frame();
        terminal
            .draw(|f| drawn = cache.render_path_dimmed(f, &list, &path, Rect::new(0, 0, 4, 2)))
            .unwrap();
        assert!(!drawn, "the caller draws the dimmed stand-in");
        assert!(cache.drawn_now(&list), "the normal form stays pinned");
    }

    #[test]
    fn a_large_decode_gives_a_dimmed_copy_of_at_most_the_stand_in_size() {
        let dir = tempfile::tempdir().unwrap();
        let (mut cache, _rx) = cache(dir.path());
        let conv = ConvId::new("signal", "alice");
        let (list, faint) = (list_avatar_key(&conv), dimmed_list_avatar_key(&conv));
        cache.insert_decoded(list.clone(), Some(DynamicImage::new_rgb8(1200, 600)));
        let size = |key: &str| match cache.entries.peek(key) {
            Some(Slot {
                state: State::Ready(entry),
                ..
            }) => Some((entry.width_px, entry.height_px)),
            _ => None,
        };
        assert_eq!(
            size(&list),
            Some((1200, 600)),
            "the normal form stays whole"
        );
        assert_eq!(
            size(&faint),
            Some((DIMMED_MAX_PX, DIMMED_MAX_PX / 2)),
            "at most 128 px on the long side, with the aspect ratio"
        );
    }
}
