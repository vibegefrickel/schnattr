//! The loops of the videos, the animations and the TGS stickers in the timeline: the jobs on the
//! decode pool, the frames for each box on screen, the clock of the ticks and the Kitty ids of
//! the frames.
//!
//! A loop plays only in a message picture or a tile on screen, and at most `MAX_LOOPS` play or
//! decode at a time. The still shows until the terminal holds every frame of the loop. A loop
//! leaves with its box: the next flush deletes its frames. The 100 ms tick of the event loop
//! draws the next frame (`Loops::Ticks`), and the shared clock puts all loops on the same ticks.

use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use image::{DynamicImage, RgbaImage};
use ratatui::layout::Rect;
use tokio::sync::mpsc;
use tuilibr::pictures::{
    jobs::{
        pool::{ThumbPhase, spawn_job},
        thumbnail_cache::GridPicture,
    },
    kitty::{
        EMIT_PASS_BYTES, KittyBackend, Pixels,
        loops::{place_loop_frame, transmit_loop_to},
        screen::{Placements, Screen, Update},
    },
    motion::{
        animation::is_animated,
        clock::{CellLoop, LoopClock},
        loop_file::{try_load_loop, try_save_loop},
        loop_frames::{LoopFrames, loop_of},
        loop_ids::LoopIds,
    },
    shape::copies::{self, Kind},
};

use super::{
    MAX_DECODE_PX, decode_caught,
    motion::{Motion, Source, sticker_loop},
};
use crate::tui::tasks::Msg;

/// The loops that play or decode at the same time: the number of loop jobs of phewr
/// (`MAX_LOOP_JOBS`). A loop of an animation holds up to 48 frames.
pub(super) const MAX_LOOPS: usize = 4;

/// The first Kitty id of the loop frames. The copies of the stills count up from 1 below it.
pub(super) const LOOP_IDS_START: u32 = 1 << 31;

/// The box of the loop decode. It is the same for each box of an attachment, so one loop file
/// serves a message picture and a tile.
pub(super) const LOOP_TARGET: (u32, u32) = (MAX_DECODE_PX, MAX_DECODE_PX);

/// Turns a file into the frames of its loop (`loop_of`, and in tests a fake decoder).
pub(super) type LoopDecoder = fn(&Motion, &Path, &AtomicBool) -> io::Result<LoopFrames>;

/// The loop decode through the programs of `motion`, with the tone map cubes in its folder.
fn decode_loop(motion: &Motion, path: &Path, cancel: &AtomicBool) -> io::Result<LoopFrames> {
    let Some(tools) = &motion.tools else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "no ffmpeg for the loop",
        ));
    };
    loop_of(tools, path, LOOP_TARGET, &motion.cache_dir, cancel)
}

/// One loop: the attachment and the pixel box of its still copy. Another box of the same
/// attachment is another loop.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct LoopKey {
    key: String,
    size: (u32, u32),
    kind: Kind,
}

impl LoopKey {
    pub(super) const fn new(key: String, size: (u32, u32), kind: Kind) -> Self {
        Self { key, size, kind }
    }
}

/// The result of a loop job, for `ImageCache::loop_ready`.
pub(crate) struct LoopResult {
    key: LoopKey,
    number: u64,
    outcome: LoopOutcome,
}

enum LoopOutcome {
    Frames(Vec<GridPicture>, Vec<Duration>),
    /// No animation, a broken file, fewer than two frames or a panic. The box keeps its still.
    Failed,
    /// The box left the screen. A later ask starts a new job.
    Cancelled,
}

/// A box of this frame that can loop.
#[derive(Clone)]
struct LoopAsk {
    key: LoopKey,
    path: PathBuf,
    /// The kind of the file. An image file loops only after its header shows an animation.
    source: Source,
    cells: Rect,
    /// False in a dimmed pane: the box keeps its loop and shows the still.
    play: bool,
}

/// A running loop job and the flag that stops its ffmpeg run.
struct Job {
    number: u64,
    cancel: Arc<AtomicBool>,
}

pub(super) struct Loops {
    /// The programs and the folder. Without a folder, nothing loops. Without the programs,
    /// only the stickers loop.
    pub(super) motion: Option<Motion>,
    /// `decode_loop`, and in tests a fake decoder.
    pub(super) decoder: LoopDecoder,
    clock: LoopClock,
    /// The tick of the frame that the TUI draws now.
    pub(super) tick: u64,
    ids: LoopIds,
    cells: HashMap<LoopKey, CellLoop>,
    running: HashMap<LoopKey, Job>,
    /// The attachments without a loop in this run.
    failed: HashSet<String>,
    /// The boxes above the budget of the terminal, until they leave the screen.
    over_budget: HashSet<LoopKey>,
    /// The boxes of this frame that can loop, in the order of the screen.
    asks: Vec<LoopAsk>,
    /// The frame ids of the loops that left. The next flush deletes them.
    stale: Vec<u32>,
    /// Numbers the jobs, so a result lands only for the job that still runs.
    jobs: u64,
}

