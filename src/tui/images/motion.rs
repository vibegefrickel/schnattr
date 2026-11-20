//! The pictures of the timeline beyond the image files: the first frame of a video, the first
//! frame of a TGS sticker, an SVG and the first page of a PDF. Also the file whose frames loop in
//! the box of an attachment.

use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use image::DynamicImage;
use tuilibr::pictures::motion::{
    Tools,
    animation::has_animation_extension,
    first_frame::first_frame_of,
    loop_frames::LoopFrames,
    lottie::{lottie_loop, lottie_still},
};

use super::MAX_DECODE_PX;
use crate::model::Attachment;

/// The type of a PDF. The timeline shows its first page. The gallery does not take it.
const PDF_MIME: &str = "application/pdf";

/// The type of an animated Telegram sticker: Lottie JSON in gzip.
const TGS_MIME: &str = "application/x-tgsticker";

/// The extension of the cached file of an animated Telegram sticker.
const TGS_EXTENSION: &str = "tgs";

/// The largest TGS file that the cache reads. Telegram allows 64 KiB of gzip.
const MAX_STICKER_BYTES: u64 = 1 << 20;

/// The programs of the video stills and of the video loops, and the folder of the loop files.
#[derive(Clone, Debug)]
pub(crate) struct Motion {
    /// `ffmpeg` and `ffprobe`. Without them, a video stays a card, and only a sticker loops.
    pub tools: Option<Tools>,
    pub cache_dir: PathBuf,
}

impl Motion {
    /// The programs next to `ffmpeg`, or on the PATH. Without `ffmpeg` or `ffprobe`, a video
    /// stays a card and only the TGS stickers loop.
    pub(crate) fn find(ffmpeg: Option<PathBuf>, cache_dir: PathBuf) -> Self {
        Self {
            tools: ffmpeg.and_then(tools_beside),
            cache_dir,
        }
    }
}

/// `ffmpeg` and the `ffprobe` next to it, or on the PATH.
fn tools_beside(ffmpeg: PathBuf) -> Option<Tools> {
    let beside = ffmpeg.with_file_name("ffprobe");
    let ffprobe = if beside.is_file() {
        beside
    } else {
        crate::macos::binary_on_path("ffprobe", std::env::var_os("PATH").as_deref())?
    };
    Some(Tools { ffmpeg, ffprobe })
}

/// How the cache makes the still of an attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Route {
    /// The picture module decodes the file: an image, and an SVG or a PDF through `sips`.
    Picture,
    /// ffmpeg gives the first frame of the video.
    Video,
    /// The Lottie renderer gives the first frame of the TGS sticker, without ffmpeg.
    Lottie,
}

impl Route {
    /// Whether only the card of the attachment on screen starts the decode of its still, never
    /// the layout (rule 9 of the motion module of tuilibr).
    pub(super) const fn waits_for_card(self) -> bool {
        matches!(self, Self::Video | Self::Lottie)
    }
}

/// The route of the still of `att`. `None` for a file without a still.
pub(super) fn route_of(att: &Attachment) -> Option<Route> {
    let essence = att.mime.split(';').next().unwrap_or_default().trim();
    if att.is_video() {
        Some(Route::Video)
    } else if essence.eq_ignore_ascii_case(TGS_MIME) || has_tgs_extension(att) {
        Some(Route::Lottie)
    } else if essence.starts_with("image/") || essence.eq_ignore_ascii_case(PDF_MIME) {
        Some(Route::Picture)
    } else {
        None
    }
}

/// Whether the cached file of `att` has the extension of a TGS sticker.
fn has_tgs_extension(att: &Attachment) -> bool {
    att.local_path
        .as_ref()
        .and_then(|path| path.extension())
        .is_some_and(|extension| extension.eq_ignore_ascii_case(TGS_EXTENSION))
}

/// Whether the timeline shows `att` as a picture. An image keeps its tile also before its
/// download. An SVG, a PDF, a sticker and a video need the file, and a video needs `videos`
/// (ffmpeg).
pub(super) fn is_picture(att: &Attachment, videos: bool) -> bool {
    match route_of(att) {
        Some(Route::Picture) => att.is_image() || att.local_path.is_some(),
        Some(Route::Video) => videos && att.local_path.is_some(),
        Some(Route::Lottie) => att.local_path.is_some(),
        None => false,
    }
}

/// What kind of file loops in a box, so the loop job picks its decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Source {
    /// A video or the motion of a Live Photo, through ffmpeg.
    Video,
    /// An image with the extension of an animation. The loop job reads its header first.
    Animation,
    /// A TGS sticker, through the Lottie renderer, without ffmpeg.
    Lottie,
}

/// The file whose frames loop in the box of `att`, and its kind. A Live Photo loops its motion,
/// a video and a sticker loop themselves, and an image loops when its file has the extension of
/// an animation.
pub(super) fn loop_source(att: &Attachment) -> Option<(PathBuf, Source)> {
    if let Some(motion) = att.motion.as_ref().filter(|path| path.is_file()) {
        return Some((motion.clone(), Source::Video));
    }
    let path = att.local_path.as_ref()?;
    match route_of(att)? {
        Route::Video => Some((path.clone(), Source::Video)),
        Route::Lottie => Some((path.clone(), Source::Lottie)),
        Route::Picture => has_animation_extension(path).then(|| (path.clone(), Source::Animation)),
    }
}

/// Turns a video file into its still (`video_still`, and in tests a fake decoder).
pub(super) type VideoDecoder = fn(&Motion, &Path) -> Option<DynamicImage>;

/// The first frame of the video `path`, fitted into `MAX_DECODE_PX`, as RGB, because a video
/// frame is opaque.
pub(super) fn video_still(motion: &Motion, path: &Path) -> Option<DynamicImage> {
    let tools = motion.tools.as_ref()?;
    let edge = (MAX_DECODE_PX, MAX_DECODE_PX);
    match first_frame_of(tools, path, edge, &motion.cache_dir) {
        Ok(frame) => Some(DynamicImage::ImageRgb8(
            DynamicImage::ImageRgba8(frame).into_rgb8(),
        )),
        Err(error) => {
            tracing::debug!(%error, "A video gave no first frame. It shows as a card.");
            None
        }
    }
}

/// The first frame of the TGS sticker `path`, fitted into `MAX_DECODE_PX`, with its alpha.
pub(super) fn sticker_still(path: &Path) -> Option<DynamicImage> {
    let edge = (MAX_DECODE_PX, MAX_DECODE_PX);
    match sticker_bytes(path).and_then(|data| lottie_still(&data, edge)) {
        Ok(frame) => Some(DynamicImage::ImageRgba8(frame)),
        Err(error) => {
            tracing::debug!(%error, "A sticker gave no first frame. It shows as a card.");
            None
        }
    }
}

/// The loop of the TGS sticker `path` for a box of `target` pixels. `Interrupted` when `cancel`
/// turns true.
pub(super) fn sticker_loop(
    path: &Path,
    target: (u32, u32),
    cancel: &AtomicBool,
) -> io::Result<LoopFrames> {
    lottie_loop(&sticker_bytes(path)?, target, cancel)
}

/// The bytes of the TGS file `path`. A file above `MAX_STICKER_BYTES` is no sticker.
fn sticker_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_STICKER_BYTES + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 > MAX_STICKER_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the sticker file is too large",
        ));
    }
    Ok(data)
}
