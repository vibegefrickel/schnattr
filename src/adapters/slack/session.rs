//! The persistent part of a Slack account (the layout's name; there is no browser session): the
//! Web API client with its error mapping (rate limits in `limiter.rs`), and the account file
//! `slack.json`.

use std::{collections::BTreeMap, path::Path, time::Duration};

use anyhow::{Context as _, Result, anyhow, bail};
use reqwest::{
    StatusCode,
    header::{CONTENT_LENGTH, CONTENT_TYPE, HeaderMap},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::limiter::{CONNECTIONS_OPEN, Limiter, Priority};
use crate::{
    adapter::{Permanent, permanent},
    adapters::common,
};

/// Slack's Web API; tests point [`Api`] at a local server instead.
pub const API_BASE: &str = "https://slack.com/api/";
/// How often one call is repeated after HTTP 429 before it counts as a transient failure.
const RATE_LIMIT_RETRIES: u32 = 5;
/// The wait after a 429 that names none (Slack always does, proxies can omit it).
const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(30);
/// A longer `Retry-After` is cut to this, so a broken header cannot park the adapter for hours.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(300);
/// The most a user action waits out 429s before it fails as transient: the outbox gives a send
/// 180 s, and a send it gave up on must not go out later anyway.
const USER_RATE_WAIT: Duration = Duration::from_secs(45);
/// Bytes read from disk per upload chunk.
const UPLOAD_CHUNK: usize = 256 * 1024;

/// How the adapter treats a Slack `error` code (docs/slack.md, section 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// Retrying cannot help: wrong input, missing rights, a gone channel.
    Permanent,
    /// The token is dead; the adapter asks for `schnattr login`.
    Auth,
    /// Everything else, including `ratelimited`: retried by the outbox or the supervisor.
    Transient,
}

/// A Slack API error code. The code is documented and machine-readable, so it is matched
/// exactly, never the text around it. A refused token names the account to log in again.
#[derive(Debug)]
pub struct SlackError {
    pub code: String,
    pub kind: ErrorKind,
    /// The account id `schnattr login` takes.
    pub account: String,
}

impl std::fmt::Display for SlackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind {
            ErrorKind::Auth => write!(
                f,
                "Slack refused the token ({}). Run `schnattr login {}`",
                self.code, self.account
            ),
            _ => write!(f, "Slack answered {}", self.code),
        }
    }
}

impl std::error::Error for SlackError {}

/// The kind of a Slack error code. The kind applies to the answers of every Web API method.
pub fn kind_of(code: &str) -> ErrorKind {
    match code {
        "channel_not_found"
        | "not_in_channel"
        | "is_archived"
        | "msg_too_long"
        | "no_text"
        | "restricted_action"
        | "restricted_action_read_only_channel"
        | "restricted_action_thread_locked"
        | "restricted_action_thread_only_channel"
        | "restricted_action_non_threadable_channel"
        | "cannot_reply_to_message"
        | "cant_update_message"
        | "cant_delete_message"
        | "edit_window_closed"
        | "invalid_name"
        | "invalid_arguments"
        | "invalid_arg_name"
        | "invalid_array_arg"
        | "invalid_charset"
        | "invalid_form_data"
        | "invalid_post_type"
        | "missing_post_type"
        | "deprecated_endpoint"
        | "method_deprecated"
        | "file_too_large"
        | "user_not_found"
        | "user_not_visible"
        | "user_disabled"
        | "invalid_user_combination"
        | "not_enough_users"
        | "too_many_users"
        | "users_list_not_supplied"
        | "app_cannot_join_channel"
        | "method_not_supported_for_channel_type"
        | "cannot_dm_bot"
        | "messages_tab_disabled"
        | "access_denied"
        | "app_access_restricted"
        | "ekm_access_denied"
        | "no_permission"
        | "team_access_not_granted"
        | "missing_scope"
        | "not_allowed_token_type"
        | "too_many_reactions"
        | "too_many_emoji"
        | "bad_timestamp"
        | "invalid_timestamp"
        | "as_user_not_supported"
        | "org_user_not_in_team"
        | "message_limit_exceeded"
        | "slack_connect_file_link_sharing_blocked"
        | "is_inactive"
        | "user_is_restricted" => ErrorKind::Permanent,
        "invalid_auth" | "not_authed" | "token_revoked" | "token_expired" | "account_inactive" => {
            ErrorKind::Auth
        }
        _ => ErrorKind::Transient,
    }
}