impl Loops {
    pub(super) fn new() -> Self {
        Self {
            motion: None,
            decoder: decode_loop,
            clock: LoopClock::starting_at(Instant::now()),
            tick: 0,
            ids: LoopIds::new(LOOP_IDS_START..u32::MAX),
            cells: HashMap::new(),
            running: HashMap::new(),
            failed: HashSet::new(),
            over_budget: HashSet::new(),
            asks: Vec::new(),
            stale: Vec::new(),
            jobs: 0,
        }
    }

    /// Start a frame at `now`: the boxes of the last frame stay until the flush of this one.
    pub(super) fn begin_frame(&mut self, now: Instant) {
        self.asks.clear();
        self.tick = self.clock.tick_at(now);
    }

    /// The box `cells` of this frame can loop the frames of the file `path`. Returns true when
    /// the loop shows in place of the still. The loop shows only when `play` holds and the
    /// terminal stores every frame.
    pub(super) fn ask(
        &mut self,
        (key, path, source): (LoopKey, PathBuf, Source),
        (cells, play): (Rect, bool),
        screen: &Screen,
        placements: &mut Placements,
    ) -> bool {
        let Some(motion) = &self.motion else {
            return false;
        };
        if source != Source::Lottie && motion.tools.is_none() {
            return false;
        }
        if !self.asks.iter().any(|ask| ask.key == key) {
            self.asks.push(LoopAsk {
                key: key.clone(),
                path,
                source,
                cells,
                play,
            });
        }
        let Some(cell) = self.cells.get_mut(&key) else {
            return false;
        };
        place_loop_frame(cell, screen, placements, play, self.tick, |_| cells).is_some()
    }

    /// The loops and the jobs of the boxes that left the screen go. Their frames leave the
    /// terminal at this flush.
    pub(super) fn drop_hidden(&mut self) {
        let asked: HashSet<&LoopKey> = self.asks.iter().map(|ask| &ask.key).collect();
        let stale = &mut self.stale;
        self.cells.retain(|key, cell| {
            let keep = asked.contains(key);
            if !keep {
                stale.extend_from_slice(&cell.ids);
            }
            keep
        });
        self.running.retain(|key, job| {
            let keep = asked.contains(key);
            if !keep {
                job.cancel.store(true, Ordering::Relaxed);
            }
            keep
        });
        self.over_budget.retain(|key| asked.contains(key));
    }

    /// Start the jobs of the boxes on screen in their order, while fewer than `MAX_LOOPS` loops
    /// play or decode. A box in a dimmed pane starts no job. The jobs wait until no still decodes (`stills_idle`), so a loop never
    /// takes a worker from a still.
    pub(super) fn start_jobs(&mut self, tx: &mpsc::UnboundedSender<Msg>, stills_idle: bool) {
        let Some(motion) = self.motion.clone() else {
            return;
        };
        if !stills_idle {
            return;
        }
        for ask in self.asks.clone() {
            if self.cells.len() + self.running.len() >= MAX_LOOPS {
                return;
            }
            if ask.play && self.wants_job(&ask.key) {
                self.spawn(ask, &motion, tx.clone());
            }
        }
    }

    /// True for a box without a loop, a job or an earlier failure.
    fn wants_job(&self, key: &LoopKey) -> bool {
        !self.cells.contains_key(key)
            && !self.running.contains_key(key)
            && !self.failed.contains(&key.key)
            && !self.over_budget.contains(key)
    }

