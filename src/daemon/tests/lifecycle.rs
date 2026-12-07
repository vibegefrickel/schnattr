//! Start-up, the lock, serving, shutdown and housekeeping.

use super::*;

#[tokio::test]
async fn housekeeping_keeps_every_message_and_only_evicts_media_for_the_cap() {
    let mut h = harness().await;
    let media = h.daemon.paths.media_dir("signal");
    std::fs::create_dir_all(media.join("avatars")).unwrap();
    let now = std::time::SystemTime::now();
    let day = Duration::from_hours(24);
    let old_file = media.join("1-0-old.jpg");
    let new_file = media.join("2-0-new.jpg");
    let avatar = media.join("avatars/alice.img");
    for (path, age) in [
        (&old_file, 2000 * day),
        (&new_file, day),
        (&avatar, 2000 * day),
    ] {
        std::fs::write(path, b"0123456789").unwrap();
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(now - age)
            .unwrap();
    }
    let now_ms = crate::model::now_ms();
    h.daemon.put_conv("signal:+49").await;
    // 25 messages from years ago and two recent ones with attachments: none of them ever go.
    for n in 1..=25 {
        let m = incoming(
            &format!("signal:+49:{n}"),
            "signal:+49",
            now_ms - 2000 * 86_400_000 + n,
            "old",
        );
        h.daemon.put_msg(&m).await;
    }
    for (id, ts, path) in [
        ("signal:+49:old-pic", now_ms - 10, &old_file),
        ("signal:+49:new-pic", now_ms - 5, &new_file),
    ] {
        let mut m = incoming(id, "signal:+49", ts, "pic");
        m.kind = MsgKind::Media;
        m.attachments.push(Attachment {
            local_path: Some(path.clone()),
            remote_ref: Some("cdn:x".into()),
            ..Attachment::new(format!("{id}:a0"), "image/jpeg")
        });
        h.daemon.put_msg(&m).await;
    }
    let summary = h.daemon.trim_media_cache(1).await.unwrap();
    assert_eq!(
        (summary.evicted_files, summary.detached_attachments),
        (0, 0),
        "20 bytes fit in a megabyte, whatever their age"
    );
    assert_eq!(summary.cached_bytes, 20);
    assert!(old_file.exists() && new_file.exists() && avatar.exists());
    assert_eq!(h.daemon.store.counts().await.unwrap().1, 27);

    // A cap of zero evicts both files and detaches both attachments. The messages stay.
    let summary = h.daemon.trim_media_cache(0).await.unwrap();
    assert_eq!(
        (summary.evicted_files, summary.detached_attachments),
        (2, 2)
    );
    assert!(!old_file.exists() && !new_file.exists() && avatar.exists());
    for id in ["signal:+49:old-pic", "signal:+49:new-pic"] {
        let detached = h.daemon.stored_msg(id).await;
        assert!(detached.attachments[0].local_path.is_none());
        assert_eq!(detached.attachments[0].remote_ref.as_deref(), Some("cdn:x"));
    }
    expect_push(
        &mut h.pushes,
        |e| matches!(e, Push::Message(m) if m.id == "signal:+49:old-pic"),
    );
    assert_eq!(h.daemon.store.counts().await.unwrap().1, 27);
}

#[tokio::test]
async fn the_cache_trim_keeps_a_recording_that_waits_in_the_outbox() {
    let h = harness().await;
    let voice = h.daemon.paths.cache_dir.join("voice");
    std::fs::create_dir_all(&voice).unwrap();
    let queued = voice.join("queued.m4a");
    let sent = voice.join("sent.m4a");
    std::fs::write(&queued, b"0123456789").unwrap();
    std::fs::write(&sent, b"0123456789").unwrap();
    h.daemon.put_conv("signal:+49").await;
    let conv_id: ConvId = "signal:+49".parse().unwrap();
    h.daemon
        .store
        .outbox_enqueue(
            NewSend {
                conv: &conv_id,
                kind: OutboxKind::File,
                body: "",
                path: queued.to_str(),
                reply_to: None,
            },
            |local_id| {
                Message::own(
                    conv_id.clone(),
                    local_id.to_owned(),
                    1,
                    String::new(),
                    None,
                    Vec::new(),
                )
            },
        )
        .await
        .unwrap();
    let summary = h.daemon.trim_media_cache(0).await.unwrap();
    assert_eq!(summary.evicted_files, 1);
    assert!(queued.exists() && !sent.exists());
}

