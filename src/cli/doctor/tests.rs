use super::{accounts::*, permissions::*, *};
use crate::{
    cli::tests::{fake_daemon, fake_daemon_of_any_build},
    config::AccountConfig,
    model::{Account, Network},
};

const NO_PROBES: Probes = Probes {
    telegram_credentials: |_| Ok(None),
    slack_credentials: |_| Ok(config::SlackTokens::default()),
    denied: |_| false,
    address_books: AddressBooks::default,
    responsible: || "Ghostty".to_owned(),
    ffmpeg: || None,
};

fn write_config(paths: &Paths, text: &str) {
    std::fs::create_dir_all(&paths.config_dir).unwrap();
    std::fs::write(paths.config_file(), text).unwrap();
}

/// A chat.db stand-in with two rows in `message`.
async fn chat_db(path: &Path) {
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    let pool = sqlx::SqlitePool::connect_with(opts).await.unwrap();
    sqlx::raw_sql("CREATE TABLE message (text TEXT); INSERT INTO message VALUES ('a'), ('b');")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
}

#[tokio::test]
async fn a_broken_config_ends_the_report_with_the_error() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    write_config(&paths, "bogus = 1\n");
    let lines = report(&paths, &NO_PROBES).await.unwrap().lines;
    assert_eq!(lines.len(), 2);
    assert!(lines[1].starts_with("  ERROR "), "{}", lines[1]);
}

#[tokio::test]
async fn the_report_checks_every_account_the_store_and_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    // iMessage reads the real chat.db of the user. The tests run `imessage_line` on a stand-in.
    write_config(
        &paths,
        "[accounts.signal]\n[accounts.whatsapp]\nacknowledge_unofficial = true\n\
         [accounts.telegram]\n[accounts.slack.acme]\n",
    );
    std::fs::create_dir_all(paths.account_dir("whatsapp")).unwrap();
    std::fs::write(adapters::whatsapp_store(&paths, "whatsapp"), b"").unwrap();
    let report = report(&paths, &NO_PROBES).await.unwrap();
    assert!(!report.needs_full_disk_access);
    let lines = report.lines.join("\n");
    for expected in [
        "account:  signal (Signal)",
        "signal.db MISSING (run `schnattr login signal`)",
        "  unofficial client acknowledged · store ",
        "whatsapp.db exists but not linked (run `schnattr login whatsapp`)",
        "  credentials MISSING",
        "telegram.json MISSING",
        "account:  slack.acme (Slack)\n  user token MISSING · app token MISSING · slack.json \
         MISSING (run `schnattr login slack.acme`)",
        "permissions: macOS grants them to Ghostty, not to schnattr\n  Contacts: no address \
         book found, names fall back to numbers\n  ffmpeg NOT found: voice messages cannot be \
         recorded\nstore:",
        "  missing (the daemon creates it at its first start)",
        "  daemon not running",
    ] {
        assert!(lines.contains(expected), "{expected:?} missing in\n{lines}");
    }
}

#[tokio::test]
async fn account_checks_explain_what_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let line = imessage_line(&dir.path().join("missing/chat.db"), &NO_PROBES).await;
    assert!(line.contains("chat.db NOT readable"), "{line}");
    let chat = dir.path().join("chat.db");
    chat_db(&chat).await;
    assert_eq!(
        imessage_line(&chat, &NO_PROBES).await,
        "  chat.db readable, 2 messages"
    );
    let whatsapp = AccountConfig::Whatsapp {
        label: None,
        acknowledge_unofficial: false,
    };
    let lines = account_lines(&paths, "whatsapp", &whatsapp, &NO_PROBES).await;
    assert!(lines[0].starts_with("  DISABLED until"), "{lines:?}");
}

/// A `WhatsApp` store stand-in: whatsapp-rust's `device` row with `pn`.
async fn whatsapp_db(path: &Path, pn: &str) {
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete)
        .create_if_missing(true);
    let pool = sqlx::SqlitePool::connect_with(opts).await.unwrap();
    sqlx::raw_sql("CREATE TABLE device (id INTEGER PRIMARY KEY NOT NULL, pn TEXT NOT NULL);")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO device (id, pn) VALUES (1, ?)")
        .bind(pn)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
}