/// The error for a Slack code of `account`, marked permanent unless a retry can help.
pub fn error_of(code: &str, account: &str) -> anyhow::Error {
    let err = SlackError {
        code: code.to_owned(),
        kind: kind_of(code),
        account: account.to_owned(),
    };
    match err.kind {
        ErrorKind::Transient => anyhow::Error::new(err),
        ErrorKind::Permanent | ErrorKind::Auth => permanent(err),
    }
}

/// The Slack error somewhere in `err`'s chain, also inside a `permanent` wrapper.
pub fn slack_error(err: &anyhow::Error) -> Option<&SlackError> {
    err.chain().find_map(|e| {
        e.downcast_ref::<SlackError>()
            .or_else(|| e.downcast_ref::<Permanent>()?.0.downcast_ref())
    })
}

/// Whether `err` broke the connection before Slack answered, so a fresh connection can help.
pub fn is_connection_error(err: &anyhow::Error) -> bool {
    err.chain()
        .filter_map(|e| e.downcast_ref::<reqwest::Error>())
        .any(|e| e.is_connect() || e.is_request() || e.is_timeout())
}

/// Whether `err` means the token is no longer valid (the account needs a new login).
pub fn is_auth(err: &anyhow::Error) -> bool {
    slack_error(err).is_some_and(|e| e.kind == ErrorKind::Auth)
}

/// Which of the account's two tokens a call carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Token {
    /// `xoxp-`: the Web API as the user.
    User,
    /// `xapp-`: only `apps.connections.open`, for Socket Mode.
    App,
}

/// One workspace's Web API: a shared HTTP client, both tokens and the per-method rate limits.
pub struct Api {
    http: reqwest::Client,
    base: String,
    /// The account id, for the login hint of a refused token.
    account: String,
    user: String,
    app: String,
    limiter: Limiter,
}

