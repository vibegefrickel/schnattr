//! Reading pictures off disk: EXIF orientation, downsizing, and the macOS conversion of the
//! formats that `image` cannot read.

use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use image::DynamicImage;

/// The decoder keeps pictures no larger than this edge. A timeline never needs more pixels than
/// that, and a 1200² RGBA bitmap is about 5.5 MB instead of 23 MB at 2400².
pub(super) const MAX_DECODE_PX: u32 = 1200;
/// Decoders refuse sources above this edge. Then `sips` downsizes them for us.
const MAX_SOURCE_PX: u32 = 12_000;

/// Read, turn upright and downsize one picture. macOS converts HEIC and similar formats into
/// `thumb_dir` once.
pub(super) fn decode(thumb_dir: &Path, path: &Path) -> Option<DynamicImage> {
    let img = match decode_upright(path) {
        Some(img) => img,
        None => decode_upright(&convert_with_macos(thumb_dir, path)?)?,
    };
    Some(
        if img.width() > MAX_DECODE_PX || img.height() > MAX_DECODE_PX {
            img.thumbnail(MAX_DECODE_PX, MAX_DECODE_PX)
        } else {
            img
        },
    )
}

/// Decode `path` as stored and apply its EXIF orientation: phones save photos sideways and
/// only tag how to turn them.
fn decode_upright(path: &Path) -> Option<DynamicImage> {
    use image::ImageDecoder as _;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_PX);
    limits.max_image_height = Some(MAX_SOURCE_PX);
    limits.max_alloc = Some(256 * 1024 * 1024);
    let mut reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).ok()?;
    if let Some(orientation) = orientation {
        img.apply_orientation(orientation);
    }
    Some(img)
}

/// Where macOS puts the converted, upright copy of `path`: one file per source path.
fn sips_output(thumb_dir: &Path, path: &Path) -> PathBuf {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&path.to_string_lossy(), &mut hasher);
    thumb_dir.join(format!(
        "{:016x}-{MAX_DECODE_PX}-up.png",
        std::hash::Hasher::finish(&hasher)
    ))
}

/// Let macOS turn a format that `image` cannot read (HEIC …) into a picture, cached by source
/// path. `QuickLook` keeps the orientation of HEIC, which `sips` ignores. `sips` is the fallback.
fn convert_with_macos(thumb_dir: &Path, path: &Path) -> Option<PathBuf> {
    convert_with(thumb_dir, path, "qlmanage", "sips")
}

/// [`convert_with_macos`] with the two converter programs given, so that tests can fake them.
fn convert_with(
    thumb_dir: &Path,
    path: &Path,
    quicklook_program: &str,
    sips_program: &str,
) -> Option<PathBuf> {
    if !path.is_file() {
        return None;
    }
    let out = sips_output(thumb_dir, path);
    if out.exists() {
        return Some(out);
    }
    quicklook(quicklook_program, path, &out)
        .or_else(|| sips(sips_program, path, &out, CONVERTER_TIMEOUT))
}

/// `QuickLook` and `sips` can hang on files that they cannot handle. Each gets this long.
/// `sips` takes over from a `QuickLook` that ran out of time.
const CONVERTER_TIMEOUT: Duration = Duration::from_secs(10);

/// Run `cmd` (output discarded) and wait at most `limit`. If the process still runs then, the
/// function kills it, and the run counts as failed.
fn finishes_within(mut cmd: Command, limit: Duration) -> bool {
    let Ok(mut child) = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// `qlmanage` thumbnails into a scratch directory (it names the file itself). Then the function
/// moves the file to `out`.
fn quicklook(program: &str, path: &Path, out: &Path) -> Option<PathBuf> {
    let scratch = out.with_extension("ql");
    std::fs::create_dir_all(&scratch).ok()?;
    let mut cmd = Command::new(program);
    cmd.args(["-t", "-s", &MAX_DECODE_PX.to_string(), "-o"])
        .arg(&scratch)
        .arg(path);
    let finished = finishes_within(cmd, CONVERTER_TIMEOUT);
    let made = std::fs::read_dir(&scratch)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "png"));
    let moved = finished
        .then_some(made)
        .flatten()
        .and_then(|made| std::fs::rename(made, out).ok());
    let _ = std::fs::remove_dir_all(&scratch);
    moved.map(|()| out.to_path_buf())
}

