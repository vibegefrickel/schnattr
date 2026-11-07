//! The privacy permissions: Full Disk Access for chat.db and Contacts, Automation for sends,
//! the Microphone for voice messages.

use std::path::{Path, PathBuf};

use super::Probes;
use crate::{adapters, config, config::AccountConfig, macos};

/// With an iMessage account in the config, chat.db.
pub(super) fn chat_db(cfg: &config::Config) -> Option<PathBuf> {
    cfg.accounts
        .values()
        .any(|acc| matches!(acc, AccountConfig::Imessage { .. }))
        .then(|| adapters::imessage::chat_db().ok())
        .flatten()
}

/// Where a missing Full Disk Access grant goes: the terminal (and multiplexer) that schnattr
/// runs in.
pub(super) fn full_disk_access_fix(who: &str) -> String {
    format!(
        "  give {who} Full Disk Access: System Settings → Privacy & Security → Full Disk Access \
         (`open '{}'` opens the pane), then restart schnattr",
        macos::FULL_DISK_ACCESS_PANE
    )
}

/// Full Disk Access for chat.db (with an iMessage account) and Contacts, and where to grant
/// it. The value is `true` while the grant is missing. macOS asks for Automation itself on the
/// first send.
pub(super) fn permission_lines(chat_db: Option<&Path>, probes: &Probes) -> (Vec<String>, bool) {
    let who = (probes.responsible)();
    let mut out = vec![format!(
        "permissions: macOS grants them to {who}, not to schnattr"
    )];
    let chat_denied = chat_db.is_some_and(probes.denied);
    if chat_db.is_some() {
        out.push(if chat_denied {
            "  chat.db NOT readable: Full Disk Access missing, iMessage stays offline".to_owned()
        } else {
            "  chat.db readable".to_owned()
        });
    }
    let books = (probes.address_books)();
    let books_denied = books.refused || books.paths.iter().any(|p| (probes.denied)(p));
    out.push(
        if books_denied {
            "  Contacts NOT readable: Full Disk Access missing, names fall back to numbers"
        } else if books.paths.is_empty() {
            "  Contacts: no address book found, names fall back to numbers"
        } else {
            "  Contacts readable"
        }
        .to_owned(),
    );
    let missing = chat_denied || books_denied;
    if missing {
        out.push(full_disk_access_fix(&who));
    }
    if chat_db.is_some() {
        out.push(format!(
            "  sending iMessages: allow {who} to control Messages when macOS asks (System \
             Settings → Privacy & Security → Automation; `open '{}'` opens the pane)",
            macos::AUTOMATION_PANE
        ));
    }
    (out, missing)
}

/// The recorder of voice messages. macOS asks for the Microphone by itself on the first
/// recording. So doctor names who gets the grant and does not probe it.
pub(super) fn microphone_line(who: &str, ffmpeg: Option<&Path>) -> String {
    match ffmpeg {
        Some(path) => format!(
            "  microphone: macOS asks {who} on the first recording (`open '{}'` opens the \
             pane); `ffmpeg` found at {}",
            macos::MICROPHONE_PANE,
            path.display()
        ),
        None => "  ffmpeg NOT found: voice messages cannot be recorded".to_owned(),
    }
}
