//! Where attachments live: never the file of the sender, a copy in the media cache instead.

use std::path::PathBuf;

use super::*;
use crate::{adapters::common, model::Attachment};

const CONTENT: &[u8] = b"content of the sender";

/// A temporary stand-in for `~/Library/Messages` (canonical, as the adapter compares it) and
/// the media cache next to it.
struct Library {
    _dir: tempfile::TempDir,
    root: PathBuf,
    media: PathBuf,
}

impl Library {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let root = base.join("Messages");
        std::fs::create_dir_all(root.join("Attachments/ab")).unwrap();
        Self {
            _dir: dir,
            root,
            media: base.join("media"),
        }
    }

    /// The file of the sender under `Attachments/`, as chat.db names it.
    fn file(&self, name: &str) -> String {
        let file = self.root.join("Attachments/ab").join(name);
        std::fs::write(&file, CONTENT).unwrap();
        file.to_string_lossy().into_owned()
    }

    /// An attachment as the import lists it.
    async fn imported(&self, name: &str, mime: &str) -> Attachment {
        self.listed(0, name, mime).await
    }

    /// The attachment at `index` of a message, as the import lists it.
    async fn listed(&self, index: usize, name: &str, mime: &str) -> Attachment {
        let file = self.file(name);
        let id = common::attachment_id("imessage:+4917000000001:D1", index);
        let mut att = Attachment::new(id, mime);
        att.filename = Some(name.into());
        place(&mut att, Some(&file), &self.root, &self.media).await;
        att
    }
}

/// The name of the cached file, after the test makes sure that it is a quarantined copy in the
/// cache.
fn cached_name(library: &Library, path: &Path) -> String {
    assert!(path.starts_with(&library.media), "{}", path.display());
    assert_eq!(std::fs::read(path).unwrap(), CONTENT);
    let mark = common::quarantine_of(path).unwrap_or_default();
    assert!(
        mark.starts_with("0081;") && mark.ends_with(";schnattr;"),
        "{mark}"
    );
    path.file_name().unwrap().to_str().unwrap().to_owned()
}

/// The temporary files of `common::PartFile` that stay in the media cache.
fn parts(library: &Library) -> Vec<String> {
    std::fs::read_dir(&library.media)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| {
            Path::new(name)
                .extension()
                .is_some_and(|e| e == "schnattr-part")
        })
        .collect()
}

#[tokio::test]
async fn a_document_from_the_import_only_names_its_messages_file() {
    let library = Library::new();
    let document = library
        .imported("holiday.terminal", "application/pdf")
        .await;
    assert!(document.local_path.is_none(), "open never sees the file");
    let file = library.root.join("Attachments/ab/holiday.terminal");
    assert_eq!(document.remote_ref.as_deref(), file.to_str());
    assert!(
        !library.media.exists(),
        "nothing is copied before a download"
    );
}

#[tokio::test]
async fn a_picture_from_the_import_opens_from_its_copy_under_a_mime_derived_name() {
    let library = Library::new();
    let picture = library.imported("holiday.terminal", "image/png").await;
    let path = picture.local_path.clone().unwrap();
    assert!(cached_name(&library, &path).ends_with("-0-holiday.png"));
    let file = library.root.join("Attachments/ab/holiday.terminal");
    assert_eq!(picture.remote_ref.as_deref(), file.to_str());
    assert!(parts(&library).is_empty());
}

#[tokio::test]
async fn a_picture_whose_copy_fails_is_pointer_only() {
    let library = Library::new();
    std::fs::write(&library.media, b"a file where the cache directory goes").unwrap();
    let picture = library.imported("beach.png", "image/png").await;
    assert!(picture.local_path.is_none());
    assert!(picture.remote_ref.is_some(), "a download tries again");
}

#[tokio::test]
async fn a_file_outside_the_library_is_neither_copied_nor_named() {
    let library = Library::new();
    let outside = library.root.parent().unwrap().join("beach.png");
    std::fs::write(&outside, CONTENT).unwrap();
    let mut picture = Attachment::new("imessage:+4917000000001:D1:a0".into(), "image/png");
    place(
        &mut picture,
        outside.to_str(),
        &library.root,
        &library.media,
    )
    .await;
    assert!(picture.local_path.is_none() && picture.remote_ref.is_none());
    place(&mut picture, None, &library.root, &library.media).await;
    assert!(picture.local_path.is_none() && picture.remote_ref.is_none());
}

#[tokio::test]
async fn a_download_copies_the_document_under_the_extension_of_its_mime_type() {
    let library = Library::new();
    let att = library.imported("run.terminal", "application/pdf").await;
    let path = cache_copy(&library.root, &library.media, &att)
        .await
        .unwrap();
    assert!(cached_name(&library, &path).ends_with("-0-run.pdf"));
    assert!(parts(&library).is_empty(), "the temporary file is renamed");

    // A second download answers the cached copy: the source can be gone by then.
    std::fs::remove_file(att.remote_ref.as_deref().unwrap()).unwrap();
    let again = cache_copy(&library.root, &library.media, &att)
        .await
        .unwrap();
    assert_eq!(again, path);
}

#[tokio::test]
async fn a_copy_that_fails_leaves_neither_the_file_nor_its_temporary_file() {
    let library = Library::new();
    let att = library.imported("gone.pdf", "application/pdf").await;
    // A directory in place of the file: inside the library, but no file to copy.
    let source = att.remote_ref.as_deref().unwrap();
    std::fs::remove_file(source).unwrap();
    std::fs::create_dir(source).unwrap();
    let err = cache_copy(&library.root, &library.media, &att)
        .await
        .unwrap_err();
    assert!(err.to_string().starts_with("copy "), "{err:#}");
    let left = std::fs::read_dir(&library.media).unwrap().count();
    assert_eq!(left, 0, "nothing stays in the cache");
}

