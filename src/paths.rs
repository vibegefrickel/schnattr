//! Filesystem locations: the XDG folders of `tuilibr::dirs`, also on macOS. The macOS folders of
//! the builds before 2026-11-20 are here too, for the one-time move (`cli::folder_move`).

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use tuilibr::dirs::AppDirs;

/// The name of the folders of schnattr below each XDG base folder.
pub(crate) const APP: &str = "schnattr";

#[derive(Clone, Debug)]
#[expect(clippy::struct_field_names, reason = "they are the four directories")]
pub(crate) struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    /// Where `S` saves the attachments of a message: the Downloads folder of the user.
    pub downloads_dir: PathBuf,
}

impl Paths {
    /// The config, data and cache folders of `dirs`, and the Downloads folder of its home. The
    /// log stays in the data folder, next to the socket of the daemon.
    pub(crate) fn from_dirs(dirs: &AppDirs) -> Self {
        Self {
            config_dir: dirs.config.clone(),
            data_dir: dirs.data.clone(),
            cache_dir: dirs.cache.clone(),
            downloads_dir: dirs.home.join("Downloads"),
        }
    }

    pub(crate) fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }
    pub(crate) fn socket(&self) -> PathBuf {
        self.data_dir.join("sock")
    }
    pub(crate) fn store_db(&self) -> PathBuf {
        self.data_dir.join("schnattr.db")
    }
    pub(crate) fn log_file(&self) -> PathBuf {
        self.data_dir.join("daemon.log")
    }
    pub(crate) fn account_dir(&self, account: &str) -> PathBuf {
        self.data_dir.join("accounts").join(account)
    }
    pub(crate) fn media_dir(&self, account: &str) -> PathBuf {
        self.cache_dir.join("media").join(account)
    }
    /// The gallery folders of the TUI: one folder of links per chat (`o` on a picture).
    pub(crate) fn gallery_dir(&self) -> PathBuf {
        self.cache_dir.join("gallery")
    }
    /// The loop files of the videos and animations in the timeline, and the tone map cubes of
    /// ffmpeg. A warm folder starts a loop without ffmpeg.
    pub(crate) fn loops_dir(&self) -> PathBuf {
        self.cache_dir.join("loops")
    }

    /// Create the directories. Data and cache hold sessions and messages, so they are
    /// owner-only.
    pub(crate) fn ensure_dirs(&self) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt as _;
        for d in [&self.config_dir, &self.data_dir, &self.cache_dir] {
            std::fs::create_dir_all(d)?;
        }
        for d in [&self.data_dir, &self.cache_dir] {
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700))?;
        }
        if let Err(e) = exclude_from_backups(&self.cache_dir) {
            tracing::debug!(
                "Time Machine still backs up {}: {e}",
                self.cache_dir.display()
            );
        }
        Ok(())
    }

    /// The lock file that keeps a second daemon from stealing the socket.
    pub(crate) fn lock_file(&self) -> PathBuf {
        self.data_dir.join("daemon.lock")
    }
}

/// The value that `tmutil addexclusion` writes: a binary property list with the string
/// `com.apple.backupd`.
const BACKUP_EXCLUSION: &[u8] = b"bplist00_\x10\x11com.apple.backupd\x08\
    \x00\x00\x00\x00\x00\x00\x01\x01\x00\x00\x00\x00\x00\x00\x00\x01\
    \x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x1c";

