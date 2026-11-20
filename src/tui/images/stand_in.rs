//! The generated picture of a chat without one: a colored square with a person or a group
//! silhouette. It goes through the cache of a real picture. So its copy for a box gets the size
//! of the box and the rounded corners of a real chat picture (`shape::copies::boxed`).

use image::{DynamicImage, Rgba, RgbaImage};

use crate::hash::fnv1a;

/// The edge of the bitmap in pixels. The copy for a box shrinks it to the box.
pub(super) const SIZE: u32 = 128;

/// Muted background colors: rose, ochre, olive, green, teal, blue, violet, plum. The hash of the
/// title picks one, so a chat keeps its color.
const PALETTE: [[u8; 3]; 8] = [
    [0x9a, 0x5c, 0x62],
    [0x9a, 0x74, 0x40],
    [0x7a, 0x84, 0x48],
    [0x4e, 0x84, 0x64],
    [0x44, 0x7f, 0x8a],
    [0x50, 0x6a, 0x9a],
    [0x74, 0x5f, 0x9c],
    [0x90, 0x58, 0x80],
];

/// The ring in the background color that parts a figure from the one behind it, in units.
const GAP: f32 = 0.025;

/// A head over shoulders, placed in unit coordinates (0 to 1 over the bitmap).
#[derive(Clone, Copy)]
struct Figure {
    x: f32,
    y: f32,
    scale: f32,
    /// How far the figure goes from the background color to white.
    lighten: f32,
}

/// The figure of a direct chat: one person in the middle.
const DIRECT: [Figure; 1] = [Figure {
    x: 0.5,
    y: 0.5,
    scale: 1.0,
    lighten: 0.55,
}];

/// The figures of a group: a fainter person behind at the left, one in front at the right.
const GROUP: [Figure; 2] = [
    Figure {
        x: 0.37,
        y: 0.47,
        scale: 0.8,
        lighten: 0.35,
    },
    Figure {
        x: 0.6,
        y: 0.53,
        scale: 0.85,
        lighten: 0.6,
    },
];

impl Figure {
    /// The signed distance of a point to the figure, in units, so the code can smooth the edge.
    fn distance(self, u: f32, v: f32) -> f32 {
        let (u, v) = ((u - self.x) / self.scale, (v - self.y) / self.scale);
        let head = circle(u, v, (0.0, -0.12), 0.17);
        // The shoulders run straight down from their widest line to the bottom edge, as on a
        // profile picture.
        let shoulders = if v < 0.4 {
            ellipse(u, v, (0.0, 0.4), (0.32, 0.28))
        } else {
            u.abs() - 0.32
        };
        head.min(shoulders) * self.scale
    }
}

/// The stand-in of a chat: one figure for a direct chat, two for a group, on a square in the
/// color of the title. The copy for a box rounds the corners after the shrink, so the soft edge
/// stays one pixel.
pub(super) fn picture(group: bool, title: &str) -> DynamicImage {
    let background = color_of(title);
    let figures: &[Figure] = if group { &GROUP } else { &DIRECT };
    DynamicImage::ImageRgba8(RgbaImage::from_fn(SIZE, SIZE, |x, y| {
        pixel(background, figures, x, y)
    }))
}

/// The background color of a title: stable across runs and builds, unlike the std hasher.
fn color_of(title: &str) -> [u8; 3] {
    PALETTE[usize::try_from(fnv1a(title.as_bytes()) % PALETTE.len() as u64).unwrap_or(0)]
}

/// One opaque pixel: the figures painted back to front over the background.
fn pixel(background: [u8; 3], figures: &[Figure], column: u32, row: u32) -> Rgba<u8> {
    let (u, v) = (unit(column), unit(row));
    let base = background.map(f32::from);
    let mut rgb = base;
    for figure in figures {
        let distance = figure.distance(u, v);
        rgb = mix(rgb, base, coverage(distance - GAP));
        rgb = mix(
            rgb,
            mix(base, [255.0; 3], figure.lighten),
            coverage(distance),
        );
    }
    let [red, green, blue] = rgb.map(channel);
    Rgba([red, green, blue, 255])
}

/// A mixed color channel as a byte, rounded.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the mix of two channels stays in 0 to 255, and the float cast saturates"
)]
const fn channel(value: f32) -> u8 {
    value.round() as u8
}

/// The middle of pixel `i` in units.
fn unit(i: u32) -> f32 {
    (i as f32 + 0.5) / SIZE as f32
}