impl Api {
    /// A client for `account` at `base` ([`API_BASE`] outside of tests).
    pub fn new(base: &str, account: &str, user: String, app: String) -> Result<Self> {
        common::install_tls_provider();
        let http = reqwest::Client::builder()
            .user_agent(concat!("schnattr/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()
            .context("Slack HTTP client")?;
        Ok(Self {
            http,
            base: base.to_owned(),
            account: account.to_owned(),
            user,
            app,
            limiter: Limiter::default(),
        })
    }

    /// Call a Web API method with form parameters, paced as `priority` asks; `T` is the answer
    /// beside `ok`.
    pub async fn request<T: DeserializeOwned>(
        &self,
        token: Token,
        priority: Priority,
        method: &str,
        params: &[(&str, &str)],
    ) -> Result<T> {
        let (_, body) = self.post(token, Some(priority), method, params).await?;
        parse(&body).with_context(|| format!("Slack {method}"))
    }

    /// Who the user token belongs to, with the scopes it was granted.
    pub async fn auth_test(&self) -> Result<AuthTest> {
        let (headers, body) = self
            .post(Token::User, Some(Priority::User), "auth.test", &[])
            .await?;
        let mut auth: AuthTest = parse(&body).context("Slack auth.test")?;
        auth.scopes = scopes_of(&headers);
        Ok(auth)
    }

    /// `auth.revoke` for the user token; Slack takes no app-level token there, that one goes
    /// with the app when it is removed from the workspace.
    pub async fn revoke(&self) -> Result<bool> {
        #[derive(Deserialize)]
        struct Revoked {
            revoked: bool,
        }
        let revoked: Revoked = self
            .request(Token::User, Priority::User, "auth.revoke", &[])
            .await?;
        Ok(revoked.revoked)
    }

    /// Wait until the next Socket Mode ticket can be asked for: `apps.connections.open` is
    /// Tier 1 (about one call a minute), and a wait of that length must not count against the
    /// connection's own timeout, so the live loop paces here before [`Api::open_connection`].
    pub async fn pace_connection(&self) {
        self.limiter
            .acquire_as(CONNECTIONS_OPEN, Priority::User)
            .await;
    }

    /// A single-use Socket Mode websocket URL, paced by [`Api::pace_connection`] first; also
    /// the check that the app token works.
    pub async fn open_connection(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct Opened {
            url: String,
        }
        let (_, body) = self.post(Token::App, None, CONNECTIONS_OPEN, &[]).await?;
        let opened: Opened = parse(&body).with_context(|| format!("Slack {CONNECTIONS_OPEN}"))?;
        Ok(opened.url)
    }

    /// POST `method` within its rate limit (`None`: the caller paced it already), waiting out
    /// 429s (a user action at most [`USER_RATE_WAIT`]); the headers and the body of an `ok`
    /// answer, the mapped error code otherwise.
    async fn post(
        &self,
        token: Token,
        priority: Option<Priority>,
        method: &str,
        params: &[(&str, &str)],
    ) -> Result<(HeaderMap, Vec<u8>)> {
        let url = format!("{}{method}", self.base);
        let body = form_body(params);
        let token = match token {
            Token::User => &self.user,
            Token::App => &self.app,
        };
        let mut waited = Duration::ZERO;
        let user_action = priority != Some(Priority::Background);
        for _ in 0..=RATE_LIMIT_RETRIES {
            if let Some(priority) = priority {
                self.limiter.acquire_as(method, priority).await;
            }
            let resp = self
                .http
                .post(&url)
                .bearer_auth(token)
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(body.clone())
                .send()
                .await
                .with_context(|| format!("Slack {method}"))?;
            if resp.status() == StatusCode::TOO_MANY_REQUESTS {
                let wait = retry_after(resp.headers());
                waited += wait;
                if user_action && waited > USER_RATE_WAIT {
                    break;
                }
                tracing::info!("slack {method}: rate limited, waiting {wait:?}");

                tokio::time::sleep(wait).await;
                continue;
            }
            if !resp.status().is_success() {
                return Err(anyhow!("Slack {method}: HTTP {}", resp.status()));
            }
            let headers = resp.headers().clone();
            let bytes = resp
                .bytes()
                .await
                .with_context(|| format!("Slack {method}"))?;
            check(&bytes, &self.account).with_context(|| format!("Slack {method}"))?;
            return Ok((headers, bytes.to_vec()));
        }
        Err(error_of("ratelimited", &self.account)).with_context(|| format!("Slack {method}"))
    }

    /// Fetch a private file (`url_private_download`) with the user token into `path`, given
    /// `timeout` in all. The token only goes to Slack; a login page or a redirect away from
    /// Slack instead of the file means the token cannot read it.
    pub async fn download(&self, url: &str, path: &Path, timeout: Duration) -> Result<()> {
        let url = reqwest::Url::parse(url).context("Slack file URL")?;
        if !self.trusted(&url) {
            return Err(permanent(anyhow!(
                "not a Slack file URL: {}",
                url.host_str().unwrap_or_default()
            )));
        }
        let resp = self
            .http
            .get(url)
            .timeout(timeout)
            .bearer_auth(&self.user)
            .send()
            .await
            .context("Slack file")?;
        file_answer(&resp, self.trusted(resp.url()))?;
        stream_to(resp, path).await
    }

    /// A picture without the token: avatars live on Slack's public CDN.
    pub async fn picture(&self, url: &str) -> Result<Option<Vec<u8>>> {
        let mut resp = self.http.get(url).send().await?.error_for_status()?;
        if resp.content_length().is_some_and(|len| len > PICTURE_LIMIT) {
            return Ok(None);
        }
        // Read with a running cap: a `Content-Length` is a promise, not a limit.
        let mut bytes = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            bytes.extend_from_slice(&chunk);
            if bytes.len() as u64 > PICTURE_LIMIT {
                return Ok(None);
            }
        }
        Ok(Some(bytes))
    }

    /// POST the `length` bytes of `path` to an upload URL of `files.getUploadURLExternal`,
    /// streamed from disk within `window`; the URL is signed, the token goes along only to
    /// Slack's own hosts. A file that does not make it in time is tried again: a stall after a
    /// lost network goes away when the network is back.
    pub async fn upload(
        &self,
        url: &str,
        path: &Path,
        length: u64,
        mime: &str,
        window: Duration,
    ) -> Result<()> {
        let url = reqwest::Url::parse(url).context("Slack upload URL")?;
        let file = tokio::fs::File::open(path)
            .await
            .with_context(|| format!("read {}", path.display()))?;
        let mut request = self
            .http
            .post(url.clone())
            .timeout(window)
            .header(CONTENT_TYPE, mime)
            .header(CONTENT_LENGTH, length)
            .body(reqwest::Body::wrap_stream(chunks_of(file)));
        if self.trusted(&url) {
            request = request.bearer_auth(&self.user);
        }
        let resp = match request.send().await {
            Err(e) if e.is_timeout() && !e.is_connect() => {
                bail!(
                    "upload too slow for this file ({length} bytes in {} s). The send will run \
                     again later.",
                    window.as_secs()
                );
            }
            res => res.context("Slack upload")?,
        };
        if !resp.status().is_success() {
            bail!("Slack upload: HTTP {}", resp.status());
        }
        Ok(())
    }

    /// Slack's own hosts over https, and the API's origin (a local server in tests): the only
    /// places the token is sent to.
    fn trusted(&self, url: &reqwest::Url) -> bool {
        let slack = url.scheme() == "https"
            && url
                .host_str()
                .is_some_and(|h| h == "slack.com" || h.ends_with(".slack.com"));
        slack || reqwest::Url::parse(&self.base).is_ok_and(|base| base.origin() == url.origin())
    }
}

/// A file download's answer, unless it is an error, a redirect away from Slack (reqwest drops
/// the token there) or the HTML login page Slack serves to a token without access.
fn file_answer(resp: &reqwest::Response, trusted: bool) -> Result<()> {
    let status = resp.status();
    if !trusted || status.is_redirection() {
        bail!("Slack sent the file request elsewhere. The token cannot read this file.");
    }
    if !status.is_success() {
        bail!("Slack file: HTTP {status}");
    }
    let html = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim_start().starts_with("text/html"));
    if html {
        bail!("Slack sent a login page instead of the file. The token cannot read this file.");
    }
    Ok(())
}

