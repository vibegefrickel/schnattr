//! `WhatsApp` through whatsapp-rust as a linked device (multi-device web protocol).
//!
//! Unofficial: Meta's terms prohibit third-party clients, and Meta can ban the account. If the
//! account does not set `acknowledge_unofficial = true`, the adapter refuses to start.

mod chats;
mod convert;
mod ids;
mod import;
mod login;
mod media;
mod names;
mod receipts;
mod send;
mod session;
#[cfg(test)]
mod tests;
mod updates;

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

use anyhow::{Result, anyhow};
use lru::LruCache;
use tokio::sync::{Mutex, mpsc};
use whatsapp_rust::{prelude::*, wacore::store::traits::ProtocolStore as _};
use whatsapp_rust_sqlite_storage::SqliteStore;

use crate::{
    adapter::{
        self, AdapterContext, BlockMessages, Command, Event, MarkRead, React, SendFile, SendText,
    },
    adapters::common::{self, Commands, Reply, Run},
    model::{Attachment, ConnState, ConvId, Message, now_ms},
};

/// The picture index beside the store (`names::Pictures`).
const PICTURES: &str = "pictures.json";

/// The history import does not fetch attachments larger than this.
const IMPORT_ATTACHMENT_LIMIT: u64 = 5 * 1024 * 1024;

/// A connected client, or None for the conversion of stored data without network access
/// (tests).
type Live<'a> = Option<&'a Arc<Client>>;

pub(crate) const TOS_NOTICE: &str = "WhatsApp's terms prohibit unofficial clients. Linking one can lead to a \
temporary or permanent account ban (faq.whatsapp.com/1217634902127718). To accept that risk, set \
acknowledge_unofficial = true in the account config.";

pub(crate) use login::show_code;
use login::{Stop, stop_reason};
pub(crate) use session::is_linked;
use session::open_store;
// After a logout, and before a new link (`schnattr login`), the store goes with its sidecars.
pub(crate) use super::sqlite_files::remove_with_sidecars as remove_store;

pub(crate) struct WhatsappAdapter {
    pub store_path: PathBuf,
    pub acknowledged: bool,
}

/// Per-account runtime state shared between the event handler and the command loop.
struct State {
    ctx: AdapterContext,
    names: common::NameCache,
    lid_to_pn: Mutex<HashMap<String, String>>,
    known: Mutex<HashSet<String>>,
    /// Authors of the newest messages that this run saw, by schnattr message id, for reaction keys.
    /// An older message falls back to its stored sender.
    origins: Mutex<LruCache<String, send::Origin>>,
    pictures: names::Pictures,
    /// The members of each group whose metadata this run read, by chat key.
    members: Mutex<HashMap<String, common::Members>>,
    /// Whether this run asked for the members of all groups (`fill_group_members`).
    members_filled: AtomicBool,
    /// Every id form of the admins of each group whose metadata this run read, by chat key.
    admins: Mutex<HashMap<String, HashSet<String>>>,
}

const NOT_AVAILABLE: &str = "WhatsApp account is not available";