#[tokio::test]
async fn open_store_drops_empty_placeholders_and_requeues_interrupted_sends() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    paths.ensure_dirs().unwrap();
    let store = Store::open(&paths.store_db()).await.unwrap();
    for id in ["signal:+49", "signal:+51", "signal:+52"] {
        store.upsert_conversation(&conv(id)).await.unwrap();
    }
    // Empty but set by the user: nothing re-announced brings the pin or mute back.
    store
        .set_pinned(&"signal:+51".parse().unwrap(), true)
        .await
        .unwrap();
    store
        .set_muted(&"signal:+52".parse().unwrap(), true)
        .await
        .unwrap();
    store
        .upsert_conversation(&conv("signal:+50"))
        .await
        .unwrap();
    store
        .upsert_message(&incoming("signal:+50:1", "signal:+50", 10, "hi"))
        .await
        .unwrap();
    let conv_id: ConvId = "signal:+50".parse().unwrap();
    let id = store
        .outbox_enqueue(
            NewSend {
                conv: &conv_id,
                kind: OutboxKind::Text,
                body: "queued",
                path: None,
                reply_to: None,
            },
            |local_id| {
                Message::own(
                    conv_id.clone(),
                    local_id.to_owned(),
                    1,
                    "queued".into(),
                    None,
                    Vec::new(),
                )
            },
        )
        .await
        .unwrap()
        .0;
    assert!(store.outbox_claim(id).await.unwrap());
    store.close().await;

    let store = open_store(&paths).await.unwrap();
    let mut ids: Vec<String> = store
        .conversations()
        .await
        .unwrap()
        .iter()
        .map(|c| c.id.to_string())
        .collect();
    ids.sort();
    assert_eq!(ids, ["signal:+50", "signal:+51", "signal:+52"]);
    let item = store.outbox_item(id).await.unwrap().unwrap();
    assert_eq!(item.state, "pending");
}

#[tokio::test(start_paused = true)]
async fn a_second_lock_on_the_data_dir_is_refused_after_ten_seconds() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    paths.ensure_dirs().unwrap();
    let _held = single_instance(&paths).await.unwrap();
    let started = Instant::now();
    let err = single_instance(&paths).await.unwrap_err().to_string();
    assert!(
        err.contains("a daemon or a `schnattr login` holds"),
        "{err}"
    );
    assert_eq!(
        started.elapsed().as_secs(),
        10,
        "waits for a daemon on its way out"
    );
}

#[tokio::test]
async fn the_holder_of_the_lock_writes_its_pid_over_the_one_before() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    paths.ensure_dirs().unwrap();
    std::fs::write(paths.lock_file(), "4294967295 and more of an old file\n").unwrap();
    assert!(!crate::daemon::lock_is_held(&paths).unwrap());
    let held = single_instance(&paths).await.unwrap();
    assert!(crate::daemon::lock_is_held(&paths).unwrap());
    assert_eq!(crate::daemon::lock_holder(&paths), Some(std::process::id()));
    assert_eq!(
        std::fs::read_to_string(paths.lock_file()).unwrap(),
        format!("{}\n", std::process::id())
    );
    drop(held);
    assert!(
        !crate::daemon::lock_is_held(&paths).unwrap(),
        "the probe does not keep the lock"
    );
    lock_within(&paths, Duration::ZERO).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_lock_released_while_waiting_is_taken_over() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    paths.ensure_dirs().unwrap();
    // The old daemon: its socket is gone, its adapters take two more seconds to stop.
    let held = single_instance(&paths).await.unwrap();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        drop(held);
    });
    let started = Instant::now();
    let taken = lock_within(&paths, Duration::from_secs(10)).await.unwrap();
    assert_eq!(started.elapsed().as_secs(), 2);
    let err = lock_within(&paths, Duration::ZERO).await.unwrap_err();
    assert!(
        err.to_string()
            .contains("a daemon or a `schnattr login` holds"),
        "{err}"
    );
    drop(taken);
    lock_within(&paths, Duration::ZERO).await.unwrap();
}

#[tokio::test]
async fn the_daemon_serves_until_asked_to_stop_and_then_cleans_up() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    // Not alphabetical on purpose: the account list keeps the config order.
    let cfg = crate::config::parse(
        "[accounts.signal]\n[accounts.imessage]\n[accounts.telegram]\n[accounts.whatsapp]\nacknowledge_unofficial = true\n",
    )
    .unwrap();
    let (log, mut seen) = mpsc::unbounded_channel();
    let build = builder(&[Behaviour::Serve], &log);
    let daemon = {
        let paths = paths.clone();
        tokio::spawn(async move { serve(paths, cfg, &build, async { Arc::default() }).await })
    };
    let client = connect(&paths).await;
    let Response::Accounts(accounts) = client.request(Request::Accounts).await.unwrap() else {
        panic!("not an account list");
    };
    let ids: Vec<&str> = accounts.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, ["signal", "imessage", "telegram", "whatsapp"]);
    assert_eq!(accounts[0].state, ConnState::Connecting);
    let err = single_instance(&paths).await.unwrap_err().to_string();
    assert!(err.contains("already running"), "{err}");

    client.request(Request::Shutdown).await.unwrap();
    daemon.await.unwrap().unwrap();
    assert!(!paths.socket().exists(), "socket removed");
    assert_eq!(
        names(&mut seen),
        ["start", "shutdown"],
        "adapters are stopped on the way out"
    );
}