/// Keep `dir` out of Time Machine, as `tmutil addexclusion` does. macOS leaves out
/// `~/Library/Caches`, but not `~/.cache`, and the media cache can hold gigabytes.
#[expect(unsafe_code, reason = "setxattr has no safe std wrapper")]
fn exclude_from_backups(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt as _;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
    // SAFETY: the path and the name are NUL-terminated C strings. The value pointer and its
    // length come from one static slice. setxattr only reads them during the call.
    let result = unsafe {
        libc::setxattr(
            path.as_ptr(),
            c"com.apple.metadata:com_apple_backup_excludeItem".as_ptr(),
            BACKUP_EXCLUSION.as_ptr().cast(),
            BACKUP_EXCLUSION.len(),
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

/// `$HOME`. Without it in the environment, the password database.
pub(crate) fn home_dir() -> Result<PathBuf> {
    std::env::home_dir().context("no home directory: HOME is not set and the user has none")
}

/// Expand a leading `~/` (chat.db stores attachment paths that way).
pub(crate) fn expand_tilde(p: &str) -> Result<PathBuf> {
    match p.strip_prefix("~/") {
        Some(rest) => Ok(home_dir()?.join(rest)),
        None => Ok(PathBuf::from(p)),
    }
}

/// The XDG folders of schnattr from the variables of the process.
pub(crate) fn app_dirs() -> Result<AppDirs> {
    AppDirs::from_env(APP, None).context("no home directory: HOME is not set or empty")
}

/// The data and the cache folder of the builds before the XDG folders (2026-11-20): the macOS
/// conventions below the home folder. Only the one-time move reads them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OldFolders {
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
}

impl OldFolders {
    /// The old folders below `home`.
    pub(crate) fn in_home(home: &Path) -> Self {
        Self {
            data_dir: home.join("Library/Application Support").join(APP),
            cache_dir: home.join("Library/Caches").join(APP),
        }
    }
}

/// Config, data and cache directories under one temporary root.
#[cfg(test)]
impl Paths {
    pub(crate) fn temp(root: &Path) -> Self {
        Self {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
            downloads_dir: root.join("downloads"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    /// The folders of schnattr for the variables in `vars`.
    fn paths_for(vars: &[(&str, &str)]) -> Paths {
        let dirs = AppDirs::from_vars(APP, None, |name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.into())
        })
        .unwrap();
        Paths::from_dirs(&dirs)
    }

    #[test]
    fn the_folders_follow_xdg_when_set_and_home_otherwise() {
        let with_xdg = paths_for(&[
            ("HOME", "/Users/me"),
            ("XDG_CONFIG_HOME", "/xdg/config"),
            ("XDG_DATA_HOME", "/xdg/data"),
            ("XDG_CACHE_HOME", "/xdg/cache"),
        ]);
        assert_eq!(with_xdg.config_dir, PathBuf::from("/xdg/config/schnattr"));
        assert_eq!(
            with_xdg.config_file(),
            PathBuf::from("/xdg/config/schnattr/config.toml")
        );
        assert_eq!(with_xdg.data_dir, PathBuf::from("/xdg/data/schnattr"));
        assert_eq!(with_xdg.cache_dir, PathBuf::from("/xdg/cache/schnattr"));
        let without = paths_for(&[("HOME", "/Users/me")]);
        assert_eq!(
            without.config_dir,
            PathBuf::from("/Users/me/.config/schnattr")
        );
        assert_eq!(
            without.data_dir,
            PathBuf::from("/Users/me/.local/share/schnattr")
        );
        assert_eq!(
            without.cache_dir,
            PathBuf::from("/Users/me/.cache/schnattr")
        );
        assert_eq!(
            without.media_dir("signal"),
            PathBuf::from("/Users/me/.cache/schnattr/media/signal")
        );
        assert_eq!(
            without.account_dir("telegram"),
            PathBuf::from("/Users/me/.local/share/schnattr/accounts/telegram")
        );
        assert_eq!(without.downloads_dir, PathBuf::from("/Users/me/Downloads"));
    }

    #[test]
    fn the_old_folders_are_the_macos_ones() {
        assert_eq!(
            OldFolders::in_home(Path::new("/Users/me")),
            OldFolders {
                data_dir: "/Users/me/Library/Application Support/schnattr".into(),
                cache_dir: "/Users/me/Library/Caches/schnattr".into(),
            }
        );
    }

    #[test]
    fn runtime_files_live_under_data_dir() {
        let p = Paths::temp(Path::new("/root"));
        for f in [p.socket(), p.store_db(), p.log_file(), p.lock_file()] {
            assert_eq!(f.parent(), Some(p.data_dir.as_path()), "{}", f.display());
        }
        assert_eq!(p.socket().file_name().unwrap(), "sock");
        assert_eq!(p.store_db().file_name().unwrap(), "schnattr.db");
        assert_eq!(p.lock_file().file_name().unwrap(), "daemon.lock");
        assert_eq!(p.log_file().file_name().unwrap(), "daemon.log");
    }

    #[test]
    fn app_dirs_reads_the_real_home() {
        let p = Paths::from_dirs(&app_dirs().unwrap());
        assert_eq!(p.downloads_dir, home_dir().unwrap().join("Downloads"));
        for dir in [&p.config_dir, &p.data_dir, &p.cache_dir] {
            assert!(dir.is_absolute() && dir.ends_with(APP), "{}", dir.display());
        }
    }

    #[test]
    fn ensure_dirs_creates_owner_only_data_and_cache() {
        let dir = tempfile::tempdir().unwrap();
        let p = Paths::temp(dir.path());
        p.ensure_dirs().unwrap();
        for d in [&p.config_dir, &p.data_dir, &p.cache_dir] {
            assert!(d.is_dir(), "{}", d.display());
        }
        for d in [&p.data_dir, &p.cache_dir] {
            let mode = std::fs::metadata(d).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{}", d.display());
        }
        p.ensure_dirs().expect("idempotent");
    }

    #[test]
    fn ensure_dirs_keeps_the_cache_out_of_time_machine() {
        let dir = tempfile::tempdir().unwrap();
        let p = Paths::temp(dir.path());
        p.ensure_dirs().unwrap();
        // `tmutil isexcluded` cannot tell the data folder: macOS leaves out the whole temporary
        // folder. So the test reads the attribute itself.
        let exclusion = |path: &Path| {
            let out = std::process::Command::new("/usr/bin/xattr")
                .args(["-px", "com.apple.metadata:com_apple_backup_excludeItem"])
                .arg(path)
                .output()
                .unwrap();
            out.status.success().then(|| {
                String::from_utf8_lossy(&out.stdout)
                    .split_whitespace()
                    .map(|byte| u8::from_str_radix(byte, 16).unwrap())
                    .collect::<Vec<u8>>()
            })
        };
        assert_eq!(
            exclusion(&p.cache_dir).as_deref(),
            Some(BACKUP_EXCLUSION),
            "the value of `tmutil addexclusion`"
        );
        assert_eq!(
            exclusion(&p.data_dir),
            None,
            "the data folder stays in the backups"
        );
        let out = std::process::Command::new("/usr/bin/tmutil")
            .arg("isexcluded")
            .arg(&p.cache_dir)
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).starts_with("[Excluded]"));
    }

    #[test]
    fn home_dir_is_absolute() {
        let h = home_dir().unwrap();
        assert!(h.is_absolute());
        assert!(!h.as_os_str().is_empty());
    }

    #[test]
    fn expand_tilde_only_touches_a_leading_tilde_slash() {
        assert_eq!(
            expand_tilde("~/Library/x.heic").unwrap(),
            home_dir().unwrap().join("Library/x.heic")
        );
        assert_eq!(
            expand_tilde("/abs/path").unwrap(),
            PathBuf::from("/abs/path")
        );
        assert_eq!(
            expand_tilde("relative/~/x").unwrap(),
            PathBuf::from("relative/~/x")
        );
        assert_eq!(expand_tilde("~user/x").unwrap(), PathBuf::from("~user/x"));
        assert_eq!(expand_tilde("~").unwrap(), PathBuf::from("~"));
    }
}
