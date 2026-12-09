//! Tests of the `WhatsApp` adapter. Fixtures: a `State` over a temporary directory, an offline
//! client over a fresh store, live message envelopes and receipts.

use wa::message::protocol_message::Type as PType;

use crate::adapters::common::{Commands as _, Members, NameCache, VoiceInfo};
use whatsapp_rust::prelude::Event as WaEvent;
use whatsapp_rust::prelude::*;

use whatsapp_rust::{
    GroupMetadata, GroupParticipant, ParticipantType,
    bytes::Bytes,
    chrono::{DateTime, TimeDelta, Utc},
    wacore::{
        download::MediaType,
        net::DisconnectReason,
        stanza::groups::GroupNotificationAction,
        types::{
            events::{self, ConnectFailureReason, LazyHistorySync, TempBanReason},
            message::MessageSource,
            presence::ReceiptType,
        },
    },
    waproto,
};

use super::{
    chats::{already_left, range_upto, spam_report},
    convert::{Incoming, Revoke, admin_target, revoke_verdict},
    ids::{is_group, is_status, secs_to_ms},
    import::{read_marker, synced_delivery, synced_mute, synced_participant},
    media::{
        Capped, MediaRef, VOICE_MIME, cache_path, download_params, media_target,
        media_type_from_name, media_type_name,
    },
    names::{Picture, Pictures, describe_failure, has_picture, is_due, picture_path, rate_limited},
    receipts::receipt_batches,
    send::{
        MAX_UPLOAD, Origin, Writer, edit_content, edited_event, key_text, media_type_of,
        refuse_too_large, sent_attachment, target_key, text_message, upload_type, voice_options,
        wire_chat, writer,
    },
    updates::{mute_ahead, mute_holds, read_on_another_device, receipt_delivery},
    *,
};
use crate::{
    adapter::{
        AdapterEvent, Event, conversations, drain_events, is_permanent, messages,
        start_and_shutdown, test_context,
    },
    model::{ConvKind, Delivery, ME, Member, Mention, MsgKind, Network, Receipt, fixtures},
};
use whatsapp_rust::spam_report::SpamFlow;
use whatsapp_rust::{NodeBuilder, features::ContactError};

mod commands;
mod convert;
mod import;
mod names;
mod outgoing;
mod receipts;
mod session;
mod updates;

const CHAT: &str = "4917000000@s.whatsapp.net";

fn state() -> (Arc<State>, mpsc::Receiver<AdapterEvent>, tempfile::TempDir) {
    let (st, rx, _queue, dir) = state_with_queue();
    (st, rx, dir)
}

/// A state whose picture queue the test reads.
fn state_with_queue() -> (
    Arc<State>,
    mpsc::Receiver<AdapterEvent>,
    mpsc::UnboundedReceiver<String>,
    tempfile::TempDir,
) {
    let (ctx, rx, dir) = test_context("whatsapp", Network::Whatsapp);
    let (pictures, queue) = Pictures::open(dir.path().join("pictures.json"));
    let st = Arc::new(State {
        ctx,
        names: NameCache::default(),
        lid_to_pn: Mutex::new(HashMap::new()),
        known: Mutex::new(HashSet::new()),
        origins: Mutex::new(LruCache::new(send::ORIGIN_CACHE)),
        pictures,
        members: Mutex::new(HashMap::new()),
        members_filled: AtomicBool::new(false),
        admins: Mutex::new(HashMap::new()),
    });
    (st, rx, queue, dir)
}

fn text(s: &str) -> wa::Message {
    wa::Message {
        conversation: Some(s.into()),
        ..Default::default()
    }
}

fn key(id: &str, from_me: bool) -> MessageField<wa::MessageKey> {
    MessageField::some(wa::MessageKey {
        remote_jid: Some(CHAT.into()),
        from_me: Some(from_me),
        id: Some(id.into()),
        ..Default::default()
    })
}

/// A received message's facts for `convert`, as the tests need them.
fn incoming<'a>(id: &'a str, from_me: bool, sender: &'a str, ts: i64, live: bool) -> Incoming<'a> {
    let (sender_key, sender_name) = if from_me {
        ("me", "me")
    } else {
        (CHAT, sender)
    };
    Incoming {
        chat: CHAT,
        id,
        from_me,
        sender_key,
        participant: None,
        sender_name,
        ts,
        live,
    }
}

