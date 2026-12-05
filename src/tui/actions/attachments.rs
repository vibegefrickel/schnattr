//! Clipboard, attachments and pictures.

use crate::{
    config::Config,
    ipc::{Request, Response},
    model::{Attachment, Message},
};

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use crate::tui::{
    App,
    tasks::{self, Msg},
};

/// `y`: copy the selected message's text with `pbcopy`.
pub(crate) fn yank(app: &mut App) {
    let Some(m) = app.timeline.messages.get(app.timeline.cursor) else {
        return;
    };
    let body = m.body.clone();
    std::thread::spawn(move || {
        if let Err(e) = tuilibr::programs::copy("pbcopy", &body) {
            tracing::debug!("pbcopy: {e}");
        }
    });
    app.status.text = "Yanked".into();
}

/// What `o`, enter or `l` does with a message.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::tui) enum Opening {
    /// The gallery of the chat, on attachment `index`.
    Gallery { index: usize, cmd: String },
    /// Every picture of the message in one start of the command.
    Pictures(String),
    /// Attachment `index` in the command.
    File { index: usize, cmd: String },
    /// The first link of the body in `open`.
    Link(String),
}

/// Enter or `l`: open an attachment of the message (`opening`), else its first link. A picture or
/// a video opens the gallery. The TUI downloads a missing file first.
pub(crate) fn open_attachment(app: &mut App) {
    open_with(app, true);
}

/// `o`: open the attachment outside schnattr, in its opener or Quick Look, never in the gallery
/// (decision 14 of tuilibr: `o` opens outside the app).
pub(crate) fn open_outside(app: &mut App) {
    open_with(app, false);
}

/// Open the attachment or the link of the message under the cursor, with or without the gallery.
fn open_with(app: &mut App, gallery: bool) {
    let Some(m) = app.timeline.messages.get(app.timeline.cursor).cloned() else {
        return;
    };
    match opening(&app.cfg, gallery, &m) {
        None => {}
        Some(Opening::Link(url)) => app.status.text = launch("open", &[url]),
        Some(Opening::Gallery { index, cmd }) => super::gallery::open(app, &m, index, cmd),
        Some(Opening::Pictures(cmd)) => open_pictures(app, &m, &cmd),
        Some(Opening::File { index, cmd }) => open_file(app, &m, index, cmd),
    }
}

/// The opener for `m`. The first available picture or video opens, else the first attachment
/// (`opened_index`). An `[open]` entry for its mime type wins. Else a picture or a video opens the
/// gallery of the chat, when `gallery` is true and the config names one. Else a video plays
/// (`video_player`), and each other file opens in Quick Look.
pub(in crate::tui) fn opening(cfg: &Config, gallery: bool, m: &Message) -> Option<Opening> {
    let Some(index) = opened_index(m) else {
        return first_link(&m.body).map(|url| Opening::Link(url.to_owned()));
    };
    let att = &m.attachments[index];
    let configured = configured_opener(cfg, &att.mime);
    if configured.is_none()
        && gallery
        && (att.is_image() || att.is_video())
        && let Some(gallery) = &cfg.gallery
    {
        return Some(Opening::Gallery {
            index,
            cmd: gallery.clone(),
        });
    }
    let cmd = configured.unwrap_or_else(|| {
        if att.is_video() {
            video_player().to_owned()
        } else {
            QUICK_LOOK.to_owned()
        }
    });
    Some(if att.is_image() {
        Opening::Pictures(cmd)
    } else {
        Opening::File { index, cmd }
    })
}

/// Attachment `index` of `m` in `cmd`, after a download when the file is missing.
fn open_file(app: &mut App, m: &Message, index: usize, cmd: String) {
    let att = &m.attachments[index];
    match on_disk(att) {
        Some(path) => app.status.text = launch(&cmd, &[path]),
        None if att.remote_ref.is_some() => {
            app.status.text = format!("Downloading {}…", att.display_name());
            let req = Request::Download {
                message_id: m.id.clone(),
                attachment_id: att.id.clone(),
            };
            app.tasks
                .request_or_report(req, "download", move |resp| match resp {
                    Response::Path(path) => Some(Msg::Status(launch(&cmd, &[path]))),
                    _ => None,
                });
        }
        None => app.status.text = "Attachment is not available".into(),
    }
}

/// The attachment that `o` opens: the first picture or video that is on disk or can download.
/// When the message has none, it is the first attachment.
fn opened_index(m: &Message) -> Option<usize> {
    let atts = &m.attachments;
    atts.iter()
        .position(|a| {
            (a.is_image() || a.is_video()) && (a.remote_ref.is_some() || on_disk(a).is_some())
        })
        .or_else(|| (!atts.is_empty()).then_some(0))
}

/// The file of `att` when it is on disk. The cache trim can remove a file that a loaded
/// message still names.
pub(super) fn on_disk(att: &Attachment) -> Option<PathBuf> {
    att.local_path.clone().filter(|path| path.exists())
}