/// `file` as a stream of chunks, so an upload never holds the whole file in memory.
fn chunks_of(
    file: tokio::fs::File,
) -> impl futures::Stream<Item = std::io::Result<Vec<u8>>> + Send + 'static {
    futures::stream::try_unfold(file, |mut file| async move {
        let mut chunk = vec![0; UPLOAD_CHUNK];
        let n = file.read(&mut chunk).await?;
        if n == 0 {
            return Ok(None);
        }
        chunk.truncate(n);
        Ok(Some((chunk, file)))
    })
}

/// A profile picture above this size is not worth caching.
pub(super) const PICTURE_LIMIT: u64 = 4 * 1024 * 1024;

/// Streamed downloads stop here: nothing in a chat is worth more disk than this, and a wrong
/// `Content-Length` must not fill the cache directory.
const DOWNLOAD_LIMIT: u64 = common::EXPLICIT_DOWNLOAD_LIMIT;

/// Write the body to `path` as it arrives, through a [`common::PartFile`] so a broken
/// download never looks complete.
async fn stream_to(mut resp: reqwest::Response, path: &Path) -> Result<()> {
    if resp
        .content_length()
        .is_some_and(|len| len > DOWNLOAD_LIMIT)
    {
        return Err(permanent(anyhow!("Slack file is too large to fetch here")));
    }
    let res = async {
        let part = common::PartFile::beside(path).await?;
        let mut file = part.create().await?;
        let mut received = 0u64;
        while let Some(chunk) = resp.chunk().await.context("Slack file")? {
            received += chunk.len() as u64;
            if received > DOWNLOAD_LIMIT {
                return Err(permanent(anyhow!("Slack file is too large to fetch here")));
            }
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        drop(file);
        part.quarantine();
        Ok(part.finish().await?)
    }
    .await;
    res.with_context(|| format!("write {}", path.display()))
}

/// The part every Web API answer shares.
#[derive(Deserialize)]
struct Envelope {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
}

/// An answer with `ok: false` as its mapped error (for `account`); anything but JSON is
/// transient.
fn check(body: &[u8], account: &str) -> Result<()> {
    let envelope: Envelope = serde_json::from_slice(body).context("not a Slack API answer")?;
    if envelope.ok {
        return Ok(());
    }
    Err(error_of(
        envelope.error.as_deref().unwrap_or("unknown_error"),
        account,
    ))
}

/// The answer of a checked call as `T`.
fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
    serde_json::from_slice(body).context("unexpected Slack answer")
}

