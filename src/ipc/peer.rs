//! Who is at the other end of a socket connection. The socket is owner-only, so every peer
//! runs as the user. The requests that log out, stop the daemon or send any readable file still
//! come only from the schnattr binary itself.

use std::{
    ffi::OsString,
    os::{
        fd::{AsFd as _, AsRawFd as _, BorrowedFd},
        unix::ffi::OsStringExt as _,
    },
    path::{Path, PathBuf},
    sync::OnceLock,
};

use anyhow::{Context as _, Result};
use interprocess::local_socket::tokio::Stream;

use super::{Request, Response};

/// The answer to a request that a foreign peer must not send.
pub(super) const REFUSED: &str = "refused: the client is not the schnattr binary";

/// The executable at the other end of one connection. The server reads it once, at the open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Peer {
    /// The same executable as the daemon: the TUI and the CLI commands.
    Schnattr,
    /// Another executable. `None` means that the server cannot read its path.
    Foreign(Option<PathBuf>),
}

impl Peer {
    /// Read the peer of `conn`. A peer that the server cannot read counts as foreign.
    pub(super) fn of(conn: &Stream) -> Self {
        let peer = match peer_path(conn) {
            Ok(peer) => peer,
            Err(e) => {
                tracing::debug!("ipc: the peer of a connection is unknown: {e:#}");
                return Self::Foreign(None);
            }
        };
        match own_path() {
            Some(own) if peer_is_trusted(&peer, own) => Self::Schnattr,
            _ => Self::Foreign(Some(peer)),
        }
    }

    /// The error reply for a `req` that this peer must not send, logged at `warn`.
    pub(super) fn refusal(&self, req: &Request) -> Option<Response> {
        let Self::Foreign(path) = self else {
            return None;
        };
        if !needs_schnattr(req) {
            return None;
        }
        let peer = path
            .as_deref()
            .map_or_else(|| "an unknown peer".to_owned(), |p| p.display().to_string());
        tracing::warn!("ipc: refused a {} request from {peer}", req.kind());
        Some(Response::Error(REFUSED.into()))
    }
}

/// The requests with effects that another program of the user must not trigger. A logout
/// revokes the device and deletes the store. A shutdown stops the daemon. A file send reads
/// any file.
const fn needs_schnattr(req: &Request) -> bool {
    matches!(
        req,
        Request::Logout { .. } | Request::Shutdown | Request::SendFile { .. }
    )
}

/// Whether `peer` names the file at the canonical path `own`. A peer path that the function
/// cannot resolve never matches.
pub(super) fn peer_is_trusted(peer: &Path, own: &Path) -> bool {
    peer.canonicalize().is_ok_and(|peer| peer == own)
}

/// The canonical path of the daemon binary, read at the first use and kept. A binary that goes
/// away later (an uninstall, a Homebrew cleanup) then does not make every peer foreign.
fn own_path() -> Option<&'static Path> {
    static OWN: OnceLock<Option<PathBuf>> = OnceLock::new();
    OWN.get_or_init(|| {
        std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .inspect_err(|e| tracing::debug!("ipc: the path of the daemon binary is unknown: {e}"))
            .ok()
    })
    .as_deref()
}

/// The executable of the process at the other end of `conn`.
fn peer_path(conn: &Stream) -> Result<PathBuf> {
    let Stream::UdSocket(socket) = conn;
    let pid = peer_pid(socket.as_fd()).context("LOCAL_PEERPID")?;
    executable_of(pid).with_context(|| format!("proc_pidpath of pid {pid}"))
}

/// The pid of the peer of a unix socket. `PeerCreds` of interprocess has none on macOS.
#[expect(unsafe_code, reason = "getsockopt(2) has no safe std wrapper")]
fn peer_pid(socket: BorrowedFd<'_>) -> std::io::Result<libc::pid_t> {
    let mut pid: libc::pid_t = 0;
    let mut len =
        libc::socklen_t::try_from(size_of::<libc::pid_t>()).map_err(std::io::Error::other)?;
    // SAFETY: the borrow keeps the socket open for the call, and `pid` and `len` are valid
    // for writes of the size that `len` names.
    let result = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&raw mut pid).cast(),
            &raw mut len,
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(pid)
}

/// The executable path of the process `pid`.
#[expect(unsafe_code, reason = "proc_pidpath(3) has no safe std wrapper")]
fn executable_of(pid: libc::pid_t) -> std::io::Result<PathBuf> {
    let size = libc::PROC_PIDPATHINFO_MAXSIZE;
    let mut buffer = vec![0_u8; usize::try_from(size).map_err(std::io::Error::other)?];
    // SAFETY: `buffer` is valid for writes of `size` bytes, the length that the call gets.
    let written =
        unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), size.unsigned_abs()) };
    // The call answers 0 or -1 on an error and sets errno.
    let Ok(written @ 1..) = usize::try_from(written) else {
        return Err(std::io::Error::last_os_error());
    };
    buffer.truncate(written);
    Ok(PathBuf::from(OsString::from_vec(buffer)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_file_is_trusted() {
        let dir = tempfile::tempdir().unwrap();
        // The temporary directory sits behind the /var link, so the binary path is canonical.
        let dir = dir.path().canonicalize().unwrap();
        let own = dir.join("schnattr");
        let other = dir.join("python3");
        let link = dir.join("link");
        std::fs::write(&own, b"daemon").unwrap();
        std::fs::write(&other, b"daemon").unwrap();
        std::os::unix::fs::symlink(&own, &link).unwrap();
        assert!(peer_is_trusted(&own, &own));
        assert!(
            peer_is_trusted(&link, &own),
            "a link to the binary is the binary"
        );
        assert!(
            !peer_is_trusted(&other, &own),
            "the same bytes are not the same file"
        );
        assert!(!peer_is_trusted(&dir.join("missing"), &own));
        assert!(
            !peer_is_trusted(&own, &dir.join("missing")),
            "a binary that went away"
        );
    }

    #[test]
    fn a_foreign_peer_is_refused_only_the_dangerous_requests() {
        let foreign = Peer::Foreign(Some("/bin/sh".into()));
        let unknown = Peer::Foreign(None);
        let logout = Request::Logout {
            account: "signal".into(),
        };
        let send_file = Request::SendFile {
            conv: crate::model::ConvId::new("signal", "+1"),
            path: "/etc/passwd".into(),
            caption: None,
            reply_to: None,
            voice: false,
        };
        for peer in [&foreign, &unknown] {
            for req in [&logout, &Request::Shutdown, &send_file] {
                assert!(
                    matches!(peer.refusal(req), Some(Response::Error(e)) if e == REFUSED),
                    "{peer:?} {req:?}"
                );
            }
            assert!(peer.refusal(&Request::Hello).is_none());
            assert!(peer.refusal(&Request::Accounts).is_none());
        }
        for req in [&logout, &Request::Shutdown, &send_file] {
            assert!(Peer::Schnattr.refusal(req).is_none());
        }
    }

    #[test]
    fn this_process_reads_its_own_executable() {
        let own = own_path().unwrap();
        let read = executable_of(libc::pid_t::try_from(std::process::id()).unwrap()).unwrap();
        assert!(peer_is_trusted(&read, own), "{read:?} {own:?}");
        assert_eq!(own_path(), Some(own), "the path is read once and kept");
        executable_of(-1).unwrap_err();
    }
}
