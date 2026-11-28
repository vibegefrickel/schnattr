//! The media cache (attachment and picture paths, file names, writes) and the fetch policy.

use std::{
    collections::HashSet,
    ffi::CString,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, anyhow};

use super::{lock, remove_stale_temporaries};
use crate::hash::fnv1a;
use crate::{adapter::permanent, model::Attachment};

/// Attach a fetched file to `att`, or log why the fetch failed. The attachment stays in the
/// list, and the user can still download it on demand.
pub(crate) fn attach_fetched(att: &mut Attachment, network: &str, res: Result<PathBuf>) {
    match res {
        Ok(path) => att.local_path = Some(path),
        Err(e) => tracing::warn!("{network}: fetch attachment: {e:#}"),
    }
}

/// The mime type for an outgoing file, by extension.
pub(crate) fn mime_of_path(path: &Path) -> String {
    mime_guess::from_path(path)
        .first_or_octet_stream()
        .to_string()
}

/// A picture cached on disk: the existing file, else what `fetch` returns (written once).
/// If `fetch` gives `Ok(None)` or empty bytes, the peer has no picture.
pub(crate) async fn cached_file<Fut>(path: PathBuf, fetch: impl FnOnce() -> Fut) -> Option<PathBuf>
where
    Fut: Future<Output = Result<Option<Vec<u8>>>>,
{
    if tokio::fs::try_exists(&path).await.unwrap_or(false) {
        return Some(path);
    }
    match fetch().await {
        Ok(Some(bytes)) if !bytes.is_empty() => {
            write_media(&path, &bytes).await.ok()?;
            Some(path)
        }
        Ok(_) => None,
        Err(e) => {
            tracing::debug!("picture {}: {e:#}", path.display());
            None
        }
    }
}

/// A file name that is safe to write into the media cache.
fn safe_filename(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| match c {
            c if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') => c,
            _ => '_',
        })
        .collect();
    shorten(&safe, FILENAME_CHARS)
}

/// The characters that a cached file name can have. The file system allows 255 bytes, and the
/// ids and the index come in front of the name of the sender.
const FILENAME_CHARS: usize = 96;

/// `name` cut to `max` characters. If `name` has a short extension, the extension stays.
fn shorten(name: &str, max: usize) -> String {
    if name.chars().count() <= max {
        return name.to_owned();
    }
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e)
        .filter(|e| e.len() < 12 && !e.is_empty());
    match ext {
        Some(ext) => {
            let keep = max.saturating_sub(ext.len() + 1);
            format!("{}.{ext}", name.chars().take(keep).collect::<String>())
        }
        None => name.chars().take(max).collect(),
    }
}

/// Live attachments above this size wait for an explicit download. The whole file goes through
/// memory on every network, so a peer must not be able to pick the size.
const LIVE_ATTACHMENT_LIMIT: u64 = 25 * 1024 * 1024;

/// The adapter refuses an explicit download (`o` on an attachment) above this declared size.
/// Signal and `WhatsApp` hand the whole file over in memory, and nothing in a chat is worth a
/// gigabyte of it.
pub(crate) const EXPLICIT_DOWNLOAD_LIMIT: u64 = 1024 * 1024 * 1024;

/// Refuse an explicit download whose declared size is above [`EXPLICIT_DOWNLOAD_LIMIT`]. A
/// retry cannot help, so the error is permanent.
pub(crate) fn check_explicit(att: &Attachment) -> Result<()> {
    match att.size {
        Some(size) if size > EXPLICIT_DOWNLOAD_LIMIT => Err(permanent(anyhow!(
            "{} is {} and too large to fetch here",
            att.display_name(),
            tuilibr::frame::byte_size(size)
        ))),
        _ => Ok(()),
    }
}

/// The size that an automatic fetch can have: the live cap, or the cap of the adapter for
/// imports.
pub(crate) const fn fetch_limit(live: bool, import_limit: u64) -> u64 {
    if live {
        LIVE_ATTACHMENT_LIMIT
    } else {
        import_limit
    }
}

/// Whether to fetch an attachment right away. Unknown sizes count as large.
pub(crate) fn should_fetch(live: bool, size: Option<u64>, import_limit: u64) -> bool {
    size.is_some_and(|s| s <= fetch_limit(live, import_limit))
}

