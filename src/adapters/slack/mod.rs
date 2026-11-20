//! Slack as the user, through an internal app. The user creates the app once per workspace
//! from the manifest that `schnattr login` prints (official API only, no browser session). The
//! adapter uses the Web API with the user token (`xoxp-`) and Socket Mode with the app-level
//! token (`xapp-`). There is no Slack SDK, only a thin client on reqwest (`session.rs`). The
//! plan is in docs/slack.md.

mod backfill;
mod convert;
mod emoji;
mod ids;
mod import;
mod limiter;
mod login;
mod media;
mod names;
mod read_state;
mod send;
mod session;
mod socket;
#[cfg(test)]
mod tests;
mod text;
mod updates;

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow};
use lru::LruCache;
use serde::de::DeserializeOwned;
use tokio::{
    sync::{Notify, mpsc, oneshot},
    task::JoinSet,
};

use crate::{
    adapter::{AdapterContext, Command, Event, MarkRead, React, SendFile, SendText},
    adapters::common::{self, AbortOnDrop, Commands, Reply, Run, lock},
    config::SlackTokens,
    model::{Attachment, ConnState, ConvId},
};

pub(crate) use login::{USER_SCOPES, login, missing_scopes};
pub(crate) use session::{API_BASE, AccountFile};

/// The account needs `schnattr login`. `id` is the account id that the command takes.
fn not_linked_text(id: &str) -> String {
    format!("Slack account is not linked. Run `schnattr login {id}`")
}
/// The newest messages per conversation at start-up. The backfill brings the older ones.
const FIRST_PAGE: usize = 200;
/// Slack sends apps no read events, so the adapter polls the read positions this often.
const READ_POLL: Duration = Duration::from_secs(60);
/// The most conversations that one poll asks for their read position.
const READ_POLL_MAX: usize = 20;
/// Commands on their way from the daemon to the command loop.
const COMMAND_QUEUE: usize = 64;
/// How long progress changes gather before the adapter writes `slack.json`.
const SAVE_DELAY: Duration = Duration::from_secs(10);

pub(crate) struct SlackAdapter {
    /// `slack.json` in the account's data directory.
    pub account_file: PathBuf,
    /// The Web API ([`API_BASE`], tests serve their own).
    pub api_base: String,
    /// Where the tokens come from (`config::slack_credentials`, the Keychain). The adapter
    /// reads them on every start, so the restart picks up a new login.
    pub credentials: fn(&str) -> Result<SlackTokens>,
}

/// A signed-in workspace, shared by the command loop, the import, the live loop and the read
/// poll.
struct State {
    ctx: AdapterContext,
    api: session::Api,
    /// Our own user id.
    me: String,
    /// Our handle, to leave out of group DM names.
    handle: String,
    names: names::Directory,
    /// `slack.json` as the adapter loaded it, with the import progress that the backfill keeps
    /// in it.
    file: StdMutex<AccountFile>,
    account_file: PathBuf,
    /// The channel ids that this run imported and then met live. The backfill walks these.
    known: StdMutex<BTreeSet<String>>,
    /// Channels that Slack refused to describe as ours, and the time of the refusal (wall
    /// clock, ms). The adapter ignores their events without a question (`updates.rs`).
    refused: StdMutex<LruCache<String, i64>>,
    /// Which conversations are complete up to now, and which wait for a catch-up.
    coverage: StdMutex<import::Coverage>,
    read: StdMutex<read_state::ReadState>,
    /// Thread roots of recent messages, for replies to replies.
    threads: StdMutex<send::Threads>,
    /// Slack refused the user token somewhere (import, backfill, poll, a command). The session
    /// then ends with a login request.
    signed_out: Notify,
    /// Wakes the idle backfill: a catch-up left gaps, a new conversation appeared.
    wake: Notify,
    /// Wakes the catch-up: a fresh Socket Mode connection is up.
    reconnected: Notify,
    /// Progress changed: the saver writes `slack.json` a little later.
    dirty: Notify,
    /// The adapter holds this while it writes `slack.json`, so two writes never share the
    /// temporary file.
    writing: StdMutex<()>,
    /// Itself, for the file fetches that run beside the event worker. `into_shared` sets it. A
    /// state without it fetches inline, as the tests do.
    this: StdMutex<std::sync::Weak<Self>>,
    /// At most this many live file fetches at once.
    media_slots: Arc<tokio::sync::Semaphore>,
    /// The live file fetches. They hold the state, so the session stops them at its end.
    fetches: StdMutex<JoinSet<()>>,
}

