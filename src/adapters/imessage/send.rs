//! Sending through Messages.app with `AppleScript`: direct chats by participant, iMessage
//! groups by chat id (the guid in chat.db). SMS/MMS and RCS groups go through the iPhone and are
//! untested, so they stay read-only.

use std::{path::PathBuf, process::Stdio, time::Duration};

use anyhow::{Context as _, Result, anyhow};
use tokio::process::Command as Process;

use crate::{
    adapter::permanent,
    macos::{self, applescript_string},
    model::{ConvId, redact},
};

use super::session::ChatRow;

pub(super) enum Payload {
    Text(String),
    File(PathBuf),
}

impl Payload {
    /// How long Messages.app can take with this payload.
    pub(super) const fn limit(&self) -> Duration {
        match self {
            Self::Text(_) => TEXT_TIMEOUT,
            Self::File(_) => FILE_TIMEOUT,
        }
    }

    /// The `AppleScript` expression for this payload. It resolves the file path, so it blocks.
    pub(super) fn literal(self) -> Result<String> {
        Ok(match self {
            Self::Text(t) => applescript_string(&t),
            Self::File(p) => {
                let abs =
                    std::fs::canonicalize(&p).with_context(|| format!("file {}", p.display()))?;
                format!("POSIX file {}", applescript_string(&abs.to_string_lossy()))
            }
        })
    }
}

/// Send `payload` to the chat of `conv` through Messages.app.
pub(super) async fn send(chats: &[ChatRow], conv: &ConvId, payload: Payload) -> Result<()> {
    deliver(sendable(chats, conv)?, payload).await
}

/// Where `conv` sends to. An unknown chat and an SMS/MMS or RCS group are permanent errors. The
/// error names the chat redacted, because the outbox logs it, and the remote is a phone number or
/// an e-mail address.
pub(super) fn sendable(chats: &[ChatRow], conv: &ConvId) -> Result<Target> {
    let chat = chats
        .iter()
        .filter(|c| c.identifier == conv.remote)
        .max_by_key(|c| c.last_date)
        .ok_or_else(|| permanent(anyhow!("unknown iMessage chat {}", redact(&conv.remote))))?;
    if !can_send(chat) {
        return Err(permanent(anyhow!(
            "sending to SMS/MMS/RCS group chats is not supported (chat {})",
            chat.guid
        )));
    }
    Ok(target_of(chat))
}

/// Run the send script. The poll loop picks the new row up and emits it.
pub(super) async fn deliver(target: Target, payload: Payload) -> Result<()> {
    let identifier = match &target {
        Target::Participant { identifier, .. } => Some(identifier.clone()),
        Target::Chat(_) => None,
    };
    let limit = payload.limit();
    // `literal` resolves the file path on the disk.
    let lines =
        tokio::task::spawn_blocking(move || payload.literal().map(|p| target.script(&p))).await??;
    let mut cmd = Process::new(OSASCRIPT);
    for l in lines {
        cmd.arg("-e").arg(l);
    }
    run_limited(cmd, limit, identifier.as_deref()).await
}

/// Groups send by chat id. Direct chats send by participant, and through SMS on an SMS or RCS
/// chat.
pub(super) fn target_of(chat: &ChatRow) -> Target {
    if chat.style == GROUP {
        Target::Chat(chat.guid.clone())
    } else {
        Target::Participant {
            identifier: chat.identifier.clone(),
            service: if matches!(chat.service.as_deref(), Some("SMS" | "RCS")) {
                "SMS"
            } else {
                "iMessage"
            },
        }
    }
}

/// The `style` of a group chat in chat.db (45 is a direct chat).
const GROUP: i64 = 43;

/// Direct chats can always send. Groups can send only on iMessage (SMS/MMS and RCS groups are
/// untested).
pub(super) fn can_send(chat: &ChatRow) -> bool {
    chat.style != GROUP || !matches!(chat.service.as_deref(), Some("SMS" | "RCS"))
}

/// Where Messages.app sends to: a participant of a direct chat, or a group by chat id.
pub(super) enum Target {
    Participant {
        identifier: String,
        service: &'static str,
    },
    Chat(String),
}

impl Target {
    /// The `osascript -e` lines that send `payload` (an `AppleScript` expression) here.
    pub(super) fn script(&self, payload: &str) -> Vec<String> {
        match self {
            Self::Participant {
                identifier,
                service,
            } => script(identifier, service, payload),
            Self::Chat(guid) => vec![
                "tell application \"Messages\"".to_owned(),
                format!("send {payload} to chat id {}", applescript_string(guid)),
                "end tell".to_owned(),
            ],
        }
    }
}

/// The `osascript -e` lines that send `payload` (an `AppleScript` expression) to `identifier`.
pub(super) fn script(identifier: &str, service: &str, payload: &str) -> Vec<String> {
    vec![
        "tell application \"Messages\"".to_owned(),
        format!(
            "send {payload} to participant {} of (1st account whose service type is {service})",
            applescript_string(identifier)
        ),
        "end tell".to_owned(),
    ]
}

/// The program that runs the send scripts.
const OSASCRIPT: &str = "osascript";

/// How long a text send can run. A hung Messages.app must not hold the poll and every later
/// send of the command loop. A killed script can still send later, and the retry can then
/// arrive twice.
const TEXT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a file send can run: the default `AppleScript` event timeout. File sends run on a
/// task of their own, so a long wait does not hold the poll.
const FILE_TIMEOUT: Duration = Duration::from_secs(120);

/// Run `cmd` and wait at most `limit`. On a timeout, `kill_on_drop` kills the child.
pub(super) async fn run_limited(
    mut cmd: Process,
    limit: Duration,
    identifier: Option<&str>,
) -> Result<()> {
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("run osascript")?;
    let Ok(out) = tokio::time::timeout(limit, child.wait_with_output()).await else {
        return Err(anyhow!(
            "osascript did not finish within {} s",
            limit.as_secs()
        ));
    };
    let out = out.context("wait for osascript")?;
    if !out.status.success() {
        return Err(osascript_error(
            out.status,
            String::from_utf8_lossy(&out.stderr).trim(),
            identifier,
        ));
    }
    Ok(())
}

/// A refused Automation permission is permanent, so the outbox stops and the user sees the fix.
/// Anything else (Messages busy, not running) can pass on a retry.
pub(super) fn osascript_error(
    status: impl std::fmt::Display,
    stderr: &str,
    identifier: Option<&str>,
) -> anyhow::Error {
    let stderr = identifier.map_or_else(|| stderr.to_owned(), |id| stderr.replace(id, &redact(id)));
    if macos::automation_denied(&stderr) {
        tracing::warn!("imessage: osascript refused: {stderr}");
        permanent(anyhow!(macos::automation_hint()))
    } else {
        anyhow!("osascript failed ({status}): {stderr}")
    }
}
