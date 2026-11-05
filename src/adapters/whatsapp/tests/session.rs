//! The device store, the pairing and the start of an account.

use super::*;

#[tokio::test]
async fn store_opens_in_a_fresh_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("accounts/whatsapp/store.db");
    open_store(&path).await.unwrap();
    assert!(path.exists());
}

#[tokio::test]
async fn unacknowledged_accounts_stay_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let (events, err) = start_and_shutdown(
        WhatsappAdapter {
            store_path: dir.path().join("whatsapp.db"),
            acknowledged: false,
        },
        Network::Whatsapp,
        CHAT,
    )
    .await;
    assert!(
        matches!(&events[..], [Event::State(ConnState::Error(e))] if e.starts_with("disabled: ")),
        "{events:?}"
    );
    assert!(is_permanent(&err));
    assert!(
        !dir.path().join("whatsapp.db").exists(),
        "no store is created"
    );
}

#[tokio::test]
async fn unlinked_accounts_ask_for_a_login() {
    let dir = tempfile::tempdir().unwrap();
    let (events, err) = start_and_shutdown(
        WhatsappAdapter {
            store_path: dir.path().join("whatsapp.db"),
            acknowledged: true,
        },
        Network::Whatsapp,
        CHAT,
    )
    .await;
    assert!(
        matches!(
            &events[..],
            [
                Event::State(ConnState::Connecting),
                Event::LoginRequired,
                Event::State(ConnState::LoggedOut)
            ]
        ),
        "{events:?}"
    );
    assert!(is_permanent(&err));
    assert!(err.to_string().contains("not available"));
}

#[tokio::test]
async fn a_store_without_a_login_asks_for_one() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("whatsapp.db");
    drop(open_store(&store_path).await.unwrap());
    let (events, err) = start_and_shutdown(
        WhatsappAdapter {
            store_path,
            acknowledged: true,
        },
        Network::Whatsapp,
        CHAT,
    )
    .await;
    assert!(
        matches!(
            &events[..],
            [
                Event::State(ConnState::Connecting),
                Event::LoginRequired,
                Event::State(ConnState::LoggedOut)
            ]
        ),
        "{events:?}"
    );
    assert!(is_permanent(&err));
}

#[tokio::test]
async fn a_paired_store_is_recognised_before_any_connection() {
    let dir = tempfile::tempdir().unwrap();
    let client = offline_client(dir.path()).await;
    assert!(client.pn().is_none(), "a fresh store is not paired");
    client
        .persistence_manager()
        .process_command(whatsapp_rust::store::commands::DeviceCommand::SetId(Some(
            CHAT.parse().unwrap(),
        )))
        .await;
    client.persistence_manager().flush().await.unwrap();
    drop(client);
    let reopened = offline_client(dir.path()).await;
    assert!(
        reopened.pn().is_some(),
        "the pairing is read from the store"
    );
    assert!(
        !reopened.is_logged_in(),
        "is_logged_in waits for a live connection, so it cannot tell a paired store"
    );
}

#[tokio::test]
async fn a_second_login_is_refused_while_the_client_runs() {
    let (mut h, _rx, _d) = offline_handler().await;
    let err = h.login().await.unwrap_err();
    assert!(is_permanent(&err));
    assert!(err.to_string().contains("--reset"), "{err:#}");
}

#[tokio::test]
async fn pairing_events_report_the_outcome_and_end_failed_runs() {
    let (st, mut rx, d) = state();
    let client = offline_client(d.path()).await;
    let paired = events::PairSuccess::builder()
        .id(Jid::pn("4917000000"))
        .lid(Jid::lid("111222"))
        .business_name(String::new())
        .platform(String::new())
        .build();
    let refused = events::PairError::builder()
        .id(Jid::pn("4917000000"))
        .lid(Jid::lid("111222"))
        .business_name(String::new())
        .platform(String::new())
        .error("bad signature".into())
        .build();
    let exhausted = events::PairingQrCodesExhausted::builder()
        .disconnected(true)
        .build();
    let logged_out = events::LoggedOut::builder()
        .on_connect(true)
        .reason(ConnectFailureReason::LoggedOut)
        .build();
    let evs = [
        WaEvent::PairSuccess(paired),
        WaEvent::PairError(refused),
        WaEvent::PairingQrCodesExhausted(exhausted),
        WaEvent::LoggedOut(logged_out),
        WaEvent::Connected(events::Connected::builder().build()),
    ];
    let stops: Vec<_> = evs.iter().map(stop_reason).collect();
    assert_eq!(
        stops,
        [
            None,
            Some(Stop::PairingFailed),
            Some(Stop::PairingFailed),
            Some(Stop::LoggedOut),
            None
        ]
    );
    let emitted = handled(&st, &client, &mut rx, evs.into()).await;
    assert!(
        matches!(
            &emitted[..],
            [
                Event::Identity { ids },
                Event::Linked,
                Event::LoginFailed(refused),
                Event::LoginFailed(late),
                Event::LoginRequired,
                Event::State(ConnState::LoggedOut),
                Event::State(ConnState::Connected),
            ] if *ids == ["4917000000@s.whatsapp.net", "111222@lid"]
                && refused.ends_with("bad signature")
                && late.contains("in time")
        ),
        "{emitted:?}"
    );
}