/// `sips` into `out` as PNG. It keeps the pixels as stored, and that is enough where `QuickLook`
/// failed.
fn sips(program: &str, path: &Path, out: &Path, limit: Duration) -> Option<PathBuf> {
    let mut cmd = Command::new(program);
    cmd.args(["-s", "format", "png", "-Z", &MAX_DECODE_PX.to_string()])
        .arg(path)
        .arg("--out")
        .arg(out);
    if finishes_within(cmd, limit) {
        return Some(out.to_path_buf());
    }
    // A stopped run can leave half a file, which the next decode takes for the cached copy.
    let _ = std::fs::remove_file(out);
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::images::tests::png;

    /// A 40×20 JPEG whose EXIF says "rotate 90° clockwise" (orientation 6), like a phone photo.
    fn sideways_jpeg(dir: &Path) -> PathBuf {
        let mut jpeg = Vec::new();
        image::RgbImage::from_pixel(40, 20, image::Rgb([200, 10, 10]))
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        // TIFF (little endian): one IFD entry, tag 0x0112 Orientation, SHORT, count 1, value 6.
        let tiff: Vec<u8> = [
            &b"II*\0"[..],
            &8u32.to_le_bytes(),
            &1u16.to_le_bytes(),
            &0x0112u16.to_le_bytes(),
            &3u16.to_le_bytes(),
            &1u32.to_le_bytes(),
            &6u16.to_le_bytes(),
            &[0, 0],
            &0u32.to_le_bytes(),
        ]
        .concat();
        let exif = [&b"Exif\0\0"[..], &tiff].concat();
        let len = u16::try_from(exif.len() + 2).unwrap().to_be_bytes();
        let app1 = [&[0xFF, 0xE1][..], &len, &exif].concat();
        let tagged = [&jpeg[..2], &app1, &jpeg[2..]].concat();
        let path = dir.join("sideways.jpg");
        std::fs::write(&path, tagged).unwrap();
        path
    }

    #[test]
    fn photos_tagged_sideways_are_turned_upright() {
        let dir = tempfile::tempdir().unwrap();
        let img = decode(dir.path(), &sideways_jpeg(dir.path())).unwrap();
        assert_eq!(
            (img.width(), img.height()),
            (20, 40),
            "rotated by its EXIF tag"
        );
    }

    #[test]
    fn a_hanging_converter_is_stopped() {
        let mut sleeper = Command::new("sleep");
        sleeper.arg("5");
        let started = Instant::now();
        assert!(!finishes_within(sleeper, Duration::from_millis(200)));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "killed, not waited for"
        );
        assert!(finishes_within(
            Command::new("true"),
            Duration::from_secs(5)
        ));
        assert!(!finishes_within(
            Command::new("false"),
            Duration::from_secs(5)
        ));
    }

    #[test]
    fn decode_downsizes_large_pictures_and_rejects_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let big = png(dir.path(), "big.png", MAX_DECODE_PX + 300, 10);
        let img = decode(dir.path(), &big).unwrap();
        assert_eq!(img.width(), MAX_DECODE_PX);
        let small = png(dir.path(), "small.png", 30, 20);
        let img = decode(dir.path(), &small).unwrap();
        assert_eq!(
            (img.width(), img.height()),
            (30, 20),
            "small ones stay as they are"
        );
        assert!(decode(dir.path(), &dir.path().join("missing.png")).is_none());
    }

    #[test]
    fn an_unreadable_format_uses_the_converted_copy_once_it_exists() {
        let dir = tempfile::tempdir().unwrap();
        let heic = dir.path().join("photo.heic");
        std::fs::write(&heic, b"not a picture image can read").unwrap();
        let out = sips_output(dir.path(), &heic);
        assert_eq!(out, sips_output(dir.path(), &heic), "stable per source");
        assert_ne!(out, sips_output(dir.path(), &dir.path().join("other.heic")));
        image::RgbImage::from_pixel(8, 6, image::Rgb([9, 9, 9]))
            .save_with_format(&out, image::ImageFormat::Jpeg)
            .unwrap();
        let img = decode(dir.path(), &heic).unwrap();
        assert_eq!((img.width(), img.height()), (8, 6));
    }

    #[test]
    fn a_converter_that_cannot_start_counts_as_failed() {
        let missing = Command::new("/nonexistent/schnattr-converter");
        assert!(!finishes_within(missing, Duration::from_secs(1)));
    }

    #[test]
    fn nothing_is_converted_for_a_path_that_is_not_a_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(convert_with_macos(dir.path(), dir.path()).is_none());
        assert!(convert_with_macos(dir.path(), &dir.path().join("gone.heic")).is_none());
    }

    #[test]
    fn pictures_above_the_source_limit_are_refused_by_the_decoder() {
        let dir = tempfile::tempdir().unwrap();
        let wide = png(dir.path(), "wide.png", MAX_SOURCE_PX + 1, 1);
        assert!(decode_upright(&wide).is_none());
        let fits = png(dir.path(), "fits.png", MAX_SOURCE_PX, 1);
        assert_eq!(decode_upright(&fits).unwrap().width(), MAX_SOURCE_PX);
    }

    /// An executable shell script `name` in `dir` with `body`, a stand-in for a converter.
    fn fake_converter(dir: &Path, name: &str, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }

    /// A source that `image` cannot read, and a directory for the converted copies.
    fn heic_in(dir: &Path) -> (PathBuf, PathBuf) {
        let source = dir.join("photo.heic");
        std::fs::write(&source, b"heic").unwrap();
        let thumbs = dir.join("thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        (source, thumbs)
    }

    /// Fake `qlmanage -t -s N -o <scratch> <file>`: writes `<file>.png` into the scratch directory.
    const QUICKLOOK_WRITES_PNG: &str = r#"cp "$6" "$5/$(basename "$6").png""#;
    /// Fake `sips ... <file> --out <out>`: copies the file to the output.
    const SIPS_COPIES: &str = r#"cp "$6" "$8""#;

    #[test]
    fn quicklook_moves_its_picture_to_the_output_and_removes_the_scratch_directory() {
        let dir = tempfile::tempdir().unwrap();
        let (source, thumbs) = heic_in(dir.path());
        let ql = fake_converter(dir.path(), "ql", QUICKLOOK_WRITES_PNG);
        let out = sips_output(&thumbs, &source);
        assert_eq!(quicklook(&ql, &source, &out), Some(out.clone()));
        assert_eq!(std::fs::read(&out).unwrap(), b"heic");
        assert!(!out.with_extension("ql").exists(), "scratch is gone");
    }

    #[test]
    fn a_converter_that_fails_or_makes_no_picture_gives_nothing_and_leaves_no_scratch() {
        let dir = tempfile::tempdir().unwrap();
        let (source, thumbs) = heic_in(dir.path());
        let out = sips_output(&thumbs, &source);
        let failing = fake_converter(dir.path(), "fail", r#"cp "$6" "$5/x.png"; exit 1"#);
        assert_eq!(
            quicklook(&failing, &source, &out),
            None,
            "exit status counts"
        );
        let empty = fake_converter(dir.path(), "empty", "exit 0");
        assert_eq!(quicklook(&empty, &source, &out), None, "no png made");
        assert!(!out.with_extension("ql").exists());
        assert!(!out.exists());
        assert_eq!(sips(&failing, &source, &out, CONVERTER_TIMEOUT), None);
        assert_eq!(
            sips("/nonexistent/sips", &source, &out, CONVERTER_TIMEOUT),
            None
        );
    }

    #[test]
    fn a_hanging_sips_is_stopped_and_leaves_no_output() {
        let dir = tempfile::tempdir().unwrap();
        let (source, thumbs) = heic_in(dir.path());
        let out = sips_output(&thumbs, &source);
        let hanging = fake_converter(dir.path(), "hang", r#"cp "$6" "$8"; exec sleep 5"#);
        let started = Instant::now();
        assert_eq!(
            sips(&hanging, &source, &out, Duration::from_millis(200)),
            None
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "killed, not waited for"
        );
        assert!(!out.exists(), "no half file stays as the cached copy");
    }

    #[test]
    fn sips_is_the_fallback_when_quicklook_fails_and_a_cached_copy_is_not_made_again() {
        let dir = tempfile::tempdir().unwrap();
        let (source, thumbs) = heic_in(dir.path());
        let out = sips_output(&thumbs, &source);
        let failing = fake_converter(dir.path(), "ql-fail", "exit 1");
        let sips_fake = fake_converter(dir.path(), "sips", SIPS_COPIES);
        let made = convert_with(&thumbs, &source, &failing, &sips_fake);
        assert_eq!(made, Some(out.clone()));
        assert_eq!(std::fs::read(&out).unwrap(), b"heic");

        // Cached: neither converter runs again, so converters that fail do not matter.
        let marker = dir.path().join("ran");
        let spy = fake_converter(
            dir.path(),
            "spy",
            &format!("touch {}; exit 1", marker.display()),
        );
        assert_eq!(convert_with(&thumbs, &source, &spy, &spy), Some(out));
        assert!(!marker.exists(), "served from the cache");

        // When QuickLook works, it runs first, and sips does not run.
        let other = dir.path().join("other.heic");
        std::fs::write(&other, b"other").unwrap();
        let ql = fake_converter(dir.path(), "ql", QUICKLOOK_WRITES_PNG);
        let out = convert_with(&thumbs, &other, &ql, &spy).unwrap();
        assert_eq!(std::fs::read(out).unwrap(), b"other");
        assert!(!marker.exists());
    }

    #[test]
    fn the_real_sips_converts_a_picture_that_decode_then_reads() {
        let dir = tempfile::tempdir().unwrap();
        let thumbs = dir.path().join("thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        let jpeg = dir.path().join("photo.jpg");
        image::RgbImage::from_pixel(30, 20, image::Rgb([5, 90, 200]))
            .save_with_format(&jpeg, image::ImageFormat::Jpeg)
            .unwrap();
        let out = sips_output(&thumbs, &jpeg);
        assert_eq!(
            sips("sips", &jpeg, &out, CONVERTER_TIMEOUT),
            Some(out.clone())
        );
        let img = decode_upright(&out).unwrap();
        assert_eq!(img.width() * 2, img.height() * 3, "3:2 as the source");
        assert!(img.width() <= MAX_DECODE_PX);
    }
}
