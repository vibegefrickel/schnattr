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

/// `o` / enter: show every picture of the message together, else open its first other
/// attachment, else its first link. The TUI downloads missing files first.
pub fn open_attachment(app: &mut App) {
    let Some(m) = app.timeline.messages.get(app.timeline.cursor).cloned() else {
        return;
    };
    if m.attachments.iter().any(Attachment::is_image) {
        open_pictures(app, &m);
        return;
    }
    let Some(att) = m.attachments.first() else {
        if let Some(url) = first_link(&m.body) {
            app.status.text = launch("open", &[url]);
        }
        return;
    };
    let cmd = opener(&app.cfg, &att.mime);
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

/// The pictures of `m`. When nothing is missing, the pictures on disk show at once. Else the
/// TUI downloads each missing picture. When the last path arrives, the whole set shows.
fn open_pictures(app: &mut App, m: &Message) {
    let pictures: Vec<&Attachment> = m.attachments.iter().filter(|a| a.is_image()).collect();
    let mime = pictures.first().map(|a| a.mime.clone()).unwrap_or_default();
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
            show_pictures(app, &mime, &ready);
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
        let (paths, arrived, mime) = (Arc::clone(&paths), Arc::clone(&arrived), mime.clone());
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
                out.push(Msg::Pictures { mime, paths });
            }
            out
        });
    }
}

/// Show pictures that are on disk: one in the `[open]` opener for `mime`. If the config names
/// a `gallery` command, several go to that command. The command starts detached with all paths
/// at once, so the viewer shows them together.
pub fn show_pictures(app: &mut App, mime: &str, paths: &[PathBuf]) {
    let cmd = match (paths, &app.cfg.gallery) {
        ([_, _, ..], Some(gallery)) => gallery.clone(),
        _ => opener(&app.cfg, mime),
    };
    app.status.text = launch(&cmd, paths);
}

/// The first web link in a message body.
pub(in crate::tui) fn first_link(body: &str) -> Option<&str> {
    body.split_whitespace()
        .find(|w| w.starts_with("http://") || w.starts_with("https://"))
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
/// For a look at one picture or PDF, it is better than an application window.
const QUICK_LOOK: &str = "qlmanage -p";

/// Command for a mime type from `[open]` in the config: exact, then `family/*`, else Quick
/// Look for pictures and PDFs and `open` for the rest.
pub(in crate::tui) fn opener(cfg: &Config, mime: &str) -> String {
    if let Some(c) = cfg.open.get(mime) {
        return c.clone();
    }
    let family = mime.split('/').next().unwrap_or_default();
    if let Some(c) = cfg.open.get(&format!("{family}/*")) {
        return c.clone();
    }
    if family == "image" || mime == "application/pdf" {
        QUICK_LOOK.to_owned()
    } else {
        "open".to_owned()
    }
}
