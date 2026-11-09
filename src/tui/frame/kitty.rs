//! The picture engine: the Kitty graphics commands of each frame. Each picture goes to the
//! terminal one time (`a=t`, with an id) and then gets a direct placement on its cells (`a=p`
//! with `c=` and `r=`). One picture can show in several places in one frame, and each place has
//! its own placement id. The engine uses no Unicode placeholders, because a terminal
//! multiplexer can turn them into placements of its own and lose them after some scrolling.
//!
//! A clear of the screen (`ESC [ 2 J`) deletes the visible placements and then every picture
//! without a placement. ratatui clears the screen when the size changes, so after a resize to
//! a new size the engine sends every picture again.
//!
//! The terminal keeps each sent picture until a delete. Above `TERMINAL_BUDGET`, the engine
//! deletes the oldest pictures that are not on screen. Each write of the engine is one
//! synchronized update. The engine writes after ratatui wrote the cells of the frame, never
//! between them.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    io::{self, Write},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ratatui::layout::Rect;

/// The pixel bytes that the terminal stores for the engine at most. A terminal evicts pictures
/// that have no placement at 320 MB without a notice, and a terminal multiplexer can store each
/// picture a second time. So the engine stays well under half of that and deletes the oldest
/// pictures off screen itself: then it knows what to send again. The count is 4 bytes per pixel,
/// also for a picture that goes out as RGB, so it is an upper limit.
pub(crate) const TERMINAL_BUDGET: usize = 128 * 1024 * 1024;

/// The z index of a picture under its cells. Below -1073741824, the terminal draws it under the
/// cell backgrounds too, so a cell with a ground color stays readable on top of it.
const UNDER_CELLS: i64 = -1_073_741_825;

/// The base64 bytes of one transmit chunk, as the protocol allows.
const CHUNK: usize = 4096;

/// The start and the end of a synchronized update: the terminal shows the bytes between them
/// in one step. The app can put one update around the cells of a frame and the write of the
/// engine. The mode is not a counter, so the end of the engine ends that update after the
/// pictures, and a second end does nothing.
pub(crate) const BEGIN_SYNC: &[u8] = b"\x1b[?2026h";
pub(crate) const END_SYNC: &[u8] = b"\x1b[?2026l";

/// The pixels of one picture: 24-bit RGB, or 32-bit RGBA when `alpha` is `true`.
pub(crate) struct Pixels<'a> {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) data: &'a [u8],
    pub(crate) alpha: bool,
}

/// The places of the pictures in the frame that the app draws now, by picture id.
#[derive(Debug, Default)]
pub(crate) struct Placements {
    cells: Vec<(u32, Rect)>,
    /// The pictures that sit under the text and the cell backgrounds (`UNDER_CELLS`), so text,
    /// lines and a colored ground on top stay readable.
    under: HashSet<u32>,
    /// An overlay covers the screen, so no picture shows in this frame.
    hidden: bool,
}

impl Placements {
    /// Puts the picture `id` on `cells` in this frame. A second call for the same picture adds
    /// a second place.
    pub(crate) fn place(&mut self, id: u32, cells: Rect) {
        if !self.hidden && !cells.is_empty() {
            self.cells.push((id, cells));
        }
    }

    /// Puts the picture `id` on `cells` under the text of the cells, as a ground for text.
    pub(crate) fn place_under(&mut self, id: u32, cells: Rect) {
        if !self.hidden && !cells.is_empty() {
            self.under.insert(id);
            self.cells.push((id, cells));
        }
    }

    /// An overlay covers the screen: this frame shows no picture. The terminal draws a picture
    /// above the text, so a `Clear` of the cells does not remove it.
    pub(crate) fn hide(&mut self) {
        self.cells.clear();
        self.under.clear();
        self.hidden = true;
    }

    /// The places of this frame, in the order of `place`.
    #[cfg(test)]
    pub(crate) fn cells(&self) -> &[(u32, Rect)] {
        &self.cells
    }

