//! Ids, `slack.json`, the login checks and the start of a signed-in adapter.

use super::*;

#[test]
fn ts_converts_to_milliseconds_and_back() {
    assert_eq!(ts_to_ms("1712345678.123456"), Some(1_712_345_678_123));
    assert_eq!(ts_to_ms("1712345678.1"), Some(1_712_345_678_100));
    assert_eq!(ts_to_ms("1712345678"), Some(1_712_345_678_000));
    assert_eq!(ts_to_ms("0000000000.000000"), Some(0));
    for bad in ["", ".5", "17.", "x.1", "-1.0", "1.1234567", "1.2.3", "+1.0"] {
        assert_eq!(ts_to_ms(bad), None, "{bad}");
    }
    assert_eq!(ms_to_ts(1_712_345_678_123), "1712345678.123000");
    assert_eq!(ms_to_ts(5), "0.005000");
    assert_eq!(
        ts_to_ms(&ms_to_ts(1_712_345_678_009)),
        Some(1_712_345_678_009)
    );
}

#[test]
fn ids_keep_the_dotted_account_and_the_exact_ts() {
    let id = message_id("slack.acme", "C1", "1712345678.123456");
    assert_eq!(id, "slack.acme:C1:1712345678.123456");
    assert_eq!(common::network_id(&id), Some("1712345678.123456"));
    let conv = ConvId::new("slack.acme", "D024BE91L");
    assert_eq!(conv.to_string(), "slack.acme:D024BE91L");
    assert_eq!(conv.to_string().parse::<ConvId>().unwrap(), conv);
    assert_eq!(
        common::attachment_id(&id, 0),
        "slack.acme:C1:1712345678.123456:a0"
    );
    let workspace_of = |account: &'static str| {
        account
            .strip_prefix("slack.")
            .filter(|name| config::is_workspace_name(name))
    };
    assert_eq!(workspace_of("slack.acme"), Some("acme"));
    assert_eq!(workspace_of("slack.client-co"), Some("client-co"));
    for bad in [
        "slack",
        "slack.",
        "slack.ACME",
        "slack.a.b",
        "teams.acme",
        "acme",
    ] {
        assert_eq!(workspace_of(bad), None, "{bad}");
    }
}

#[test]
fn another_user_or_workspace_starts_without_the_old_dms_and_progress() {
    let auth = |user_id: &str, team_id: &str| AuthTest {
        user_id: user_id.into(),
        user: "me".into(),
        team_id: team_id.into(),
        team: "ACME".into(),
        url: "https://acme.slack.com/".into(),
        scopes: Vec::new(),
    };
    let mut file = AccountFile::default();
    file.adopt(&auth("U0456", "T0123"));
    file.ims.insert("U1".into(), "D1".into());
    file.conversations.insert("D1".into(), Progress::default());
    assert!(!file.adopt(&auth("U0456", "T0123")));
    assert_eq!(file.ims.len(), 1, "the same user keeps everything");
    assert!(file.adopt(&auth("U0789", "T0123")));
    assert!(
        file.ims.is_empty() && file.conversations.is_empty(),
        "another user's DMs are filed under strangers"
    );
    file.ims.insert("U1".into(), "D1".into());
    assert!(file.adopt(&auth("U0789", "T0999")));
    assert!(file.ims.is_empty(), "another workspace, same for its ids");
}

#[test]
fn the_account_file_round_trips_owner_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("accounts/slack.acme/slack.json");
    assert_eq!(AccountFile::load(&path).unwrap(), None, "before the login");
    let auth = AuthTest {
        user_id: "U0456".into(),
        user: "me".into(),
        team_id: "T0123".into(),
        team: "ACME".into(),
        url: "https://acme.slack.com/".into(),
        scopes: vec!["chat:write".into()],
    };
    let mut file = AccountFile::default();
    assert!(file.adopt(&auth));
    assert!(!file.adopt(&auth), "nothing new the second time");
    assert_eq!(file.domain, "acme");
    file.save(&path).unwrap();
    assert_eq!(AccountFile::load(&path).unwrap(), Some(file.clone()));
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(!path.with_extension("tmp").exists());
    std::fs::write(&path, br#"{"team":"Old","later_field":1}"#).unwrap();
    let old = AccountFile::load(&path).unwrap().unwrap();
    assert_eq!((old.team.as_str(), old.user_id.as_str()), ("Old", ""));
    std::fs::write(&path, b"not json").unwrap();
    let err = AccountFile::load(&path).unwrap_err().to_string();
    assert!(
        err.starts_with("parse ") && err.ends_with("slack.json"),
        "{err}"
    );
}

#[test]
fn the_manifest_asks_for_every_scope_doctor_checks() {
    let text = manifest("schnattr (a very long computer name that Slack would refuse)");
    let listed: Vec<&str> = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("user: [")?.strip_suffix(']'))
        .unwrap()
        .split(", ")
        .collect();
    assert_eq!(listed, USER_SCOPES);
    assert!(text.contains("socket_mode_enabled: true"));
    assert!(text.contains("token_rotation_enabled: false"));
    assert!(text.contains("user_events: [message.channels, "));
    assert!(
        text.contains("group_unarchive, channel_deleted, group_deleted, member_joined_channel")
            && text.contains("group_left, team_join, user_change"),
        "{text}"
    );
    assert!(
        text.contains("  name: \"schnattr (a very long computer name\"\n"),
        "{text}"
    );
    let all: Vec<String> = USER_SCOPES.map(str::to_owned).to_vec();
    assert!(missing_scopes(&all).is_empty());
    let some = ["chat:write".to_owned(), "users:read".to_owned()];
    let missing = missing_scopes(&some);
    assert_eq!(missing.len(), USER_SCOPES.len() - 2);
    assert_eq!(missing[0], "channels:history", "in manifest order");
}