#[tokio::test]
async fn own_ids_of_the_configured_accounts_are_loaded_at_start() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("t.db")).await.unwrap();
    store
        .set_own_ids("signal", &["a".into(), "b".into()])
        .await
        .unwrap();
    store.set_own_ids("gone", &["c".into()]).await.unwrap();
    let cfg = crate::config::parse("[accounts.signal]\n[accounts.imessage]\n").unwrap();
    let own = stored_own_ids(&store, &cfg).await.unwrap();
    assert_eq!(own.len(), 1, "{own:?}");
    assert_eq!(
        own["signal"],
        BTreeSet::from(["a".to_owned(), "b".to_owned()])
    );
}

#[tokio::test]
async fn the_dispatcher_stores_events_until_every_sender_is_gone() {
    let h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let (tx, rx) = mpsc::channel(8);
    let dispatcher = spawn_background(&h.daemon, rx);
    let m = incoming("signal:+49:1", "signal:+49", 10, "hi");
    tx.send(from("signal", Event::Message(m))).await.unwrap();
    // An unknown account fails to dispatch. The loop logs and continues.
    let lost = incoming("nobody:+1:1", "nobody:+1", 10, "lost");
    tx.send(from("nobody", Event::Message(lost))).await.unwrap();
    drop(tx);
    dispatcher.await.unwrap();
    let store = &h.daemon.store;
    assert!(store.message("signal:+49:1").await.unwrap().is_some());
    assert!(store.message("nobody:+1:1").await.unwrap().is_none());
}

#[tokio::test]
async fn shutdown_tells_adapters_and_survives_failed_tasks() {
    let mut h = harness().await;
    let (sd_tx, sd_rx) = watch::channel(false);
    let tasks = BackgroundTasks {
        supervisors: vec![tokio::spawn(async { panic!("supervisor panicked") })],
        server: tokio::spawn(async { Some(Err(anyhow::anyhow!("socket gone"))) }),
        dispatcher: tokio::spawn(async { Some(()) }),
    };
    shutdown(&h.daemon, sd_tx, tasks).await;
    assert!(matches!(h.commands.try_recv(), Ok(Command::Shutdown)));
    assert!(*sd_rx.borrow(), "the ipc server is told to stop");
}

#[tokio::test]
async fn shutdown_abandons_a_stuck_supervisor_after_five_seconds() {
    let h = harness().await;
    let (sd_tx, sd_rx) = watch::channel(false);
    let tasks = BackgroundTasks {
        supervisors: vec![tokio::spawn(std::future::pending())],
        server: serve_ipc(&h.daemon, sd_rx).unwrap(),
        dispatcher: tokio::spawn(async { Some(()) }),
    };
    assert!(h.daemon.paths.socket().exists());
    tokio::time::pause();
    let started = Instant::now();
    shutdown(&h.daemon, sd_tx, tasks).await;
    assert_eq!(started.elapsed().as_secs(), 5);
    assert!(!h.daemon.paths.socket().exists());
}

#[tokio::test]
async fn housekeeping_steps_copy_the_store_once_a_day_and_keep_working() {
    let h = harness().await;
    h.daemon.put_conv("signal:+49").await;
    let dir = crate::store::backup_dir(&h.daemon.paths.store_db());
    let copies = || std::fs::read_dir(&dir).map_or_default(|d| d.flatten().count());
    let today = || {
        jiff::Timestamp::now()
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .date()
    };
    let start = today();
    h.daemon.back_up().await;
    assert_eq!(copies(), 1, "the first run writes today's copy");
    h.daemon.back_up().await;
    if today() == start {
        assert_eq!(copies(), 1, "a second run the same day writes none");
    }
    // These two only log. They must leave the store and the media files alone.
    let media = h.daemon.paths.media_dir("signal");
    std::fs::create_dir_all(&media).unwrap();
    std::fs::write(media.join("1-0-a.bin"), b"x").unwrap();
    h.daemon.upkeep().await;
    h.daemon.trim_and_report().await;
    assert_eq!(h.daemon.store.counts().await.unwrap().0, 1);
    assert!(media.join("1-0-a.bin").exists(), "the cache fits its cap");
}