    /// The places by picture id and placement id, sorted, so the same frame gives the same
    /// bytes. The n-th place of a picture gets the placement id n.
    fn numbered(&self) -> Vec<((u32, u32), Rect)> {
        let mut counts: HashMap<u32, u32> = HashMap::new();
        let mut numbered: Vec<((u32, u32), Rect)> = self
            .cells
            .iter()
            .map(|&(id, cells)| {
                let count = counts.entry(id).or_insert(0);
                *count += 1;
                ((id, *count), cells)
            })
            .collect();
        numbered.sort_unstable_by_key(|(key, _)| *key);
        numbered
    }
}

/// One picture that the terminal stores.
#[derive(Clone, Copy, Debug)]
struct Stored {
    /// The pixel bytes, 4 per pixel.
    bytes: usize,
    /// The update that placed the picture last.
    used: u64,
}

/// What the terminal holds: the sent pictures and the cells of their placements. A new `a=p`
/// with the same picture id and placement id moves a placement.
#[derive(Debug)]
pub(crate) struct Screen {
    stored: HashMap<u32, Stored>,
    /// The pictures that the terminal can still store after a clear: a terminal that kept them
    /// through the clear still needs their delete. They count for no budget.
    maybe_stored: HashSet<u32>,
    /// The stored pictures whose pixels go out again at their next placement: after a focus
    /// gain, the terminal or a multiplexer can have dropped them. They still count for the
    /// budget.
    resend: HashSet<u32>,
    /// The sum of the bytes in `stored`.
    stored_bytes: usize,
    /// The cells by picture id and placement id.
    placed: HashMap<(u32, u32), Rect>,
    /// The size after the last resize. A resize to the same size clears nothing.
    size: Option<(u16, u16)>,
    /// The count of the updates, for the age of a stored picture.
    updates: u64,
    budget: usize,
}

impl Default for Screen {
    fn default() -> Self {
        Self::with_budget(TERMINAL_BUDGET)
    }
}

impl Screen {
    /// A screen that keeps at most `budget` pixel bytes in the terminal. A test sets a small
    /// budget.
    pub(crate) fn with_budget(budget: usize) -> Self {
        Self {
            stored: HashMap::new(),
            maybe_stored: HashSet::new(),
            resend: HashSet::new(),
            stored_bytes: 0,
            placed: HashMap::new(),
            size: None,
            updates: 0,
            budget,
        }
    }

