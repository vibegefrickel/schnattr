//! The one-time move of the folders, in temporary folders only.

use std::{os::unix::fs::PermissionsExt as _, pin::Pin, sync::Arc, time::SystemTime};

use tokio::sync::{broadcast, watch};

use super::*;
use crate::{
    ipc::{Pushed, Request, Response},
    model::{Attachment, fixtures},
    store::{NewSend, OutboxKind},
};

/// The new folders and the old folders below one temporary folder. The names stay short,
/// because a socket path has a limit of 104 bytes.
struct Folders {
    _root: tempfile::TempDir,
    paths: Paths,
    old: OldFolders,
}

impl Folders {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths {
            config_dir: root.path().join("config"),
            data_dir: root.path().join("share/schnattr"),
            cache_dir: root.path().join("cache/schnattr"),
            downloads_dir: root.path().join("downloads"),
        };
        let old = OldFolders {
            data_dir: root.path().join("od"),
            cache_dir: root.path().join("oc"),
        };
        Self {
            _root: root,
            paths,
            old,
        }
    }

    /// An old data folder with an account file and an old cache folder with a picture.
    fn with_old_folders(self) -> Self {
        write(&self.old.data_dir.join("accounts/signal/state.json"), "{}");
        write(&self.old.cache_dir.join("media/signal/a.png"), "png");
        for dir in [&self.old.data_dir, &self.old.cache_dir] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        self
    }

    /// Run the move with `seams` and return its lines.
    fn run(&self, seams: Seams) -> (Result<()>, Vec<Note>) {
        let mut notes = Notes::default();
        let moved = run_with(&self.paths, &self.old, seams, &mut notes);
        (moved, notes.0)
    }
}

/// The real rename, with a short wait for a daemon.
const QUICK: Seams = Seams {
    rename: |from, to| fs::rename(from, to),
    stop_wait: Duration::from_secs(1),
};

/// A rename that fails as between two volumes, so that the move copies.
const TWO_VOLUMES: Seams = Seams {
    rename: |_, _| Err(io::Error::from(io::ErrorKind::CrossesDevices)),
    stop_wait: Duration::from_secs(1),
};

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}

fn warnings(notes: &[Note]) -> Vec<&str> {
    notes
        .iter()
        .filter(|note| note.warning)
        .map(|note| note.text.as_str())
        .collect()
}

#[test]
fn a_move_on_one_volume_renames_both_folders_and_leaves_no_trace() {
    let folders = Folders::new().with_old_folders();
    let (moved, notes) = folders.run(QUICK);
    moved.unwrap();
    let paths = &folders.paths;
    assert_eq!(
        read(&paths.data_dir.join("accounts/signal/state.json")),
        "{}"
    );
    assert_eq!(read(&paths.media_dir("signal").join("a.png")), "png");
    for dir in [&paths.data_dir, &paths.cache_dir] {
        assert_eq!(mode(dir), 0o700, "{}", dir.display());
    }
    assert!(!present(&folders.old.data_dir));
    assert!(
        !present(&folders.old.cache_dir),
        "the link goes after the rewrite"
    );
    assert!(!present(&marker(paths)));
    assert!(warnings(&notes).is_empty(), "{notes:?}");
    assert!(
        notes.iter().any(|note| note.text.starts_with("Moved ")),
        "{notes:?}"
    );
    let (again, notes) = folders.run(QUICK);
    again.unwrap();
    assert!(notes.is_empty(), "the second start has no work: {notes:?}");
}