/// The declared size passed the policy. The bytes that arrived must stay under the same cap,
/// because the peer picks the declared size, not the real one. `None` is an explicit download.
pub(crate) fn check_fetched(len: usize, limit: Option<u64>) -> Result<()> {
    let len = u64::try_from(len).unwrap_or(u64::MAX);
    match limit {
        Some(cap) if len > cap => Err(anyhow!("attachment is {len} bytes, declared under {cap}")),
        _ => Ok(()),
    }
}

/// The file extension for a download. `open` picks the app by extension. When the mime type is
/// known, the mime type names the extension. The extension of the sender counts only for an
/// unknown or generic type. Neither must name a file that runs code or follows a link: such an
/// extension becomes `bin`.
fn extension_for(mime: &str, sender_extension: Option<&str>) -> String {
    mime_extension(mime, sender_extension)
        .or_else(|| sender_extension.map(str::to_owned))
        .filter(|extension| !is_denied(extension))
        .unwrap_or_else(|| "bin".into())
}

/// The extension of a known mime type, or `None` for an unknown or generic one, because those
/// say nothing about the content. `mime_guess` lists the extensions of a type alphabetically.
/// When the type lists the extension of the sender, that extension stays (`xls`, not `slk`).
fn mime_extension(mime: &str, sender_extension: Option<&str>) -> Option<String> {
    let essence = mime_essence(mime);
    if essence == "application/octet-stream" {
        return None;
    }
    if let Some(usual) = usual_extension(&essence) {
        return Some(usual.to_owned());
    }
    let listed = mime_guess::get_mime_extensions_str(&essence)?;
    sender_extension
        .filter(|sender| {
            listed
                .iter()
                .any(|known| known.eq_ignore_ascii_case(sender))
        })
        .or_else(|| listed.first().copied())
        .map(str::to_owned)
}

/// The type and subtype of a mime type in lower case, without parameters. Senders write
/// `text/plain; charset=utf-8` or capitals, and the exact matches must still apply.
fn mime_essence(mime: &str) -> String {
    mime.split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

/// Extensions that make `open` run a script, an installer or an app, or follow a link. A
/// sender must not pick them, and quarantine only asks once before the harm.
const DENIED_EXTENSIONS: &[&str] = &[
    "command",
    "tool",
    "sh",
    "zsh",
    "bash",
    "scpt",
    "scptd",
    "applescript",
    "terminal",
    "webloc",
    "inetloc",
    "fileloc",
    "afploc",
    "ftploc",
    "jar",
    "app",
    "pkg",
    "mpkg",
    "dmg",
    "dmgpart",
    "sparseimage",
    "img",
    "udif",
    "iso",
    "cdr",
    "toast",
    "dvdr",
    "term",
    "atloc",
    "nslloc",
    "workflow",
    "action",
    "csh",
    "tcsh",
    "ksh",
    "mobileconfig",
    "prefpane",
    "shortcut",
    "osax",
    "kext",
];

/// Whether an extension is on [`DENIED_EXTENSIONS`], in any letter case, because macOS ignores
/// the case.
fn is_denied(extension: &str) -> bool {
    DENIED_EXTENSIONS
        .iter()
        .any(|denied| denied.eq_ignore_ascii_case(extension))
}

/// `name` split into its stem and its extension, so the cache name keeps the sender's stem and
/// picks its own extension. A tail that is no plain extension stays part of the stem.
fn split_extension(name: &str) -> (&str, Option<&str>) {
    match name.rsplit_once('.') {
        Some((stem, extension))
            if !stem.is_empty()
                && !extension.is_empty()
                && extension.len() <= 16
                && extension.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            (stem, Some(extension))
        }
        _ => (name, None),
    }
}

