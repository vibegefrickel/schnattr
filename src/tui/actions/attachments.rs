//! Clipboard, attachments and pictures.

use crate::{
    config::Config,
    ipc::{Request, Response},
    model::{Attachment, Message},
};

use std::{
    path::PathBuf,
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
pub fn yank(app: &mut App) {
    let Some(m) = app.timeline.messages.get(app.timeline.cursor) else {
        return;
    };
    let body = m.body.clone();
    std::thread::spawn(move || {
        use std::io::Write as _;
        if let Ok(mut child) = std::process::Command::new("pbcopy")
            .stdin(std::process::Stdio::piped())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(body.as_bytes());
            }
            let _ = child.wait();
        }
    });
    app.status.text = "Yanked".into();
}

/// What `o` does with a message.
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

/// `o` / enter: open an attachment of the message (`opening`), else its first link. The TUI
/// downloads a missing file first.
pub fn open_attachment(app: &mut App) {
    let Some(m) = app.timeline.messages.get(app.timeline.cursor).cloned() else {
        return;
    };
    match opening(&app.cfg, &m) {
        None => {}
        Some(Opening::Link(url)) => app.status.text = launch("open", &[url]),
        Some(Opening::Gallery { index, cmd }) => super::gallery::open(app, &m, index, cmd),
        Some(Opening::Pictures(cmd)) => open_pictures(app, &m, &cmd),
        Some(Opening::File { index, cmd }) => open_file(app, &m, index, cmd),
    }
}

/// The opener for `m`. The first available picture or video opens, else the first attachment
/// (`opened_index`). An `[open]` entry for its mime type wins. Else a picture or a video opens the
/// gallery of the chat, when the config names one. Each other file opens in Quick Look.
pub(in crate::tui) fn opening(cfg: &Config, m: &Message) -> Option<Opening> {
    let Some(index) = opened_index(m) else {
        return first_link(&m.body).map(|url| Opening::Link(url.to_owned()));
    };
    let att = &m.attachments[index];
    let configured = configured_opener(cfg, &att.mime);
    if configured.is_none()
        && (att.is_image() || att.is_video())
        && let Some(gallery) = &cfg.gallery
    {
        return Some(Opening::Gallery {
            index,
            cmd: gallery.clone(),
        });
    }
    let cmd = configured.unwrap_or_else(|| QUICK_LOOK.to_owned());
    Some(if att.is_image() {
        Opening::Pictures(cmd)
    } else {
        Opening::File { index, cmd }
    })
}

/// Attachment `index` of `m` in `cmd`, after a download when the file is missing.
fn open_file(app: &mut App, m: &Message, index: usize, cmd: String) {
    let att = &m.attachments[index];
    match att.local_path.clone() {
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
    let ready: Vec<PathBuf> = pictures
        .iter()
        .filter_map(|a| a.local_path.clone())
        .collect();
    let missing: Vec<&Attachment> = pictures
        .iter()
        .copied()
        .filter(|a| a.local_path.is_none() && a.remote_ref.is_some())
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
    use std::process::Stdio;
    let shown = args
        .iter()
        .map(|a| a.as_ref().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    let mut words = cmd.split_whitespace();
    let program = words.next().unwrap_or("open");
    let spawned = std::process::Command::new(program)
        .args(words)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match spawned {
        Ok(child) => {
            crate::tui::start::reap(child, program);
            format!("{cmd} {shown}")
        }
        Err(e) => format!("{cmd} {shown}: {e}"),
    }
}

/// Quick Look, the preview that a space in Finder shows. It opens at once and closes with esc.
/// It shows pictures, PDFs, audio and documents, and it adds no voice message to Music.
const QUICK_LOOK: &str = "qlmanage -p";

/// The `[open]` command for a mime type: exact, then `family/*`.
fn configured_opener(cfg: &Config, mime: &str) -> Option<String> {
    let family = mime.split('/').next().unwrap_or_default();
    cfg.open
        .get(mime)
        .or_else(|| cfg.open.get(&format!("{family}/*")))
        .cloned()
}