/// A list whose unreadable items are dropped with a warning instead of failing the whole
/// page: one message or member with an unexpected field must not make a conversation
/// unimportable for good.
pub(super) fn lenient<'de, D, T>(deserializer: D) -> std::result::Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: DeserializeOwned,
{
    let items = Vec::<serde_json::Value>::deserialize(deserializer)?;
    let mut skipped = 0usize;
    let mut first = None;
    let kept = items
        .into_iter()
        .filter_map(|v| match serde_json::from_value(v) {
            Ok(item) => Some(item),
            Err(e) => {
                skipped += 1;
                first.get_or_insert(e);
                None
            }
        })
        .collect();
    if let Some(e) = first {
        // One line per list, not per item: a changed field hits every item of a page.
        tracing::warn!(
            "slack: skipping {skipped} unreadable {}(s): {e}",
            short_type::<T>()
        );
    }
    Ok(kept)
}

/// `MessageJson` for `...::slack::convert::MessageJson`.
pub(super) fn short_type<T>() -> &'static str {
    std::any::type_name::<T>()
        .rsplit("::")
        .next()
        .unwrap_or("item")
}

/// How long a 429 asks us to wait: `Retry-After` in seconds, capped.
pub fn retry_after(headers: &HeaderMap) -> Duration {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok())
        .map_or(DEFAULT_RETRY_AFTER, |secs| {
            Duration::from_secs(secs).min(MAX_RETRY_AFTER)
        })
}

/// The scopes in `x-oauth-scopes`, the token's granted set.
fn scopes_of(headers: &HeaderMap) -> Vec<String> {
    headers
        .get("x-oauth-scopes")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `application/x-www-form-urlencoded` for `params`; Slack takes every argument this way.
pub fn form_body(params: &[(&str, &str)]) -> String {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params)
        .finish()
}

/// Where the next page of a listing starts (`response_metadata`); empty on the last page.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub(super) struct Cursor {
    pub(super) next_cursor: String,
}

/// `auth.test`: who the user token belongs to.
#[derive(Debug, Clone, Deserialize)]
pub struct AuthTest {
    pub user_id: String,
    #[serde(default)]
    pub user: String,
    pub team_id: String,
    #[serde(default)]
    pub team: String,
    /// `https://<domain>.slack.com/`
    #[serde(default)]
    pub url: String,
    /// From the `x-oauth-scopes` header, not the body.
    #[serde(skip)]
    pub scopes: Vec<String>,
}

