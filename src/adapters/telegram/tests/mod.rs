//! Tests of the Telegram adapter. Fixtures: a `State` over a temporary session, an offline
//! grammers client, tl objects decoded from their wire form, and fake listing pages.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    os::unix::fs::PermissionsExt as _,
    path::Path,
    sync::Arc,
    time::Duration,
};

use grammers_client::{
    Client, InvocationError, SenderPool,
    media::Uploaded,
    message::{InputMessage, Message as GrammersMessage},
    peer::{Dialog, Peer, User},
    sender::UpdatesConfiguration,
    tl,
    update::{MessageDeletion, Raw, Update},
};
use grammers_session::{
    Session as _,
    types::{PeerAuth, PeerId, PeerInfo, PeerRef, UpdateState, UpdatesState},
    updates::{State as UpdateMeta, UpdatesLike},
};
use tokio::sync::{mpsc, oneshot};

use super::{
    Connection, Handler, State, TelegramAdapter,
    commands::{leave_result, newest_read_id, target, telegram_emoticon},
    convert::*,
    ids::*,
    import::{
        BACKFILL_PAGE, Backfill, Gap, Listing, NETWORK_PAUSE, Pass, Progress, dialog_info,
        flood_wait, next_dialog, page,
    },
    login::{
        check_password, complete_login, login_url, sign_in_interactive, sign_in_qr, signed_in,
    },
    media::{fetch_now, media_of, message_parts, quarantined},
    names::{MAX_FLOOD_WAITS, MEMBERS_PACE, members_wait, peer_title, through_floods},
    persist,
    send::{
        PHOTO_LIMIT, Sent, VOICE_MIME, edited_message, file_media, file_payload, message_of,
        notify_settings, random_id_of, rpc_error, send_media_request, send_message_request,
        send_result, sent_message, text_message, upload_error, voice_media,
    },
    serve,
    session::*,
    stream_loop,
    updates::*,
};
use crate::{
    adapter::{
        Adapter as _, AdapterContext, AdapterEvent, Command, Event, MarkRead, React, SendFile,
        SendText, drain_events, is_permanent, test_context,
    },
    adapters::common::{self, Members},
    model::{
        Attachment, ConnState, ConvId, ConvKind, Delivery, Member, Mention, Message, MsgKind,
        Network, Receipt, now_ms,
    },
};

mod chat_actions;
mod convert;
mod import;
mod media;
mod names;
mod send;
mod session;
mod updates;

fn msg(id: i32, outgoing: bool) -> TelegramMsg {
    TelegramMsg {
        chat: 4711,
        id,
        date_ms: 1_000 + i64::from(id),
        outgoing,
        sender_name: "Bea".into(),
        sender_id: "4711".into(),
        text: "hello".into(),
        ..Default::default()
    }
}

/// Notification settings with nothing set but the mute deadline.
fn notify(mute_until: Option<i32>) -> tl::enums::PeerNotifySettings {
    tl::types::PeerNotifySettings {
        show_previews: None,
        silent: None,
        mute_until,
        ios_sound: None,
        android_sound: None,
        other_sound: None,
        stories_muted: None,
        stories_hide_sender: None,
        stories_ios_sound: None,
        stories_android_sound: None,
        stories_other_sound: None,
    }
    .into()
}

/// Our user id in the fixture state.
const ME: i64 = 99;

const CHAT: i64 = 4711;

const CHANNEL: i64 = -1_000_000_000_456;

fn context() -> (
    AdapterContext,
    mpsc::Receiver<AdapterEvent>,
    tempfile::TempDir,
) {
    test_context("telegram", Network::Telegram)
}

fn state() -> (State, mpsc::Receiver<AdapterEvent>, tempfile::TempDir) {
    let (ctx, rx, dir) = context();
    let session = Arc::new(FileSession::open(&dir.path().join("telegram.json")).unwrap());
    (State::with_me(ctx, session, ME), rx, dir)
}

fn user_peer(id: i64) -> tl::enums::Peer {
    tl::enums::Peer::User(tl::types::PeerUser { user_id: id })
}

fn rpc(name: &str) -> InvocationError {
    InvocationError::Rpc(grammers_client::sender::RpcError {
        code: 400,
        name: name.into(),
        value: None,
        caused_by: None,
    })
}

