//! iMessage has no login: Messages.app on this Mac is the account. What the CLI prints instead.

/// Printed by `schnattr login imessage`: the permissions the app schnattr runs in needs.
pub fn requirements() -> String {
    format!(
        "iMessage needs no login. Give {} Full Disk Access (System Settings → Privacy & \
         Security → Full Disk Access), restart it, then allow it to control Messages when macOS \
         asks on the first send.",
        crate::macos::responsible()
    )
}
