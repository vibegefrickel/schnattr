//! `schnattr login slack.<workspace>` against the local Web API: the stored tokens, pasted
//! ones, and what refuses them. The Keychain and the terminal stay out: `sign_in` takes them
//! as `Flow`.

use super::*;
use crate::adapters::slack::login::{Flow, sign_in};

/// Every scope the manifest asks for, as `x-oauth-scopes` lists them.
fn all_scopes() -> String {
    USER_SCOPES.join(", ")
}

/// A server that accepts both tokens: `auth.test` with `scopes`, then `apps.connections.open`.
async fn accepting(scopes: &str) -> Routes {
    let routes = Routes::start().await;
    routes.on(
        "/api/auth.test",
        answer(200, &[("x-oauth-scopes", scopes)], AUTH_TEST),
    );
    routes.ok(
        "apps.connections.open",
        r#"{"ok":true,"url":"wss://wss.slack.com/link"}"#,
    );
    routes
}

/// A prompt that gives `answers` in turn, and fails the test when asked once more.
fn paste(answers: &[&str]) -> impl FnMut(&str) -> Result<String> {
    let mut answers: VecDeque<String> = answers.iter().map(|a| (*a).to_owned()).collect();
    move |label: &str| {
        Ok(answers
            .pop_front()
            .unwrap_or_else(|| panic!("asked once too often: {label}")))
    }
}

fn account_file(dir: &tempfile::TempDir) -> std::path::PathBuf {
    dir.path().join("slack.json")
}

#[tokio::test]
async fn stored_tokens_are_checked_and_the_account_file_is_written_without_a_prompt() {
    let routes = accepting(&all_scopes()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut ask = paste(&[]);
    let flow = Flow {
        stored: Some(("xoxp-stored".into(), "xapp-stored".into())),
        ask: &mut ask,
        api_base: &format!("{}api/", routes.base),
    };
    let (pasted, auth) = sign_in(&account_file(&dir), "slack.acme", "schnattr", flow)
        .await
        .unwrap();
    assert_eq!(pasted, None, "nothing new to store");
    assert_eq!((auth.user.as_str(), auth.team.as_str()), ("me", "ACME"));
    assert_eq!(auth.domain(), "acme");
    let file = std::fs::read_to_string(account_file(&dir)).unwrap();
    assert!(file.contains("U0456") && file.contains("T0123"), "{file}");
    assert_eq!(
        routes.lines(),
        ["post /api/auth.test", "post /api/apps.connections.open"]
    );
    assert!(
        routes.requests()[0].contains("bearer xoxp-stored"),
        "the user token on auth.test"
    );
    assert!(
        routes.requests()[1].contains("bearer xapp-stored"),
        "the app token on the connection"
    );
}

#[tokio::test]
async fn pasted_tokens_are_asked_again_until_they_have_their_prefix_and_then_stored() {
    let routes = accepting(&all_scopes()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut ask = paste(&[
        "xapp-wrong-one",
        " xoxp-good ",
        "xoxp-not-an-app",
        "xapp-good",
    ]);
    let flow = Flow {
        stored: None,
        ask: &mut ask,
        api_base: &format!("{}api/", routes.base),
    };
    let (pasted, _auth) = sign_in(&account_file(&dir), "slack.acme", "schnattr", flow)
        .await
        .unwrap();
    assert_eq!(pasted, Some(("xoxp-good".into(), "xapp-good".into())));
    assert!(routes.requests()[0].contains("bearer xoxp-good"));
    assert!(account_file(&dir).is_file());
}

#[tokio::test]
async fn three_bad_pastes_end_the_login_before_any_request() {
    let routes = accepting(&all_scopes()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut ask = paste(&["", "xoxp-with space", "xoxp-"]);
    let flow = Flow {
        stored: None,
        ask: &mut ask,
        api_base: &format!("{}api/", routes.base),
    };
    let err = sign_in(&account_file(&dir), "slack.acme", "schnattr", flow)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "no xoxp-… token given");
    assert!(routes.requests().is_empty(), "nothing was sent");
    assert!(!account_file(&dir).exists());
}

#[tokio::test]
async fn a_user_token_without_every_scope_is_refused_with_the_missing_ones() {
    let routes = accepting("channels:history, chat:write").await;
    let dir = tempfile::tempdir().unwrap();
    let mut ask = paste(&[]);
    let flow = Flow {
        stored: Some(("xoxp-stored".into(), "xapp-stored".into())),
        ask: &mut ask,
        api_base: &format!("{}api/", routes.base),
    };
    let err = sign_in(&account_file(&dir), "slack.acme", "schnattr", flow)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.starts_with("the user token lacks the scopes ")
            && err.contains("users:read")
            && !err.contains("chat:write"),
        "{err}"
    );
    assert_eq!(
        routes.lines(),
        ["post /api/auth.test"],
        "no connection is opened"
    );
    assert!(!account_file(&dir).exists());
}

#[tokio::test]
async fn a_refused_user_token_and_a_refused_app_token_name_the_token() {
    let routes = Routes::start().await;
    routes.on(
        "/api/auth.test",
        answer(200, &[], r#"{"ok":false,"error":"invalid_auth"}"#),
    );
    let dir = tempfile::tempdir().unwrap();
    let base = format!("{}api/", routes.base);
    let mut ask = paste(&[]);
    let flow = Flow {
        stored: Some(("xoxp-bad".into(), "xapp-x".into())),
        ask: &mut ask,
        api_base: &base,
    };
    let err = sign_in(&account_file(&dir), "slack.acme", "schnattr", flow)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "the user token does not work");
    assert!(format!("{err:#}").contains("invalid_auth"), "{err:#}");

    // auth.test passes, and the connection for Socket Mode is refused.
    routes.on(
        "/api/auth.test",
        answer(200, &[("x-oauth-scopes", &all_scopes())], AUTH_TEST),
    );
    let mut ask = paste(&[]);
    let flow = Flow {
        stored: Some(("xoxp-ok".into(), "xapp-bad".into())),
        ask: &mut ask,
        api_base: &base,
    };
    let err = sign_in(&account_file(&dir), "slack.acme", "schnattr", flow)
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .starts_with("the app-level token does not work"),
        "{err}"
    );
    assert!(!account_file(&dir).exists());
}