/// The live file fetches that run at once. A burst of pictures must not open a download for
/// each picture.
const MEDIA_SLOTS: usize = 4;

impl State {
    fn new(ctx: AdapterContext, api: session::Api, this: SlackAdapter, file: AccountFile) -> Self {
        Self {
            ctx,
            api,
            me: file.user_id.clone(),
            handle: file.user.clone(),
            names: names::Directory::default(),
            file: StdMutex::new(file),
            account_file: this.account_file,
            known: StdMutex::default(),
            refused: StdMutex::new(LruCache::new(updates::REFUSED_KEPT)),
            coverage: StdMutex::default(),
            read: StdMutex::default(),
            threads: StdMutex::default(),
            signed_out: Notify::new(),
            wake: Notify::new(),
            reconnected: Notify::new(),
            dirty: Notify::new(),
            writing: StdMutex::new(()),
            this: StdMutex::new(std::sync::Weak::new()),
            media_slots: Arc::new(tokio::sync::Semaphore::new(MEDIA_SLOTS)),
            fetches: StdMutex::default(),
        }
    }

    /// The state behind an `Arc` that knows itself, so live file fetches can run as tasks.
    pub(super) fn into_shared(self) -> Arc<Self> {
        Arc::new_cyclic(|weak| {
            *lock(&self.this) = std::sync::Weak::clone(weak);
            self
        })
    }

    /// A Web API call with the user token, at the pace that `priority` asks for. A refused token
    /// ends the session.
    async fn ask<T: DeserializeOwned>(
        &self,
        priority: limiter::Priority,
        method: &str,
        params: &[(&str, &str)],
    ) -> Result<T> {
        let res = self
            .api
            .request(session::Token::User, priority, method, params)
            .await;
        if let Err(e) = &res
            && session::is_auth(e)
        {
            self.signed_out.notify_one();
        }
        res
    }
}

/// The command side of a connected workspace (`send.rs`). Block keeps the default, because
/// Slack has no user-level block.
struct Handler {
    state: Arc<State>,
    /// The read poll in flight. A tick starts no second one.
    poll: Option<AbortOnDrop>,
    /// Uploads and downloads in flight beside the command loop. They stop with it.
    transfers: JoinSet<()>,
}

impl Handler {
    /// `work` as a transfer beside the command loop. After the transfer, the answer goes out.
    fn beside<T: Send + 'static>(
        &mut self,
        work: impl Future<Output = Result<T>> + Send + 'static,
    ) -> Reply<T> {
        // A finished transfer leaves its empty result until this loop takes it.
        while self.transfers.try_join_next().is_some() {}
        let (reply, answer) = oneshot::channel();
        self.transfers.spawn(async move {
            #[expect(clippy::let_underscore_must_use, reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it")]
            let _ = reply.send(work.await);
        });
        Reply::Later(answer)
    }
}

impl Commands for Handler {
    fn tick_every(&self) -> Option<Duration> {
        Some(READ_POLL)
    }

    /// Start a read poll beside the command loop, so commands never wait for it.
    fn tick(&mut self) -> impl Future<Output = Result<()>> {
        if self.poll.as_ref().is_none_or(|p| p.0.is_finished()) {
            let state = Arc::clone(&self.state);
            self.poll = Some(AbortOnDrop(tokio::spawn(async move {
                state.poll_read().await;
            })));
        }
        std::future::ready(Ok(()))
    }

    async fn send_text(&mut self, text: SendText) -> Result<()> {
        self.state
            .send_text(&text.conv, text.body, text.reply_to)
            .await
    }