#[test]
fn a_move_across_volumes_copies_compares_and_then_deletes() {
    let folders = Folders::new().with_old_folders();
    let old = &folders.old;
    let secret = old.data_dir.join("accounts/signal/key");
    write(&secret, "key");
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(
        old.data_dir.join("accounts"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    std::os::unix::fs::symlink("signal/key", old.data_dir.join("accounts/link")).unwrap();
    let picture = old.cache_dir.join("media/signal/a.png");
    let week_ago = SystemTime::now() - Duration::from_hours(7 * 24);
    fs::File::options()
        .write(true)
        .open(&picture)
        .unwrap()
        .set_modified(week_ago)
        .unwrap();
    // The socket file of a daemon that ended: nothing listens on it.
    drop(std::os::unix::net::UnixListener::bind(old.data_dir.join("sock")).unwrap());
    let (moved, notes) = folders.run(TWO_VOLUMES);
    moved.unwrap();
    let paths = &folders.paths;
    let copied = paths.data_dir.join("accounts/signal/key");
    assert_eq!(read(&copied), "key");
    assert_eq!(mode(&copied), 0o600);
    assert_eq!(mode(&paths.data_dir.join("accounts")), 0o700);
    assert_eq!(mode(&paths.data_dir), 0o700);
    assert_eq!(
        fs::read_link(paths.data_dir.join("accounts/link")).unwrap(),
        Path::new("signal/key")
    );
    assert!(
        !present(&paths.data_dir.join("sock")),
        "the socket stays behind"
    );
    let modified = fs::metadata(paths.media_dir("signal").join("a.png"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(modified, week_ago, "the cache trim keeps the age");
    assert!(!present(&old.data_dir));
    assert!(!present(&old.cache_dir));
    assert!(!present(&tree_part(&paths.data_dir)));
    assert!(
        notes.iter().any(|note| note.text.starts_with("Deleted ")),
        "{notes:?}"
    );
}

/// The part folder of a copy to `to`.
fn tree_part(to: &Path) -> PathBuf {
    let name = to.file_name().unwrap().to_string_lossy();
    to.with_file_name(format!(".{name}.part"))
}

#[test]
fn a_failed_copy_leaves_the_old_folder_whole() {
    let folders = Folders::new().with_old_folders();
    let unreadable = folders.old.data_dir.join("accounts/signal/locked");
    write(&unreadable, "locked");
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    let (moved, _) = folders.run(TWO_VOLUMES);
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o600)).unwrap();
    let error = format!("{:#}", moved.unwrap_err());
    assert!(error.contains("cannot move its data folder"), "{error}");
    assert!(error.contains("stays as it was"), "{error}");
    let old = &folders.old;
    assert_eq!(read(&old.data_dir.join("accounts/signal/state.json")), "{}");
    assert_eq!(read(&unreadable), "locked");
    assert!(!present(&folders.paths.data_dir));
    assert!(!present(&tree_part(&folders.paths.data_dir)));
    assert_eq!(read(&old.cache_dir.join("media/signal/a.png")), "png");
    assert!(
        !present(&folders.paths.cache_dir),
        "the cache waits for the data"
    );
}

#[test]
fn two_data_folders_both_stay_and_the_old_cache_stays_with_its_store() {
    let folders = Folders::new().with_old_folders();
    let (old, paths) = (&folders.old, &folders.paths);
    write(&paths.data_dir.join("new"), "new");
    let (moved, notes) = folders.run(QUICK);
    moved.unwrap();
    assert_eq!(read(&paths.data_dir.join("new")), "new");
    assert!(!present(&paths.data_dir.join("accounts")));
    assert_eq!(read(&old.data_dir.join("accounts/signal/state.json")), "{}");
    assert!(
        fs::symlink_metadata(&old.cache_dir).unwrap().is_dir(),
        "the old cache stays a folder, without a link"
    );
    assert_eq!(read(&old.cache_dir.join("media/signal/a.png")), "png");
    assert!(
        !present(&paths.cache_dir),
        "the cache moves only with its store"
    );
    let warned = warnings(&notes);
    assert_eq!(warned.len(), 1, "one warning for both: {notes:?}");
    for folder in [&old.data_dir, &paths.data_dir, &old.cache_dir] {
        let folder = folder.display().to_string();
        assert!(warned[0].contains(&folder), "{folder}: {}", warned[0]);
    }
}

#[test]
fn two_cache_folders_both_stay_when_the_data_has_no_old_copy() {
    let folders = Folders::new().with_old_folders();
    let (old, paths) = (&folders.old, &folders.paths);
    fs::remove_dir_all(&old.data_dir).unwrap();
    write(&paths.cache_dir.join("new"), "new");
    let (moved, notes) = folders.run(QUICK);
    moved.unwrap();
    assert_eq!(read(&paths.cache_dir.join("new")), "new");
    assert_eq!(read(&old.cache_dir.join("media/signal/a.png")), "png");
    let warned = warnings(&notes);
    assert_eq!(warned.len(), 1, "{notes:?}");
    for folder in [&old.cache_dir, &paths.cache_dir] {
        let folder = folder.display().to_string();
        assert!(warned[0].contains(&folder), "{folder}: {}", warned[0]);
    }
}

#[test]
fn the_cache_moves_alone_when_the_data_has_no_old_copy() {
    let folders = Folders::new().with_old_folders();
    let (old, paths) = (&folders.old, &folders.paths);
    fs::remove_dir_all(&old.data_dir).unwrap();
    let (moved, notes) = folders.run(QUICK);
    moved.unwrap();
    assert!(warnings(&notes).is_empty(), "{notes:?}");
    assert_eq!(read(&paths.media_dir("signal").join("a.png")), "png");
    assert!(!present(&old.cache_dir));
}

#[test]
fn no_folder_moves_nothing_and_the_first_start_creates_the_new_ones() {
    let folders = Folders::new();
    let (moved, notes) = folders.run(QUICK);
    moved.unwrap();
    assert!(notes.is_empty(), "{notes:?}");
    let paths = &folders.paths;
    assert!(!present(&paths.data_dir));
    assert!(
        !present(&paths.data_dir.with_file_name(MOVE_LOCK)),
        "no lock without work"
    );
    paths.ensure_dirs().unwrap();
    for dir in [&paths.data_dir, &paths.cache_dir] {
        assert_eq!(mode(dir), 0o700, "{}", dir.display());
    }
}

/// A daemon of an older build in the old data folder: it holds the lock, and a shutdown
/// request releases the lock and ends its greetings.
struct OldDaemon {
    lock: Mutex<Option<fs::File>>,
    seen: Mutex<Vec<Request>>,
    bcast: broadcast::Sender<Pushed>,
}

impl crate::ipc::server::Handler for OldDaemon {
    fn handle(&self, req: Request) -> Pin<Box<dyn Future<Output = Response> + Send + '_>> {
        let stopped = self.lock.lock().unwrap().is_none();
        let answer = match (&req, stopped) {
            (Request::Hello, false) => Response::Hello {
                protocol: crate::ipc::PROTOCOL_VERSION,
                version: "old".into(),
                build: "an older build".into(),
                pid: 0,
            },
            (Request::Shutdown, _) => {
                self.lock.lock().unwrap().take();
                Response::Ok
            }
            _ => Response::Error("stopping".into()),
        };
        self.seen.lock().unwrap().push(req);
        Box::pin(async move { answer })
    }

    fn subscribe(&self) -> broadcast::Receiver<Pushed> {
        self.bcast.subscribe()
    }
}

impl OldDaemon {
    /// Whether a shutdown request came, and the lock is free.
    fn was_asked_to_stop(&self) -> bool {
        self.lock.lock().unwrap().is_none()
            && self
                .seen
                .lock()
                .unwrap()
                .iter()
                .any(|req| matches!(req, Request::Shutdown))
    }
}

/// Serve an [`OldDaemon`] on the socket of `old` on its own thread, until `stop` sends.
fn start_old_daemon(old: &Paths) -> (Arc<OldDaemon>, watch::Sender<bool>) {
    let lock = fs::File::create(old.lock_file()).unwrap();
    lock.try_lock().unwrap();
    let daemon = Arc::new(OldDaemon {
        lock: Mutex::new(Some(lock)),
        seen: Mutex::default(),
        bcast: broadcast::channel(4).0,
    });
    let (stop, stopped) = watch::channel(false);
    let handler: Arc<dyn crate::ipc::server::Handler> = Arc::<OldDaemon>::clone(&daemon);
    let socket = old.socket();
    let (ready, bound) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async move {
            let listener = crate::ipc::server::bind(&socket).unwrap();
            ready.send(()).unwrap();
            crate::ipc::server::serve(listener, handler, stopped).await
        })
    });
    bound.recv().unwrap();
    (daemon, stop)
}

