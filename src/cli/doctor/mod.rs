//! `schnattr doctor`: config, stores, permissions and daemon state at a glance.

#![expect(clippy::print_stdout, reason = "command-line output")]

mod accounts;
mod permissions;

use std::{io::IsTerminal as _, path::Path};

use anyhow::Result;

use self::{
    accounts::account_lines,
    permissions::{chat_db, microphone_line, permission_lines},
};
use super::daemon_request;
use crate::{
    adapters::{self, contacts::AddressBooks},
    config, ipc, macos,
    model::ConnState,
    paths::Paths,
    prompt, secrets, store,
};

/// What doctor asks macOS outside the data directory: the Keychain and the privacy
/// permissions. Tests answer instead.
struct Probes {
    telegram_credentials: CredentialLookup,
    slack_credentials: fn(&str) -> Result<config::SlackTokens>,
    /// Whether macOS refuses to open a file that is there: Full Disk Access is missing.
    denied: fn(&Path) -> bool,
    /// The Contacts databases that are there, and whether macOS refused to list them.
    address_books: fn() -> AddressBooks,
    /// The app that macOS grants the permissions to: the terminal app (and multiplexer).
    responsible: fn() -> String,
    /// The ffmpeg that records voice messages, from the PATH.
    ffmpeg: fn() -> Option<std::path::PathBuf>,
}

/// `config::telegram_credentials` with the Keychain filled in: `api_id` and `api_hash`.
type CredentialLookup = fn(&str) -> Result<Option<(i32, String)>>;

/// The report's lines, and whether Full Disk Access is missing (doctor then offers the pane).
struct Report {
    lines: Vec<String>,
    needs_full_disk_access: bool,
}

/// Print the report. If the Full Disk Access grant is missing, offer its pane.
pub(super) fn run(paths: &Paths) -> Result<()> {
    let probes = Probes {
        telegram_credentials: |account| config::telegram_credentials(account, secrets::get),
        slack_credentials: |account| config::slack_credentials(account, secrets::get),
        denied: macos::access_denied,
        address_books: adapters::contacts::address_books,
        responsible: macos::responsible,
        ffmpeg: macos::ffmpeg,
    };
    let rt = tokio::runtime::Runtime::new()?;
    let report = rt.block_on(report(paths, &probes))?;
    for line in &report.lines {
        println!("{line}");
    }
    if report.needs_full_disk_access
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
        && prompt::confirm("Open System Settings → Full Disk Access now?")?
    {
        macos::open_settings(macos::FULL_DISK_ACCESS_PANE)?;
    }
    Ok(())
}

/// Every line of the report, in order.
async fn report(paths: &Paths, probes: &Probes) -> Result<Report> {
    let mut out = vec![format!("config:   {}", paths.config_file().display())];
    let cfg = match config::load(paths) {
        Ok((c, _)) => c,
        Err(e) => {
            out.push(format!("  ERROR {e:#}"));
            return Ok(Report {
                lines: out,
                needs_full_disk_access: false,
            });
        }
    };
    for (id, acc) in &cfg.accounts {
        out.push(format!("account:  {id} ({})", acc.network().title()));
        out.extend(account_lines(paths, id, acc, probes).await);
    }
    let (permissions, needs_full_disk_access) = permission_lines(chat_db(&cfg).as_deref(), probes);
    out.extend(permissions);
    out.push(microphone_line(
        &(probes.responsible)(),
        (probes.ffmpeg)().as_deref(),
    ));
    out.extend(store_lines(paths).await?);
    out.push(format!("socket:   {}", paths.socket().display()));
    out.extend(daemon_lines(paths).await);
    Ok(Report {
        lines: out,
        needs_full_disk_access,
    })
}

/// The store's counts, or why it does not open.
async fn store_lines(paths: &Paths) -> Result<Vec<String>> {
    let mut out = vec![format!("store:    {}", paths.store_db().display())];
    match store::Store::open(&paths.store_db()).await {
        Ok(s) => {
            let (c, m) = s.counts().await?;
            out.push(format!("  {c} chats, {m} messages"));
        }
        Err(e) => out.push(format!("  ERROR {e:#}")),
    }
    Ok(out)
}

/// The running daemon's identity and its accounts' states.
async fn daemon_lines(paths: &Paths) -> Vec<String> {
    let hello = daemon_request(paths, ipc::Request::Hello, |r| match r {
        ipc::Response::Hello {
            version,
            build,
            pid,
            ..
        } => Ok(format!(
            "  daemon running: pid {pid}, version {version}, build {build}{}",
            if build == ipc::build_id() {
                ""
            } else {
                " (older build than this binary)"
            }
        )),
        other => Err(Box::new(other)),
    })
    .await;
    let line = match hello {
        Ok(Some(line)) => line,
        Ok(None) => return vec!["  daemon not running".to_owned()],
        Err(e) => return vec![format!("  daemon not answering: {e:#}")],
    };
    let mut out = vec![line];
    let accounts = daemon_request(paths, ipc::Request::Accounts, |r| match r {
        ipc::Response::Accounts(accounts) => Ok(accounts),
        other => Err(Box::new(other)),
    })
    .await;
    for a in accounts.ok().flatten().unwrap_or_default() {
        out.push(format!("  {:<12} {}", a.id, state_text(&a.id, &a.state)));
    }
    out
}

/// An account's connection state in words.
fn state_text(id: &str, state: &ConnState) -> String {
    match state {
        ConnState::Connected => "connected".to_owned(),
        ConnState::Connecting => "connecting".to_owned(),
        ConnState::Disconnected => "disconnected".to_owned(),
        ConnState::LoggedOut => format!("not linked (run `schnattr login {id}`)"),
        ConnState::Error(e) => format!("error: {e}"),
    }
}

#[cfg(test)]
mod tests;
