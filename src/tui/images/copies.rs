//! The copies of a decoded picture for the boxes of cells that show it. The picture engine
//! places a copy 1:1 in its cells, without a scale, so each copy has the exact pixel size of its
//! box. A chat picture fills its box and gets rounded corners. A message picture keeps its
//! aspect and its hard corners, and transparent pixels fill the rest of its box. A tile of a
//! message fills its square box with the middle of the picture, with hard corners and a
//! transparent inset.

use image::{DynamicImage, RgbImage, RgbaImage, imageops::FilterType};

use super::corners::round_corners;

/// The factor for the alpha of each pixel of a dimmed list picture. The picture then blends
/// into the background of the terminal, in a dark and in a light theme.
pub(super) const DIMMED_ALPHA: f32 = 0.5;

/// The longest side of a message picture or a tile copy. The terminal scales a smaller copy into
/// its cells, so a large box on a dense screen sends far fewer bytes.
pub(super) const MESSAGE_MAX_PX: u32 = 1024;

/// The pixel size of the copy for a box of `size` pixels: a message picture or a tile at most
/// `MESSAGE_MAX_PX` on its longest side, with the shape of the box. A chat picture keeps the box
/// size, so its inset and its corners stay one screen pixel.
pub(super) fn capped((width, height): (u32, u32), kind: Kind) -> (u32, u32) {
    let longest = width.max(height);
    if matches!(kind, Kind::Chat) || longest <= MESSAGE_MAX_PX {
        return (width, height);
    }
    let scale = |side: u32| {
        u32::try_from(u64::from(side) * u64::from(MESSAGE_MAX_PX) / u64::from(longest))
            .unwrap_or(u32::MAX)
            .max(1)
    };
    (scale(width), scale(height))
}

/// The transparent pixels around a chat picture on each side, so two pictures in the list do not
/// touch.
const CHAT_INSET: u32 = 1;

/// The transparent pixels around a tile on each side. The tiles touch in their cells, so two
/// tiles have twice this space between them, across and down.
pub(super) const TILE_INSET: u32 = 2;

/// What a copy is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// The picture of a chat or its stand-in: it fills its box and has rounded corners.
    Chat,
    /// A picture of a message: it never grows and keeps its hard corners. An own message
    /// (`right`) puts it at the right edge of its box, so it sits flush right.
    Message { right: bool },
    /// A tile in the grid of a message with two or more pictures: the middle of the picture
    /// fills the box less `TILE_INSET`, with hard corners.
    Tile,
}

/// The pixels of a copy in the two formats of the engine, so the bytes always match the
/// width, the height and the format of the transmit.
pub(super) enum Bitmap {
    /// 3 bytes per pixel, sent as `f=24`.
    Rgb(RgbImage),
    /// 4 bytes per pixel. The engine sends it as `f=32` while a pixel is transparent.
    Rgba(RgbaImage),
}

impl Bitmap {
    /// `image` in one of the two formats: RGBA when it has an alpha channel, else RGB.
    pub(super) fn of(image: DynamicImage) -> Self {
        match image {
            DynamicImage::ImageRgb8(pixels) => Self::Rgb(pixels),
            DynamicImage::ImageRgba8(pixels) => Self::Rgba(pixels),
            other if other.color().has_alpha() => Self::Rgba(other.to_rgba8()),
            other => Self::Rgb(other.to_rgb8()),
        }
    }

    /// The width and the height in pixels.
    pub(super) fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Rgb(pixels) => pixels.dimensions(),
            Self::Rgba(pixels) => pixels.dimensions(),
        }
    }

    /// The raw bytes, row by row.
    pub(super) fn bytes(&self) -> &[u8] {
        match self {
            Self::Rgb(pixels) => pixels.as_raw(),
            Self::Rgba(pixels) => pixels.as_raw(),
        }
    }

    /// Whether the bytes have an alpha channel.
    pub(super) fn has_alpha(&self) -> bool {
        matches!(self, Self::Rgba(_))
    }

    /// A copy as RGBA, for the dim and for the tests.
    pub(super) fn to_rgba8(&self) -> RgbaImage {
        match self {
            Self::Rgb(pixels) => DynamicImage::ImageRgb8(pixels.clone()).to_rgba8(),
            Self::Rgba(pixels) => pixels.clone(),
        }
    }
}

/// One copy of a picture under its own Kitty id.
pub(super) struct BoxCopy {
    /// The pixel size of the box.
    pub(super) size: (u32, u32),
    /// One attachment can show as a picture and as a tile in boxes of one size.
    pub(super) kind: Kind,
    pub(super) dimmed: bool,
    pub(super) id: u32,
    pub(super) pixels: Bitmap,
    /// The frame that placed the copy last.
    pub(super) used: u64,
}