impl AuthTest {
    /// The workspace's subdomain, `acme` for `https://acme.slack.com/`.
    pub fn domain(&self) -> String {
        reqwest::Url::parse(&self.url)
            .ok()
            .and_then(|u| u.host_str()?.strip_suffix(".slack.com").map(str::to_owned))
            .unwrap_or_default()
    }
}

/// `slack.json` beside the account's other data: who we are in the workspace, what the token
/// can do and how far the import got per conversation. Missing fields use their default value,
/// so older files keep loading.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountFile {
    pub team_id: String,
    pub team: String,
    pub domain: String,
    pub user_id: String,
    pub user: String,
    pub scopes: Vec<String>,
    /// The DM channel (`D…`) with each person, by their user id. DMs are filed under the
    /// person, so a chat keeps its id when its first message opens the channel; kept here so a
    /// restart knows the channels opened since the last listing.
    pub ims: BTreeMap<String, String>,
    /// Import and backfill progress by channel id.
    pub conversations: BTreeMap<String, Progress>,
}

/// How much of one conversation's history is here; every `ts` is Slack's exact string.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Progress {
    /// The newest message seen: the next start-up asks only for what came after it.
    pub newest: String,
    /// The oldest message the backfill reached; empty before the first page.
    pub oldest: String,
    /// The history is walked back to the first message (threads and gaps can remain).
    pub complete: bool,
    /// Stretches between two known messages that are still to fetch (a long time offline).
    pub gaps: Vec<Gap>,
    /// Thread parents whose replies are still to fetch.
    pub threads: Vec<String>,
    /// Active threads to ask again after time away: parent ts -> the newest reply seen, the
    /// point the replies are asked from.
    pub rechecks: BTreeMap<String, String>,
    /// The newest message in unix milliseconds: recent conversations are walked first.
    pub last_activity: i64,
    /// The most recently active threads, parent ts -> newest reply ts seen: replies to older
    /// threads show up in no history page, so these are asked again after time away.
    pub active: BTreeMap<String, String>,
    /// A history request answered `channel_not_found`. The backfill and the catch-up do not ask
    /// until a page or a live message arrives. The start-up import asks one time on each start.
    pub unreadable: bool,
}

/// Messages after `after` and before `before` (both exclusive) are missing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gap {
    pub after: String,
    pub before: String,
}

impl AccountFile {
    /// The file at `path`; `None` before the first login.
    pub fn load(path: &Path) -> Result<Option<Self>> {
        common::read_json(path)
    }

    /// Write it owner-only and atomically (it names the account; tokens stay in the Keychain).
    pub fn save(&self, path: &Path) -> Result<()> {
        common::write_private(path, &serde_json::to_vec_pretty(self)?)
            .with_context(|| format!("write {}", path.display()))
    }

    /// The DM channel with `user`, once there is one.
    pub(super) fn im_with(&self, user: &str) -> Option<&str> {
        self.ims.get(user).map(String::as_str)
    }

    /// The person a DM `channel` is with; `None` for every other channel.
    pub(super) fn im_peer(&self, channel: &str) -> Option<&str> {
        self.ims
            .iter()
            .find(|(_, im)| *im == channel)
            .map(|(user, _)| user.as_str())
    }

    /// Take over who we are from `auth.test`; whether anything changed. Another user or
    /// workspace starts from nothing: the DM channels and the progress were the old one's.
    pub fn adopt(&mut self, auth: &AuthTest) -> bool {
        let before = self.clone();
        if self.user_id != auth.user_id || self.team_id != auth.team_id {
            self.ims.clear();
            self.conversations.clear();
        }
        self.team_id.clone_from(&auth.team_id);
        self.team.clone_from(&auth.team);
        self.domain = auth.domain();
        self.user_id.clone_from(&auth.user_id);
        self.user.clone_from(&auth.user);
        self.scopes.clone_from(&auth.scopes);
        *self != before
    }
}
