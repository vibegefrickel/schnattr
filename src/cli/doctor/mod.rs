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
use super::{build_age, daemon_request, daemon_request_any_build};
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
        Ok((c, created)) => {
            out.extend(super::first_run_note(paths, created));
            c
        }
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
    out.extend(store_lines(paths).await);
    out.push(format!("socket:   {}", paths.socket().display()));
    out.extend(daemon_lines(paths).await);
    Ok(Report {
        lines: out,
        needs_full_disk_access,
    })
}

/// The store's counts, or why it does not open. Doctor only reads: a store that is missing or
/// due for a migration stays as it is.
async fn store_lines(paths: &Paths) -> Vec<String> {
    let path = paths.store_db();
    let state = if path.exists() {
        store_state(&path)
            .await
            .unwrap_or_else(|e| format!("  ERROR {e:#}"))
    } else {
        "  missing (the daemon creates it at its first start)".to_owned()
    };
    vec![format!("store:    {}", path.display()), state]
}

/// The counts of the store at `path`, or its version when the next start migrates it.
async fn store_state(path: &Path) -> Result<String> {
    let store = store::Store::open_read_only(path).await?;
    let state = if let Some(version) = store.migration_due().await? {
        format!("  store version {version}, migrates at the next start")
    } else {
        let (c, m) = store.counts().await?;
        format!("  {c} chats, {m} messages")
    };
    store.close().await;
    Ok(state)
}

/// The running daemon's identity and its accounts' states. A daemon of another build gets the
/// greeting only, which every build reads alike.
async fn daemon_lines(paths: &Paths) -> Vec<String> {
    let hello = daemon_request_any_build(paths, ipc::Request::Hello, |r| match r {
        ipc::Response::Hello {
            version,
            build,
            pid,
            ..
        } => Ok((
            format!("  daemon running: pid {pid}, version {version}, build {build}"),
            build,
        )),
        other => Err(Box::new(other)),
    })
    .await;
    let (line, build) = match hello {
        Ok(Some(greeting)) => greeting,
        Ok(None) => return vec!["  daemon not running".to_owned()],
        Err(e) => return vec![format!("  daemon not answering: {e:#}")],
    };
    if build != ipc::build_id() {
        return vec![format!(
            "{line} ({} build than this binary)",
            build_age(&build)
        )];
    }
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