/// The copy of `source` for a box of `size` pixels. A chat picture gets the rounded corners and
/// a transparent inset (`chat_copy`). A message picture shrinks into the box with its aspect.
/// A tile is the middle of the picture in a transparent inset (`tile_copy`).
pub(super) fn boxed(source: &DynamicImage, size: (u32, u32), kind: Kind) -> Bitmap {
    Bitmap::of(match kind {
        Kind::Chat => chat_copy(source, size),
        Kind::Message { right } => padded(&fit(source, size), size, right),
        Kind::Tile => tile_copy(source, size),
    })
}

/// A chat picture: cut to the shape of the box less `CHAT_INSET` on each side, sized to that
/// exact size with `FilterType::Triangle`, rounded, and put in the middle of a transparent box.
/// The soft edge of the corners is one pixel of the screen. A box too small for the inset gets
/// none.
fn chat_copy(source: &DynamicImage, (box_width, box_height): (u32, u32)) -> DynamicImage {
    let inset = if box_width > 4 * CHAT_INSET && box_height > 4 * CHAT_INSET {
        CHAT_INSET
    } else {
        0
    };
    let inner = (box_width - 2 * inset, box_height - 2 * inset);
    let picture = round_corners(exact(&cover(source, inner), inner));
    if inset == 0 {
        return picture;
    }
    let mut canvas = RgbaImage::new(box_width, box_height);
    image::imageops::replace(
        &mut canvas,
        &picture.to_rgba8(),
        i64::from(inset),
        i64::from(inset),
    );
    DynamicImage::ImageRgba8(canvas)
}

/// A tile: cut to the shape of the box less `TILE_INSET` on each side, sized to that exact size,
/// and put in the middle of a transparent box. A box too small for the inset gets none.
fn tile_copy(source: &DynamicImage, (box_width, box_height): (u32, u32)) -> DynamicImage {
    if box_width <= 4 * TILE_INSET || box_height <= 4 * TILE_INSET {
        return exact(
            &cover(source, (box_width, box_height)),
            (box_width, box_height),
        );
    }
    let inner = (box_width - 2 * TILE_INSET, box_height - 2 * TILE_INSET);
    let picture = exact(&cover(source, inner), inner);
    let mut canvas = RgbaImage::new(box_width, box_height);
    image::imageops::replace(
        &mut canvas,
        &picture.to_rgba8(),
        i64::from(TILE_INSET),
        i64::from(TILE_INSET),
    );
    DynamicImage::ImageRgba8(canvas)
}

/// A copy of `bitmap` with the alpha of each pixel multiplied by `DIMMED_ALPHA`. A transparent
/// pixel stays transparent. The engine sends the copy as RGBA.
pub(super) fn dimmed(bitmap: &Bitmap) -> Bitmap {
    let mut pixels = bitmap.to_rgba8();
    for pixel in pixels.pixels_mut() {
        pixel.0[3] = (f32::from(pixel.0[3]) * DIMMED_ALPHA).round() as u8;
    }
    Bitmap::Rgba(pixels)
}

/// The middle part of `image` with the shape of the box. The terminal fills the cells of a
/// placement, so a picture with another shape would be squished.
fn cover(image: &DynamicImage, (box_width, box_height): (u32, u32)) -> DynamicImage {
    let (width, height) = (u64::from(image.width()), u64::from(image.height()));
    let (box_width, box_height) = (u64::from(box_width.max(1)), u64::from(box_height.max(1)));
    let (cut_width, cut_height) = if width * box_height > height * box_width {
        (height * box_width / box_height, height)
    } else {
        (width, width * box_height / box_width)
    };
    let narrow = |value: u64| u32::try_from(value).unwrap_or(u32::MAX).max(1);
    let (cut_width, cut_height) = (narrow(cut_width), narrow(cut_height));
    let x = image.width().saturating_sub(cut_width) / 2;
    let y = image.height().saturating_sub(cut_height) / 2;
    image.crop_imm(x, y, cut_width, cut_height)
}

/// `image` at the exact size of the box, so the inset stays one pixel. `Triangle` averages the
/// pixels, so a shrink does not alias.
fn exact(image: &DynamicImage, (box_width, box_height): (u32, u32)) -> DynamicImage {
    if (image.width(), image.height()) == (box_width, box_height) {
        return image.clone();
    }
    image.resize_exact(box_width, box_height, FilterType::Triangle)
}