#[tokio::test]
async fn the_whatsapp_store_says_whether_it_is_linked() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let whatsapp = AccountConfig::Whatsapp {
        label: None,
        acknowledge_unofficial: true,
    };
    let line = async || account_lines(&paths, "whatsapp", &whatsapp, &NO_PROBES).await[0].clone();
    assert!(
        line()
            .await
            .ends_with("whatsapp.db MISSING (run `schnattr login whatsapp`)")
    );
    let path = adapters::whatsapp_store(&paths, "whatsapp");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    whatsapp_db(&path, "").await;
    assert!(
        line()
            .await
            .ends_with("whatsapp.db exists but not linked (run `schnattr login whatsapp`)")
    );
    std::fs::remove_file(&path).unwrap();
    whatsapp_db(&path, "4917000000:12@s.whatsapp.net").await;
    assert!(line().await.ends_with("whatsapp.db exists, linked"));
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&path)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete);
    let mut writer = <sqlx::SqliteConnection as sqlx::Connection>::connect_with(&opts)
        .await
        .unwrap();
    sqlx::raw_sql("BEGIN EXCLUSIVE")
        .execute(&mut writer)
        .await
        .unwrap();
    let locked = line().await;
    assert!(
        locked.contains("whatsapp.db exists, link unknown (") && locked.contains("locked"),
        "{locked}"
    );
}

#[tokio::test]
async fn a_denied_chat_db_names_the_missing_permission() {
    let dir = tempfile::tempdir().unwrap();
    let denied = Probes {
        denied: |_| true,
        ..NO_PROBES
    };
    assert_eq!(
        imessage_line(&dir.path().join("chat.db"), &denied).await,
        "  chat.db NOT readable: no Full Disk Access (see permissions)"
    );
}

#[test]
fn missing_full_disk_access_names_the_app_and_the_settings_pane() {
    let denied = Probes {
        denied: |p| p.ends_with("chat.db"),
        address_books: || AddressBooks {
            paths: vec!["/book/AddressBook-v22.abcddb".into()],
            refused: false,
        },
        ..NO_PROBES
    };
    let (lines, missing) = permission_lines(Some(Path::new("/m/chat.db")), &denied);
    assert!(missing);
    assert_eq!(
        lines[..4],
        [
            "permissions: macOS grants them to Ghostty, not to schnattr",
            "  chat.db NOT readable: Full Disk Access missing, iMessage stays offline",
            "  Contacts readable",
            "  give Ghostty Full Disk Access: System Settings → Privacy & Security → Full Disk \
             Access (`open 'x-apple.systempreferences:com.apple.preference.security?\
             Privacy_AllFiles'` opens the pane), then restart schnattr",
        ]
    );
    assert!(
        lines[4].starts_with("  sending iMessages: allow Ghostty to control"),
        "{}",
        lines[4]
    );
    let contacts_only = Probes {
        denied: |_| true,
        ..denied
    };
    let (lines, missing) = permission_lines(None, &contacts_only);
    assert!(missing);
    assert_eq!(
        lines[1],
        "  Contacts NOT readable: Full Disk Access missing, names fall back to numbers"
    );
    assert_eq!(
        lines.len(),
        3,
        "no chat.db or Automation line without iMessage"
    );

    let refused = Probes {
        address_books: || AddressBooks {
            paths: Vec::new(),
            refused: true,
        },
        ..NO_PROBES
    };
    let (lines, missing) = permission_lines(None, &refused);
    assert!(missing, "a refused listing is no missing address book");
    assert_eq!(
        lines[1..],
        [
            "  Contacts NOT readable: Full Disk Access missing, names fall back to numbers",
            &full_disk_access_fix("Ghostty"),
        ]
    );
}