#[tokio::test]
async fn the_housekeeping_loop_waits_for_start_up_and_then_copies_the_store() {
    let h = harness().await;
    let dir = crate::store::backup_dir(&h.daemon.paths.store_db());
    let copies = || {
        std::fs::read_dir(&dir).map_or_default(|d| {
            d.flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "db"))
                .count()
        })
    };
    tokio::time::pause();
    let task = tokio::spawn(Arc::clone(&h.daemon).housekeeping_loop());
    // The loop must be asleep before the clock moves.
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(30)).await;
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(2));
        tokio::task::yield_now().await;
    }
    assert_eq!(
        copies(),
        0,
        "nothing runs before the start-up delay is over"
    );
    tokio::time::advance(Duration::from_secs(31)).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while std::time::Instant::now() < deadline {
        if copies() > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
        tokio::task::yield_now().await;
    }
    task.abort();
    tokio::time::resume();
    assert_eq!(copies(), 1, "the first pass copied the store");
}

#[cfg(unix)]
#[tokio::test]
async fn a_media_file_that_cannot_be_removed_stays_in_the_count() {
    use std::os::unix::fs::PermissionsExt as _;
    let h = harness().await;
    let media = h.daemon.paths.media_dir("signal");
    std::fs::create_dir_all(&media).unwrap();
    std::fs::write(media.join("1-0-a.bin"), b"0123456789").unwrap();
    std::fs::set_permissions(&media, std::fs::Permissions::from_mode(0o555)).unwrap();
    let summary = h.daemon.trim_media_cache(0).await;
    std::fs::set_permissions(&media, std::fs::Permissions::from_mode(0o755)).unwrap();
    let summary = summary.unwrap();
    assert_eq!(summary.evicted_files, 0);
    assert_eq!(summary.cached_bytes, 10);
    assert!(media.join("1-0-a.bin").exists());
}

#[tokio::test(start_paused = true)]
async fn a_panicking_contacts_reload_logs_once_at_error_and_the_checks_go_on() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::daemon::{
        contacts::{CONTACTS_CHECK, run_contacts_checks},
        watchdog::Watchdog,
    };

    let (_guard, logs) = capture_logs();
    let steps = Arc::new(AtomicUsize::new(0));
    let watchdog = Arc::new(Watchdog::default());
    let counted = Arc::clone(&steps);
    // The first two checks panic, the third reloads, the fourth panics again.
    let checks = watchdog.spawn(
        "the contacts reload",
        run_contacts_checks(CONTACTS_CHECK, move || {
            let fine = counted.fetch_add(1, Ordering::SeqCst) == 2;
            async move { assert!(fine, "a corrupt Contacts database") }
        }),
    );
    tokio::time::sleep(CONTACTS_CHECK / 2).await;
    assert_eq!(
        steps.load(Ordering::SeqCst),
        0,
        "no reload right after the first load"
    );
    tokio::time::sleep(CONTACTS_CHECK * 4).await;
    assert_eq!(
        steps.load(Ordering::SeqCst),
        4,
        "the checks go on after the panic"
    );
    assert!(
        watchdog.reason().is_none(),
        "a panicking reload keeps the daemon"
    );
    assert!(!checks.is_finished());
    checks.abort();
    let lines = logs.lines("the reload panicked");
    let levels: Vec<&str> = lines
        .iter()
        .map(|line| line.split_whitespace().next().unwrap_or_default())
        .collect();
    assert_eq!(levels, ["ERROR", "DEBUG", "ERROR"], "{lines:?}");
}

#[tokio::test]
async fn a_panicking_first_contacts_load_gives_an_empty_book_and_logs_at_error() {
    use crate::{adapters::contacts::Contacts, daemon::contacts::first_contacts_load};

    /// The first load meets a corrupt Contacts database.
    #[expect(
        clippy::unused_async,
        reason = "a future that panics when it is polled"
    )]
    async fn corrupt() -> Contacts {
        panic!("a corrupt Contacts database")
    }

    let (_guard, logs) = capture_logs();
    let contacts = first_contacts_load(corrupt()).await;
    assert_eq!(contacts.entries(), 0);
    let lines = logs.lines("the first load panicked");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("ERROR"), "{}", lines[0]);
    assert!(
        lines[0].contains("a corrupt Contacts database"),
        "{}",
        lines[0]
    );
}
