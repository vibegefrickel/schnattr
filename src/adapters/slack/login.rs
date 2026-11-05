//! `schnattr login slack.<workspace>`: the user creates an internal app of their own from the
//! manifest printed here, installs it and pastes two tokens. Both are checked against Slack and
//! kept in the Keychain; `slack.json` records who we are in the workspace.

#![expect(clippy::print_stdout, reason = "interactive login flow")]

use std::path::Path;

use anyhow::{Context as _, Result, bail};

use super::session::{API_BASE, AccountFile, Api, AuthTest};
use crate::{
    config::{self, SLACK_APP_TOKEN, SLACK_USER_TOKEN},
    prompt::prompt_hidden,
    secrets,
};

/// The user scopes the manifest asks for and `doctor` checks (docs/slack.md, section 2.3).
pub const USER_SCOPES: [&str; 21] = [
    "channels:history",
    "groups:history",
    "im:history",
    "mpim:history",
    "channels:read",
    "groups:read",
    "im:read",
    "mpim:read",
    "channels:write",
    "groups:write",
    "im:write",
    "mpim:write",
    "chat:write",
    "reactions:read",
    "reactions:write",
    "files:read",
    "files:write",
    "users:read",
    "users:read.email",
    "team:read",
    "emoji:read",
];

/// The events Socket Mode delivers to the user (docs/slack.md, section 2.3).
const USER_EVENTS: [&str; 20] = [
    "message.channels",
    "message.groups",
    "message.im",
    "message.mpim",
    "reaction_added",
    "reaction_removed",
    "channel_rename",
    "group_rename",
    "channel_archive",
    "channel_unarchive",
    "group_archive",
    "group_unarchive",
    "channel_deleted",
    "group_deleted",
    "member_joined_channel",
    "channel_left",
    "group_left",
    "team_join",
    "user_change",
    "emoji_changed",
];

/// Slack's limit for an app's display name.
const APP_NAME_MAX: usize = 35;
const USER_PREFIX: &str = "xoxp-";
const APP_PREFIX: &str = "xapp-";
/// Pasting a token is tried this often before the login gives up.
const ATTEMPTS: usize = 3;

/// The app manifest (YAML): user scopes only, no bot user, Socket Mode on, token rotation off
/// (rotated user tokens expire every 12 hours).
pub fn manifest(app_name: &str) -> String {
    let name: String = app_name.chars().take(APP_NAME_MAX).collect();
    format!(
        "display_information:\n  name: {name:?}\noauth_config:\n  scopes:\n    user: [{}]\n\
         settings:\n  socket_mode_enabled: true\n  token_rotation_enabled: false\n  \
         org_deploy_enabled: false\n  event_subscriptions:\n    user_events: [{}]\n",
        USER_SCOPES.join(", "),
        USER_EVENTS.join(", ")
    )
}

/// The manifest's scopes the token was not granted, in manifest order.
pub fn missing_scopes(granted: &[String]) -> Vec<&'static str> {
    USER_SCOPES
        .into_iter()
        .filter(|scope| !granted.iter().any(|g| g == scope))
        .collect()
}

/// What the flow needs from outside, so that the tests give fakes: the tokens in the Keychain,
/// how to ask for a token, and where the Web API is.
pub(super) struct Flow<'a> {
    pub stored: Option<(String, String)>,
    pub ask: &'a mut dyn FnMut(&str) -> Result<String>,
    pub api_base: &'a str,
}

/// Sign `account` in: the tokens from the Keychain if both are there (`--reset` forgets them),
/// else pasted ones; either way checked against Slack before anything is stored.
pub async fn login(account_file: &Path, account: &str, app_name: &str) -> Result<()> {
    let stored = config::slack_credentials(account, secrets::get)?.both();
    let mut ask = |label: &str| prompt_hidden(label);
    let flow = Flow {
        stored,
        ask: &mut ask,
        api_base: API_BASE,
    };
    let (pasted, auth) = sign_in(account_file, account, app_name, flow).await?;
    if let Some((user, app)) = pasted {
        secrets::set(&secrets::key(account, SLACK_USER_TOKEN), &user)?;
        secrets::set(&secrets::key(account, SLACK_APP_TOKEN), &app)?;
        println!(
            "tokens stored in the Keychain as schnattr/{account}.{SLACK_USER_TOKEN} and \
             schnattr/{account}.{SLACK_APP_TOKEN}"
        );
    }
    println!(
        "signed in as {} in {} ({}.slack.com)",
        auth.user,
        auth.team,
        auth.domain()
    );
    Ok(())
}

