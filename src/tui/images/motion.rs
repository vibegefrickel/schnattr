//! The pictures of the timeline beyond the image files: the first frame of a video, an SVG and
//! the first page of a PDF. Also the file whose frames loop in the box of an attachment.

use std::path::{Path, PathBuf};

use image::DynamicImage;
use tuilibr::pictures::motion::{
    Tools, animation::has_animation_extension, first_frame::first_frame_of,
};

use super::MAX_DECODE_PX;
use crate::model::Attachment;

/// The type of a PDF. The timeline shows its first page. The gallery does not take it.
const PDF_MIME: &str = "application/pdf";

/// The programs of the video stills and of the loops, and the folder of the loop files.
#[derive(Clone, Debug)]
pub struct Motion {
    pub tools: Tools,
    pub cache_dir: PathBuf,
}

impl Motion {
    /// The programs next to `ffmpeg`, or on the PATH. Without `ffmpeg` or `ffprobe`, a video
    /// stays a card and nothing loops.
    pub fn find(ffmpeg: Option<PathBuf>, cache_dir: PathBuf) -> Option<Self> {
        let ffmpeg = ffmpeg?;
        let beside = ffmpeg.with_file_name("ffprobe");
        let ffprobe = if beside.is_file() {
            beside
        } else {
            crate::macos::binary_on_path("ffprobe", std::env::var("PATH").ok())?
        };
        Some(Self {
            tools: Tools { ffmpeg, ffprobe },
            cache_dir,
        })
    }
}

/// How the cache makes the still of an attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Route {
    /// The picture module decodes the file: an image, and an SVG or a PDF through `sips`.
    Picture,
    /// ffmpeg gives the first frame of the video.
    Video,
}

/// The route of the still of `att`. `None` for a file without a still.
pub(super) fn route_of(att: &Attachment) -> Option<Route> {
    let essence = att.mime.split(';').next().unwrap_or_default().trim();
    if att.is_video() {
        Some(Route::Video)
    } else if essence.starts_with("image/") || essence.eq_ignore_ascii_case(PDF_MIME) {
        Some(Route::Picture)
    } else {
        None
    }
}

/// Whether the timeline shows `att` as a picture. An image keeps its tile also before its
/// download. An SVG, a PDF and a video need the file, and a video needs `videos` (ffmpeg).
pub(super) fn is_picture(att: &Attachment, videos: bool) -> bool {
    match route_of(att) {
        Some(Route::Picture) => att.is_image() || att.local_path.is_some(),
        Some(Route::Video) => videos && att.local_path.is_some(),
        None => false,
    }
}

/// The file whose frames loop in the box of `att`, and whether that file is a video. A Live
/// Photo loops its motion, a video loops itself, and an image loops when its file has the
/// extension of an animation. The loop job reads the header of such an image.
pub(super) fn loop_source(att: &Attachment) -> Option<(PathBuf, bool)> {
    if let Some(motion) = att.motion.as_ref().filter(|path| path.is_file()) {
        return Some((motion.clone(), true));
    }
    let path = att.local_path.as_ref()?;
    match route_of(att)? {
        Route::Video => Some((path.clone(), true)),
        Route::Picture => has_animation_extension(path).then(|| (path.clone(), false)),
    }
}

/// Turns a video file into its still (`video_still`, and in tests a fake decoder).
pub(super) type VideoDecoder = fn(&Motion, &Path) -> Option<DynamicImage>;

/// The first frame of the video `path`, fitted into `MAX_DECODE_PX`, as RGB, because a video
/// frame is opaque.
pub(super) fn video_still(motion: &Motion, path: &Path) -> Option<DynamicImage> {
    let edge = (MAX_DECODE_PX, MAX_DECODE_PX);
    match first_frame_of(&motion.tools, path, edge, &motion.cache_dir) {
        Ok(frame) => Some(DynamicImage::ImageRgb8(
            DynamicImage::ImageRgba8(frame).into_rgb8(),
        )),
        Err(error) => {
            tracing::debug!(%error, "A video gave no first frame. It shows as a card.");
            None
        }
    }
}