/// The old data folder as a `Paths`, for the daemon helpers.
fn old_data_paths(folders: &Folders) -> Paths {
    Paths {
        data_dir: folders.old.data_dir.clone(),
        ..folders.paths.clone()
    }
}

#[test]
fn a_daemon_in_the_old_folder_stops_before_the_move() {
    let folders = Folders::new().with_old_folders();
    let (daemon, stop) = start_old_daemon(&old_data_paths(&folders));
    let (moved, notes) = folders.run(QUICK);
    stop.send(true).unwrap();
    moved.unwrap();
    assert!(daemon.was_asked_to_stop(), "{notes:?}");
    assert_eq!(
        read(&folders.paths.data_dir.join("accounts/signal/state.json")),
        "{}"
    );
    assert!(!present(&folders.old.data_dir));
}

#[test]
fn a_daemon_in_the_old_folder_stops_also_when_both_folders_exist() {
    let folders = Folders::new().with_old_folders();
    write(&folders.paths.data_dir.join("new"), "new");
    let (daemon, stop) = start_old_daemon(&old_data_paths(&folders));
    let (moved, notes) = folders.run(QUICK);
    stop.send(true).unwrap();
    moved.unwrap();
    assert!(daemon.was_asked_to_stop(), "{notes:?}");
    assert!(!crate::daemon::lock_is_held(&old_data_paths(&folders)).unwrap());
    assert_eq!(warnings(&notes).len(), 1, "{notes:?}");
    assert_eq!(
        read(&folders.old.data_dir.join("accounts/signal/state.json")),
        "{}",
        "nothing moved"
    );
}