/// Telegram's answer to too many requests: wait `seconds`.
fn flood(seconds: u32) -> InvocationError {
    InvocationError::Rpc(grammers_client::sender::RpcError {
        code: 420,
        name: "FLOOD_WAIT".into(),
        value: Some(seconds),
        caused_by: None,
    })
}

/// The receipt the daemon hands over for a read of `message_id`.
fn read_receipt(message_id: &str) -> Receipt {
    Receipt {
        message_id: message_id.into(),
        sender_id: CHAT.to_string(),
        ts: 1,
    }
}

// Offline grammers objects: a client whose sender pool never runs answers every request with
// `Dropped` at once. The tests decode tl objects from their wire form with every flag unset.

/// A client without a running sender pool: every request fails at once.
fn offline(session: &Arc<FileSession>) -> Client {
    let SenderPool { runner, handle, .. } = SenderPool::new(Arc::clone(session), 1);
    drop(runner);
    Client::new(handle)
}

fn harness() -> (
    State,
    Client,
    mpsc::Receiver<AdapterEvent>,
    tempfile::TempDir,
) {
    let (st, rx, dir) = state();
    let client = offline(&st.session);
    (st, client, rx, dir)
}

fn now_s() -> i32 {
    i32::try_from(now_ms() / 1000).unwrap_or(i32::MAX)
}

/// Appends a value to a byte buffer, because grammers 0.12 serializes into a sink closure.
trait Put {
    fn put(&self, buffer: &mut Vec<u8>);
}

impl<T: tl::Serializable> Put for T {
    fn put(&self, buffer: &mut Vec<u8>) {
        self.serialize(&mut |bytes: &[u8]| buffer.extend_from_slice(bytes));
    }
}

/// A tl object from its wire form. `write` serializes the fields that no flag guards.
fn decode<T: tl::Deserializable>(write: impl FnOnce(&mut Vec<u8>)) -> T {
    let mut buf = Vec::new();
    write(&mut buf);
    T::from_bytes(&buf).unwrap()
}

/// A user with an access hash and nothing else.
fn raw_user(id: i64) -> tl::types::User {
    let mut u: tl::types::User = decode(|b| {
        0u32.put(b);
        0u32.put(b);
        id.put(b);
    });
    u.access_hash = Some(1);
    u
}

fn named(id: i64, first: &str) -> tl::types::User {
    let mut u = raw_user(id);
    u.first_name = Some(first.into());
    u
}

fn user(client: &Client, u: tl::types::User) -> Peer {
    Peer::User(User::from_raw(client, u.into()))
}

/// A channel with an access hash. The caller sets `broadcast` or `megagroup`.
fn raw_channel(id: i64, title: &str) -> tl::types::Channel {
    let mut c: tl::types::Channel = decode(|b| {
        0u32.put(b);
        0u32.put(b);
        id.put(b);
        title.to_owned().put(b);
        tl::enums::ChatPhoto::Empty.put(b);
        0i32.put(b);
    });
    c.access_hash = Some(1);
    c
}

/// A small group with `members` members.
fn raw_chat(id: i64, title: &str, members: i32) -> tl::types::Chat {
    decode(|b| {
        0u32.put(b);
        id.put(b);
        title.to_owned().put(b);
        tl::enums::ChatPhoto::Empty.put(b);
        members.put(b);
        0i32.put(b);
        0i32.put(b);
    })
}

fn chat_peer(client: &Client, chat: impl Into<tl::enums::Chat>) -> Peer {
    Peer::from_raw(client, chat.into())
}

fn chat_photo(photo_id: i64) -> tl::enums::ChatPhoto {
    tl::types::ChatPhoto {
        has_video: false,
        photo_id,
        stripped_thumb: None,
        dc_id: 2,
    }
    .into()
}

/// An incoming message in the chat with `CHAT`, sent at `date` (seconds).
fn tg_message(client: &Client, id: i32, date: i32, input: InputMessage) -> GrammersMessage {
    GrammersMessage::from_raw_short_updates(
        client,
        tl::types::UpdateShortSentMessage {
            out: false,
            id,
            pts: 1,
            pts_count: 1,
            date,
            media: None,
            entities: None,
            ttl_period: None,
        },
        input,
        PeerRef {
            id: PeerId::user(CHAT).unwrap(),
            auth: PeerAuth::from_hash(1),
        },
    )
}