    /// An upload takes up to minutes: it runs beside the command loop, so reads, reactions
    /// and edits behind it do not wait for it.
    fn send_file(&mut self, file: SendFile) -> impl Future<Output = Reply<()>> {
        let SendFile {
            conv,
            path,
            caption,
            reply_to,
            ..
        } = file;
        let state = Arc::clone(&self.state);
        std::future::ready(
            self.beside(async move { state.send_file(&conv, &path, caption, reply_to).await }),
        )
    }

    /// Revokes the user token. The app-level token stays valid (`Api::revoke`).
    async fn logout(&mut self) -> Result<String> {
        self.state.api.revoke().await.and_then(|revoked| {
            if revoked {
                Ok("revoked the user token; the app token stays until the app is removed from the \
                workspace"
                    .to_owned())
            } else {
                Err(anyhow!("Slack did not revoke the user token"))
            }
        })
    }

    /// A big file takes a while. It comes beside the command loop, and the loop goes on
    /// meanwhile.
    fn download(&mut self, attachment: Attachment) -> impl Future<Output = Reply<PathBuf>> {
        let state = Arc::clone(&self.state);
        std::future::ready(self.beside(async move { state.download(&attachment).await }))
    }

    /// Always synced. The read state of Slack is our own, so `notify_senders` has nothing to
    /// tell.
    async fn mark_read(&mut self, read: MarkRead) -> Result<()> {
        let res = self.state.mark_read(&read.conv, &read.receipts).await;
        if let Err(e) = &res {
            tracing::debug!(
                "{}: mark {} read: {e:#}",
                self.state.ctx.account,
                read.conv.remote
            );
        }
        res
    }

    async fn react(&mut self, reaction: React) -> Result<()> {
        let React {
            conv,
            message_id,
            emoji,
            remove,
            ..
        } = reaction;
        self.state.react(&conv, message_id, emoji, remove).await
    }

    async fn edit(&mut self, conv: ConvId, message_id: String, body: String) -> Result<()> {
        self.state.edit(&conv, message_id, body).await
    }

    async fn delete(&mut self, conv: ConvId, message_id: String) -> Result<()> {
        self.state.delete(&conv, message_id).await
    }
}

impl Run for SlackAdapter {
    async fn run(self, ctx: AdapterContext, cmds: mpsc::Receiver<Command>) -> Result<()> {
        ctx.emit(Event::State(ConnState::Connecting)).await;
        let Some((api, auth)) = sign_in(&self, &ctx.account).await? else {
            return common::not_linked(&ctx, cmds, &not_linked_text(&ctx.account)).await;
        };
        let file = remember(&self.account_file, &auth).await;
        ctx.emit(Event::Identity {
            ids: vec![auth.user_id],
        })
        .await;
        // `Connected` waits for Socket Mode's hello (`socket.rs`).
        let state = State::new(ctx, api, self, file).into_shared();

        let mut cmds = cmds;
        let ended = session(&state, &mut cmds).await;
        state.flush().await;
        match ended {
            Ended::Shutdown => {
                state.ctx.emit(Event::State(ConnState::Disconnected)).await;
                Ok(())
            }
            Ended::SignedOut => {
                common::not_linked(&state.ctx, cmds, &not_linked_text(&state.ctx.account)).await
            }
            Ended::Failed(e) => Err(e),
        }
    }
}

/// Why a signed-in session ended.
enum Ended {
    Shutdown,
    /// Slack refused a token: the account needs `schnattr login`.
    SignedOut,
    /// The daemon restarts the adapter after it.
    Failed(anyhow::Error),
}

/// Commands, the import with its backfill and Socket Mode side by side, until one of them ends
/// the session. Everything else stops with it. Commands reach the command loop through a
/// queue. After a refused token, the channel of the daemon is then still there to answer them.
async fn session(state: &Arc<State>, cmds: &mut mpsc::Receiver<Command>) -> Ended {
    let _fetches = StopFetches(state);
    let _import = spawn_import(Arc::clone(state));
    let _saver = AbortOnDrop(tokio::spawn(Arc::clone(state).saver()));
    let mut handler = Handler {
        state: Arc::clone(state),
        poll: None,
        transfers: JoinSet::new(),
    };
    let (forward, inner) = mpsc::channel(COMMAND_QUEUE);
    let link = socket::Slack(&state.api);
    let ended = tokio::select! {
        biased;
        res = common::run_commands(inner, &mut handler) => res.map_or_else(Ended::Failed, |()| Ended::Shutdown),
        () = pass_on(cmds, forward) => Ended::Shutdown,
        () = state.signed_out.notified() => Ended::SignedOut,
        ended = state.live(&link) => ended,
    };
    // This waits until every fetch stops, so that none emits after the session.
    let mut fetches = std::mem::take(&mut *lock(&state.fetches));
    fetches.shutdown().await;
    ended
}