impl Run for WhatsappAdapter {
    async fn run(self, ctx: AdapterContext, mut cmds: mpsc::Receiver<Command>) -> Result<()> {
        if !self.acknowledged {
            ctx.emit(Event::State(ConnState::Error(format!(
                "disabled: {TOS_NOTICE}"
            ))))
            .await;
            return common::drain(cmds, NOT_AVAILABLE).await;
        }
        ctx.emit(Event::State(ConnState::Connecting)).await;
        let (pictures, picture_queue) =
            names::Pictures::open(self.store_path.with_file_name(PICTURES));
        let state = Arc::new(State {
            ctx: ctx.clone(),
            names: common::NameCache::default(),
            lid_to_pn: Mutex::new(HashMap::new()),
            known: Mutex::new(HashSet::new()),
            origins: Mutex::new(LruCache::new(send::ORIGIN_CACHE)),
            pictures,
            members: Mutex::new(HashMap::new()),
            members_filled: AtomicBool::new(false),
            admins: Mutex::new(HashMap::new()),
        });
        let (stop_tx, mut stop_rx) = mpsc::unbounded_channel();
        let store = open_store(&self.store_path).await?;
        learn_stored_lids(&state, &store).await;
        let bot = build_bot(store, &state, stop_tx).await?;
        let client = bot.client();
        // The store holds the phone-number JID of a paired device. `is_logged_in` is the wrong
        // test: it turns true only after the server accepts a live connection, so here it is always
        // false.
        if client.pn().is_none() {
            let Some(reply) = common::wait_for_login(&ctx, &mut cmds, NOT_AVAILABLE).await else {
                return Ok(());
            };
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the daemon can stop waiting for the answer (a timeout or a shutdown), and then nobody reads it"
            )]
            let _ = reply.send(Ok(()));
        } else {
            ctx.emit(identity(client.pn(), client.lid())).await;
        }
        let handle = bot.spawn();
        let fetch = names::fetch_pictures(Arc::clone(&state), Arc::clone(&client), picture_queue);
        let _pictures = common::AbortOnDrop(tokio::spawn(fetch));
        state.pictures.want_due(now_ms());
        state.want_pictures_of(&state.ctx.stored_chats);
        // One-off cleanup: builds before October 2026 stored `status@broadcast` as a chat.
        // Remove this step when no store from before October 2026 is left.
        if state
            .ctx
            .stored_chats
            .iter()
            .any(|chat| chat == ids::STATUS)
        {
            let conv = state.conv(ids::STATUS);
            state.ctx.emit(Event::ConversationRemoved { conv }).await;
        }
        let mut handler = Handler { state, client };
        let stop = tokio::select! {
            res = common::run_commands(cmds, &mut handler) => {
                res?;
                None
            }
            Some(stop) = stop_rx.recv() => Some(stop),
        };
        handle.shutdown().await;
        ctx.emit(Event::State(ConnState::Disconnected)).await;
        stopped(stop.as_ref(), &self.store_path)
    }
}

/// How a run ends: by itself, or because the pairing or the phone stopped it. After a logout,
/// the store goes, so the next start pairs again.
fn stopped(stop: Option<&Stop>, store_path: &Path) -> Result<()> {
    match stop {
        None => Ok(()),
        Some(Stop::PairingFailed) => Err(anyhow!("pairing ended without a link")),
        Some(Stop::LoggedOut) => {
            remove_store(store_path)?;
            Err(anyhow!(
                "logged out by the phone. Link again with `schnattr login`."
            ))
        }
    }
}

/// Our phone-number and LID JIDs in the form that sender keys take. A fresh pairing reports
/// them in `PairSuccess`, and a linked store has them from the start.
fn identity(pn: Option<Jid>, lid: Option<Jid>) -> Event {
    let ids = [pn, lid]
        .into_iter()
        .flatten()
        .map(|jid| jid.to_non_ad_string())
        .collect();
    Event::Identity { ids }
}

/// The LID/PN pairs that the client learned in earlier runs. A chat that the store holds under
/// a LID from before the adapter knew its pair merges into the phone-number chat now. It does
/// not wait for a message that names it.
async fn learn_stored_lids(state: &State, store: &SqliteStore) {
    match store.get_all_lid_mappings().await {
        Ok(entries) => {
            for e in entries {
                let (lid, pn) = (Jid::lid(e.lid.as_str()), Jid::pn(e.phone_number.as_str()));
                state.learn_lid(&lid, &pn).await;
            }
        }
        Err(e) => tracing::warn!("whatsapp: stored LID mappings unreadable: {e}"),
    }
}

/// The client over the account's store. Pairing codes become `Event::LoginCode`s, and the
/// client passes events that end the run to `stop`.
async fn build_bot(
    store: SqliteStore,
    state: &Arc<State>,
    stop: mpsc::UnboundedSender<Stop>,
) -> Result<Bot> {
    let ctx = state.ctx.clone();
    let st = Arc::clone(state);
    Bot::builder()
        .with_backend(store)
        .on_qr_code(move |code, valid| {
            let ctx = ctx.clone();
            async move {
                let valid_secs = valid.as_secs();
                ctx.emit(Event::LoginCode { code, valid_secs }).await;
            }
        })
        .on_event(move |ev, client| {
            let (st, stop) = (Arc::clone(&st), stop.clone());
            async move {
                st.handle(&ev, &client).await;
                if let Some(reason) = stop_reason(&ev) {
                    #[expect(clippy::let_underscore_must_use, reason = "the run can end first and drop the receiver, and then the stop has no use")]
                    let _ = stop.send(reason);
                }
            }
        })
        .build()
        .await
        .map_err(|e| anyhow!("whatsapp client: {e}"))
}