#[test]
fn the_microphone_line_names_the_grant_and_ffmpeg() {
    assert_eq!(
        microphone_line("Ghostty", Some(Path::new("/opt/homebrew/bin/ffmpeg"))),
        "  microphone: macOS asks Ghostty on the first recording (`open \
         'x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone'` opens \
         the pane); `ffmpeg` found at /opt/homebrew/bin/ffmpeg"
    );
    assert_eq!(
        microphone_line("Ghostty", None),
        "  ffmpeg NOT found: voice messages cannot be recorded"
    );
}

#[tokio::test]
async fn telegram_credentials_come_from_the_keychain() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let telegram = AccountConfig::Telegram { label: None };
    let source = async |probes: &Probes| {
        account_lines(&paths, "telegram", &telegram, probes).await[0].clone()
    };
    assert_eq!(
        source(&NO_PROBES).await,
        "  credentials MISSING (run `schnattr login telegram`)"
    );
    let keychain = Probes {
        telegram_credentials: |_| Ok(Some((1, "hash".into()))),
        ..NO_PROBES
    };
    assert_eq!(source(&keychain).await, "  credentials macOS Keychain");
    let locked = Probes {
        telegram_credentials: |_| Err(anyhow::anyhow!("locked")),
        ..NO_PROBES
    };
    assert_eq!(
        source(&locked).await,
        "  credentials Keychain not readable: locked"
    );
}

#[tokio::test]
async fn slack_checks_tokens_account_file_and_scopes() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let slack = AccountConfig::Slack { label: None };
    let keychain = Probes {
        slack_credentials: |_| {
            Ok(config::SlackTokens {
                user: Some("xoxp-1".into()),
                app: Some("xapp-1".into()),
            })
        },
        ..NO_PROBES
    };
    let mut file = adapters::slack::AccountFile {
        team_id: "T0123".into(),
        team: "ACME".into(),
        user_id: "U0456".into(),
        scopes: adapters::slack::USER_SCOPES.map(str::to_owned).to_vec(),
        ..Default::default()
    };
    let path = adapters::slack_account_file(&paths, "slack.acme");
    file.save(&path).unwrap();
    assert_eq!(
        account_lines(&paths, "slack.acme", &slack, &keychain).await,
        [
            "  user token present · app token present · slack.json: ACME (T0123), user U0456",
            "  scopes ok (21/21)",
        ]
    );
    file.scopes
        .retain(|s| s != "channels:write" && s != "im:read");
    file.save(&path).unwrap();
    let lines = account_lines(&paths, "slack.acme", &slack, &keychain).await;
    assert!(
        lines[1].starts_with("  scopes MISSING: im:read, channels:write (add them"),
        "{lines:?}"
    );
    std::fs::write(&path, b"{").unwrap();
    let locked = Probes {
        slack_credentials: |_| Err(anyhow::anyhow!("locked")),
        ..NO_PROBES
    };
    let lines = account_lines(&paths, "slack.acme", &slack, &locked).await;
    assert!(
        lines[0].starts_with("  tokens: Keychain not readable: locked · slack.json NOT readable"),
        "{lines:?}"
    );
    assert_eq!(lines.len(), 1, "no scope line without a readable file");
}

#[tokio::test]
async fn an_unopenable_store_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    std::fs::create_dir_all(paths.store_db()).unwrap();
    let lines = store_lines(&paths).await;
    assert!(lines[1].starts_with("  ERROR "), "{lines:?}");
}

#[tokio::test]
async fn doctor_reads_the_store_and_neither_creates_nor_migrates_it() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    let path = paths.store_db();
    assert_eq!(
        store_lines(&paths).await[1],
        "  missing (the daemon creates it at its first start)"
    );
    assert!(!path.exists(), "doctor created no store");
    paths.ensure_dirs().unwrap();
    store::Store::open(&path).await.unwrap().close().await;
    assert_eq!(store_lines(&paths).await[1], "  0 chats, 0 messages");

    let opts = sqlx::sqlite::SqliteConnectOptions::new().filename(&path);
    let pool = sqlx::SqlitePool::connect_with(opts).await.unwrap();
    sqlx::raw_sql("PRAGMA user_version = 7")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        store_lines(&paths).await[1],
        "  store version 7, migrates at the next start"
    );
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&pool)
        .await
        .unwrap();
    pool.close().await;
    assert_eq!(version, 7, "doctor migrated nothing");
    assert!(!store::backup_dir(&path).exists(), "doctor wrote no backup");
}

