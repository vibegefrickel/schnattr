//! Small macOS glue that the TUI and the adapters share: `AppleScript` quoting and the privacy
//! permissions. The permissions are Full Disk Access for chat.db and Contacts, Automation for
//! iMessage sends, and Microphone for voice messages.

use std::{fs::File, io, path::Path, process::Command};

use anyhow::{Context as _, Result, ensure};

/// System Settings → Privacy & Security → Full Disk Access.
pub(crate) const FULL_DISK_ACCESS_PANE: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";

/// System Settings → Privacy & Security → Automation.
pub(crate) const AUTOMATION_PANE: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation";

/// System Settings → Privacy & Security → Microphone.
pub(crate) const MICROPHONE_PANE: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";

/// Terminal apps by bundle id and `TERM_PROGRAM`, with the name that System Settings lists them
/// under.
const TERMINALS: &[(&str, &str, &str)] = &[
    ("com.apple.Terminal", "Apple_Terminal", "Terminal"),
    ("com.googlecode.iterm2", "iTerm.app", "iTerm"),
    ("com.mitchellh.ghostty", "ghostty", "Ghostty"),
    ("net.kovidgoyal.kitty", "kitty", "kitty"),
    ("com.github.wez.wezterm", "WezTerm", "WezTerm"),
    ("org.alacritty", "alacritty", "Alacritty"),
    ("dev.warp.Warp-Stable", "WarpTerminal", "Warp"),
    ("com.microsoft.VSCode", "vscode", "Visual Studio Code"),
];

/// Quote `s` as an `AppleScript` string literal.
///
/// `/usr/bin/security -i` tokenizes the same way, so `secrets` quotes with it too.
pub(crate) fn applescript_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Whether `err` or a cause is a refusal of access by the OS. EPERM is what privacy protection
/// answers, EACCES what file modes answer.
pub(crate) fn is_permission_denied(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        let io = cause.downcast_ref::<io::Error>().or_else(|| {
            cause.downcast_ref::<sqlx::Error>().and_then(|e| match e {
                sqlx::Error::Io(io) => Some(io),
                _ => None,
            })
        });
        io.is_some_and(|e| e.kind() == io::ErrorKind::PermissionDenied)
    })
}

/// Whether the OS refuses to open `path` although it is there. sqlite only says "unable to
/// open database file".
pub(crate) fn access_denied(path: &Path) -> bool {
    File::open(path).is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied)
}

/// Whether the open of `path` failed with `err` because of missing permissions, not a missing
/// or broken file.
pub(crate) fn open_denied(err: &anyhow::Error, path: &Path) -> bool {
    is_permission_denied(err) || access_denied(path)
}

/// Whether the stderr of osascript says that macOS refused Apple Events: -1743 not authorized,
/// -1744 macOS must ask the user first.
pub(crate) fn automation_denied(stderr: &str) -> bool {
    ["-1743", "-1744"].iter().any(|code| stderr.contains(code))
}

/// Whether the stderr of ffmpeg says that `AVFoundation` did not open the microphone. Then
/// macOS refused the permission, and ffmpeg names no reason of its own. Only the lines of
/// `AVFoundation` count: "Permission denied" on the output file is no microphone refusal.
pub(crate) fn microphone_denied(stderr: &str) -> bool {
    stderr
        .lines()
        .map(str::to_lowercase)
        .filter(|line| line.contains("avfoundation"))
        .any(|line| {
            [
                "failed to create av capture input device",
                "not authorized",
                "denied",
            ]
            .iter()
            .any(|text| line.contains(text))
        })
}

/// The fix for a refused Microphone permission, as one line for the status line.
pub(crate) fn microphone_hint() -> String {
    format!(
        "Allow {} to use the microphone (System Settings → Privacy & Security → Microphone)",
        responsible()
    )
}

/// The ffmpeg that records voice messages, from the PATH of this process.
pub(crate) fn ffmpeg() -> Option<std::path::PathBuf> {
    binary_on_path("ffmpeg", std::env::var_os("PATH").as_deref())
}

/// Who macOS holds the privacy grants of schnattr against: the terminal app that started it,
/// and the multiplexer in between.
pub(crate) fn responsible() -> String {
    let var = |key: &str| std::env::var(key).ok();
    let terminal = responsible_from(
        var("__CFBundleIdentifier").as_deref(),
        var("TERM_PROGRAM").as_deref(),
    );
    match multiplexer(var) {
        Some(mux) => with_multiplexer(
            &terminal,
            mux,
            binary_on_path(mux, std::env::var_os("PATH").as_deref()).as_deref(),
        ),
        None => terminal,
    }
}