/// The extension that macOS knows a type under. `mime_guess` lists alternatives alphabetically,
/// and its first pick for JPEG is `jfif`. `jfif` has no registered type, so `open` refuses the
/// file.
fn usual_extension(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "application/x-tgsticker" => "tgs",
        "image/heic" => "heic",
        "image/heif" => "heif",
        "image/tiff" => "tiff",
        "image/svg+xml" => "svg",
        "video/mp4" => "mp4",
        "video/quicktime" => "mov",
        "video/webm" => "webm",
        "video/3gpp" => "3gp",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "m4a",
        "audio/aac" => "aac",
        "audio/ogg" | "audio/opus" => "ogg",
        "audio/wav" | "audio/x-wav" => "wav",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        "text/vcard" => "vcf",
        "text/html" => "html",
        "text/markdown" => "md",
        "application/xml" | "text/xml" => "xml",
        "application/msword" => "doc",
        "application/vnd.ms-excel" => "xls",
        "application/vnd.ms-powerpoint" => "ppt",
        "video/mpeg" => "mpg",
        "video/x-matroska" => "mkv",
        _ => return None,
    })
}

/// Where the cache holds an attachment:
/// `<media_dir>/<network id>-<hash>-<index>-<stem>.<extension>`. The hash covers the whole
/// message id, so equal network ids of two chats (Telegram counts them from 1 in each channel)
/// get two files. The stem comes from the sender, and the extension comes from
/// [`extension_for`]. Without a name, the stem is `attachment`. The path is the same on each
/// call. The function sanitises every part that comes from the network, so the path cannot
/// leave `media_dir`.
pub(crate) fn media_path(
    media_dir: &Path,
    message_id: &str,
    index: usize,
    file_name: Option<&str>,
    mime: &str,
) -> PathBuf {
    let network_id = safe_filename(message_id.rsplit(':').next().unwrap_or("0"));
    let stamp = format!(
        "{network_id}-{:08x}",
        fnv1a(message_id.as_bytes()) & 0xffff_ffff
    );
    let base = file_name
        .map(safe_filename)
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| "attachment".to_owned());
    let (stem, sender_extension) = split_extension(&base);
    let extension = extension_for(mime, sender_extension);
    media_dir.join(format!("{stamp}-{index}-{stem}.{extension}"))
}

/// Write fetched attachment bytes to the media cache under the name that `media_path` gives
/// them.
/// The quarantine attribute goes on before the rename, so the final name never lacks it.
pub(crate) async fn save_attachment(
    media_dir: &Path,
    message_id: &str,
    index: usize,
    file_name: Option<&str>,
    mime: &str,
    bytes: &[u8],
) -> Result<PathBuf> {
    let path = media_path(media_dir, message_id, index, file_name, mime);
    let written = async {
        let part = PartFile::beside(&path).await?;
        part.write(bytes).await?;
        part.quarantine();
        part.finish().await
    };
    written
        .await
        .with_context(|| format!("write {}", path.display()))?;
    Ok(path)
}