#[test]
fn pasted_tokens_need_their_prefix() {
    assert_eq!(
        token_with_prefix("  xoxp-123-abc\n", "xoxp-").as_deref(),
        Some("xoxp-123-abc")
    );
    for bad in ["xoxp-", "xapp-1", "xoxb-1", "xoxp-1 2", ""] {
        assert_eq!(token_with_prefix(bad, "xoxp-"), None, "{bad}");
    }
}

/// Run the adapter against `base` until the queued `Shutdown`, with a send on the way.
async fn run_until_shutdown(
    base: &str,
    credentials: fn(&str) -> Result<SlackTokens>,
) -> (
    Result<()>,
    Vec<Event>,
    Option<Result<()>>,
    tempfile::TempDir,
) {
    let (ctx, mut rx, dir) = context();
    let adapter = SlackAdapter {
        account_file: dir.path().join("slack.json"),
        api_base: base.to_owned(),
        credentials,
    };
    let (tx, cmds) = mpsc::channel(8);
    let (reply, sent) = oneshot::channel();
    let text = SendText::new(ConvId::new("slack.acme", "C1"), "hi");
    tx.send(Command::SendText(text, reply)).await.unwrap();
    tx.send(Command::Shutdown).await.unwrap();
    let res = adapter.run(ctx, cmds).await;
    // `None`: the adapter ended before it served commands.
    (res, drain_events(&mut rx), sent.await.ok(), dir)
}

#[tokio::test]
async fn a_valid_token_announces_who_we_are_and_connects() {
    let scopes = USER_SCOPES.join(",");
    let (base, _requests) =
        serve(vec![answer(200, &[("x-oauth-scopes", &scopes)], AUTH_TEST)]).await;
    let (res, events, sent, dir) = run_until_shutdown(&base, BOTH_TOKENS).await;
    res.unwrap();
    assert!(
        matches!(
            &events[..],
            [
                Event::State(ConnState::Connecting),
                Event::Identity { ids },
                ..,
                Event::State(ConnState::Disconnected),
            ] if ids == &["U0456"]
        ),
        "{events:?}"
    );
    assert_eq!(
        count_connected(&events),
        0,
        "connected only once Socket Mode says hello: {events:?}"
    );
    let err = sent.unwrap().unwrap_err();
    // The canned server answers only auth.test: the send fails as the outbox retries it.
    assert!(!is_permanent(&err), "{err:#}");
    let file = AccountFile::load(&dir.path().join("slack.json"))
        .unwrap()
        .unwrap();
    assert_eq!(
        (file.team_id.as_str(), file.domain.as_str()),
        ("T0123", "acme")
    );
    assert_eq!(file.scopes.len(), USER_SCOPES.len());
}

#[tokio::test]
async fn missing_or_refused_tokens_ask_for_a_login() {
    let (res, events, sent, _dir) =
        run_until_shutdown("http://127.0.0.1:9/api/", |_| Ok(SlackTokens::default())).await;
    res.unwrap();
    assert!(
        matches!(
            &events[..],
            [
                Event::State(ConnState::Connecting),
                Event::LoginRequired,
                Event::State(ConnState::LoggedOut)
            ]
        ),
        "{events:?}"
    );
    assert_eq!(
        sent.unwrap().unwrap_err().to_string(),
        "The Slack account is not linked. Run `schnattr login slack.acme`."
    );

    let (base, _requests) = serve(vec![answer(
        200,
        &[],
        r#"{"ok":false,"error":"token_revoked"}"#,
    )])
    .await;
    let (res, events, _sent, _dir) = run_until_shutdown(&base, BOTH_TOKENS).await;
    res.unwrap();
    assert!(matches!(events[1], Event::LoginRequired), "{events:?}");

    let (base, _requests) = serve(vec![answer(
        200,
        &[],
        r#"{"ok":false,"error":"internal_error"}"#,
    )])
    .await;
    let (res, _events, _sent, _dir) = run_until_shutdown(&base, BOTH_TOKENS).await;
    assert!(res.is_err(), "a transient failure is left to the restart");
    let (res, _events, _sent, _dir) =
        run_until_shutdown(&base, |_| Err(anyhow::anyhow!("locked"))).await;
    assert_eq!(res.unwrap_err().to_string(), "locked");
}

/// The TLS set-up against the real Slack: an invalid token must come back as `invalid_auth`.
#[tokio::test]
#[ignore = "needs the network: cargo test --release slack -- --ignored"]
async fn https_reaches_slack() {
    let api = Api::new(
        API_BASE,
        "slack.acme",
        "xoxp-invalid".into(),
        "xapp-invalid".into(),
    )
    .unwrap();
    let err = api.auth_test().await.unwrap_err();
    assert!(is_auth(&err), "{err:#}");
}

#[tokio::test]
async fn a_damaged_account_file_starts_over_with_the_signed_in_user() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("slack.json");
    std::fs::write(&path, "{not json").unwrap();
    let scopes = USER_SCOPES.join(",");
    let (base, _requests) =
        serve(vec![answer(200, &[("x-oauth-scopes", &scopes)], AUTH_TEST)]).await;
    let auth = api(&base).auth_test().await.unwrap();
    let file = remember(&path, &auth).await;
    assert_eq!(
        (file.team_id.as_str(), file.domain.as_str()),
        ("T0123", "acme")
    );
    assert!(file.conversations.is_empty());
}