/// How much of a pixel lies inside a shape at the signed `distance` (in units). The edge is one
/// pixel soft, so the scaled picture has no jagged rim.
fn coverage(distance: f32) -> f32 {
    (0.5 - distance * SIZE as f32).clamp(0.0, 1.0)
}

/// The signed distance to a circle: negative inside.
fn circle(u: f32, v: f32, (cx, cy): (f32, f32), radius: f32) -> f32 {
    (u - cx).hypot(v - cy) - radius
}

/// An approximate signed distance to an ellipse: exact on its axes, close enough for an edge
/// of one pixel elsewhere.
fn ellipse(u: f32, v: f32, (cx, cy): (f32, f32), (rx, ry): (f32, f32)) -> f32 {
    (((u - cx) / rx).hypot((v - cy) / ry) - 1.0) * rx.min(ry)
}

/// The blend of two colors, `amount` of the way from `from` to `to`.
fn mix(from: [f32; 3], to: [f32; 3], amount: f32) -> [f32; 3] {
    [0, 1, 2].map(|i| from[i] + (to[i] - from[i]) * amount)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuilibr::pictures::shape::copies;

    fn rgba(image: &DynamicImage, x: u32, y: u32) -> [u8; 4] {
        image.to_rgba8().get_pixel(x, y).0
    }

    #[test]
    fn the_picture_is_a_square_of_the_fixed_size() {
        let image = picture(false, "Alice");
        assert_eq!((image.width(), image.height()), (SIZE, SIZE));
    }

    #[test]
    fn the_square_is_opaque_and_its_copy_gets_the_rounded_corners() {
        for group in [false, true] {
            let image = picture(group, "Alice");
            assert!(
                image.to_rgba8().pixels().all(|pixel| pixel.0[3] == 255),
                "the corners stay for the copy"
            );
            let copy = DynamicImage::ImageRgba8(
                copies::boxed(&image, (40, 40), copies::Kind::Chat).to_rgba8(),
            );
            for (x, y) in [(0, 0), (39, 0), (0, 39), (39, 39)] {
                assert_eq!(rgba(&copy, x, y)[3], 0, "corner {x},{y}");
            }
            for (x, y) in [(20, 20), (20, 1), (1, 20), (5, 5)] {
                assert_eq!(rgba(&copy, x, y)[3], 255, "inside {x},{y}");
            }
            for (x, y) in [(20, 0), (0, 20)] {
                assert_eq!(rgba(&copy, x, y)[3], 0, "the inset at {x},{y}");
            }
        }
    }

    #[test]
    fn a_title_keeps_its_color_and_titles_spread_over_the_palette() {
        let edge = |title: &str| rgba(&picture(false, title), SIZE / 2, 2);
        assert_eq!(edge("Alice"), edge("Alice"));
        let colors: std::collections::HashSet<[u8; 4]> =
            (0..32).map(|n| edge(&format!("chat {n}"))).collect();
        assert!(colors.len() > 4, "{} colors", colors.len());
        assert!(
            colors.iter().all(|c| PALETTE.contains(&[c[0], c[1], c[2]])),
            "the edge of the square has the color of the palette"
        );
    }

    #[test]
    fn the_silhouette_is_lighter_than_the_background() {
        let image = picture(false, "Alice");
        let background = rgba(&image, SIZE / 2, 2);
        let head = rgba(&image, SIZE / 2, SIZE * 38 / 100);
        assert!(
            (0..3).all(|i| head[i] > background[i]),
            "{head:?} over {background:?}"
        );
    }

    #[test]
    fn the_shoulders_reach_the_bottom_edge() {
        for group in [false, true] {
            let image = picture(group, "Alice");
            let background = rgba(&image, SIZE / 2, 2);
            let bottom = rgba(&image, SIZE / 2, SIZE - 1);
            assert!(
                (0..3).all(|i| bottom[i] > background[i]),
                "{bottom:?} over {background:?}"
            );
            assert_eq!(bottom[3], 255, "the bottom edge is opaque");
            assert_eq!(
                rgba(&image, 3, SIZE - 20),
                background,
                "the background beside the shoulders"
            );
        }
    }

    #[test]
    fn a_group_and_a_direct_chat_differ() {
        let (direct, group) = (picture(false, "Alice"), picture(true, "Alice"));
        assert_ne!(direct.to_rgba8().as_raw(), group.to_rgba8().as_raw());
        assert_eq!(
            rgba(&direct, SIZE / 2, 2),
            rgba(&group, SIZE / 2, 2),
            "same background"
        );
    }
}