/// The one message event of `events`, or a panic naming what came instead.
fn only_message(events: &[Event]) -> &Message {
    match events {
        [Event::Message(m)] => m,
        other => panic!("{other:?}"),
    }
}

const GROUP: &str = "123-456@g.us";

/// A LID as a group addresses its members.
const LID: &str = "100000012345678@lid";

const MSG: &str = "whatsapp:4917000000@s.whatsapp.net:MSG1";

/// A client over a fresh store: never linked nor connected, so every network call fails at
/// once instead of reaching `WhatsApp`.
async fn offline_client(dir: &Path) -> Arc<Client> {
    let store = open_store(&dir.join("whatsapp.db")).await.unwrap();
    Bot::builder()
        .with_backend(store)
        .build()
        .await
        .unwrap()
        .client()
}

/// What `st` emits for `events`, handled with `client`.
async fn handled(
    st: &State,
    client: &Arc<Client>,
    rx: &mut mpsc::Receiver<AdapterEvent>,
    events: Vec<WaEvent>,
) -> Vec<Event> {
    for ev in &events {
        st.handle(ev, client).await;
    }
    drain_events(rx)
}

/// A live message's envelope from `sender` in `chat`, with the push name `WhatsApp` attaches.
fn info(chat: Jid, sender: Jid, id: &str, from_me: bool) -> MessageInfo {
    MessageInfo {
        source: MessageSource {
            is_group: is_group(&chat),
            chat,
            sender,
            is_from_me: from_me,
            ..Default::default()
        },
        id: id.into(),
        push_name: "Bea Push".into(),
        timestamp: DateTime::from_timestamp(5, 0).unwrap(),
        ..Default::default()
    }
}

/// A live batch of "hello" texts with the given envelopes.
fn batch(infos: Vec<MessageInfo>) -> WaEvent {
    let messages: Vec<_> = infos
        .into_iter()
        .map(|info| {
            InboundMessage::builder()
                .message(Arc::new(text("hello")))
                .info(Arc::new(info))
                .build()
        })
        .collect();
    WaEvent::Messages(
        MessageBatch::builder()
            .messages(messages.into())
            .origin(BatchOrigin::Live)
            .build(),
    )
}

/// An offline client that knows the contact `111222@lid` is `CHAT`, as its store does once a
/// message, history sync or usync named the pair, while this run's own map is still empty.
async fn client_knowing_the_lid(dir: &Path) -> Arc<Client> {
    let client = offline_client(dir).await;
    client
        .add_lid_pn_mapping(
            "111222",
            "4917000000",
            whatsapp_rust::wacore::types::lid_pn::LearningSource::PeerLidMessage,
        )
        .await
        .unwrap();
    client
}

/// The command handler over an offline client.
async fn offline_handler() -> (Handler, mpsc::Receiver<AdapterEvent>, tempfile::TempDir) {
    let (state, rx, dir) = state();
    let client = offline_client(dir.path()).await;
    (Handler { state, client }, rx, dir)
}

/// A stored reference to an encrypted image.
fn media_ref() -> MediaRef {
    MediaRef {
        direct_path: "/v/t62/x".into(),
        media_key: vec![1; 32],
        file_sha256: vec![2; 32],
        file_enc_sha256: vec![3; 32],
        file_length: 4,
        media_type: "image".into(),
        mime: "image/jpeg".into(),
        file_name: None,
    }
}

/// A receipt for the stanza `id` in `chat`, from `sender`.
fn wa_receipt(chat: &str, id: &str, sender: &str) -> Receipt {
    Receipt {
        message_id: format!("whatsapp:{chat}:{id}"),
        sender_id: sender.into(),
        ts: 1,
    }
}

/// The chats waiting in a picture queue.
fn queued(queue: &mut mpsc::UnboundedReceiver<String>) -> Vec<String> {
    std::iter::from_fn(|| queue.try_recv().ok()).collect()
}
