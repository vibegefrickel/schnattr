//! The Web API client against a local server: answers, error kinds and rate limits.

use super::*;

#[tokio::test]
async fn calls_post_the_form_with_the_right_token_and_parse_ok_answers() {
    let (base, mut requests) = serve(vec![
        answer(200, &[], r#"{"ok":true,"url":"wss://wss.slack.com/link"}"#),
        answer(
            200,
            &[],
            r#"{"ok":true,"channel":{"id":"C1"},"warning":"x"}"#,
        ),
    ])
    .await;
    let api = api(&base);
    assert_eq!(
        api.open_connection().await.unwrap(),
        "wss://wss.slack.com/link"
    );
    let first = requests.recv().await.unwrap();
    assert!(
        first.starts_with("post /api/apps.connections.open http/1.1"),
        "{first}"
    );
    assert!(first.contains("authorization: bearer xapp-app"), "{first}");

    let info: serde_json::Value = api
        .request(
            Token::User,
            Priority::User,
            "conversations.info",
            &[("channel", "C1"), ("note", "a b&c=ü")],
        )
        .await
        .unwrap();
    assert_eq!(info["channel"]["id"], "C1");
    let second = requests.recv().await.unwrap();
    assert!(
        second.contains("authorization: bearer xoxp-user"),
        "{second}"
    );
    assert!(
        second.contains("content-type: application/x-www-form-urlencoded"),
        "{second}"
    );
    assert!(
        second.ends_with("\r\n\r\nchannel=c1&note=a+b%26c%3d%c3%bc"),
        "{second}"
    );
}

#[tokio::test]
async fn error_answers_map_to_permanent_auth_or_transient_errors() {
    let failing = |code: &str| answer(200, &[], &format!(r#"{{"ok":false,"error":"{code}"}}"#));
    let (base, _requests) = serve(vec![
        failing("channel_not_found"),
        failing("invalid_auth"),
        failing("internal_error"),
        answer(503, &[], "{}"),
        answer(200, &[], "<html>login</html>"),
        answer(200, &[], r#"{"ok":false}"#),
    ])
    .await;
    let api = api(&base);
    let call =
        || api.request::<serde_json::Value>(Token::User, Priority::User, "chat.postMessage", &[]);
    let gone = call().await.unwrap_err();
    assert!(is_permanent(&gone) && !is_auth(&gone), "{gone:#}");
    assert_eq!(
        format!("{gone:#}"),
        "Slack chat.postMessage: Slack answered channel_not_found"
    );
    let auth = call().await.unwrap_err();
    assert!(is_permanent(&auth) && is_auth(&auth), "{auth:#}");
    assert_eq!(
        format!("{auth:#}"),
        "Slack chat.postMessage: Slack refused the token (invalid_auth). Run `schnattr login \
         slack.acme`",
        "the hint names the account"
    );
    let busy = call().await.unwrap_err();
    assert!(!is_permanent(&busy), "{busy:#}");
    assert_eq!(slack_error(&busy).unwrap().code, "internal_error");
    let down = call().await.unwrap_err();
    assert!(!is_permanent(&down) && format!("{down:#}").contains("HTTP 503"));
    let html = call().await.unwrap_err();
    assert!(!is_permanent(&html) && format!("{html:#}").contains("not a Slack API answer"));
    let bare = call().await.unwrap_err();
    assert_eq!(slack_error(&bare).unwrap().code, "unknown_error");
}

#[tokio::test]
async fn a_rate_limited_call_waits_and_is_repeated() {
    let (base, mut requests) = serve(vec![
        answer(
            429,
            &[("retry-after", "0")],
            r#"{"ok":false,"error":"ratelimited"}"#,
        ),
        answer(200, &[], r#"{"ok":true,"messages":[]}"#),
    ])
    .await;
    let history: serde_json::Value = api(&base)
        .request(
            Token::User,
            Priority::User,
            "conversations.history",
            &[("channel", "C1")],
        )
        .await
        .unwrap();
    assert!(history["messages"].as_array().unwrap().is_empty());
    for _ in 0..2 {
        let request = requests.recv().await.unwrap();
        assert!(request.ends_with("channel=c1"), "the same call: {request}");
    }
}

#[tokio::test]
async fn auth_test_reads_the_identity_and_the_granted_scopes() {
    let (base, _requests) = serve(vec![answer(
        200,
        &[(
            "x-oauth-scopes",
            "channels:history, chat:write,users:read.email",
        )],
        AUTH_TEST,
    )])
    .await;
    let auth = api(&base).auth_test().await.unwrap();
    assert_eq!(
        (
            auth.user_id.as_str(),
            auth.team_id.as_str(),
            auth.team.as_str()
        ),
        ("U0456", "T0123", "ACME")
    );
    assert_eq!(
        auth.scopes,
        ["channels:history", "chat:write", "users:read.email"]
    );
    assert_eq!(auth.domain(), "acme");
}

#[tokio::test]
async fn login_validation_wants_every_scope_and_a_working_app_token() {
    let scopes = USER_SCOPES.join(",");
    let (base, _requests) = serve(vec![
        answer(200, &[("x-oauth-scopes", "chat:write")], AUTH_TEST),
        answer(200, &[("x-oauth-scopes", &scopes)], AUTH_TEST),
        answer(200, &[], r#"{"ok":false,"error":"not_allowed_token_type"}"#),
        answer(200, &[("x-oauth-scopes", &scopes)], AUTH_TEST),
        answer(200, &[], r#"{"ok":true,"url":"wss://x"}"#),
    ])
    .await;
    let api = api(&base);
    let err = validate(&api).await.unwrap_err().to_string();
    assert!(
        err.starts_with("the user token lacks the scopes channels:history, groups:history"),
        "{err}"
    );
    let err = validate(&api).await.unwrap_err();
    assert!(
        format!("{err:#}").starts_with("the app-level token does not work"),
        "{err:#}"
    );
    assert_eq!(validate(&api).await.unwrap().user_id, "U0456");
}

#[test]
fn error_codes_are_sorted_into_kinds() {
    for code in [
        "channel_not_found",
        "not_in_channel",
        "is_archived",
        "msg_too_long",
        "no_text",
        "restricted_action",
        "cant_update_message",
        "cant_delete_message",
        "edit_window_closed",
        "invalid_name",
        "file_too_large",
        "missing_scope",
        "not_allowed_token_type",
        "user_not_visible",
        "invalid_user_combination",
        "too_many_users",
        "restricted_action_read_only_channel",
        "restricted_action_thread_locked",
        "cannot_reply_to_message",
        "ekm_access_denied",
        "access_denied",
        "no_permission",
        "users_list_not_supplied",
        "app_cannot_join_channel",
        "invalid_arg_name",
        "method_deprecated",
        "too_many_reactions",
        "too_many_emoji",
        "bad_timestamp",
        "invalid_timestamp",
        "as_user_not_supported",
        "org_user_not_in_team",
        "message_limit_exceeded",
        "slack_connect_file_link_sharing_blocked",
        "is_inactive",
        "user_is_restricted",
    ] {
        assert_eq!(kind_of(code), ErrorKind::Permanent, "{code}");
        assert!(
            is_permanent(&error_of(code, "slack.acme")) && !is_auth(&error_of(code, "slack.acme"))
        );
    }
    for code in [
        "invalid_auth",
        "not_authed",
        "token_revoked",
        "account_inactive",
    ] {
        assert_eq!(kind_of(code), ErrorKind::Auth, "{code}");
        let err = error_of(code, "slack.acme").context("Slack auth.test");
        assert!(is_permanent(&err) && is_auth(&err), "{code}");
        assert!(
            err.root_cause()
                .to_string()
                .ends_with("Run `schnattr login slack.acme`")
        );
    }
    for code in ["ratelimited", "internal_error", "fatal_error", "whatever"] {
        assert_eq!(kind_of(code), ErrorKind::Transient, "{code}");
        assert!(!is_permanent(&error_of(code, "slack.acme")));
    }
    assert!(slack_error(&anyhow::anyhow!("other")).is_none());
}

#[test]
fn retry_after_takes_seconds_with_a_default_and_a_cap() {
    let headers = |value: &str| {
        let mut h = HeaderMap::new();
        h.insert("retry-after", HeaderValue::from_str(value).unwrap());
        h
    };
    assert_eq!(retry_after(&headers("7")), Duration::from_secs(7));
    assert_eq!(retry_after(&headers(" 0 ")), Duration::ZERO);
    assert_eq!(retry_after(&headers("soon")), Duration::from_secs(30));
    assert_eq!(retry_after(&HeaderMap::new()), Duration::from_secs(30));
    assert_eq!(retry_after(&headers("86400")), Duration::from_secs(300));
}

#[test]
fn form_bodies_are_percent_encoded() {
    assert_eq!(form_body(&[]), "");
    assert_eq!(
        form_body(&[("text", "Hi *you* & <@U1>"), ("ts", "17.5")]),
        "text=Hi+*you*+%26+%3C%40U1%3E&ts=17.5"
    );
    assert_eq!(form_body(&[("e", "ä\n")]), "e=%C3%A4%0A");
}

#[tokio::test(start_paused = true)]
async fn the_limiter_allows_a_burst_then_paces_at_eighty_percent_of_the_tier() {
    let limiter = Limiter::default();
    let start = tokio::time::Instant::now();
    // Tier 3 (50/min): a burst of 10, then one call per 1.5 s (40/min).
    for _ in 0..10 {
        limiter
            .acquire_as("conversations.history", Priority::User)
            .await;
    }
    assert_eq!(start.elapsed(), Duration::ZERO);
    limiter
        .acquire_as("conversations.history", Priority::User)
        .await;
    assert_eq!(start.elapsed(), Duration::from_millis(1500));
    for _ in 0..39 {
        limiter
            .acquire_as("conversations.history", Priority::User)
            .await;
    }
    let minute = start.elapsed();
    assert!(
        minute >= Duration::from_secs(59) && minute <= Duration::from_secs(61),
        "50 calls in about a minute: {minute:?}"
    );
    // Buckets are per method. Tier 2 (20/min) bursts 4 and then waits 3.75 s.
    let other = tokio::time::Instant::now();
    for _ in 0..5 {
        limiter.acquire_as("users.list", Priority::User).await;
    }
    assert_eq!(other.elapsed(), Duration::from_millis(3750));
    // An idle bucket refills up to its burst, not beyond.
    tokio::time::sleep(Duration::from_secs(600)).await;
    let refilled = tokio::time::Instant::now();
    for _ in 0..4 {
        limiter.acquire_as("users.list", Priority::User).await;
    }
    assert_eq!(refilled.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn a_socket_ticket_is_tier_one_and_removing_a_reaction_tier_two() {
    let limiter = Limiter::default();
    // Tier 1 (1/min): the bucket holds one call, the next waits out 80 % of a minute.
    let start = tokio::time::Instant::now();
    limiter
        .acquire_as("apps.connections.open", Priority::User)
        .await;
    assert_eq!(start.elapsed(), Duration::ZERO);
    limiter
        .acquire_as("apps.connections.open", Priority::User)
        .await;
    assert_eq!(start.elapsed(), Duration::from_secs(75));
    // A background call on it (nobody makes one) runs up a debt instead of waiting forever.
    limiter
        .acquire_as("apps.connections.open", Priority::Background)
        .await;
    assert_eq!(start.elapsed(), Duration::from_secs(150));
    // `reactions.remove` is Tier 2 (burst 4, then 3.75 s), and `reactions.add` stays Tier 3.
    let remove = tokio::time::Instant::now();
    for _ in 0..5 {
        limiter.acquire_as("reactions.remove", Priority::User).await;
    }
    assert_eq!(remove.elapsed(), Duration::from_millis(3750));
    let add = tokio::time::Instant::now();
    for _ in 0..10 {
        limiter.acquire_as("reactions.add", Priority::User).await;
    }
    assert_eq!(add.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn background_calls_get_half_the_rate_and_leave_half_the_burst() {
    let limiter = Limiter::default();
    let start = tokio::time::Instant::now();
    // Tier 3: a burst of 10 refilling at 40/min. A background call costs two and keeps five.
    for _ in 0..2 {
        limiter
            .acquire_as("conversations.history", Priority::Background)
            .await;
    }
    assert_eq!(start.elapsed(), Duration::ZERO);
    limiter
        .acquire_as("conversations.history", Priority::Background)
        .await;
    assert_eq!(start.elapsed(), Duration::from_millis(1500));
    // Then one call every 3 s: 20/min, half of the steady rate.
    limiter
        .acquire_as("conversations.history", Priority::Background)
        .await;
    assert_eq!(start.elapsed(), Duration::from_millis(4500));
    // The user finds the reserved half of the burst at once.
    for _ in 0..5 {
        limiter
            .acquire_as("conversations.history", Priority::User)
            .await;
    }
    assert_eq!(start.elapsed(), Duration::from_millis(4500));
}

#[tokio::test]
async fn a_user_action_gives_up_on_a_long_rate_limit_as_transient() {
    let (base, mut requests) = serve(vec![answer(
        429,
        &[("retry-after", "60")],
        r#"{"ok":false,"error":"ratelimited"}"#,
    )])
    .await;
    let start = std::time::Instant::now();
    let err = api(&base)
        .request::<serde_json::Value>(Token::User, Priority::User, "chat.postMessage", &[])
        .await
        .unwrap_err();
    assert!(start.elapsed() < Duration::from_secs(5), "no waiting");
    assert!(!is_permanent(&err), "{err:#}");
    assert_eq!(slack_error(&err).unwrap().code, "ratelimited");
    requests.recv().await.unwrap();
    assert!(requests.try_recv().is_err(), "asked once");
}