    /// Run the loop job of `ask` on the decode pool. The frames arrive as a `Msg`.
    fn spawn(&mut self, ask: LoopAsk, motion: &Motion, tx: mpsc::UnboundedSender<Msg>) {
        self.jobs += 1;
        let number = self.jobs;
        let cancel = Arc::new(AtomicBool::new(false));
        self.running.insert(
            ask.key.clone(),
            Job {
                number,
                cancel: Arc::clone(&cancel),
            },
        );
        let (decoder, motion) = (self.decoder, motion.clone());
        spawn_job(ThumbPhase::Sharp, move || {
            let outcome = decode_caught(|| Some(loop_job(decoder, &motion, &ask, &cancel)))
                .unwrap_or(LoopOutcome::Failed);
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the event loop drops the receiver only when the TUI quits, and then nobody reads the message"
            )]
            let _ = tx.send(Msg::LoopReady(LoopResult {
                key: ask.key,
                number,
                outcome,
            }));
        });
    }

    /// Keep the frames of a job that still runs, while its box is on screen.
    pub(super) fn ready(&mut self, result: LoopResult) {
        let LoopResult {
            key,
            number,
            outcome,
        } = result;
        if self
            .running
            .get(&key)
            .is_none_or(|job| job.number != number)
        {
            return;
        }
        self.running.remove(&key);
        match outcome {
            LoopOutcome::Frames(frames, delays) if frames.len() >= 2 => {
                if self.asks.iter().any(|ask| ask.key == key) {
                    self.insert(key, frames, &delays);
                }
            }
            LoopOutcome::Frames(..) | LoopOutcome::Failed => {
                self.failed.insert(key.key);
            }
            LoopOutcome::Cancelled => {}
        }
    }

    /// A loop of `frames` under a free run of ids. The ids skip the loops that play and the
    /// ones that wait for their delete.
    fn insert(&mut self, key: LoopKey, frames: Vec<GridPicture>, delays: &[Duration]) {
        let count = u32::try_from(CellLoop::id_count(false, frames.len())).unwrap_or(u32::MAX);
        let (cells, stale) = (&self.cells, &self.stale);
        let first_id = self.ids.allocate(count, |run| {
            cells
                .values()
                .flat_map(|cell| &cell.ids)
                .chain(stale)
                .any(|id| run.contains(id))
        });
        let cell = CellLoop::new(frames, delays, first_id, false);
        if let Some(old) = self.cells.insert(key, cell) {
            self.stale.extend(old.ids);
        }
    }

    /// Sends the frames of the loops on screen that the terminal does not store, in the order of
    /// the screen, within the byte cap of the pass. `kept` is the bytes of the stills on screen.
    /// A loop above the budget of the terminal goes, and its box keeps the still. The stills
    /// that the last pass held back go first. A dimmed pane sends no frames.
    pub(super) fn send_frames<W: io::Write + ?Sized>(
        &mut self,
        update: &mut Update<'_, W>,
        (screen, backend): (&mut Screen, KittyBackend),
        placements: &mut Placements,
        mut kept: usize,
    ) -> io::Result<()> {
        let stills_wait = !screen.waiting().is_empty();
        for ask in &self.asks {
            let Some(cell) = self.cells.get(&ask.key) else {
                continue;
            };
            for &id in &cell.ids {
                placements.keep(id);
            }
            if cell.ids.iter().all(|&id| screen.stores(id)) {
                kept = kept.saturating_add(cell.bytes());
                continue;
            }
            if !ask.play || stills_wait || update.pixel_bytes() >= EMIT_PASS_BYTES {
                continue;
            }
            let bytes = cell.bytes();
            if kept.saturating_add(bytes) > screen.budget() {
                self.over_budget.insert(ask.key.clone());
                continue;
            }
            transmit_loop_to(backend, screen, update, cell)?;
            update.add_pixel_bytes(bytes);
            kept = kept.saturating_add(bytes);
        }
        let over: Vec<LoopKey> = self.over_budget.iter().cloned().collect();
        for key in over {
            if let Some(cell) = self.cells.remove(&key) {
                self.stale.extend(cell.ids);
            }
        }
        Ok(())
    }

    /// The frame ids that the next flush deletes.
    pub(super) fn take_stale(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.stale)
    }

    /// The pixels of the loop frame `id`, for a new transfer after a focus gain.
    pub(super) fn pixels_of(&self, id: u32) -> Option<Pixels<'_>> {
        self.cells.values().find_map(|cell| {
            let index = cell.ids.iter().position(|&frame| frame == id)?;
            cell.frames.get(index).map(|frame| (&frame.image).into())
        })
    }

    /// Whether a loop on screen needs a draw at `now`: its first frame waits, or its next frame
    /// is due.
    pub(super) fn waiting(&self, now: Instant) -> bool {
        let tick = self.clock.tick_at(now);
        self.asks
            .iter()
            .filter(|ask| ask.play)
            .filter_map(|ask| self.cells.get(&ask.key))
            .any(|cell| cell.placed != Some(cell.id_at(tick)))
    }

    /// The file of `key` changed: its loops go, and it can loop again.
    pub(super) fn forget(&mut self, key: &str) {
        self.failed.remove(key);
        let stale = &mut self.stale;
        self.cells.retain(|loop_key, cell| {
            let keep = loop_key.key != key;
            if !keep {
                stale.extend_from_slice(&cell.ids);
            }
            keep
        });
        self.running.retain(|loop_key, job| {
            let keep = loop_key.key != key;
            if !keep {
                job.cancel.store(true, Ordering::Relaxed);
            }
            keep
        });
    }

    /// The keys of the loops that show a frame now, for the tests.
    #[cfg(test)]
    pub(super) fn playing(&self) -> Vec<&str> {
        let mut keys: Vec<&str> = self
            .cells
            .iter()
            .filter(|(_, cell)| cell.placed.is_some())
            .map(|(key, _)| key.key.as_str())
            .collect();
        keys.sort_unstable();
        keys
    }

    /// The keys of the loops that the cache holds, for the tests.
    #[cfg(test)]
    pub(super) fn held(&self) -> Vec<&str> {
        let mut keys: Vec<&str> = self.cells.keys().map(|key| key.key.as_str()).collect();
        keys.sort_unstable();
        keys
    }

    /// The keys of the loop jobs that run, for the tests.
    #[cfg(test)]
    pub(super) fn decoding(&self) -> Vec<&str> {
        let mut keys: Vec<&str> = self.running.keys().map(|key| key.key.as_str()).collect();
        keys.sort_unstable();
        keys
    }

    /// The frame ids of the loop of `key`, for the tests.
    #[cfg(test)]
    pub(super) fn ids_of(&self, key: &str) -> Vec<u32> {
        self.cells
            .iter()
            .filter(|(loop_key, _)| loop_key.key == key)
            .flat_map(|(_, cell)| cell.ids.clone())
            .collect()
    }
}

