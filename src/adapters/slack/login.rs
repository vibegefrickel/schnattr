//! `schnattr login slack.<workspace>`. The user creates an internal app of their own from the
//! manifest that this flow prints, installs it and pastes two tokens. The flow makes sure that
//! Slack accepts both tokens and keeps them in the Keychain. `slack.json` records who we are in
//! the workspace.

#![expect(clippy::print_stdout, reason = "interactive login flow")]

use std::path::Path;

use anyhow::{Context as _, Result, bail};

use super::session::{API_BASE, AccountFile, Api, AuthTest};
use crate::{
    config::{self, SLACK_APP_TOKEN, SLACK_USER_TOKEN},
    prompt::prompt_hidden,
    secrets,
};

/// The user scopes that the manifest asks for and that `doctor` looks for (docs/slack.md,
/// section 2.3).
pub(crate) const USER_SCOPES: [&str; 21] = [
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

/// The events that Socket Mode delivers to the user (docs/slack.md, section 2.3).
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
/// How often the login asks for a pasted token before it gives up.
const ATTEMPTS: usize = 3;

/// The app manifest (YAML): user scopes only, no bot user, Socket Mode on, token rotation off
/// (rotated user tokens expire every 12 hours).
pub(super) fn manifest(app_name: &str) -> String {
    let name: String = app_name.chars().take(APP_NAME_MAX).collect();
    format!(
        "display_information:\n  name: {name:?}\noauth_config:\n  scopes:\n    user: [{}]\n\
         settings:\n  socket_mode_enabled: true\n  token_rotation_enabled: false\n  \
         org_deploy_enabled: false\n  event_subscriptions:\n    user_events: [{}]\n",
        USER_SCOPES.join(", "),
        USER_EVENTS.join(", ")
    )
}

/// The scopes of the manifest that Slack did not grant to the token, in manifest order.
pub(crate) fn missing_scopes(granted: &[String]) -> Vec<&'static str> {
    USER_SCOPES
        .into_iter()
        .filter(|scope| !granted.iter().any(|g| g == scope))
        .collect()
}

/// What the flow needs from outside: the tokens in the Keychain, how to ask for a token, and
/// where the Web API is. The tests give fakes for these.
pub(super) struct Flow<'a> {
    pub stored: Option<(String, String)>,
    pub ask: &'a mut dyn FnMut(&str) -> Result<String>,
    pub api_base: &'a str,
}

/// Sign `account` in. If both tokens are in the Keychain, the flow uses them (`--reset` forgets
/// them), else it asks for pasted ones. In both cases, the flow makes sure that Slack accepts
/// the tokens before it stores anything.
pub(crate) async fn login(account_file: &Path, account: &str, app_name: &str) -> Result<()> {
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

/// The stored tokens, else pasted ones. The flow makes sure that Slack accepts them and writes
/// the account file. Returns the pasted tokens, so that `login` stores them, and who we are.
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

/// Make sure that both tokens work and that the user token has every scope that the manifest
/// asks for.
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

/// Ask for a token until the user pastes one with `prefix`.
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

/// The pasted token. It is `None` unless it has the expected prefix and nothing that cannot be
/// part of a token.
pub(super) fn token_with_prefix(input: &str, prefix: &str) -> Option<String> {
    let token = input.trim();
    (token.len() > prefix.len()
        && token.starts_with(prefix)
        && !token.contains(char::is_whitespace))
    .then(|| token.to_owned())
}