/// The pictures of `m`. When nothing is missing, the pictures on disk show at once. Else the
/// TUI downloads each missing picture. When the last path arrives, the whole set shows.
fn open_pictures(app: &mut App, m: &Message, cmd: &str) {
    let pictures: Vec<&Attachment> = m.attachments.iter().filter(|a| a.is_image()).collect();
    let ready: Vec<PathBuf> = pictures.iter().copied().filter_map(on_disk).collect();
    let missing: Vec<&Attachment> = pictures
        .iter()
        .copied()
        .filter(|a| on_disk(a).is_none() && a.remote_ref.is_some())
        .collect();
    if missing.is_empty() {
        if ready.is_empty() {
            app.status.text = "Attachment is not available".into();
        } else {
            app.status.text = launch(cmd, &ready);
        }
        return;
    }
    let total = missing.len();
    app.status.text = format!("Downloading {total} of {} pictures…", pictures.len());
    let paths = Arc::new(Mutex::new(ready));
    let arrived = Arc::new(AtomicUsize::new(0));
    for att in missing {
        let req = Request::Download {
            message_id: m.id.clone(),
            attachment_id: att.id.clone(),
        };
        let (paths, arrived, cmd) = (Arc::clone(&paths), Arc::clone(&arrived), cmd.to_owned());
        app.tasks.request(req, move |res| {
            // The TUI reports and counts a failed download, so the pictures that came still
            // show. A progress line does not overwrite its message.
            let mut out = Vec::new();
            let done = arrived.fetch_add(1, Ordering::SeqCst) + 1;
            match res {
                Ok(Response::Path(path)) => {
                    if let Ok(mut paths) = paths.lock() {
                        paths.push(path);
                    }
                    if done < total {
                        out.push(Msg::Status(format!(
                            "downloaded {done} of {total} pictures…"
                        )));
                    }
                }
                Ok(_) => {}
                Err(e) => out.push(tasks::failed("download", &e)),
            }
            if done == total
                && let Some(paths) = paths.lock().ok().map(|mut p| std::mem::take(&mut *p))
                && !paths.is_empty()
            {
                out.push(Msg::Status(launch(&cmd, &paths)));
            }
            out
        });
    }
}

/// `S`: save every attachment of the selected message to the Downloads folder. A file on disk
/// copies at once, and a missing file downloads first. The long text of a Signal message is the
/// body already, so it stays out.
pub(crate) fn save_attachments(app: &mut App) {
    let Some(m) = app.timeline.messages.get(app.timeline.cursor).cloned() else {
        return;
    };
    let files: Vec<&Attachment> = m.attachments.iter().filter(|a| !a.is_long_text()).collect();
    if files.is_empty() {
        app.status.text = "No attachment to save".into();
        return;
    }
    let downloads = app.paths.downloads_dir.clone();
    let total = files.len();
    let tally = Arc::new(Mutex::new(Tally::new(total)));
    let mut missing = Vec::new();
    let mut status = None;
    for att in files {
        let name = att.display_name();
        status = match on_disk(att) {
            Some(path) => record(&tally, save_copy(&downloads, &name, &path)),
            None if att.remote_ref.is_some() => {
                missing.push(att);
                None
            }
            None => record(&tally, Err(format!("{name} is not available"))),
        };
    }
    if missing.is_empty() {
        app.status.text = status.unwrap_or_default();
        return;
    }
    let fetched = missing.len();
    app.status.text = format!("Downloading {fetched} of {total} files…");
    for att in missing {
        let req = Request::Download {
            message_id: m.id.clone(),
            attachment_id: att.id.clone(),
        };
        let (tally, downloads, name) = (Arc::clone(&tally), downloads.clone(), att.display_name());
        app.tasks.request(req, move |res| {
            let saved = match res {
                Ok(Response::Path(path)) => save_copy(&downloads, &name, &path),
                Ok(_) => Err(format!("{name}: unexpected answer")),
                Err(e) => Err(tasks::failure_text("download", &e)),
            };
            record(&tally, saved).map(Msg::Status)
        });
    }
}

/// The count of one `S`: how many files are done and saved, and the last error.
struct Tally {
    total: usize,
    done: usize,
    saved: usize,
    error: Option<String>,
}

impl Tally {
    const fn new(total: usize) -> Self {
        Self {
            total,
            done: 0,
            saved: 0,
            error: None,
        }
    }

    /// The status line, once every file is done. One line names the last error only.
    fn report(&self) -> String {
        let files = if self.total == 1 { "file" } else { "files" };
        match &self.error {
            None => format!("Saved {} {files} to Downloads", self.saved),
            Some(e) => format!(
                "Saved {} of {} {files} to Downloads: {e}",
                self.saved, self.total
            ),
        }
    }
}

/// Count one `saved` file and give the report when it was the last one.
fn record(tally: &Mutex<Tally>, saved: Result<PathBuf, String>) -> Option<String> {
    let mut tally = tally.lock().ok()?;
    tally.done += 1;
    match saved {
        Ok(_) => tally.saved += 1,
        Err(e) => tally.error = Some(e),
    }
    (tally.done == tally.total).then(|| tally.report())
}

