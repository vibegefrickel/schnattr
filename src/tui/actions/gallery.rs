//! `o` on a picture or a video: the gallery of the whole chat in the `gallery` command.
//!
//! The command gets one file, and the viewer (phewr) shows the folder of that file in the order
//! of the names. So the TUI writes one folder per chat with links that it names in chat order.

use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use super::attachments::{launch, on_disk};
use crate::{
    adapters::common::fnv1a,
    ipc::{Request, Response},
    model::{ConvId, MediaItem, Message},
    tui::{
        App,
        tasks::{self, Msg},
    },
};

/// The fewest digits of a link name. phewr sorts by name, so each name has the same width.
const NAME_DIGITS: usize = 5;

/// A temporary folder older than this is a leftover of a TUI that stopped during a write.
const LEFTOVER_AGE: Duration = Duration::from_secs(60);

/// Makes the names of the temporary folders of this process unique.
static COUNTER: AtomicU64 = AtomicU64::new(0);

/// One write at a time. Two fast presses of `o` give two writes, and the second rename
/// into the place of the folder fails while the first one is not complete.
static WRITING: Mutex<()> = Mutex::new(());

/// Open attachment `index` of `m` in the gallery of its chat. The cache trim can remove a file
/// that a loaded message still names, so a file that is not on disk downloads first.
pub(super) fn open(app: &mut App, m: &Message, index: usize, cmd: String) {
    let att = &m.attachments[index];
    let conv = m.conv.clone();
    let message_id = m.id.clone();
    match on_disk(att) {
        Some(path) => {
            let item = MediaItem {
                message_id,
                index,
                path,
            };
            show(app, conv, item, cmd);
        }
        None if att.remote_ref.is_some() => {
            app.status.text = format!("Downloading {}…", att.display_name());
            let req = Request::Download {
                message_id: message_id.clone(),
                attachment_id: att.id.clone(),
            };
            app.tasks
                .request_or_report(req, "download", move |resp| match resp {
                    Response::Path(path) => Some(Msg::Gallery {
                        conv,
                        item: MediaItem {
                            message_id,
                            index,
                            path,
                        },
                        cmd,
                    }),
                    _ => None,
                });
        }
        None => app.status.text = "Attachment is not available".into(),
    }
}

/// Ask the daemon for the cached media of `conv`, write the folder, then start `cmd` on the
/// link of `opened`. The folder holds one link per cached file of the chat, so the write
/// runs on the blocking pool.
pub fn show(app: &App, conv: ConvId, opened: MediaItem, cmd: String) {
    let root = app.paths.gallery_dir();
    let tx = app.tasks.sender();
    let req = Request::ChatMedia { conv: conv.clone() };
    app.tasks
        .request_or_report(req, "gallery", move |resp| match resp {
            Response::ChatMedia(items) => {
                tokio::task::spawn_blocking(move || {
                    let msg = match write_folder(&root, &conv, &opened, items) {
                        Ok(link) => Msg::Status(launch(&cmd, &[link])),
                        Err(e) => tasks::failed("gallery", &e.into()),
                    };
                    let _ = tx.send(msg);
                });
                None
            }
            _ => None,
        });
}

/// The folder of the gallery of `conv`. The name has no spaces, because `launch` splits the
/// command line at whitespace.
pub(in crate::tui) fn folder(root: &Path, conv: &ConvId) -> PathBuf {
    root.join(format!("{:016x}", fnv1a(conv.to_string().as_bytes())))
}

/// Write the gallery folder of `conv` again with one link per item in chat order. The link of
/// `opened` is the answer. When `items` does not hold `opened`, its link comes last. A file
/// that is not on disk gives no link, so no link in the folder dangles.
fn write_folder(
    root: &Path,
    conv: &ConvId,
    opened: &MediaItem,
    mut items: Vec<MediaItem>,
) -> io::Result<PathBuf> {
    let selected = match items
        .iter()
        .position(|i| i.message_id == opened.message_id && i.index == opened.index)
    {
        Some(n) => n,
        None if opened.path.exists() => {
            items.push(opened.clone());
            items.len() - 1
        }
        None => {
            let gone = format!("{} is not on disk", opened.path.display());
            return Err(io::Error::new(io::ErrorKind::NotFound, gone));
        }
    };
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    std::fs::create_dir_all(root)?;
    remove_leftovers(root);
    let width = items.len().to_string().len().max(NAME_DIGITS);
    let names: Vec<String> = items
        .iter()
        .enumerate()
        .map(|(n, item)| link_name(n + 1, width, &item.path))
        .collect();
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let fresh = root.join(format!(".{}.{counter}.new", std::process::id()));
    let written = std::fs::create_dir(&fresh).and_then(|()| {
        items
            .iter()
            .zip(&names)
            .try_for_each(|(item, name)| std::os::unix::fs::symlink(&item.path, fresh.join(name)))
    });
    let dir = folder(root, conv);
    if let Err(e) = written.and_then(|()| replace(&fresh, &dir)) {
        let _ = std::fs::remove_dir_all(&fresh);
        return Err(e);
    }
    Ok(dir.join(&names[selected]))
}

/// The name of link `n`: the zero-padded number and the lower-case extension of the target.
fn link_name(n: usize, width: usize, target: &Path) -> String {
    match target.extension() {
        Some(ext) => format!("{n:0width$}.{}", ext.to_string_lossy().to_lowercase()),
        None => format!("{n:0width$}"),
    }
}

/// Put `fresh` in the place of `dir`. A viewer can still show the old folder, so the old
/// folder goes away only after the new links are complete.
fn replace(fresh: &Path, dir: &Path) -> io::Result<()> {
    let old = fresh.with_extension("old");
    match std::fs::rename(dir, &old) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    std::fs::rename(fresh, dir)?;
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// Remove the temporary folders that a stopped TUI left in `root`.
fn remove_leftovers(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > LEFTOVER_AGE));
        if entry.file_name().to_string_lossy().starts_with('.') && old {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An item of message `m` at `path`.
    fn item(index: usize, path: &Path) -> MediaItem {
        MediaItem {
            message_id: "m".into(),
            index,
            path: path.to_owned(),
        }
    }

    #[test]
    fn writes_of_one_chat_at_the_same_time_all_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("gallery");
        let conv: ConvId = "signal:alice".parse().unwrap();
        let items: Vec<MediaItem> = (0..50)
            .map(|i| {
                let path = dir.path().join(format!("{i}.jpg"));
                std::fs::write(&path, b"jpg").unwrap();
                item(i, &path)
            })
            .collect();
        let writes: Vec<_> = (0..8)
            .map(|_| {
                let (root, conv, items) = (root.clone(), conv.clone(), items.clone());
                std::thread::spawn(move || write_folder(&root, &conv, &items[0], items.clone()))
            })
            .collect();
        for write in writes {
            let link = write.join().unwrap().unwrap();
            assert_eq!(link, folder(&root, &conv).join("00001.jpg"));
        }
        assert_eq!(std::fs::read_dir(folder(&root, &conv)).unwrap().count(), 50);
        assert_eq!(
            std::fs::read_dir(&root).unwrap().count(),
            1,
            "no temporary folder stays"
        );
    }

    #[test]
    fn an_opened_file_that_is_gone_gives_no_link() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("gallery");
        let conv: ConvId = "signal:alice".parse().unwrap();
        let gone = item(0, &dir.path().join("gone.jpg"));
        let error = write_folder(&root, &conv, &gone, Vec::new()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(!folder(&root, &conv).exists());
    }
}