    /// Sends the frame: deleted pictures, removed placements, new pictures, every placement of
    /// the frame (also an unchanged one) and the deletes of the budget. `pixels` gives the data of a
    /// picture that the terminal does not have. A picture without data gets no placement.
    /// `frame` is empty after the call.
    pub(crate) fn update<'a>(
        &mut self,
        out: &mut impl Write,
        frame: &mut Placements,
        deleted: &[u32],
        mut pixels: impl FnMut(u32) -> Option<Pixels<'a>>,
    ) -> io::Result<()> {
        let frame = std::mem::take(frame);
        let wanted = frame.numbered();
        self.updates += 1;
        let mut bytes = Vec::new();
        for &id in deleted {
            let stored = self.forget(id);
            let maybe_stored = self.maybe_stored.remove(&id);
            if stored || maybe_stored {
                delete_picture(&mut bytes, id);
            }
        }
        let mut gone: Vec<(u32, u32)> = self
            .placed
            .keys()
            .filter(|key| !wanted.iter().any(|(wanted, _)| wanted == *key))
            .copied()
            .collect();
        gone.sort_unstable();
        for key in gone {
            delete_placement(&mut bytes, key);
            self.placed.remove(&key);
        }
        for &(key, cells) in &wanted {
            if !self.send(&mut bytes, key.0, &mut pixels) {
                continue;
            }
            // Each frame places every picture again: a placement is a few bytes, and a terminal
            // or a multiplexer that dropped one gets it back in the next frame.
            place(&mut bytes, key, cells, frame.under.contains(&key.0));
            self.placed.insert(key, cells);
        }
        self.trim(&mut bytes);
        write_update(out, &bytes)
    }

    /// A resize to a new size clears the screen, and the clear deletes every picture. The next
    /// update sends and places every picture again.
    pub(crate) fn resized(&mut self, columns: u16, rows: u16) {
        if self.size.replace((columns, rows)) != Some((columns, rows)) {
            self.cleared();
        }
    }

    /// The app cleared the screen, for example after a program ran in the terminal. The next
    /// update sends and places every picture again.
    /// The terminal can still hold the pictures, so their ids move to `maybe_stored`, and a later
    /// delete still reaches them.
    pub(crate) fn cleared(&mut self) {
        self.maybe_stored
            .extend(self.stored.drain().map(|(id, _)| id));
        self.resend.clear();
        self.stored_bytes = 0;
        self.placed.clear();
    }

    /// The terminal has the focus again. A terminal or a multiplexer can drop pictures while
    /// another app has the focus, so each picture sends its pixels again at its next placement.
    /// Nothing cleared the screen: the pictures still count for the budget, and a placement that
    /// the next frame does not use still gets its delete.
    pub(crate) fn focus_gained(&mut self) {
        self.resend.extend(self.stored.keys());
    }

    /// Deletes every stored picture, so the terminal frees its memory when the app quits.
    pub(crate) fn delete_all(&mut self, out: &mut impl Write) -> io::Result<()> {
        let mut ids: Vec<u32> = self
            .stored
            .keys()
            .chain(&self.maybe_stored)
            .copied()
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let mut bytes = Vec::new();
        for id in ids {
            delete_picture(&mut bytes, id);
        }
        self.cleared();
        self.maybe_stored.clear();
        write_update(out, &bytes)
    }

    /// The pixel bytes that the terminal stores now.
    #[cfg(test)]
    pub(crate) fn stored_bytes(&self) -> usize {
        self.stored_bytes
    }

    /// Makes sure that the terminal has the picture `id`, and marks it as used in this update.
    /// Returns `false` for a picture without data.
    fn send<'a>(
        &mut self,
        bytes: &mut Vec<u8>,
        id: u32,
        pixels: &mut impl FnMut(u32) -> Option<Pixels<'a>>,
    ) -> bool {
        if !self.stored.contains_key(&id) || self.resend.contains(&id) {
            let Some(picture) = pixels(id) else {
                return false;
            };
            transmit(bytes, id, &picture);
            self.maybe_stored.remove(&id);
            self.resend.remove(&id);
            let size = stored_size(&picture);
            self.stored_bytes += size;
            let old = self.stored.insert(
                id,
                Stored {
                    bytes: size,
                    used: 0,
                },
            );
            // A send with the same id replaces the pixels in the terminal.
            if let Some(old) = old {
                self.stored_bytes = self.stored_bytes.saturating_sub(old.bytes);
            }
        }
        if let Some(stored) = self.stored.get_mut(&id) {
            stored.used = self.updates;
        }
        true
    }

    /// Deletes the oldest pictures that this update did not place, until the stored bytes fit
    /// the budget.
    fn trim(&mut self, bytes: &mut Vec<u8>) {
        if self.stored_bytes <= self.budget {
            return;
        }
        let mut old: Vec<(u64, u32)> = self
            .stored
            .iter()
            .filter(|(_, stored)| stored.used < self.updates)
            .map(|(id, stored)| (stored.used, *id))
            .collect();
        old.sort_unstable();
        for (_, id) in old {
            if self.stored_bytes <= self.budget {
                break;
            }
            self.forget(id);
            delete_picture(bytes, id);
        }
    }

    /// Removes the picture `id` and its placements from the record. Returns `false` when the
    /// terminal did not store it.
    fn forget(&mut self, id: u32) -> bool {
        self.placed.retain(|(placed, _), _| *placed != id);
        self.resend.remove(&id);
        let Some(stored) = self.stored.remove(&id) else {
            return false;
        };
        self.stored_bytes = self.stored_bytes.saturating_sub(stored.bytes);
        true
    }
}