/// Copy `source` into `downloads` as `name`, beside an earlier file of that name. The copy keeps
/// the quarantine attribute, as a copy in Finder does.
fn save_copy(downloads: &Path, name: &str, source: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(downloads).map_err(|e| format!("{}: {e}", downloads.display()))?;
    let target = free_name(downloads, &download_name(name));
    std::fs::copy(source, &target)
        .map(|_| target)
        .map_err(|e| format!("{name}: {e}"))
}

/// A file name for the Downloads folder: the name as the sender gave it, without a directory
/// and without a leading dot, so the file shows in Finder.
pub(in crate::tui) fn download_name(name: &str) -> String {
    let base = name
        .rsplit(['/', ':'])
        .next()
        .unwrap_or(name)
        .trim()
        .trim_start_matches('.');
    if base.is_empty() {
        "attachment".to_owned()
    } else {
        base.to_owned()
    }
}

/// `name` in `dir`, or `name 2`, `name 3`, … before the extension, when the name is taken.
pub(in crate::tui) fn free_name(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, format!(".{extension}")),
        _ => (name, String::new()),
    };
    (2..=FREE_NAME_TRIES)
        .map(|n| dir.join(format!("{stem} {n}{extension}")))
        .find(|path| !path.exists())
        .unwrap_or(first)
}

/// How many numbered names `free_name` tries. After that many copies, the copy overwrites.
const FREE_NAME_TRIES: usize = 10_000;

/// The first web link in a message body, without the punctuation of the sentence around it.
pub(in crate::tui) fn first_link(body: &str) -> Option<&str> {
    body.split_whitespace()
        .find(|w| w.starts_with("http://") || w.starts_with("https://"))
        .map(trim_punctuation)
}

/// A word without the sentence punctuation after a link. A closing bracket stays when the link
/// opens one itself, because Wikipedia names end in `_(film)`.
fn trim_punctuation(word: &str) -> &str {
    let mut link = word;
    loop {
        let trimmed = link.trim_end_matches(['.', ',', ';', ':', '!', '?', '\'', '"']);
        let trimmed = match trimmed.chars().next_back() {
            Some(close @ (')' | ']' | '}' | '>')) => {
                let open = match close {
                    ')' => '(',
                    ']' => '[',
                    '}' => '{',
                    _ => '<',
                };
                if trimmed.matches(open).count() < trimmed.matches(close).count() {
                    trimmed.strip_suffix(close).unwrap_or(trimmed)
                } else {
                    trimmed
                }
            }
            _ => trimmed,
        };
        if trimmed.len() == link.len() {
            return link;
        }
        link = trimmed;
    }
}

/// Start `cmd args…` detached and say what happened for the status line. `cmd` is a command
/// line from `[open]`: its words (split at whitespace, no quoting) are the program and its first
/// arguments. The child gets no part of the terminal, so a player cannot read the keys of the
/// TUI or write over its screen.
pub(in crate::tui) fn launch(cmd: &str, args: &[impl AsRef<std::ffi::OsStr>]) -> String {
    let shown = args
        .iter()
        .map(|a| a.as_ref().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    let mut words = cmd.split_whitespace();
    let program = words.next().unwrap_or("open");
    let name = program.to_owned();
    let all = words
        .map(std::ffi::OsStr::new)
        .chain(args.iter().map(AsRef::as_ref));
    let launched = tuilibr::programs::launch(program, all, move |exit| match exit {
        Ok(status) if !status.success() => tracing::debug!("{name} exited with {status}"),
        Ok(_) => {}
        Err(e) => tracing::debug!("waiting for {name} failed: {e}"),
    });
    match launched {
        Ok(()) => format!("{cmd} {shown}"),
        Err(e) => format!("{cmd} {shown}: {e}"),
    }
}

/// Quick Look, the preview that a space in Finder shows. It opens at once and closes with esc.
/// It shows pictures, PDFs, audio and documents, and it adds no voice message to Music.
const QUICK_LOOK: &str = "qlmanage -p";

/// mpv in its own window, as yazi and youtr play a video. `qlmanage -p` ends with an exception
/// on a video on macOS 26 (`highlightedTimeRanges`), so a video never goes to Quick Look.
const MPV: &str = "mpv --force-window";

/// The player of a video without an `[open]` entry and without a gallery: mpv when it is on
/// PATH, else `open`, which hands the video to the default app of macOS.
pub(in crate::tui) fn video_player() -> &'static str {
    if crate::macos::binary_on_path("mpv", std::env::var_os("PATH").as_deref()).is_some() {
        MPV
    } else {
        "open"
    }
}

/// The `[open]` command for a mime type: exact, then `family/*`.
fn configured_opener(cfg: &Config, mime: &str) -> Option<String> {
    let family = mime.split('/').next().unwrap_or_default();
    cfg.open
        .get(mime)
        .or_else(|| cfg.open.get(&format!("{family}/*")))
        .cloned()
}