/// `image` shrunk into the box with its aspect. A smaller picture keeps its size.
fn fit(image: &DynamicImage, (box_width, box_height): (u32, u32)) -> DynamicImage {
    if image.width() <= box_width && image.height() <= box_height {
        return image.clone();
    }
    image.resize(box_width, box_height, FilterType::Triangle)
}

/// `image` at the top of a transparent box of `size`, at the left edge or at the `right` edge.
/// The cells of the box are rounded up, so the picture keeps its size. A picture that fills the
/// box stays RGB.
fn padded(image: &DynamicImage, (box_width, box_height): (u32, u32), right: bool) -> DynamicImage {
    let (width, height) = (image.width(), image.height());
    if width >= box_width && height >= box_height {
        return if image.color().has_alpha() {
            DynamicImage::ImageRgba8(image.to_rgba8())
        } else {
            DynamicImage::ImageRgb8(image.to_rgb8())
        };
    }
    let mut canvas = RgbaImage::new(box_width.max(width), box_height.max(height));
    let x = if right {
        i64::from(canvas.width() - width)
    } else {
        0
    };
    image::imageops::replace(&mut canvas, &image.to_rgba8(), x, 0);
    DynamicImage::ImageRgba8(canvas)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The picture of a message from another person.
    const LEFT: Kind = Kind::Message { right: false };

    fn alpha(bitmap: &Bitmap, x: u32, y: u32) -> u8 {
        bitmap.to_rgba8().get_pixel(x, y).0[3]
    }

    #[test]
    fn a_chat_copy_fills_its_box_with_rounded_corners() {
        let wide = DynamicImage::new_rgb8(1200, 600);
        let copy = boxed(&wide, (40, 42), Kind::Chat);
        assert_eq!(copy.dimensions(), (40, 42), "the exact box");
        assert_eq!(alpha(&copy, 0, 0), 0, "a transparent corner");
        assert_eq!(alpha(&copy, 39, 41), 0);
        assert_eq!(alpha(&copy, 20, 21), 255, "an opaque middle");
        let soft = (0..6)
            .flat_map(|y| (0..6).map(move |x| (x, y)))
            .filter(|&(x, y)| (1..255).contains(&alpha(&copy, x, y)))
            .count();
        assert!(soft >= 3, "{soft} partly transparent pixels on the arc");
    }

    #[test]
    fn a_small_chat_picture_grows_to_the_box_less_the_inset() {
        let small = DynamicImage::new_rgb8(96, 96);
        let copy = boxed(&small, (240, 120), Kind::Chat);
        assert_eq!(copy.dimensions(), (240, 120), "the exact box");
        assert_eq!(alpha(&copy, 0, 0), 0);
        assert_eq!(alpha(&copy, 120, 60), 255, "the middle");
    }

    #[test]
    fn a_chat_copy_keeps_one_transparent_pixel_on_each_side() {
        let photo = DynamicImage::new_rgb8(400, 400);
        let copy = boxed(&photo, (40, 40), Kind::Chat);
        for (x, y) in [(20, 0), (20, 39), (0, 20), (39, 20)] {
            assert_eq!(alpha(&copy, x, y), 0, "the inset at {x},{y}");
        }
        for (x, y) in [(20, 1), (20, 38), (1, 20), (38, 20)] {
            assert_eq!(alpha(&copy, x, y), 255, "the picture at {x},{y}");
        }
        let tiny = boxed(&photo, (4, 4), Kind::Chat);
        assert_eq!(alpha(&tiny, 2, 0), 255, "a tiny box gets no inset");
    }

    #[test]
    fn a_message_copy_keeps_its_aspect_and_its_hard_corners() {
        let photo = DynamicImage::new_rgb8(1200, 900);
        let copy = boxed(&photo, (600, 460), LEFT);
        assert_eq!(copy.dimensions(), (600, 460), "the exact box");
        assert_eq!(alpha(&copy, 0, 0), 255, "a hard corner");
        assert_eq!(
            alpha(&copy, 599, 449),
            255,
            "the picture ends at its own height"
        );
        assert_eq!(alpha(&copy, 0, 450), 0, "transparent below it");

        let exact = boxed(&DynamicImage::new_rgb8(30, 20), (30, 20), LEFT);
        assert!(
            matches!(exact, Bitmap::Rgb(_)),
            "a picture that fills its box stays RGB"
        );
        let small = boxed(&DynamicImage::new_rgb8(35, 25), (40, 40), LEFT);
        assert_eq!(small.dimensions(), (40, 40), "never grown");
        assert_eq!(alpha(&small, 34, 24), 255);
        assert_eq!(alpha(&small, 35, 0), 0);
    }

    #[test]
    fn an_own_message_copy_sits_at_the_right_edge_of_its_box() {
        let own = boxed(
            &DynamicImage::new_rgb8(35, 25),
            (40, 40),
            Kind::Message { right: true },
        );
        assert_eq!(own.dimensions(), (40, 40));
        assert_eq!(alpha(&own, 4, 0), 0, "transparent at the left");
        assert_eq!(alpha(&own, 5, 0), 255);
        assert_eq!(alpha(&own, 39, 24), 255, "flush right");
        assert_eq!(alpha(&own, 39, 25), 0, "transparent below it");
    }

    #[test]
    fn a_bitmap_has_the_bytes_of_its_format() {
        let gray = Bitmap::of(DynamicImage::new_luma8(3, 2));
        assert!(
            !gray.has_alpha() && gray.bytes().len() == 3 * 2 * 3,
            "gray becomes RGB"
        );
        let gray_alpha = Bitmap::of(DynamicImage::new_luma_a8(3, 2));
        assert!(gray_alpha.has_alpha() && gray_alpha.bytes().len() == 3 * 2 * 4);
        let deep = Bitmap::of(DynamicImage::new_rgb16(3, 2));
        assert_eq!(deep.bytes().len(), 3 * 2 * 3, "16 bits become 8");
        assert_eq!(deep.dimensions(), (3, 2));
    }

    #[test]
    fn a_dimmed_copy_keeps_its_size_and_halves_the_alpha() {
        let mut source = RgbaImage::from_pixel(30, 20, image::Rgba([200, 100, 50, 255]));
        source.put_pixel(0, 0, image::Rgba([9, 9, 9, 0]));
        source.put_pixel(1, 0, image::Rgba([9, 9, 9, 101]));
        let out = dimmed(&Bitmap::Rgba(source)).to_rgba8();
        assert_eq!(out.dimensions(), (30, 20), "the same size");
        assert_eq!(
            out.get_pixel(5, 5).0,
            [200, 100, 50, 128],
            "the color stays"
        );
        assert_eq!(out.get_pixel(0, 0).0[3], 0, "transparent stays transparent");
        assert_eq!(out.get_pixel(1, 0).0[3], 51);
        let opaque = dimmed(&Bitmap::of(DynamicImage::new_rgb8(4, 4))).to_rgba8();
        assert!(
            opaque.pixels().all(|pixel| pixel.0[3] == 128),
            "a decode without alpha gets half"
        );
        let rounded = boxed(&DynamicImage::new_rgb8(80, 80), (40, 40), Kind::Chat);
        let faint = dimmed(&rounded);
        assert_eq!(alpha(&faint, 0, 0), 0, "the corners stay transparent");
        assert_eq!(alpha(&faint, 20, 20), 128);
    }

    #[test]
    fn a_tile_copy_is_the_middle_of_the_picture_with_hard_corners_in_an_inset() {
        // Three bands from left to right: red, green, blue. A square cut keeps the green one.
        let bands = RgbImage::from_fn(300, 100, |x, _| match x / 100 {
            0 => image::Rgb([255, 0, 0]),
            1 => image::Rgb([0, 255, 0]),
            _ => image::Rgb([0, 0, 255]),
        });
        let copy = boxed(&DynamicImage::ImageRgb8(bands), (40, 40), Kind::Tile);
        assert_eq!(copy.dimensions(), (40, 40), "the exact square box");
        let pixels = copy.to_rgba8();
        let (first, last) = (TILE_INSET, 39 - TILE_INSET);
        for (x, y) in [
            (first, first),
            (last, first),
            (first, last),
            (last, last),
            (20, 20),
        ] {
            let pixel = pixels.get_pixel(x, y).0;
            assert_eq!(pixel, [0, 255, 0, 255], "hard green at {x}, {y}");
        }
        for (x, y) in [(0, 0), (first - 1, 20), (20, last + 1), (39, 39)] {
            assert_eq!(alpha(&copy, x, y), 0, "a transparent inset at {x}, {y}");
        }
        let small = boxed(&DynamicImage::new_rgb8(10, 30), (40, 40), Kind::Tile);
        assert_eq!(
            small.dimensions(),
            (40, 40),
            "a small picture grows to fill the tile"
        );
    }

    #[test]
    fn message_and_tile_copies_stay_under_the_cap_and_chat_copies_do_not() {
        assert_eq!(capped((3200, 1600), LEFT), (1024, 512));
        assert_eq!(capped((1600, 1600), Kind::Tile), (1024, 1024));
        assert_eq!(capped((800, 400), LEFT), (800, 400), "small enough");
        assert_eq!(
            capped((3200, 1600), Kind::Chat),
            (3200, 1600),
            "1:1 for the corners"
        );
    }
}