#[test]
fn removing_a_store_reports_what_is_not_a_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("whatsapp.db");
    std::fs::create_dir(&db).unwrap();
    let err = remove_store(&db).unwrap_err();
    assert!(err.to_string().starts_with("remove "), "{err:#}");
}

#[test]
fn removing_a_store_takes_its_sidecars_and_tolerates_none() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("whatsapp.db");
    for f in [
        "whatsapp.db",
        "whatsapp.db-wal",
        "whatsapp.db-shm",
        "other.db",
    ] {
        std::fs::write(dir.path().join(f), b"x").unwrap();
    }
    remove_store(&db).unwrap();
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["other.db"]);
    remove_store(&db).unwrap();
}

#[tokio::test]
async fn unusable_store_paths_are_errors() {
    use std::os::unix::ffi::OsStrExt as _;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, b"").unwrap();
    assert!(
        open_store(&file.join("store.db")).await.is_err(),
        "the parent is a file"
    );
    let odd = dir.path().join(std::ffi::OsStr::from_bytes(b"\xff.db"));
    let err = open_store(&odd).await.err().unwrap();
    assert!(err.to_string().contains("utf-8"), "{err:#}");
}

/// A store stand-in with whatsapp-rust's `device` row, paired (`pn` set) or not.
async fn device_store(path: &Path, pn: &str) {
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete)
        .create_if_missing(true);
    let pool = sqlx::SqlitePool::connect_with(opts).await.unwrap();
    sqlx::raw_sql(
        "CREATE TABLE device (id INTEGER PRIMARY KEY NOT NULL, lid TEXT NOT NULL, pn TEXT NOT NULL);",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO device (id, lid, pn) VALUES (1, '', ?)")
        .bind(pn)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
}

#[tokio::test]
async fn the_linked_probe_tells_a_paired_store_from_a_fresh_or_locked_one() {
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("empty.db");
    std::fs::write(&empty, b"").unwrap();
    assert!(!is_linked(&empty).await.unwrap(), "no device table yet");
    let fresh = dir.path().join("fresh.db");
    device_store(&fresh, "").await;
    assert!(
        !is_linked(&fresh).await.unwrap(),
        "an unlinked start writes the row without a number"
    );
    let paired = dir.path().join("paired.db");
    device_store(&paired, "4917000000:12@s.whatsapp.net").await;
    assert!(is_linked(&paired).await.unwrap());
    // Held by a writer: unknown, not "not linked".
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&paired)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete);
    let mut writer = <sqlx::SqliteConnection as sqlx::Connection>::connect_with(&opts)
        .await
        .unwrap();
    sqlx::raw_sql("BEGIN EXCLUSIVE")
        .execute(&mut writer)
        .await
        .unwrap();
    let locked = is_linked(&paired).await.unwrap_err();
    assert!(format!("{locked:#}").contains("locked"), "{locked:#}");
    let missing = is_linked(&dir.path().join("none/whatsapp.db")).await;
    assert!(missing.is_err(), "a missing store is no answer either");
}

#[test]
fn a_stopped_run_names_its_cause_and_a_logout_removes_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("whatsapp.db");
    for name in ["whatsapp.db", "whatsapp.db-wal", "whatsapp.db-shm"] {
        std::fs::write(dir.path().join(name), b"x").unwrap();
    }
    assert!(
        stopped(None, &store).is_ok(),
        "the command loop ended by itself"
    );
    assert_eq!(
        stopped(Some(&Stop::PairingFailed), &store)
            .unwrap_err()
            .to_string(),
        "pairing ended without a link"
    );
    assert!(store.is_file(), "a failed pairing keeps the store");
    assert_eq!(
        stopped(Some(&Stop::LoggedOut), &store)
            .unwrap_err()
            .to_string(),
        "logged out by the phone. Link again with `schnattr login`."
    );
    assert!(
        std::fs::read_dir(dir.path()).unwrap().next().is_none(),
        "the store and its sidecars are gone"
    );
    assert!(
        stopped(Some(&Stop::LoggedOut), &store).is_err(),
        "a logout without a store is still a logout"
    );
}
