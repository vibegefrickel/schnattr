//! Slack as the user, through an internal app the user creates once per workspace from the
//! manifest `schnattr login` prints (official API only, no browser session): the Web API with
//! the user token (`xoxp-`), Socket Mode with the app-level token (`xapp-`). No Slack SDK, a
//! thin client on reqwest (`session.rs`). Plan: docs/slack.md.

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

pub use login::{USER_SCOPES, login, missing_scopes};
pub use session::{API_BASE, AccountFile};

/// The account needs `schnattr login`; `id` is the account id the command takes.
fn not_linked_text(id: &str) -> String {
    format!("Slack account is not linked. Run `schnattr login {id}`")
}
/// Newest messages per conversation at start-up; the backfill brings the older ones.
const FIRST_PAGE: usize = 200;
/// Slack sends apps no read events: read positions are polled this often.
const READ_POLL: Duration = Duration::from_secs(60);
/// Conversations asked for their read position per poll at most.
const READ_POLL_MAX: usize = 20;
/// Commands on their way from the daemon to the command loop.
const COMMAND_QUEUE: usize = 64;
/// How long progress changes gather before `slack.json` is written.
const SAVE_DELAY: Duration = Duration::from_secs(10);

pub struct SlackAdapter {
    /// `slack.json` in the account's data directory.
    pub account_file: PathBuf,
    /// The Web API ([`API_BASE`]; tests serve their own).
    pub api_base: String,
    /// Where the tokens come from (`config::slack_credentials`, the Keychain), read on every
    /// start so a new login is picked up by the restart.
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
    /// `slack.json` as loaded, with the import progress the backfill keeps in it.
    file: StdMutex<AccountFile>,
    account_file: PathBuf,
    /// Channel ids imported this run and met live since: the backfill walks these.
    known: StdMutex<BTreeSet<String>>,
    /// Channels that Slack refused to describe as ours, and when (wall clock, ms): their events
    /// are dropped without a question (`updates.rs`).
    refused: StdMutex<LruCache<String, i64>>,
    /// Which conversations are complete up to now, and which wait for a catch-up.
    coverage: StdMutex<import::Coverage>,
    read: StdMutex<read_state::ReadState>,
    /// Thread roots of recent messages, for replies to replies.
    threads: StdMutex<send::Threads>,
    /// Slack refused the user token somewhere (import, backfill, poll, a command): the session
    /// ends with a login request.
    signed_out: Notify,
    /// Wakes the idle backfill: a catch-up left gaps, a new conversation appeared.
    wake: Notify,
    /// Wakes the catch-up: a fresh Socket Mode connection is up.
    reconnected: Notify,
    /// Progress changed: the saver writes `slack.json` a little later.
    dirty: Notify,
    /// Held while `slack.json` is written, so two writes never share the temporary file.
    writing: StdMutex<()>,
    /// Itself, for the file fetches that run beside the event worker (`into_shared` sets it;
    /// a state held without one fetches inline, as the tests do).
    this: StdMutex<std::sync::Weak<Self>>,
    /// At most this many live file fetches at once.
    media_slots: Arc<tokio::sync::Semaphore>,
    /// The live file fetches; they hold the state, so the session stops them when it ends.
    fetches: StdMutex<JoinSet<()>>,
}

/// Live file fetches running at once; a burst of pictures must not open a download each.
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

    /// A Web API call with the user token, paced as `priority` asks; a refused token ends the
    /// session.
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

/// The command side of a connected workspace (`send.rs`); blocking stays the default, Slack has
/// no user-level block.
struct Handler {
    state: Arc<State>,
    /// The read poll in flight; a tick starts no second one.
    poll: Option<AbortOnDrop>,
    /// Uploads and downloads in flight beside the command loop; they stop with it.
    transfers: JoinSet<()>,
}

impl Handler {
    /// `work` as a transfer beside the command loop, answered when it is done.
    fn beside<T: Send + 'static>(
        &mut self,
        work: impl Future<Output = Result<T>> + Send + 'static,
    ) -> Reply<T> {
        // Finished transfers leave their empty results until they are taken.
        while self.transfers.try_join_next().is_some() {}
        let (reply, answer) = oneshot::channel();
        self.transfers.spawn(async move {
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

    /// Revokes the user token; the app-level token stays valid (`Api::revoke`).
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

    /// A big file takes a while: it comes beside the command loop, which goes on meanwhile.
    fn download(&mut self, attachment: Attachment) -> impl Future<Output = Reply<PathBuf>> {
        let state = Arc::clone(&self.state);
        std::future::ready(self.beside(async move { state.download(&attachment).await }))
    }

    /// Always synced: Slack's read state is our own, `notify_senders` has nothing to tell.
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
    /// Left to the daemon's restart.
    Failed(anyhow::Error),
}

/// Commands, the import with its backfill and Socket Mode side by side until one of them ends
/// the session; everything else stops with it. Commands reach the command loop through a
/// queue, so after a refused token the daemon's channel is still there to answer them.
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
    // Waits until every fetch has stopped, so none emits after the session.
    let mut fetches = std::mem::take(&mut *lock(&state.fetches));
    fetches.shutdown().await;
    ended
}

/// Stops the live file fetches when the session future is dropped before its end, where it
/// cannot wait for them: the state lives on after the session (a login request is answered
/// from it), and no fetch may emit then.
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

/// The start-up import and then the backfill run beside the command loop; commands must not
/// wait for them. A failed import is tried again with backoff (a refused token ends the
/// session instead). Both stop with the adapter.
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

/// `auth.test` with the account's tokens; `None` when they are missing or Slack refuses them.
/// Any other failure is worth a retry: the daemon restarts the adapter with backoff.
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

/// Both tokens of `account`, read off the runtime (the Keychain lookup runs a process); `None`
/// while one is missing. A failing lookup (locked Keychain) is an error, so it is retried.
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
/// import progress it holds; a failure only costs the doctor's summary and refetched pages.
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