/// Writes `bytes` as one synchronized update. The cursor goes back to where ratatui left it.
fn write_update(out: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    out.write_all(BEGIN_SYNC)?;
    out.write_all(b"\x1b7")?;
    out.write_all(bytes)?;
    out.write_all(b"\x1b8")?;
    out.write_all(END_SYNC)?;
    out.flush()
}

/// The bytes that the terminal stores for `picture`: 4 per pixel.
fn stored_size(picture: &Pixels<'_>) -> usize {
    let pixels = u64::from(picture.width) * u64::from(picture.height) * 4;
    usize::try_from(pixels).unwrap_or(usize::MAX)
}

/// `a=t`: the pixels in base64 chunks, stored under `id`, without a placement. A picture with
/// transparent pixels goes out as RGBA (`f=32`). Every other picture goes out as RGB (`f=24`),
/// because RGB is a quarter smaller.
fn transmit(bytes: &mut Vec<u8>, id: u32, picture: &Pixels<'_>) {
    let Pixels { width, height, .. } = *picture;
    let (format, data) = if !picture.alpha {
        (24, Cow::Borrowed(picture.data))
    } else if is_opaque(picture.data) {
        (24, Cow::Owned(without_alpha(picture.data)))
    } else {
        (32, Cow::Borrowed(picture.data))
    };
    let data = STANDARD.encode(data);
    let chunks: Vec<&[u8]> = data.as_bytes().chunks(CHUNK).collect();
    let last = chunks.len().saturating_sub(1);
    for (index, chunk) in chunks.iter().enumerate() {
        let more = u8::from(index < last);
        if index == 0 {
            bytes.extend_from_slice(
                format!("\x1b_Ga=t,f={format},t=d,s={width},v={height},i={id},q=2,m={more};")
                    .as_bytes(),
            );
        } else {
            // Some terminals take `q` from the last chunk, so each chunk repeats it. Else an
            // `OK` answer can arrive on stdin as keys.
            bytes.extend_from_slice(format!("\x1b_Gq=2,m={more};").as_bytes());
        }
        bytes.extend_from_slice(chunk);
        bytes.extend_from_slice(b"\x1b\\");
    }
}

/// Whether each pixel of the RGBA `data` has the full alpha.
fn is_opaque(data: &[u8]) -> bool {
    data.as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| pixel[3] == u8::MAX)
}

/// The RGB bytes of the RGBA `data`.
fn without_alpha(data: &[u8]) -> Vec<u8> {
    data.as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| pixel.iter().take(3).copied())
        .collect()
}

/// `a=p`: the picture fills these cells. `C=1` keeps the cursor where it is. A picture `under`
/// the text gets `UNDER_CELLS`: the terminal draws it below the text and the cell backgrounds.
fn place(bytes: &mut Vec<u8>, (id, placement): (u32, u32), cells: Rect, under: bool) {
    let (row, column) = (cells.y + 1, cells.x + 1);
    let (columns, rows) = (cells.width, cells.height);
    let z = if under {
        format!(",z={UNDER_CELLS}")
    } else {
        String::new()
    };
    bytes.extend_from_slice(
        format!(
            "\x1b[{row};{column}H\x1b_Ga=p,i={id},p={placement},c={columns},r={rows},C=1{z},q=2\x1b\\"
        )
        .as_bytes(),
    );
}

/// `d=i`: the placement goes, and the picture stays in the terminal for a later placement.
fn delete_placement(bytes: &mut Vec<u8>, (id, placement): (u32, u32)) {
    bytes.extend_from_slice(format!("\x1b_Ga=d,d=i,i={id},p={placement},q=2\x1b\\").as_bytes());
}

/// `d=I`: the picture and its placements go, so the store of the terminal stays small.
fn delete_picture(bytes: &mut Vec<u8>, id: u32) {
    bytes.extend_from_slice(format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\").as_bytes());
}