#[test]
fn new_folders_that_link_to_the_old_ones_are_no_old_folders() {
    let folders = Folders::new().with_old_folders();
    let (old, paths) = (&folders.old, &folders.paths);
    for (link, target) in [
        (&paths.data_dir, &old.data_dir),
        (&paths.cache_dir, &old.cache_dir),
    ] {
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(target, link).unwrap();
    }
    let (daemon, stop) = start_old_daemon(&old_data_paths(&folders));
    let (moved, notes) = folders.run(QUICK);
    stop.send(true).unwrap();
    moved.unwrap();
    assert!(notes.is_empty(), "{notes:?}");
    assert!(
        daemon.seen.lock().unwrap().is_empty(),
        "the live daemon keeps running"
    );
    assert_eq!(read(&old.data_dir.join("accounts/signal/state.json")), "{}");
    assert_eq!(read(&old.cache_dir.join("media/signal/a.png")), "png");
}

#[test]
fn a_daemon_that_does_not_stop_blocks_the_start() {
    for both_exist in [false, true] {
        let folders = Folders::new().with_old_folders();
        if both_exist {
            write(&folders.paths.data_dir.join("new"), "new");
        }
        let lock = fs::File::create(old_data_paths(&folders).lock_file()).unwrap();
        lock.try_lock().unwrap();
        let (moved, _) = folders.run(QUICK);
        let error = format!("{:#}", moved.unwrap_err());
        assert!(error.contains("does not stop"), "{error}");
        assert!(error.contains("Nothing moved"), "{error}");
        assert_eq!(present(&folders.paths.data_dir), both_exist);
        assert!(!present(&folders.paths.cache_dir));
        assert_eq!(
            read(&folders.old.data_dir.join("accounts/signal/state.json")),
            "{}"
        );
        drop(lock);
    }
}