/// Uploads and downloads run on their own tasks, so a slow transfer never holds up a read
/// marker or the next text.
struct Handler {
    state: Arc<State>,
    client: Arc<Client>,
}

impl Commands for Handler {
    async fn send_text(&mut self, text: SendText) -> Result<()> {
        let payload = send::Payload::Text {
            body: text.body,
            reply_to: text.reply_to,
            mentions: text.mentions,
        };
        send::send(&self.client, &self.state, &text.conv, payload, text.key).await
    }

    fn send_file(&mut self, file: SendFile) -> impl Future<Output = Reply<()>> {
        let (client, state) = (Arc::clone(&self.client), Arc::clone(&self.state));
        std::future::ready(Reply::spawn(async move {
            let payload = send::Payload::File {
                path: file.path,
                caption: file.caption,
                voice: file.voice,
            };
            let sending = send::send(&client, &state, &file.conv, payload, file.key);
            common::within_send_budget("whatsapp", sending).await
        }))
    }

    fn download(&mut self, attachment: Attachment) -> impl Future<Output = Reply<PathBuf>> {
        let (client, ctx) = (Arc::clone(&self.client), self.state.ctx.clone());
        std::future::ready(Reply::spawn(async move {
            media::download(&client, &ctx, &attachment).await
        }))
    }

    /// When the daemon asks, read receipts to the senders (blue ticks, which our privacy setting
    /// can turn off). Then always the read sync for our own devices. Both are bounded to
    /// `receipts`. The function reports any failure, so the daemon sends the receipts again after
    /// a reconnect.
    async fn mark_read(&mut self, read: MarkRead) -> Result<()> {
        let remote = &read.conv.remote;
        let Ok(jid) = remote.parse::<Jid>() else {
            let bad = anyhow!("bad WhatsApp chat id {remote}");
            return Err(adapter::permanent(bad));
        };
        self.state.want_picture(remote);
        self.state
            .mark_read(&self.client, &jid, &read.receipts, read.notify_senders)
            .await
    }

    async fn react(&mut self, reaction: React) -> Result<()> {
        send::react(&self.client, &self.state, reaction).await
    }

    async fn edit(
        &mut self,
        conv: ConvId,
        message_id: String,
        body: String,
        mentions: Vec<crate::model::Mention>,
    ) -> Result<()> {
        send::edit(
            &self.client,
            &self.state,
            &conv,
            &message_id,
            &body,
            mentions,
        )
        .await
    }

    async fn delete(&mut self, conv: ConvId, message_id: String) -> Result<()> {
        send::delete(&self.client, &self.state, &conv, &message_id).await
    }

    async fn block(&mut self, conv: ConvId, messages: BlockMessages) -> Result<bool> {
        chats::block(&self.client, &self.state, &conv, &messages).await
    }

    async fn unblock(&mut self, conv: ConvId) -> Result<bool> {
        chats::unblock(&self.client, &conv).await
    }

    async fn delete_conversation(&mut self, conv: ConvId, newest: Vec<Message>) -> Result<bool> {
        chats::delete_chat(&self.client, &self.state, &conv, newest.first())
            .await
            .map(|()| true)
    }

    async fn set_muted(&mut self, conv: ConvId, muted: bool) -> Result<()> {
        chats::set_muted(&self.client, &conv, muted).await
    }

    fn login(&mut self) -> impl Future<Output = Result<()>> {
        std::future::ready(Err(adapter::permanent(anyhow!(
            "already linked (or linking). To link it anew, run `schnattr login whatsapp --reset`."
        ))))
    }

    /// Deregisters this companion device and disconnects. The library does this as best effort:
    /// offline, it skips the IQ and only logs it. The run loop then ends as logged out.
    async fn logout(&mut self) -> Result<String> {
        let connected = self.client.is_connected();
        self.client.logout().await;
        if connected {
            Ok("unlinked this device".to_owned())
        } else {
            Err(anyhow!("not connected, the device was not deregistered"))
        }
    }
}
