//! iMessage has no login: Messages.app on this Mac is the account. This module holds what the
//! CLI prints instead.

/// `schnattr login imessage` prints this: the permissions for the app that runs schnattr.
pub(crate) fn requirements() -> String {
    format!(
        "iMessage needs no login. Give {} Full Disk Access (System Settings → Privacy & \
         Security → Full Disk Access), restart it, then allow it to control Messages when macOS \
         asks on the first send.",
        crate::macos::responsible()
    )
}