fn text(client: &Client, id: i32, date: i32, body: &str) -> GrammersMessage {
    tg_message(client, id, date, InputMessage::new().text(body))
}

fn raw_mut(m: &mut GrammersMessage) -> &mut tl::types::Message {
    match &mut m.raw {
        tl::enums::Message::Message(m) => m,
        other => panic!("{other:?}"),
    }
}

fn with_media(mut m: GrammersMessage, media: tl::enums::MessageMedia) -> GrammersMessage {
    raw_mut(&mut m).media = Some(media);
    m
}

fn photo_media(size: i32) -> tl::enums::MessageMedia {
    let photo = tl::types::Photo {
        has_stickers: false,
        id: 5,
        access_hash: 6,
        file_reference: Vec::new(),
        date: 0,
        sizes: vec![
            tl::types::PhotoSize {
                r#type: "x".into(),
                w: 800,
                h: 600,
                size,
            }
            .into(),
        ],
        video_sizes: None,
        dc_id: 2,
    };
    tl::types::MessageMediaPhoto {
        spoiler: false,
        live_photo: false,
        photo: Some(photo.into()),
        ttl_seconds: None,
        video: None,
    }
    .into()
}

/// Make `chat` resolvable to a peer reference, as grammers does for every peer it sees.
async fn know(st: &State, chat: i64) {
    st.session
        .cache_peer(PeerInfo::User {
            id: chat,
            auth: Some(PeerAuth::from_hash(1)),
            bot: Some(false),
            is_self: Some(false),
        })
        .await
        .unwrap();
}

/// A listing page: an item, a page Telegram did not answer, a flood wait of n seconds, or an
/// RPC error by name.
enum Page<T> {
    Item(T),
    Fail,
    Flood(u32),
    Rpc(&'static str),
}

/// Remember a legacy group (`-id` on the wire of the Bot API) and a channel in the session.
async fn know_group_and_channel(st: &State) {
    st.session
        .cache_peer(PeerInfo::Chat { id: 4712 })
        .await
        .unwrap();
    st.session
        .cache_peer(PeerInfo::Channel {
            id: 456,
            auth: Some(PeerAuth::from_hash(1)),
            kind: None,
        })
        .await
        .unwrap();
}

/// `count` incoming texts of `CHAT` from id `newest` down, as Telegram lists history.
fn listed(client: &Client, newest: i32, count: i32) -> Vec<Page<GrammersMessage>> {
    (0..count)
        .map(|n| Page::Item(text(client, newest - n, newest - n, "x")))
        .collect()
}

fn emoji(e: &str) -> tl::enums::Reaction {
    tl::types::ReactionEmoji { emoticon: e.into() }.into()
}

/// `count` reactions with `e`. `ours` marks one of them as chosen by us.
fn counted(e: &str, count: i32, ours: bool) -> tl::enums::ReactionCount {
    tl::types::ReactionCount {
        chosen_order: ours.then_some(0),
        reaction: emoji(e),
        count,
    }
    .into()
}

/// `user` reacted with `e` at second 2.
fn reacted(user: i64, e: &str) -> tl::enums::MessagePeerReaction {
    tl::types::MessagePeerReaction {
        big: false,
        unread: false,
        my: false,
        peer_id: user_peer(user),
        date: 2,
        reaction: emoji(e),
    }
    .into()
}

fn reactions(
    results: Vec<tl::enums::ReactionCount>,
    recent: Option<Vec<tl::enums::MessagePeerReaction>>,
) -> tl::types::MessageReactions {
    tl::types::MessageReactions {
        min: false,
        can_see_list: true,
        reactions_as_tags: false,
        results,
        recent_reactions: recent,
        top_reactors: None,
    }
}

/// Reactions as `emoji sender sender_id` strings, in order.
fn shown(reactions: &[crate::model::Reaction]) -> Vec<String> {
    reactions
        .iter()
        .map(|r| format!("{} {} {}", r.emoji, r.sender, r.sender_id))
        .collect()
}