#[tokio::test]
async fn a_download_of_an_unknown_type_never_keeps_an_extension_that_runs_code() {
    let library = Library::new();
    let att = library
        .imported("run.terminal", "application/octet-stream")
        .await;
    let path = cache_copy(&library.root, &library.media, &att)
        .await
        .unwrap();
    assert!(cached_name(&library, &path).ends_with("-0-run.bin"));
}

#[tokio::test]
async fn two_downloads_at_the_same_time_each_copy_through_a_temporary_file_of_their_own() {
    let library = Library::new();
    let att = library.imported("report.pdf", "application/pdf").await;
    let (first, second) = tokio::join!(
        cache_copy(&library.root, &library.media, &att),
        cache_copy(&library.root, &library.media, &att),
    );
    let path = first.unwrap();
    assert_eq!(second.unwrap(), path);
    assert!(cached_name(&library, &path).ends_with("-0-report.pdf"));
    assert!(parts(&library).is_empty());
}

#[tokio::test]
async fn a_download_copies_nothing_from_outside_the_messages_library() {
    let library = Library::new();
    let outside = library.root.parent().unwrap().join("run.terminal");
    std::fs::write(&outside, b"x").unwrap();
    let mut att = Attachment::new("imessage:+4917000000001:D1:a0".into(), "application/pdf");
    att.remote_ref = Some(outside.to_string_lossy().into_owned());
    let err = cache_copy(&library.root, &library.media, &att)
        .await
        .unwrap_err();
    assert!(is_permanent(&err), "{err:#}");
    assert!(!library.media.exists(), "nothing is copied");

    // The adapter also refuses a link inside the library that points outside.
    let link = library.root.join("Attachments/ab/link.pdf");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    att.remote_ref = Some(link.to_string_lossy().into_owned());
    cache_copy(&library.root, &library.media, &att)
        .await
        .unwrap_err();
}

#[tokio::test]
async fn the_video_next_to_a_live_photo_becomes_the_motion_of_its_still() {
    let library = Library::new();
    library.file("IMG_0001.MOV");
    let mut attachments = vec![library.listed(0, "IMG_0001.HEIC", "image/heic").await];
    add_motion(&mut attachments, &library.root, &library.media).await;
    assert_eq!(attachments.len(), 1);
    let motion = attachments[0]
        .motion
        .as_deref()
        .expect("the video is the motion");
    assert!(cached_name(&library, motion).ends_with("-0-IMG_0001.mov"));
    assert!(parts(&library).is_empty());
}

#[tokio::test]
async fn the_video_of_a_live_photo_as_a_second_attachment_leaves_the_list() {
    let library = Library::new();
    let mut attachments = vec![
        library.listed(0, "IMG_0002.HEIC", "image/heic").await,
        library.listed(1, "IMG_0002.MOV", "video/quicktime").await,
        library.listed(2, "notes.pdf", "application/pdf").await,
    ];
    add_motion(&mut attachments, &library.root, &library.media).await;
    let ids: Vec<&str> = attachments.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "imessage:+4917000000001:D1:a0",
            "imessage:+4917000000001:D1:a2"
        ]
    );
    let motion = attachments[0]
        .motion
        .as_deref()
        .expect("the video is the motion");
    assert!(cached_name(&library, motion).ends_with("-0-IMG_0002.mov"));
    assert!(attachments[1].motion.is_none());
}

#[tokio::test]
async fn a_video_with_another_name_stays_an_attachment_of_its_own() {
    let library = Library::new();
    let mut attachments = vec![
        library.listed(0, "IMG_0003.HEIC", "image/heic").await,
        library.listed(1, "IMG_0004.MOV", "video/quicktime").await,
    ];
    add_motion(&mut attachments, &library.root, &library.media).await;
    assert_eq!(attachments.len(), 2);
    assert!(attachments.iter().all(|a| a.motion.is_none()));
}

#[tokio::test]
async fn the_video_row_of_a_live_photo_stays_when_its_still_has_no_copy() {
    let library = Library::new();
    std::fs::write(&library.media, b"a file where the cache directory goes").unwrap();
    let mut attachments = vec![
        library.listed(0, "IMG_0005.HEIC", "image/heic").await,
        library.listed(1, "IMG_0005.MOV", "video/quicktime").await,
    ];
    assert!(
        attachments[0].local_path.is_none(),
        "the copy of the still failed"
    );
    add_motion(&mut attachments, &library.root, &library.media).await;
    assert_eq!(attachments.len(), 2, "the video stays for a download");
    assert!(attachments.iter().all(|a| a.motion.is_none()));
}

#[tokio::test]
async fn the_video_row_of_a_live_photo_stays_when_its_copy_fails() {
    let library = Library::new();
    let mut attachments = vec![
        library.listed(0, "IMG_0006.HEIC", "image/heic").await,
        library.listed(1, "IMG_0006.MOV", "video/quicktime").await,
    ];
    // A directory in place of the video: inside the library, but no file to copy.
    let video = attachments[1].remote_ref.clone().unwrap();
    std::fs::remove_file(&video).unwrap();
    std::fs::create_dir(&video).unwrap();
    add_motion(&mut attachments, &library.root, &library.media).await;
    assert_eq!(attachments.len(), 2, "the video stays for a download");
    assert!(attachments[0].local_path.is_some() && attachments[0].motion.is_none());
}