#[test]
fn a_second_start_waits_for_the_move_of_the_first() {
    let folders = Folders::new().with_old_folders();
    let lock = move_lock(&folders.paths).unwrap();
    let (paths, old) = (folders.paths.clone(), folders.old.clone());
    let second = std::thread::spawn(move || {
        let mut notes = Notes::default();
        run_with(&paths, &old, QUICK, &mut notes).map(|()| notes.0)
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(present(&folders.old.data_dir), "the second start waits");
    assert!(!present(&folders.paths.data_dir));
    drop(lock);
    let notes = second.join().unwrap().unwrap();
    assert!(warnings(&notes).is_empty(), "{notes:?}");
    assert!(present(&folders.paths.data_dir));
}

/// A store at `path` with one message, one chat and one queued voice send that name files in
/// the folder `cache`, and one attachment outside it.
fn store_with_paths(path: &Path, cache: &Path) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let store = Store::open(path).await.unwrap();
        let mut message = fixtures::message("signal:+1:1", "signal:+1", 1, false, "hi");
        let mut picture = Attachment::new("a".into(), "image/png");
        picture.local_path = Some(cache.join("media/signal/a.png"));
        picture.thumbnail = Some(cache.join("thumbs/a.png"));
        picture.motion = Some(cache.join("media/signal/a.mov"));
        let mut elsewhere = Attachment::new("b".into(), "image/png");
        elsewhere.local_path = Some("/elsewhere/b.png".into());
        message.attachments = vec![picture, elsewhere];
        store.upsert_message(&message).await.unwrap();
        let mut chat = fixtures::conv("signal:+1");
        chat.avatar = Some(cache.join("media/signal/avatars/alice.jpg"));
        store.upsert_conversation(&chat).await.unwrap();
        let voice = cache.join("voice/1.m4a").to_string_lossy().into_owned();
        let conv = "signal:+1".parse().unwrap();
        store
            .outbox_enqueue(
                NewSend {
                    conv: &conv,
                    kind: OutboxKind::Voice,
                    body: "",
                    path: Some(&voice),
                    reply_to: None,
                },
                |local| fixtures::message(local, "signal:+1", 2, true, ""),
            )
            .await
            .unwrap();
        store.close().await;
    });
}

/// The stored paths: the three of the first attachment, the one of the second, the chat
/// picture and the queued file.
fn stored_paths(path: &Path) -> Vec<PathBuf> {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let store = Store::open(path).await.unwrap();
        let message = store.message("signal:+1:1").await.unwrap().unwrap();
        let chat = store
            .conversation(&"signal:+1".parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        let queued = store.outbox_due("signal", i64::MAX).await.unwrap();
        store.close().await;
        let [picture, elsewhere] = &message.attachments[..] else {
            panic!("{:?}", message.attachments);
        };
        vec![
            picture.local_path.clone().unwrap(),
            picture.thumbnail.clone().unwrap(),
            picture.motion.clone().unwrap(),
            elsewhere.local_path.clone().unwrap(),
            chat.avatar.unwrap(),
            PathBuf::from(queued[0].path.clone().unwrap()),
        ]
    })
}