/// If the session future drops before its end, this guard stops the live file fetches. The
/// guard cannot wait for them there. The state lives on after the session (it answers a login
/// request), and a fetch must not emit then.
struct StopFetches<'a>(&'a State);

impl Drop for StopFetches<'_> {
    fn drop(&mut self) {
        lock(&self.0.fetches).abort_all();
    }
}

/// Hand the daemon's commands to the command loop until the daemon closes the channel.
async fn pass_on(cmds: &mut mpsc::Receiver<Command>, forward: mpsc::Sender<Command>) {
    while let Some(cmd) = cmds.recv().await {
        if forward.send(cmd).await.is_err() {
            return;
        }
    }
}

/// The start-up import and then the backfill run beside the command loop. Commands must not
/// wait for them. After a failed import, the adapter tries again with backoff (a refused token
/// ends the session instead). Both stop with the adapter.
fn spawn_import(state: Arc<State>) -> AbortOnDrop {
    AbortOnDrop(tokio::spawn(async move {
        let mut failures = 0;
        while let Err(e) = state.import().await {
            if session::is_auth(&e) {
                return;
            }
            failures += 1;
            let wait = common::reconnect_backoff(failures);
            tracing::warn!("{}: import: {e:#}; again in {wait:?}", state.ctx.account);
            tokio::time::sleep(wait).await;
        }
        state.backfill().await;
    }))
}

/// `auth.test` with the tokens of the account. When the tokens are missing or Slack refuses
/// them, the result is `None`. Any other failure is worth a retry: the daemon restarts the
/// adapter with backoff.
async fn sign_in(
    this: &SlackAdapter,
    account: &str,
) -> Result<Option<(session::Api, session::AuthTest)>> {
    let Some((user, app)) = tokens(this.credentials, account).await? else {
        return Ok(None);
    };
    let api = session::Api::new(&this.api_base, account, user, app)?;
    match api.auth_test().await {
        Ok(auth) => {
            let missing = missing_scopes(&auth.scopes);
            if !missing.is_empty() {
                tracing::warn!(
                    "{account}: the token lacks the scopes {}. Reinstall the app from the manifest",
                    missing.join(", ")
                );
            }
            Ok(Some((api, auth)))
        }
        Err(e) if session::is_auth(&e) => {
            tracing::warn!("{account}: {e:#}");
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Both tokens of `account`, read off the runtime (the Keychain lookup runs a process). The
/// result is `None` while one is missing. A failed lookup (locked Keychain) is an error, so a
/// retry follows.
async fn tokens(
    credentials: fn(&str) -> Result<SlackTokens>,
    account: &str,
) -> Result<Option<(String, String)>> {
    let account = account.to_owned();
    let tokens = tokio::task::spawn_blocking(move || credentials(&account))
        .await
        .context("Keychain lookup")??;
    Ok(tokens.both())
}

/// `slack.json` in step with `auth.test` (a new token can belong to another user), with the
/// import progress that it holds. A failure costs only the summary of the doctor and refetched
/// pages.
async fn remember(path: &Path, auth: &session::AuthTest) -> AccountFile {
    let path = path.to_path_buf();
    let owned = auth.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<AccountFile> {
        let mut file = AccountFile::load(&path)?.unwrap_or_default();
        if file.adopt(&owned) {
            file.save(&path)?;
        }
        Ok(file)
    })
    .await;
    match res {
        Ok(Ok(file)) => return file,
        Ok(Err(e)) => tracing::warn!("slack: {e:#}"),
        Err(e) => tracing::warn!("slack: account file: {e}"),
    }
    let mut file = AccountFile::default();
    file.adopt(auth);
    file
}