/// The terminal multiplexer that schnattr runs inside, from the markers that each one sets.
/// For everything that starts in it, macOS reads the grants of the multiplexer, not the grants
/// of the terminal app.
pub(crate) fn multiplexer(var: impl Fn(&str) -> Option<String>) -> Option<&'static str> {
    if var("TERM_PROGRAM").as_deref() == Some("herdr") {
        Some("herdr")
    } else if var("TMUX").is_some() {
        Some("tmux")
    } else if var("ZELLIJ").is_some() {
        Some("zellij")
    } else if var("STY").is_some() {
        Some("screen")
    } else {
        None
    }
}

/// The real file of the program `name` on `path` (symlinks resolved). System Settings needs the
/// actual binary, which Homebrew keeps under a versioned Cellar path.
pub(crate) fn binary_on_path(
    name: &str,
    path: Option<&std::ffi::OsStr>,
) -> Option<std::path::PathBuf> {
    tuilibr::programs::find_on_path(name, path).and_then(|found| std::fs::canonicalize(found).ok())
}

/// "Ghostty and herdr (/opt/homebrew/Cellar/herdr/0.9.3/bin/herdr)": both need the grant.
pub(crate) fn with_multiplexer(terminal: &str, mux: &str, binary: Option<&Path>) -> String {
    match binary {
        Some(path) => format!("{terminal} and {mux} ({})", path.display()),
        None => format!("{terminal} and {mux}"),
    }
}

/// [`responsible`] from the environment that it reads. The bundle id is the app itself, while
/// `TERM_PROGRAM` can name a multiplexer.
pub(crate) fn responsible_from(bundle: Option<&str>, term_program: Option<&str>) -> String {
    let by_bundle = |id: &str| {
        TERMINALS.iter().find(|t| t.0 == id).map_or_else(
            || id.rsplit('.').next().unwrap_or(id).to_owned(),
            |t| t.2.to_owned(),
        )
    };
    bundle
        .filter(|id| !id.is_empty())
        .map(by_bundle)
        .or_else(|| {
            let program = term_program?;
            TERMINALS
                .iter()
                .find(|t| t.1 == program)
                .map(|t| t.2.to_owned())
        })
        .unwrap_or_else(|| "your terminal".to_owned())
}

/// The fix for missing Full Disk Access, as one line for a status bar or a log.
pub(crate) fn full_disk_access_hint(what: &str) -> String {
    format!(
        "no access to {what}: give {} Full Disk Access (System Settings → Privacy & Security → \
         Full Disk Access; ⌘⇧G in the + dialog takes a path), restart them, then restart schnattr",
        responsible()
    )
}

/// The fix for a refused Automation permission (sending through Messages.app).
pub(crate) fn automation_hint() -> String {
    format!(
        "Messages refused control by {}: allow it in System Settings → Privacy & Security → \
         Automation",
        responsible()
    )
}

/// Show a System Settings pane, for example [`FULL_DISK_ACCESS_PANE`].
pub(crate) fn open_settings(pane: &str) -> Result<()> {
    let status = Command::new("/usr/bin/open")
        .arg(pane)
        .status()
        .context("run /usr/bin/open")?;
    ensure!(status.success(), "open {pane} failed ({status})");
    Ok(())
}

/// A file `name` in `dir` that the current user cannot open. If the user can read it anyway
/// (root), `None`, so a test has nothing to show.
#[cfg(test)]
pub(crate) fn unreadable_file(dir: &Path, name: &str) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    let path = dir.join(name);
    std::fs::write(&path, b"").ok()?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).ok()?;
    File::open(&path).is_err().then_some(path)
}

#[cfg(test)]
mod tests {
    use anyhow::anyhow;

    use super::*;

