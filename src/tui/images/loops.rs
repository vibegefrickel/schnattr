//! The loops of the videos, the animations and the TGS stickers in the timeline: the boxes on
//! screen for the shared loop player of tuilibr, and the jobs on the decode pool.
//!
//! The player (`tuilibr::pictures::kitty::loops::player`) keeps the frames, the caps, the Kitty
//! ids and the clock. A loop plays only in a message picture or a tile on screen, and at most
//! `MAX_LOOPS` play or decode at a time. The still shows until the terminal holds every frame of
//! the loop. A loop leaves with its box: the next flush deletes its frames. The event loop wakes
//! at the next frame change of a loop (`ImageCache::loop_wake`).

use std::{collections::HashMap, io, path::Path, path::PathBuf, sync::atomic::AtomicBool};

use image::{DynamicImage, RgbaImage};
use ratatui::layout::Rect;
use tokio::sync::mpsc;
use tuilibr::pictures::{
    jobs::{
        pool::{ThumbPhase, spawn_job},
        thumbnail_cache::GridPicture,
    },
    kitty::{
        loops::player::{self, LoopLimits, LoopOutcome, LoopPlayer, LoopTicket, run_caught_with},
        screen::{Placements, Screen},
    },
    motion::{
        animation::is_animated,
        clock::LoopClock,
        loop_file::load_or_decode,
        loop_frames::{LoopFrames, loop_of},
    },
    shape::copies::{self, Kind},
};

