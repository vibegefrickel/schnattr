//! The checks of one account: its store or session, its credentials, its link.

use std::path::Path;

use anyhow::Result;

use super::Probes;
use crate::{adapters, config::AccountConfig, macos, paths::Paths};

/// Whether a store or session file of account `id` is there yet.
pub(super) fn file_state(p: &Path, id: &str) -> String {
    if p.exists() {
        "exists".to_owned()
    } else {
        format!("MISSING (run `schnattr login {id}`)")
    }
}

/// [`file_state`] for a SQLite store, which also says whether `linked` found a link.
/// A store that the daemon holds locked reads as unknown, not as unlinked.
/// The function evaluates `linked` only for a file that exists, so a missing store never hits
/// sqlx.
async fn linked_state<Fut>(p: &Path, id: &str, linked: impl FnOnce() -> Fut) -> String
where
    Fut: Future<Output = Result<bool>>,
{
    if !p.exists() {
        return file_state(p, id);
    }
    match linked().await {
        Ok(true) => "exists, linked".to_owned(),
        Ok(false) => format!("exists but not linked (run `schnattr login {id}`)"),
        Err(e) => format!("exists, link unknown ({e:#})"),
    }
}

/// The per-network checks of one account.
pub(super) async fn account_lines(
    paths: &Paths,
    id: &str,
    acc: &AccountConfig,
    probes: &Probes,
) -> Vec<String> {
    match acc {
        AccountConfig::Signal { .. } => {
            let p = adapters::signal_store(paths, id);
            vec![format!(
                "  presage store {} {}",
                p.display(),
                linked_state(&p, id, || adapters::signal::is_linked(&p)).await
            )]
        }
        AccountConfig::Imessage { .. } => match adapters::imessage::chat_db() {
            Ok(p) => vec![imessage_line(&p, probes).await],
            Err(e) => vec![format!("  chat.db: {e:#}")],
        },
        AccountConfig::Whatsapp {
            acknowledge_unofficial,
            ..
        } => {
            let p = adapters::whatsapp_store(paths, id);
            vec![format!(
                "  {} · store {} {}",
                if *acknowledge_unofficial {
                    "unofficial client acknowledged"
                } else {
                    "DISABLED until acknowledge_unofficial = true"
                },
                p.display(),
                linked_state(&p, id, || adapters::whatsapp::is_linked(&p)).await
            )]
        }
        AccountConfig::Telegram { .. } => {
            let source = match (probes.telegram_credentials)(id) {
                Ok(Some(_)) => "macOS Keychain".to_owned(),
                Ok(None) => format!("MISSING (run `schnattr login {id}`)"),
                Err(e) => format!("Keychain not readable: {e:#}"),
            };
            let p = adapters::telegram_session(paths, id);
            vec![
                format!("  credentials {source}"),
                format!("  session {} {}", p.display(), file_state(&p, id)),
            ]
        }
        AccountConfig::Slack { .. } => slack_lines(paths, id, probes),
    }
}

/// Tokens, `slack.json` and the scopes that it records. All of it is offline.
fn slack_lines(paths: &Paths, id: &str, probes: &Probes) -> Vec<String> {
    let present = |token: &Option<String>| {
        if token.is_some() {
            "present"
        } else {
            "MISSING"
        }
    };
    let tokens = match (probes.slack_credentials)(id) {
        Ok(t) => format!(
            "user token {} · app token {}",
            present(&t.user),
            present(&t.app)
        ),
        Err(e) => format!("tokens: Keychain not readable: {e:#}"),
    };
    let path = adapters::slack_account_file(paths, id);
    let (file, scopes) = match adapters::slack::AccountFile::load(&path) {
        Ok(Some(f)) => (
            format!("slack.json: {} ({}), user {}", f.team, f.team_id, f.user_id),
            Some(scope_line(id, &f.scopes)),
        ),
        Ok(None) => ("slack.json MISSING".to_owned(), None),
        Err(e) => (format!("slack.json NOT readable: {e:#}"), None),
    };
    let hint = if tokens.contains("MISSING") || file.contains("MISSING") {
        format!(" (run `schnattr login {id}`)")
    } else {
        String::new()
    };
    let mut out = vec![format!("  {tokens} · {file}{hint}")];
    out.extend(scopes);
    out
}

/// The granted scopes of account `id` against the scopes of the manifest.
fn scope_line(id: &str, granted: &[String]) -> String {
    let missing = adapters::slack::missing_scopes(granted);
    let all = adapters::slack::USER_SCOPES.len();
    if missing.is_empty() {
        format!("  scopes ok ({all}/{all})")
    } else {
        format!(
            "  scopes MISSING: {} (add them to the app, reinstall it, `schnattr login {id} \
             --reset`)",
            missing.join(", ")
        )
    }
}

/// Whether chat.db opens, which is what Full Disk Access decides.
pub(super) async fn imessage_line(p: &Path, probes: &Probes) -> String {
    match adapters::imessage::open(p).await {
        Ok(pool) => {
            let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM message")
                .fetch_one(&pool)
                .await
                .unwrap_or(-1);
            format!("  chat.db readable, {n} messages")
        }
        Err(e) if macos::is_permission_denied(&e) || (probes.denied)(p) => {
            "  chat.db NOT readable: no Full Disk Access (see permissions)".to_owned()
        }
        Err(e) => format!("  chat.db NOT readable ({e:#})"),
    }
}