    #[test]
    fn applescript_strings_escape_quotes_and_backslashes() {
        assert_eq!(applescript_string(r#"a"b\c"#), r#""a\"b\\c""#);
    }

    #[test]
    fn permission_errors_are_told_from_other_io_errors() {
        let denied = io::Error::from_raw_os_error(1); // EPERM, what privacy protection answers
        let mode = io::Error::from_raw_os_error(13); // EACCES
        let missing = io::Error::from(io::ErrorKind::NotFound);
        assert!(is_permission_denied(&anyhow!(denied).context("open")));
        assert!(is_permission_denied(&anyhow!(mode)));
        assert!(is_permission_denied(&anyhow!(sqlx::Error::Io(
            io::Error::from_raw_os_error(1)
        ))));
        assert!(!is_permission_denied(&anyhow!(missing)));
        assert!(!is_permission_denied(&anyhow!(
            "unable to open database file"
        )));
    }

    #[tokio::test]
    async fn an_unreadable_database_is_a_permission_problem_a_missing_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.db");
        assert!(!access_denied(&missing));
        let Some(path) = unreadable_file(dir.path(), "chat.db") else {
            return;
        };
        assert!(access_denied(&path));
        let opts = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .read_only(true);
        let err = sqlx::SqlitePool::connect_with(opts)
            .await
            .context("open")
            .unwrap_err();
        assert!(open_denied(&err, &path), "{err:#}");
        assert!(!open_denied(&anyhow!("broken"), &missing));
    }

    #[test]
    fn osascript_automation_refusals_are_recognised() {
        assert!(automation_denied(
            "36:120: execution error: Not authorized to send Apple events to Messages. (-1743)"
        ));
        assert!(automation_denied("execution error: (-1744)"));
        assert!(!automation_denied(
            "execution error: Messages got an error: Can’t get participant. (-1728)"
        ));
    }

    #[test]
    fn ffmpeg_microphone_refusals_are_recognised() {
        assert!(microphone_denied(
            "[AVFoundation indev @ 0x7eac14140] Failed to create AV capture input device: \
             Cannot use MacBook Pro Microphone"
        ));
        assert!(!microphone_denied(
            "[AVFoundation indev @ 0x7eac14140] Audio device not found"
        ));
        assert!(
            !microphone_denied(
                "[out#0/ipod @ 0x1] Error opening output /cache/voice/1.m4a: Permission denied"
            ),
            "an unwritable output file is no microphone refusal"
        );
        assert!(microphone_hint().ends_with(
            " to use the microphone (System Settings → Privacy & Security → Microphone)"
        ));
    }

    #[test]
    fn the_responsible_app_is_the_terminal() {
        let ghostty = Some("com.mitchellh.ghostty");
        assert_eq!(responsible_from(ghostty, Some("tmux")), "Ghostty");
        assert_eq!(responsible_from(Some("org.example.Shell"), None), "Shell");
        assert_eq!(responsible_from(None, Some("Apple_Terminal")), "Terminal");
        assert_eq!(responsible_from(None, Some("tmux")), "your terminal");
        assert_eq!(responsible_from(Some(""), None), "your terminal");
    }

    #[test]
    fn multiplexers_are_named_with_their_real_binary() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| (*v).to_owned())
            }
        };
        assert_eq!(
            multiplexer(env(&[("TERM_PROGRAM", "herdr")])),
            Some("herdr")
        );
        assert_eq!(
            multiplexer(env(&[("TMUX", "/tmp/tmux-501/default,1,0")])),
            Some("tmux")
        );
        assert_eq!(multiplexer(env(&[("ZELLIJ", "0")])), Some("zellij"));
        assert_eq!(multiplexer(env(&[("STY", "1.tty.host")])), Some("screen"));
        assert_eq!(multiplexer(env(&[("TERM_PROGRAM", "ghostty")])), None);

        // A Homebrew-style symlink resolves to the versioned file that System Settings needs.
        let dir = tempfile::tempdir().unwrap();
        let cellar = dir.path().join("Cellar/herdr/0.9.3/bin");
        std::fs::create_dir_all(&cellar).unwrap();
        std::fs::write(cellar.join("herdr"), b"").unwrap();
        let executable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(cellar.join("herdr"), executable).unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(cellar.join("herdr"), bin.join("herdr")).unwrap();
        let path = std::env::join_paths([dir.path().join("empty"), bin]).unwrap();
        let found = binary_on_path("herdr", Some(&path)).unwrap();
        assert_eq!(found, std::fs::canonicalize(cellar.join("herdr")).unwrap());
        assert!(binary_on_path("herdr", None).is_none());

        assert_eq!(
            with_multiplexer("Ghostty", "herdr", Some(&found)),
            format!("Ghostty and herdr ({})", found.display())
        );
        assert_eq!(
            with_multiplexer("Ghostty", "tmux", None),
            "Ghostty and tmux"
        );
    }

    #[test]
    fn hints_name_the_settings_pane() {
        assert!(
            full_disk_access_hint("Messages data").starts_with("no access to Messages data: give ")
        );
        assert!(full_disk_access_hint("x").contains(
            "Full Disk Access (System Settings → Privacy & Security → Full Disk Access; ⌘⇧G in \
             the + dialog takes a path), restart them, then restart schnattr"
        ));
        assert!(
            automation_hint()
                .ends_with(": allow it in System Settings → Privacy & Security → Automation")
        );
    }
}