use super::{
    MAX_DECODE_PX,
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
pub(crate) struct LoopKey {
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
pub(crate) type LoopResult = player::LoopResult<LoopKey>;

/// What the job of a box needs and the key does not hold.
#[derive(Clone)]
struct LoopAsk {
    path: PathBuf,
    /// The kind of the file. An image file loops only after its header shows an animation.
    source: Source,
    /// The cells of the box, for the cells of each frame.
    cells: Rect,
}

pub(super) struct Loops {
    /// The programs and the folder. Without a folder, nothing loops. Without the programs,
    /// only the stickers loop.
    pub(super) motion: Option<Motion>,
    /// `decode_loop`, and in tests a fake decoder.
    pub(super) decoder: LoopDecoder,
    /// The frames, the jobs, the caps, the Kitty ids and the clock of the loops.
    pub(super) player: LoopPlayer<LoopKey>,
    /// The clock of the player, so a test can pin the tick of a frame.
    #[cfg(test)]
    pub(super) clock: LoopClock,
    /// The file of each box of this frame that can loop.
    asks: HashMap<LoopKey, LoopAsk>,
    /// The boxes whose job started, in their order, for the tests.
    #[cfg(test)]
    started: Vec<LoopKey>,
}

impl Loops {
    pub(super) fn new() -> Self {
        let clock = LoopClock::starting_at(std::time::Instant::now());
        let limits = LoopLimits {
            max_jobs: MAX_LOOPS,
            max_loops: Some(MAX_LOOPS),
        };
        Self {
            motion: None,
            decoder: decode_loop,
            player: LoopPlayer::new(LOOP_IDS_START..u32::MAX, limits).with_clock(clock),
            #[cfg(test)]
            clock,
            asks: HashMap::new(),
            #[cfg(test)]
            started: Vec::new(),
        }
    }

    /// Start a frame at `now`: the boxes of the last frame go.
    pub(super) fn begin_frame(&mut self, now: std::time::Instant) {
        self.asks.clear();
        self.player.begin_frame(now);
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
        self.asks.entry(key.clone()).or_insert(LoopAsk {
            path,
            source,
            cells,
        });
        self.player.show(key.clone(), play);
        self.player
            .place(&key, screen, placements, |_| cells)
            .is_some()
    }

    /// Start the jobs of the boxes on screen in their order, within `MAX_LOOPS`. A box in a
    /// dimmed pane starts no job. The jobs wait until no still decodes (`stills_idle`), so a
    /// loop never takes a worker from a still.
    pub(super) fn start_jobs(&mut self, tx: &mpsc::UnboundedSender<Msg>, stills_idle: bool) {
        let Self {
            motion: Some(motion),
            decoder,
            player,
            asks,
            ..
        } = self
        else {
            return;
        };
        if !stills_idle {
            return;
        }
        #[cfg(test)]
        let started = &mut self.started;
        player.start_jobs(|ticket| {
            let Some(ask) = asks.get(&ticket.key) else {
                return false;
            };
            #[cfg(test)]
            started.push(ticket.key.clone());
            spawn(ticket, ask.clone(), (*decoder, motion.clone()), tx.clone());
            true
        });
    }

    /// The file of `key` changed: its loops go, and it can loop again.
    pub(super) fn forget(&mut self, key: &str) {
        self.player.forget_where(|loop_key| loop_key.key == key);
    }

    /// Start the frame of the tests at `tick`, after `begin_frame`.
    #[cfg(test)]
    pub(super) fn pin_tick(&mut self, tick: u64) {
        self.player.begin_frame(self.clock.instant_of(tick));
    }

    /// The keys of the boxes whose job started, in their order, for the tests.
    #[cfg(test)]
    pub(super) fn started(&self) -> Vec<&str> {
        self.started.iter().map(|key| key.key.as_str()).collect()
    }

    /// The keys of the boxes of this frame whose job runs now, for the tests.
    #[cfg(test)]
    pub(super) fn decoding(&self) -> Vec<&str> {
        let mut keys: Vec<&str> = self
            .asks
            .keys()
            .filter(|key| self.player.is_decoding(key))
            .map(|key| key.key.as_str())
            .collect();
        keys.sort_unstable();
        keys
    }

    /// The keys of the loops that show a frame now, for the tests.
    #[cfg(test)]
    pub(super) fn playing(&self) -> Vec<&str> {
        self.keys_where(|key| self.player.is_playing(key))
    }

    /// The keys of the loops that the player holds, for the tests.
    #[cfg(test)]
    pub(super) fn held(&self) -> Vec<&str> {
        self.keys_where(|key| !self.player.ids_of(key).is_empty())
    }

    /// The frame ids of the loop of `key`, for the tests.
    #[cfg(test)]
    pub(super) fn ids_of(&self, key: &str) -> Vec<u32> {
        let mut keys: Vec<&LoopKey> = self.started.iter().filter(|k| k.key == key).collect();
        keys.dedup();
        keys.into_iter()
            .flat_map(|key| self.player.ids_of(key).iter().copied())
            .collect()
    }

    /// The sorted keys of the started boxes where `keep` holds. Every loop had a job.
    #[cfg(test)]
    fn keys_where(&self, keep: impl Fn(&LoopKey) -> bool) -> Vec<&str> {
        let mut keys: Vec<&str> = self
            .started
            .iter()
            .filter(|key| keep(key))
            .map(|key| key.key.as_str())
            .collect();
        keys.sort_unstable();
        keys.dedup();
        keys
    }
}

/// Run the loop job of `ticket` on the decode pool. The frames arrive as a `Msg`.
fn spawn(
    ticket: LoopTicket<LoopKey>,
    ask: LoopAsk,
    (decoder, motion): (LoopDecoder, Motion),
    tx: mpsc::UnboundedSender<Msg>,
) {
    spawn_job(ThumbPhase::Sharp, move || {
        let outcome = run_caught_with(
            || loop_job(decoder, &motion, &ticket, &ask),
            |panic| tracing::warn!(panic, "A loop decode panicked. The loop counts as failed."),
        );
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the event loop drops the receiver only when the TUI quits, and then nobody reads the message"
        )]
        let _ = tx.send(Msg::LoopReady(ticket.finish(outcome)));
    });
}

/// The frames of `ask` in the shape of its box: from the loop file, or from a decode that
/// writes the loop file. A sticker renders without ffmpeg.
fn loop_job(
    decoder: LoopDecoder,
    motion: &Motion,
    ticket: &LoopTicket<LoopKey>,
    ask: &LoopAsk,
) -> LoopOutcome {
    if ask.source == Source::Animation && !is_animated(&ask.path) {
        return LoopOutcome::Failed;
    }
    let cancel = ticket.cancel();
    let decode = || match ask.source {
        Source::Lottie => sticker_loop(&ask.path, LOOP_TARGET, cancel),
        Source::Video | Source::Animation => decoder(motion, &ask.path, cancel),
    };
    let frames = load_or_decode(&motion.cache_dir, &ask.path, LOOP_TARGET, decode).map(
        |(frames, saved)| {
            if let Err(error) = saved {
                tracing::debug!(%error, "A loop file was not written. The next visit decodes again.");
            }
            frames
        },
    );
    if let Err(error) = &frames
        && error.kind() != io::ErrorKind::Interrupted
    {
        tracing::debug!(%error, "A loop decode failed. The box keeps its still.");
    }
    LoopOutcome::of(frames, |frame, _| shaped(frame, &ticket.key, ask.cells))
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