/// Mark a downloaded attachment as a browser marks its downloads, so that Gatekeeper examines
/// an executable before it runs. The value is `<flags>;<seconds since the epoch, hex>;<agent>;`.
#[expect(unsafe_code, reason = "setxattr has no safe std wrapper")]
fn quarantine(path: &Path) -> std::io::Result<()> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let value = format!("0081;{seconds:x};schnattr;");
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: the path and the name are NUL-terminated C strings. The value pointer and its
    // length come from one live `String`. setxattr only reads them during the call.
    let result = unsafe {
        libc::setxattr(
            path.as_ptr(),
            c"com.apple.quarantine".as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            0,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// The quarantine attribute of `path`, read with the system tool, for the tests of each fetch.
#[cfg(test)]
pub(crate) fn quarantine_of(path: &Path) -> Option<String> {
    let out = std::process::Command::new("/usr/bin/xattr")
        .args(["-p", "com.apple.quarantine"])
        .arg(path)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Where the cache holds a profile or group picture: `<media>/avatars/<name>`. The name is
/// sanitised like the name of an attachment.
pub(crate) fn avatar_path(media_dir: &Path, name: &str) -> PathBuf {
    media_dir.join("avatars").join(safe_filename(name))
}

/// Cache a picture once under `<media>/avatars/<prefix>-<hash of the bytes>.img` and return its
/// path. The write goes to a temp file and then a rename (`tuilibr::files::write_atomic_unsynced`).
/// A crash then cannot leave a truncated picture, and two writers of the same picture cannot
/// clash. The hash is a fixed one, so a toolchain update does not orphan the cache. This does one
/// small plain write for each new picture, without `fsync`, so async callers accept the short
/// block. A picture that a crash loses comes again with the next import.
pub(crate) fn cache_picture(media_dir: &Path, prefix: &str, bytes: &[u8]) -> Option<PathBuf> {
    let path = avatar_path(media_dir, &format!("{prefix}-{:016x}.img", fnv1a(bytes)));
    if !path.exists() {
        let dir = path.parent()?;
        std::fs::create_dir_all(dir).ok()?;
        if first_in_run(dir) {
            sweep_in_background(dir.to_owned());
        }
        tuilibr::files::write_atomic_unsynced(&path, bytes, None).ok()?;
    }
    Some(path)
}

/// Write downloaded bytes to the media cache without blocking the runtime. The bytes go to a
/// [`PartFile`] first, so the final name only ever holds a whole file.
pub(crate) async fn write_media(path: &Path, bytes: &[u8]) -> Result<()> {
    let written = async {
        let part = PartFile::beside(path).await?;
        part.write(bytes).await?;
        part.finish().await
    };
    written
        .await
        .with_context(|| format!("write {}", path.display()))
}

/// A download under a temp name (`tuilibr::files::temp_path`) beside its place in the media
/// cache. Two fetches of one file never write into each other, and each one renames a whole file
/// into place. If this guard drops before `finish`, the temporary file goes: after an error, and
/// also after an abort of the task of the fetch.
pub(crate) struct PartFile {
    path: PathBuf,
    temporary: PathBuf,
    finished: bool,
}

impl PartFile {
    /// Make the directory of `path` and reserve a temporary name beside it. The stale temporary
    /// files of an earlier run in that directory go first.
    pub(crate) async fn beside(path: &Path) -> std::io::Result<Self> {
        if let Some(dir) = path.parent() {
            tokio::fs::create_dir_all(dir).await?;
            if first_in_run(dir) {
                let dir = dir.to_owned();
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a failed sweep only leaves old temporary files, and the new file does not depend on it"
                )]
                let _ = tokio::task::spawn_blocking(move || remove_stale_temporaries(&dir)).await;
            }
        }
        Ok(Self {
            path: path.to_owned(),
            temporary: tuilibr::files::temp_path(path)?,
            finished: false,
        })
    }

    /// The temporary path that a streaming download writes to.
    pub(crate) fn temporary(&self) -> &Path {
        &self.temporary
    }

    /// Open the temporary file for a stream. It must not exist yet, so that no other writer
    /// shares it.
    pub(crate) async fn create(&self) -> std::io::Result<tokio::fs::File> {
        tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.temporary)
            .await
    }

    /// Write all of `bytes` into the temporary file at once.
    pub(crate) async fn write(&self, bytes: &[u8]) -> std::io::Result<()> {
        use tokio::io::AsyncWriteExt as _;
        let mut file = self.create().await?;
        file.write_all(bytes).await?;
        file.flush().await
    }

    /// Mark the temporary file for Gatekeeper before the rename, so the final name never exists
    /// without the attribute. A failure only logs: the file stays usable.
    pub(crate) fn quarantine(&self) {
        if let Err(e) = quarantine(&self.temporary) {
            tracing::warn!(path = %self.path.display(), "quarantine: {e}");
        }
    }

    /// Rename the whole file into its place in the media cache.
    pub(crate) async fn finish(mut self) -> std::io::Result<()> {
        tokio::fs::rename(&self.temporary, &self.path).await?;
        self.finished = true;
        Ok(())
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if !self.finished {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a drop cannot report a failure, and the sweep of a later run deletes a temporary file that stays"
            )]
            let _ = std::fs::remove_file(&self.temporary);
        }
    }
}

/// Whether `dir` gets its first sweep in this run. Only a crash of an earlier run leaves stale
/// temporary files, because each [`PartFile`] of this run removes its own. A media directory
/// holds thousands of files, so one scan per write is too much.
fn first_in_run(dir: &Path) -> bool {
    static SWEPT: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);
    lock(&SWEPT).insert(dir.to_owned())
}