/// A quit during a loop decode ends the ffmpeg runs within their poll time.
impl Drop for Loops {
    fn drop(&mut self) {
        self.running
            .values()
            .for_each(|job| job.cancel.store(true, Ordering::Relaxed));
    }
}

/// The frames of `ask` in the shape of its box: from the loop file, or from a decode that
/// writes the loop file. A sticker renders without ffmpeg.
fn loop_job(
    decoder: LoopDecoder,
    motion: &Motion,
    ask: &LoopAsk,
    cancel: &AtomicBool,
) -> LoopOutcome {
    if ask.source == Source::Animation && !is_animated(&ask.path) {
        return LoopOutcome::Failed;
    }
    let decode = || match ask.source {
        Source::Lottie => sticker_loop(&ask.path, LOOP_TARGET, cancel),
        Source::Video | Source::Animation => decoder(motion, &ask.path, cancel),
    };
    let frames = match loop_frames(motion, &ask.path, decode) {
        Ok(frames) => frames,
        Err(error) if error.kind() == io::ErrorKind::Interrupted => return LoopOutcome::Cancelled,
        Err(error) => {
            tracing::debug!(%error, "A loop decode failed. The box keeps its still.");
            return LoopOutcome::Failed;
        }
    };
    let pictures = frames
        .frames
        .into_iter()
        .map(|frame| shaped(frame, &ask.key, ask.cells))
        .collect();
    LoopOutcome::Frames(pictures, frames.delays)
}

/// The loop of `path` from the loop file, else from `decode`, which fills the loop file.
fn loop_frames(
    motion: &Motion,
    path: &Path,
    decode: impl FnOnce() -> io::Result<LoopFrames>,
) -> io::Result<LoopFrames> {
    if let Some(frames) = try_load_loop(&motion.cache_dir, path, LOOP_TARGET) {
        return Ok(frames);
    }
    let frames = decode()?;
    if let Err(error) = try_save_loop(&motion.cache_dir, path, LOOP_TARGET, &frames) {
        tracing::debug!(%error, "A loop file was not written. The next visit decodes again.");
    }
    Ok(frames)
}

/// A loop frame in the shape of the still copy of its box. A tile keeps the size of its box, so
/// its inset matches the still. A message picture shrinks its box to the pixels of the frame:
/// the terminal scales the frame into the same cells, and a loop of 48 frames stays small.
fn shaped(frame: RgbaImage, key: &LoopKey, cells: Rect) -> GridPicture {
    let size = match key.kind {
        Kind::Tile => key.size,
        _ => shrunk_to(key.size, frame.dimensions()),
    };
    let copy = copies::boxed(&DynamicImage::ImageRgba8(frame), size, key.kind);
    GridPicture {
        image: copy.to_rgba8(),
        cells: (cells.width, cells.height),
    }
}

/// `size` scaled down until `frame` fits it without a scale on its longer side, never up.
fn shrunk_to(size: (u32, u32), frame: (u32, u32)) -> (u32, u32) {
    let (width, height) = (u64::from(size.0.max(1)), u64::from(size.1.max(1)));
    let (frame_width, frame_height) = (u64::from(frame.0), u64::from(frame.1));
    // The side of the frame that meets the box first sets the scale.
    let (part, whole) = if frame_width * height >= frame_height * width {
        (frame_width, width)
    } else {
        (frame_height, height)
    };
    if part >= whole {
        return size;
    }
    let side = |side: u64| {
        u32::try_from(side * part / whole)
            .unwrap_or(u32::MAX)
            .max(1)
    };
    (side(width), side(height))
}