/// The stored tokens, else pasted ones, checked against Slack, and the account file written.
/// Returns the pasted tokens, so that `login` stores them, and who we are.
pub(super) async fn sign_in(
    account_file: &Path,
    account: &str,
    app_name: &str,
    flow: Flow<'_>,
) -> Result<(Option<(String, String)>, AuthTest)> {
    let (user, app) = if let Some(tokens) = flow.stored.clone() {
        println!(
            "checking the tokens in the Keychain (`schnattr login {account} --reset` asks for new ones)"
        );
        tokens
    } else {
        print_setup(app_name);
        (
            ask_token(
                &mut *flow.ask,
                "User OAuth Token (xoxp-…, hidden): ",
                USER_PREFIX,
            )?,
            ask_token(
                &mut *flow.ask,
                "App-Level Token (xapp-…, hidden): ",
                APP_PREFIX,
            )?,
        )
    };
    let api = Api::new(flow.api_base, account, user.clone(), app.clone())?;
    let auth = validate(&api).await?;
    let mut file = AccountFile::load(account_file)
        .ok()
        .flatten()
        .unwrap_or_default();
    file.adopt(&auth);
    file.save(account_file)?;
    let pasted = flow.stored.is_none().then_some((user, app));
    Ok((pasted, auth))
}

/// Both tokens work and the user token has every scope the manifest asks for.
pub(super) async fn validate(api: &Api) -> Result<AuthTest> {
    let auth = api
        .auth_test()
        .await
        .context("the user token does not work")?;
    let missing = missing_scopes(&auth.scopes);
    if !missing.is_empty() {
        bail!(
            "the user token lacks the scopes {}. Add them to the app (see the manifest). \
             Reinstall the app. Then log in again with the new token (--reset).",
            missing.join(", ")
        );
    }
    api.open_connection().await.context(
        "the app-level token does not work (it needs connections:write, and Socket Mode must be on)",
    )?;
    Ok(auth)
}

/// What to click in Slack, with the manifest to paste.
fn print_setup(app_name: &str) {
    println!("Slack needs a small app of your own in this workspace (internal, no review):");
    println!(
        "  1. https://api.slack.com/apps -> Create New App -> From a manifest -> pick the workspace"
    );
    println!("  2. paste this manifest (YAML):\n");
    for line in manifest(app_name).lines() {
        println!("     {line}");
    }
    println!();
    println!(
        "  3. Install to Workspace. Then open OAuth & Permissions and copy the User OAuth Token (xoxp-…)"
    );
    println!(
        "  4. Basic Information -> App-Level Tokens -> Generate, scope connections:write -> copy it (xapp-…)"
    );
    println!("The tokens go into the macOS Keychain (service \"schnattr\"), never into a file.");
}

/// Ask for a token until one with `prefix` is pasted.
fn ask_token(
    ask: &mut dyn FnMut(&str) -> Result<String>,
    label: &str,
    prefix: &str,
) -> Result<String> {
    for _ in 0..ATTEMPTS {
        if let Some(token) = token_with_prefix(&ask(label)?, prefix) {
            return Ok(token);
        }
        println!("that is not a {prefix}… token");
    }
    bail!("no {prefix}… token given")
}

/// The pasted token, if it has the expected prefix and nothing that cannot be part of one.
pub(super) fn token_with_prefix(input: &str, prefix: &str) -> Option<String> {
    let token = input.trim();
    (token.len() > prefix.len()
        && token.starts_with(prefix)
        && !token.contains(char::is_whitespace))
    .then(|| token.to_owned())
}