#[tokio::test]
async fn a_running_daemon_reports_its_build_and_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    fake_daemon(&paths, |req| match req {
        ipc::Request::Accounts => ipc::Response::Accounts(vec![Account {
            id: "signal".into(),
            network: Network::Signal,
            label: "signal".into(),
            state: ConnState::Connected,
        }]),
        _ => ipc::Response::Ok,
    });
    let lines = daemon_lines(&paths).await;
    assert!(lines[0].starts_with("  daemon running: pid "), "{lines:?}");
    assert!(
        lines[0].ends_with(&format!(" build {}", ipc::build_id())),
        "no build note for this build: {lines:?}"
    );
    assert_eq!(lines[1], "  signal       connected");
    assert_eq!(
        state_text("slack.acme", &ConnState::LoggedOut),
        "not linked (run `schnattr login slack.acme`)"
    );
    assert_eq!(
        state_text("signal", &ConnState::Error("boom".into())),
        "error: boom"
    );
}

#[tokio::test]
async fn a_daemon_answering_nonsense_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    fake_daemon_of_any_build(&paths, |_| ipc::Response::Ok);
    assert_eq!(
        daemon_lines(&paths).await,
        ["  daemon not answering: unexpected reply Ok"]
    );
}

#[test]
fn a_readable_chat_db_is_reported_without_a_fix() {
    let (lines, missing) = permission_lines(Some(Path::new("/m/chat.db")), &NO_PROBES);
    assert!(!missing);
    assert!(lines.iter().any(|l| l == "  chat.db readable"), "{lines:?}");
}

#[test]
fn a_file_is_reported_as_there_or_missing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session");
    assert_eq!(
        file_state(&file, "telegram"),
        "MISSING (run `schnattr login telegram`)"
    );
    std::fs::write(&file, b"x").unwrap();
    assert_eq!(file_state(&file, "telegram"), "exists");
}

#[tokio::test]
async fn a_daemon_of_this_build_with_unreadable_accounts_gets_one_line() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::temp(dir.path());
    fake_daemon(&paths, |_| ipc::Response::Ok);
    let lines = daemon_lines(&paths).await;
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(!lines[0].contains("build than"), "{lines:?}");
}

#[tokio::test]
async fn a_daemon_of_another_build_is_called_newer_or_older_and_gets_no_account_request() {
    static BUILD: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    for (build, note) in [
        (format!("1-{}", u64::MAX), " (newer build than this binary)"),
        ("1-0".to_owned(), " (older build than this binary)"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::temp(dir.path());
        *BUILD.lock().unwrap() = build.clone();
        fake_daemon_of_any_build(&paths, |req| match req {
            ipc::Request::Hello => ipc::Response::Hello {
                protocol: ipc::PROTOCOL_VERSION,
                version: "0.0.1".into(),
                build: BUILD.lock().unwrap().clone(),
                pid: 7,
            },
            _ => ipc::Response::Accounts(Vec::new()),
        });
        let lines = daemon_lines(&paths).await;
        assert_eq!(
            lines,
            [format!(
                "  daemon running: pid 7, version 0.0.1, build {build}{note}"
            )],
            "no account request to another build"
        );
    }
}

#[test]
fn connection_states_read_in_words() {
    assert_eq!(state_text("signal", &ConnState::Connecting), "connecting");
    assert_eq!(
        state_text("signal", &ConnState::Disconnected),
        "disconnected"
    );
    assert_eq!(state_text("signal", &ConnState::Connected), "connected");
}