#[test]
fn the_stored_cache_paths_point_at_the_new_folder_after_the_move() {
    let folders = Folders::new().with_old_folders();
    let (old, paths) = (&folders.old, &folders.paths);
    let old_store = old.data_dir.join("schnattr.db");
    store_with_paths(&old_store, &old.cache_dir);
    for file in ["thumbs/a.png", "media/signal/a.mov", "voice/1.m4a"] {
        write(&old.cache_dir.join(file), file);
    }
    write(&old.cache_dir.join("media/signal/avatars/alice.jpg"), "jpg");
    let (moved, notes) = folders.run(QUICK);
    moved.unwrap();
    assert!(warnings(&notes).is_empty(), "{notes:?}");
    assert!(
        paths.data_dir.join("backups").join(STORE_BACKUP).is_file(),
        "the copy of the store moved along"
    );
    let stored = stored_paths(&paths.store_db());
    assert_eq!(
        stored,
        vec![
            paths.cache_dir.join("media/signal/a.png"),
            paths.cache_dir.join("thumbs/a.png"),
            paths.cache_dir.join("media/signal/a.mov"),
            PathBuf::from("/elsewhere/b.png"),
            paths.cache_dir.join("media/signal/avatars/alice.jpg"),
            paths.cache_dir.join("voice/1.m4a"),
        ]
    );
    for path in stored
        .iter()
        .filter(|path| path.starts_with(&paths.cache_dir))
    {
        assert!(path.is_file(), "{}", path.display());
    }
    assert!(!present(&old.cache_dir));
    assert!(!present(&marker(paths)));
}

#[test]
fn a_leftover_link_of_the_cache_move_goes_at_the_next_start() {
    let folders = Folders::new();
    let (old, paths) = (&folders.old, &folders.paths);
    write(&paths.cache_dir.join("media/signal/a.png"), "png");
    std::os::unix::fs::symlink(&paths.cache_dir, &old.cache_dir).unwrap();
    let (moved, notes) = folders.run(QUICK);
    moved.unwrap();
    assert!(warnings(&notes).is_empty(), "{notes:?}");
    assert!(!present(&old.cache_dir), "the link is gone: {notes:?}");
    assert_eq!(read(&paths.cache_dir.join("media/signal/a.png")), "png");
}

#[test]
fn the_link_keeps_the_old_paths_in_reach_until_the_rewrite_succeeds() {
    let folders = Folders::new().with_old_folders();
    let (old, paths) = (&folders.old, &folders.paths);
    write(&old.data_dir.join("schnattr.db"), "not a database");
    let (moved, notes) = folders.run(QUICK);
    moved.unwrap();
    assert_eq!(warnings(&notes).len(), 1, "{notes:?}");
    assert_eq!(fs::read_link(&old.cache_dir).unwrap(), paths.cache_dir);
    assert_eq!(
        read(&old.cache_dir.join("media/signal/a.png")),
        "png",
        "an old stored path still finds its file"
    );
    assert_eq!(
        read(&marker(paths)),
        old.cache_dir.to_string_lossy(),
        "the marker waits for the next start"
    );
    fs::remove_file(paths.store_db()).unwrap();
    store_with_paths(&paths.store_db(), &old.cache_dir);
    let (again, notes) = folders.run(QUICK);
    again.unwrap();
    assert!(warnings(&notes).is_empty(), "{notes:?}");
    assert_eq!(
        stored_paths(&paths.store_db())[0],
        paths.cache_dir.join("media/signal/a.png")
    );
    assert!(!present(&old.cache_dir), "the link goes after the rewrite");
    assert!(!present(&marker(paths)));
}

#[test]
fn the_backup_of_the_store_replaces_the_copy_of_an_earlier_run() {
    let folders = Folders::new().with_old_folders();
    let old_paths = Paths {
        data_dir: folders.old.data_dir.clone(),
        ..folders.paths
    };
    write(&old_paths.store_db(), "store");
    let backup = crate::store::backup_dir(&old_paths.store_db()).join(STORE_BACKUP);
    write(&with_suffix(&backup, "-wal"), "an old wal");
    assert!(back_up_store(&old_paths).unwrap());
    assert_eq!(read(&backup), "store");
    assert!(
        !present(&with_suffix(&backup, "-wal")),
        "no old wal meets the copy"
    );
}