/// Sweep `dir` on the blocking pool, so that a sync caller on the runtime does not wait for the
/// scan. Outside a runtime, the sweep runs at once.
fn sweep_in_background(dir: PathBuf) {
    match tokio::runtime::Handle::try_current() {
        Ok(runtime) => drop(runtime.spawn_blocking(move || remove_stale_temporaries(&dir))),
        Err(_) => remove_stale_temporaries(&dir),
    }
}

#[cfg(test)]
mod tests {
    use anyhow::bail;

    use super::*;
    use crate::adapter::is_permanent;

    /// The names of the files in `dir`, sorted.
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn write_media_creates_the_directory_and_names_the_file_on_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("media/a.bin");
        write_media(&path, b"abc").await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
        assert_eq!(
            names_in(&dir.path().join("media")),
            ["a.bin"],
            "no temporary"
        );
        assert_eq!(
            quarantine_of(&path),
            None,
            "a picture is no download to check"
        );
        // The rename onto a directory fails after the write of the bytes.
        let err = write_media(&dir.path().join("media"), b"x")
            .await
            .unwrap_err();
        assert!(err.to_string().starts_with("write "), "{err:#}");
        assert_eq!(
            names_in(dir.path()),
            ["media"],
            "the temporary file is removed"
        );
    }

    #[tokio::test]
    async fn a_second_write_replaces_a_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        let (first, second) =
            tokio::join!(write_media(&path, b"first"), write_media(&path, b"other"));
        first.unwrap();
        second.unwrap();
        let kept = std::fs::read(&path).unwrap();
        assert!(kept == b"first" || kept == b"other", "{kept:?}");
        assert_eq!(names_in(dir.path()), ["a.bin"]);
    }

    #[tokio::test]
    async fn a_part_file_that_is_not_finished_removes_its_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cut.bin");
        let part = PartFile::beside(&path).await.unwrap();
        part.write(b"01234").await.unwrap();
        assert!(part.temporary().exists());
        assert!(part.create().await.is_err(), "no second writer shares it");
        drop(part);
        assert!(
            names_in(dir.path()).is_empty(),
            "neither the file nor its temporary"
        );
    }

    #[tokio::test]
    async fn stale_temporary_files_of_a_media_directory_go_once_per_run() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, age: u64| {
            let path = dir.path().join(name);
            let f = std::fs::File::create(&path).unwrap();
            f.set_modified(SystemTime::now() - std::time::Duration::from_secs(age))
                .unwrap();
            path
        };
        let stale = file(".1-0000-0-a.pdf.123.0.tmp", 120);
        let busy = file(".2-0000-0-b.pdf.456.0.tmp", 1);
        let old = file(".8-0000-0-g.pdf.123.0.schnattr-part", 120);
        let cached = file("3-0000-0-c.pdf", 120);
        let dotted = file("7-0000-0-report.2024.11.tmp", 120);
        write_media(&dir.path().join("4-0000-0-d.pdf"), b"%PDF")
            .await
            .unwrap();
        assert!(!stale.exists(), "a crash left it");
        assert!(busy.exists(), "another writer is at work");
        assert!(!old.exists(), "a crash of an older build left it");
        assert!(cached.exists(), "a cached file stays");
        assert!(
            dotted.exists(),
            "a cached file with digits in its name stays"
        );
        let later = file(".5-0000-0-e.pdf.123.0.tmp", 120);
        write_media(&dir.path().join("6-0000-0-f.pdf"), b"%PDF")
            .await
            .unwrap();
        assert!(later.exists(), "one sweep per directory and run");
    }

    /// Make sure that a quarantine value has the browser shape with our agent and a current time.
    fn assert_quarantined(path: &Path) {
        let value = quarantine_of(path).expect("a quarantine attribute");
        let parts: Vec<&str> = value.split(';').collect();
        assert_eq!(parts.len(), 4, "{value}");
        assert_eq!((parts[0], parts[2], parts[3]), ("0081", "schnattr", ""));
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let stamp = u64::from_str_radix(parts[1], 16).unwrap();
        assert!(now.abs_diff(stamp) < 60, "{value}");
        assert_eq!(parts[1], parts[1].to_lowercase(), "lower-case hex");
    }

    #[test]
    fn quarantine_sets_the_attribute_that_browsers_set() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tool.command");
        std::fs::write(&path, b"#!/bin/sh\n").unwrap();
        assert_eq!(quarantine_of(&path), None, "a plain write sets none");
        quarantine(&path).unwrap();
        assert_quarantined(&path);
        assert!(quarantine(&dir.path().join("missing")).is_err());
    }

    #[tokio::test]
    async fn saved_attachments_are_quarantined() {
        let dir = tempfile::tempdir().unwrap();
        let path = save_attachment(dir.path(), "signal:alice:1", 0, Some("a.pdf"), "", b"%PDF")
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"%PDF");
        assert_quarantined(&path);
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(names_in(dir.path()), [name], "no temporary");
        let err = save_attachment(&path, "signal:alice:2", 0, Some("b.pdf"), "", b"%PDF")
            .await
            .unwrap_err();
        assert!(err.to_string().starts_with("write "), "{err:#}");
    }

    #[tokio::test]
    async fn cached_files_are_fetched_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("avatars/a.img");
        let fetched = cached_file(path.clone(), async || Ok(Some(b"pic".to_vec()))).await;
        assert_eq!(fetched.as_deref(), Some(path.as_path()));
        assert_eq!(std::fs::read(&path).unwrap(), b"pic");
        let again = cached_file(path.clone(), async || bail!("must not be called")).await;
        assert_eq!(again.as_deref(), Some(path.as_path()), "existing file wins");

        let none = dir.path().join("none.img");
        assert!(
            cached_file(none.clone(), async || { Ok(None) })
                .await
                .is_none()
        );
        assert!(
            cached_file(none.clone(), async || { Ok(Some(Vec::new())) })
                .await
                .is_none(),
            "empty picture"
        );
        assert!(
            cached_file(none.clone(), async || { bail!("offline") })
                .await
                .is_none()
        );
        assert!(!none.exists());
    }

    #[test]
    fn mime_is_guessed_from_the_extension() {
        assert_eq!(mime_of_path(Path::new("a.PNG")), "image/png");
        assert_eq!(
            mime_of_path(Path::new("a.unknownext")),
            "application/octet-stream"
        );
    }

    #[tokio::test]
    async fn write_media_creates_parent_directories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deep/er/file.bin");
        write_media(&path, b"x").await.unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"x");
    }

    #[test]
    fn a_cached_picture_is_written_once_under_a_stable_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = cache_picture(dir.path(), "contact", b"png").unwrap();
        assert!(path.starts_with(dir.path().join("avatars")));
        assert_eq!(std::fs::read(&path).unwrap(), b"png");
        assert_eq!(cache_picture(dir.path(), "contact", b"png"), Some(path));
        assert_eq!(
            std::fs::read_dir(dir.path().join("avatars"))
                .unwrap()
                .count(),
            1
        );
    }

    #[test]
    fn media_path_stays_inside_the_cache_dir() {
        let dir = Path::new("/cache/whatsapp");
        let p = media_path(
            dir,
            "whatsapp:x@s.whatsapp.net:../../etc",
            0,
            Some("../../passwd"),
            "text/plain",
        );
        assert!(p.starts_with(dir));
        assert_eq!(p.components().count(), dir.components().count() + 1);
        let p = media_path(
            dir,
            "signal:+49:1700000000000",
            2,
            Some("photo.JPG"),
            "image/jpeg",
        );
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("1700000000000-") && name.ends_with("-2-photo.jpg"),
            "{name}"
        );
        let p = media_path(dir, "signal:+49:17", 0, None, "image/png");
        assert!(p.extension().is_some_and(|e| e == "png"));
    }

    #[test]
    fn media_paths_differ_per_chat_and_stay_the_same_per_call() {
        let dir = Path::new("/cache/telegram");
        let first = media_path(dir, "telegram:-100:5", 0, None, "image/png");
        let other_chat = media_path(dir, "telegram:-200:5", 0, None, "image/png");
        assert_ne!(first, other_chat, "channel ids count from 1 in each chat");
        assert_eq!(
            first,
            media_path(dir, "telegram:-100:5", 0, None, "image/png")
        );
    }

    /// The file name that `media_path` gives a sender's name and mime type.
    fn cached_name(file_name: &str, mime: &str) -> String {
        let path = media_path(
            Path::new("/cache/signal"),
            "signal:+49:17",
            0,
            Some(file_name),
            mime,
        );
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        name.split_once("-0-").unwrap().1.to_owned()
    }

    #[test]
    fn the_mime_type_names_the_extension_over_a_dotted_name() {
        assert_eq!(cached_name("holiday.terminal", "image/png"), "holiday.png");
        assert_eq!(cached_name("holiday.webloc", "image/jpeg"), "holiday.jpg");
        assert_eq!(cached_name("IMG.jfif", "image/jpeg"), "IMG.jpg");
        assert_eq!(cached_name("x.\u{202e}gpj", "image/png"), "x._gpj.png");
    }

    #[test]
    fn a_denied_extension_with_an_unknown_mime_type_becomes_bin() {
        assert_eq!(
            cached_name("run.command", "application/octet-stream"),
            "run.bin"
        );
        assert_eq!(
            cached_name("link.WEBLOC", "application/x-unknown-thing"),
            "link.bin"
        );
        assert_eq!(cached_name("installer.pkg", ""), "installer.bin");
        assert_eq!(
            cached_name("script.sh", "application/x-sh"),
            "script.bin",
            "a mime type cannot name a denied extension either"
        );
        for opened_by_one_key in [
            "img",
            "udif",
            "iso",
            "cdr",
            "toast",
            "dvdr",
            "dmgpart",
            "sparseimage",
            "term",
            "atloc",
            "nslloc",
        ] {
            assert_eq!(
                cached_name(
                    &format!("x.{opened_by_one_key}"),
                    "application/octet-stream"
                ),
                "x.bin"
            );
        }
        assert_eq!(
            cached_name("disk.iso", "application/x-iso9660-image"),
            "disk.bin"
        );
    }

    #[test]
    fn a_plain_document_keeps_its_extension_and_its_stem() {
        assert_eq!(cached_name("report.pdf", "application/pdf"), "report.pdf");
        assert_eq!(
            cached_name("notes.2026.odt", "application/octet-stream"),
            "notes.2026.odt"
        );
        assert_eq!(cached_name("archive.tar.zst", ""), "archive.tar.zst");
        assert_eq!(
            cached_name("noext", "application/octet-stream"),
            "noext.bin"
        );
        assert_eq!(cached_name(".hidden", "text/plain"), ".hidden.txt");
    }

    #[test]
    fn the_extension_of_the_sender_stays_when_the_mime_type_lists_it() {
        // mime_guess lists the extensions of a type alphabetically: `slk` before `xls`.
        assert_eq!(
            cached_name("budget.xls", "application/vnd.ms-excel"),
            "budget.xls"
        );
        assert_eq!(
            cached_name("deck.ppt", "application/vnd.ms-powerpoint"),
            "deck.ppt"
        );
        assert_eq!(cached_name("busy.IFB", "text/calendar"), "busy.IFB");
        assert_eq!(cached_name("clip.mpg", "video/mpeg"), "clip.mpg");
        assert_eq!(cached_name("data.xml", "application/xml"), "data.xml");
        assert_eq!(cached_name("data.xml", "text/xml"), "data.xml");
        assert_eq!(cached_name("page.shtml", "text/html"), "page.html");
        assert_eq!(
            cached_name("budget", "application/vnd.ms-excel"),
            "budget.xls"
        );
        assert_eq!(
            cached_name("holiday.slk", "image/png"),
            "holiday.png",
            "an extension the type does not list is replaced"
        );
        assert_eq!(cached_name("run.csh", "application/x-csh"), "run.bin");
    }

    #[test]
    fn parameters_and_capitals_of_a_mime_type_are_ignored() {
        assert_eq!(
            cached_name("report.pdf", "Application/Octet-Stream"),
            "report.pdf"
        );
        assert_eq!(
            cached_name("report.pdf", "application/octet-stream; charset=binary"),
            "report.pdf"
        );
        assert_eq!(
            cached_name("notes.txt", "text/plain; charset=utf-8"),
            "notes.txt"
        );
        assert_eq!(cached_name("voice", "audio/ogg; codecs=opus"), "voice.ogg");
        assert_eq!(cached_name("IMG", "IMAGE/JPEG"), "IMG.jpg");
    }

    #[test]
    fn extension_for_jpeg_is_jpg_not_jfif() {
        // The first choice of mime_guess for JPEG is "jfif". macOS cannot open that extension.
        assert_eq!(extension_for("image/jpeg", None), "jpg");
        assert_eq!(extension_for("video/quicktime", None), "mov");
        assert_eq!(extension_for("audio/ogg", None), "ogg");
        assert_eq!(extension_for("application/x-tgsticker", None), "tgs");
        assert_eq!(extension_for("application/x-unknown-thing", None), "bin");
    }

    #[test]
    fn fetch_policy_caps_live_and_unknown_sizes() {
        assert!(should_fetch(true, Some(1024), 5));
        assert!(!should_fetch(true, Some(LIVE_ATTACHMENT_LIMIT + 1), 5));
        assert!(!should_fetch(true, None, 5));
        assert!(should_fetch(false, Some(5), 5));
        assert!(!should_fetch(false, Some(6), 5));
    }

    #[test]
    fn an_explicit_download_above_the_limit_is_refused_for_good() {
        let mut att = Attachment::new("m:a0".into(), "video/mp4");
        assert!(
            check_explicit(&att).is_ok(),
            "unknown size: the fetch decides"
        );
        att.size = Some(EXPLICIT_DOWNLOAD_LIMIT);
        check_explicit(&att).unwrap();
        att.size = Some(EXPLICIT_DOWNLOAD_LIMIT + 1);
        let err = check_explicit(&att).unwrap_err();
        assert!(is_permanent(&err), "{err:#}");
    }

    #[test]
    fn fetched_bytes_must_stay_under_the_declared_cap() {
        check_fetched(5, Some(5)).unwrap();
        assert!(check_fetched(6, Some(5)).is_err());
        check_fetched(usize::MAX, None).unwrap();
    }

    #[test]
    fn a_fetched_file_is_attached_and_a_failure_leaves_the_attachment_bare() {
        let mut att = Attachment::new("signal:+49:1:0".into(), "image/png");
        attach_fetched(&mut att, "signal", Err(anyhow!("offline")));
        assert_eq!(att.local_path, None);
        attach_fetched(&mut att, "signal", Ok(PathBuf::from("/tmp/a.png")));
        assert_eq!(att.local_path.as_deref(), Some(Path::new("/tmp/a.png")));
    }

    #[test]
    fn avatar_paths_are_sanitised_under_avatars() {
        let dir = Path::new("/m");
        assert_eq!(avatar_path(dir, "u-1.img"), dir.join("avatars/u-1.img"));
        assert_eq!(avatar_path(dir, "../x/y"), dir.join("avatars/.._x_y"));
    }

    #[test]
    fn a_long_name_is_cut_but_keeps_a_short_extension() {
        let long = format!("{}.pdf", "a".repeat(200));
        let safe = safe_filename(&long);
        assert_eq!(safe.chars().count(), FILENAME_CHARS);
        assert!(safe.ends_with("a.pdf"), "{safe}");
        let no_extension = safe_filename(&"b".repeat(200));
        assert_eq!(no_extension, "b".repeat(FILENAME_CHARS));
        // A long "extension" is part of the name, so the function cuts it with the rest.
        let long_tail = safe_filename(&format!("{}.{}", "c".repeat(100), "d".repeat(20)));
        assert_eq!(long_tail.chars().count(), FILENAME_CHARS);
        assert!(long_tail.starts_with("cccc"), "{long_tail}");
    }

    #[tokio::test]
    async fn write_media_fails_when_the_directory_cannot_be_made() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("plain");
        std::fs::write(&file, b"x").unwrap();
        assert!(write_media(&file.join("sub/a.bin"), b"abc").await.is_err());
    }

    #[test]
    fn safe_filename_whitelists() {
        assert_eq!(safe_filename("a b/c\\d.png"), "a_b_c_d.png");
        assert_eq!(safe_filename(".."), "..");
    }
}
