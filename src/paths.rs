//! Filesystem locations: the macOS conventions for data and cache, XDG for the config.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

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
    pub(crate) fn from_env() -> Result<Self> {
        Ok(Self::from_env_with(
            &home_dir()?,
            std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
        ))
    }

    /// `from_env` with the environment as an argument, so that tests do not touch the process
    /// env.
    fn from_env_with(home: &Path, xdg_config_home: Option<PathBuf>) -> Self {
        let config_dir = xdg_config_home
            .unwrap_or_else(|| home.join(".config"))
            .join("schnattr");
        Self {
            config_dir,
            data_dir: home.join("Library/Application Support/schnattr"),
            cache_dir: home.join("Library/Caches/schnattr"),
            downloads_dir: home.join("Downloads"),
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
        Ok(())
    }

    /// The lock file that keeps a second daemon from stealing the socket.
    pub(crate) fn lock_file(&self) -> PathBuf {
        self.data_dir.join("daemon.lock")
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

    #[test]
    fn config_follows_xdg_when_set_and_home_otherwise() {
        let with_xdg = Paths::from_env_with(Path::new("/Users/me"), Some("/xdg/cfg".into()));
        assert_eq!(with_xdg.config_dir, PathBuf::from("/xdg/cfg/schnattr"));
        assert_eq!(
            with_xdg.config_file(),
            PathBuf::from("/xdg/cfg/schnattr/config.toml")
        );
        let without = Paths::from_env_with(Path::new("/Users/me"), None);
        assert_eq!(
            without.config_dir,
            PathBuf::from("/Users/me/.config/schnattr")
        );
    }

    #[test]
    fn data_and_cache_follow_macos_conventions() {
        let p = Paths::from_env_with(Path::new("/Users/me"), None);
        assert_eq!(
            p.data_dir,
            PathBuf::from("/Users/me/Library/Application Support/schnattr")
        );
        assert_eq!(
            p.cache_dir,
            PathBuf::from("/Users/me/Library/Caches/schnattr")
        );
        assert_eq!(
            p.media_dir("signal"),
            PathBuf::from("/Users/me/Library/Caches/schnattr/media/signal")
        );
        assert_eq!(
            p.account_dir("telegram"),
            PathBuf::from("/Users/me/Library/Application Support/schnattr/accounts/telegram")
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
    fn from_env_reads_the_real_home() {
        let p = Paths::from_env().unwrap();
        assert!(p.data_dir.starts_with(home_dir().unwrap()));
        assert!(p.cache_dir.starts_with(home_dir().unwrap()));
        assert_eq!(p.downloads_dir, home_dir().unwrap().join("Downloads"));
        assert!(p.config_dir.ends_with("schnattr"));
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
