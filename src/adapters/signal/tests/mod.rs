//! Tests for the Signal adapter. A registered presage manager over a temporary store stands in
//! for the real one: everything up to a network call (sends, profile and attachment fetches,
//! the websocket) runs against it.

use std::{
    cell::{Cell, RefCell},
    convert::Infallible,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime},
};

use base64::prelude::*;
use presage::{
    Manager,
    libsignal_service::{
        Profile,
        content::{Content, ContentBody, DataMessage, Metadata},
        groups_v2::Role,
        prelude::{ProfileKey, Uuid, phonenumber},
        profile_name::ProfileName,
        proto::{
            AttachmentPointer, EditMessage, GroupContextV2, NullMessage, ReceiptMessage,
            SyncMessage, Verified, attachment_pointer, data_message, receipt_message,
            sync_message::{self, Sent},
        },
        protocol::{Aci, DeviceId, ServiceId},
    },
    model::{
        contacts::Contact,
        groups::{Group, Member},
        messages::Received,
    },
    proto::sync_message::Read,
    store::{ContentsStore as _, StateStore as _, Thread},
};
use presage_store_sqlite::SqliteStore;
use prost::Message as _;
use tokio::sync::{Notify, mpsc, oneshot};

use super::{
    Handler, Mgr, STABLE, STILL_DOWNLOADING, SignalAdapter, TRANSFERS_GRACE,
    commands::{self, target_timestamp},
    convert::{
        Account, Incoming, convert, edit_message, is_silent, kind_of, quote_id,
        reaction_or_tombstone,
    },
    failures_after, identity,
    ids::{now_ts, parse_remote, stored_ts, thread_remote},
    import::{conversations, import},
    is_linked, load_manager,
    media::{
        self, VOICE_MIME, attachment, from_pointer, long_text, long_text_pointer, pointer_of, save,
        spec_for, sticker_pointer,
    },
    names::{
        Names, Picture, contact_avatar, describe_thread, group_avatar, member_key, profile_name,
        settle_picture, version_name,
    },
    panic_message, reconnect_forever,
    send::{
        self, OneAtATime, Transport, deletion_of, edit_echo, edit_of, group_context, quote_of,
        reaction_of, read_syncs, receipts_by_sender, sent_echo, stored_author, text_message,
        with_duration,
    },
    session::open_store,
    updates::{handle_stream, read_events, read_sender},
    without_panic,
};
use crate::{
    adapter::{
        AdapterContext, AdapterEvent, Command, Event, MarkRead, React, SendFile, SendText, Vote,
        drain_events, is_permanent, permanent, start_and_shutdown, test_context,
    },
    adapters::common::{
        self, Commands as _, Reply, VoiceInfo, is_placeholder, message_id, short_id,
    },
    model::{
        Attachment, ConnState, ConvId, ConvKind, Conversation, Delivery, ME, Mention, Message,
        MsgKind, Network, Poll, fixtures::receipt,
    },
};

mod handler;
mod names;
mod outgoing;
mod pure;
mod receive;

const UUID: &str = "a8184d6c-0000-4000-8000-000000000001";

fn context() -> (
    AdapterContext,
    mpsc::Receiver<AdapterEvent>,
    tempfile::TempDir,
) {
    test_context("signal", Network::Signal)
}

/// Our own ACI in the test store.
const OWN: &str = "0b5ae0d0-1111-4222-8333-444455556666";
/// A second contact, next to Alice (`UUID`).
const BOB: &str = "c0ffee00-1111-4222-8333-444455556666";
const GROUP_KEY: [u8; 32] = [7u8; 32];

fn uuid(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap()
}

fn aci(s: &str) -> ServiceId {
    ServiceId::Aci(uuid(s).into())
}

fn own() -> Uuid {
    uuid(OWN)
}

/// A manager as `load_manager` returns it after linking. Nothing here opens a connection.
async fn manager(dir: &Path) -> Mgr {
    let mut store = open_store(&dir.join("signal.db")).await.unwrap();
    let phone = phonenumber::parse(None, "+4915112345678").unwrap();
    let registration = serde_json::json!({
        "signal_servers": "Staging",
        "device_name": "schnattr",
        "phone_number": serde_json::to_value(phone).unwrap(),
        "uuid": OWN,
        "pni": BOB,
        "password": "secret",
        "device_id": 2,
        "registration_id": 1,
        "pni_registration_id": 2,
        "profile_key": BASE64_STANDARD.encode([0u8; 32]),
    });
    store
        // From a string, serde reads the profile key as a borrowed `&str`.
        .save_registration_data(&serde_json::from_str(&registration.to_string()).unwrap())
        .await
        .unwrap();
    Manager::load_registered(store).await.unwrap()
}

/// `body` from `sender`, sent at `ts` (milliseconds).
fn content(sender: &str, ts: u64, body: ContentBody) -> Content {
    let at = (SystemTime::UNIX_EPOCH + Duration::from_millis(ts)).into();
    Content::from_body(
        body,
        Metadata {
            sender: aci(sender),
            destination: aci(OWN),
            sender_device: DeviceId::new(1).unwrap(),
            pni_verified: None,
            client_timestamp: at,
            server_timestamp: at,
            needs_receipt: false,
            unidentified_sender: false,
            was_plaintext: false,
            server_guid: None,
        },
    )
}

fn text(body: &str) -> DataMessage {
    DataMessage {
        body: Some(body.into()),
        ..Default::default()
    }
}

fn data(sender: &str, ts: u64, dm: DataMessage) -> Content {
    content(sender, ts, ContentBody::DataMessage(dm))
}

fn group_dm(body: &str) -> DataMessage {
    DataMessage {
        group_v2: Some(GroupContextV2 {
            master_key: Some(GROUP_KEY.to_vec()),
            revision: Some(4),
            ..Default::default()
        }),
        ..text(body)
    }
}

/// A real group-change update: no body, so `is_silent` drops the message itself.
fn group_change() -> DataMessage {
    DataMessage {
        group_v2: Some(GroupContextV2 {
            master_key: Some(GROUP_KEY.to_vec()),
            revision: Some(5),
            group_change: Some(vec![1, 2, 3]),
        }),
        ..Default::default()
    }
}

/// A poll of two options, one choice per voter.
fn poll(question: &str) -> DataMessage {
    DataMessage {
        poll_create: Some(data_message::PollCreate {
            question: Some(question.into()),
            allow_multiple: Some(false),
            options: vec!["Pizza".into(), "Ramen".into()],
        }),
        ..Default::default()
    }
}

/// A vote on the poll that Alice sent at `target`.
fn poll_vote(target: Option<u64>, options: Vec<u32>, count: u32) -> DataMessage {
    DataMessage {
        poll_vote: Some(data_message::PollVote {
            target_author_aci_binary: Some(uuid(UUID).as_bytes().to_vec()),
            target_sent_timestamp: target,
            option_indexes: options,
            vote_count: Some(count),
        }),
        ..Default::default()
    }
}

fn contact(id: &str, name: &str, phone: Option<&str>, profile_key: Vec<u8>) -> Contact {
    Contact {
        uuid: uuid(id),
        phone_number: phone.map(|p| phonenumber::parse(None, p).unwrap()),
        name: name.into(),
        verified: Verified::default(),
        profile_key,
        expire_timer: 0,
        expire_timer_version: 2,
        inbox_position: 0,
        avatar: None,
    }
}

fn group(title: &str, avatar: &str, members: &[&str]) -> Group {
    Group {
        title: title.into(),
        avatar: avatar.into(),
        disappearing_messages_timer: None,
        access_control: None,
        revision: 4,
        members: members
            .iter()
            .map(|m| Member {
                aci: Aci::from(uuid(m)),
                role: Role::Default,
                profile_key: ProfileKey::create([1u8; 32]),
                joined_at_revision: 0,
                label: None,
                label_emoji: None,
            })
            .collect(),
        pending_members: Vec::new(),
        requesting_members: Vec::new(),
        invite_link_password: Vec::new(),
        description: None,
    }
}

async fn save_contact(manager: &Mgr, c: &Contact) {
    manager.store().clone().save_contact(c).await.unwrap();
}

fn message(event: &Event) -> &Message {
    let Event::Message(m) = event else {
        panic!("not a message: {event:?}")
    };
    m
}

fn conversation(event: &Event) -> &Conversation {
    let Event::Conversation(c) = event else {
        panic!("not a conversation: {event:?}")
    };
    c
}

/// `convert` of live content, as the receive loop calls it.
async fn live(manager: &Mgr, ctx: &AdapterContext, names: &Names, c: &Content) -> Vec<Event> {
    let account = Account {
        manager,
        ctx,
        names,
        me: own(),
    };
    convert(account, c, true, None).await
}

/// The network side of sends: records what goes out, or fails like a lost connection.
/// A clone records on its own, and shares `downloads`.
#[derive(Clone)]
struct Wire {
    store: SqliteStore,
    sent: Vec<(String, ContentBody, u64)>,
    fail: bool,
    /// Fail only sends to this recipient.
    fail_to: Option<String>,
    /// Refuse sends to this recipient for good, as Signal does for an unregistered one.
    refuse_to: Option<String>,
    /// Each download waits for one notification, then answers the attachment id as its path.
    downloads: Arc<Notify>,
}

impl Wire {
    async fn new(dir: &Path) -> Self {
        Self {
            store: manager(dir).await.store().clone(),
            sent: Vec::new(),
            fail: false,
            fail_to: None,
            refuse_to: None,
            downloads: Arc::default(),
        }
    }

    fn record(&mut self, to: String, body: ContentBody, ts: u64) -> anyhow::Result<()> {
        if self.fail || self.fail_to.as_ref() == Some(&to) {
            anyhow::bail!("websocket closed");
        }
        if self.refuse_to.as_ref() == Some(&to) {
            return Err(permanent(anyhow::anyhow!("recipient not found")));
        }
        self.sent.push((to, body, ts));
        Ok(())
    }

    /// The only body sent, and its timestamp.
    fn single(&self, to: &str) -> (&ContentBody, u64) {
        let [(recipient, body, ts)] = &self.sent[..] else {
            panic!("{:?}", self.sent)
        };
        assert_eq!(recipient, to);
        (body, *ts)
    }
}

impl Transport for Wire {
    fn contents(&self) -> &SqliteStore {
        &self.store
    }

    fn to_contact(
        &mut self,
        sid: ServiceId,
        body: ContentBody,
        ts: u64,
    ) -> impl Future<Output = anyhow::Result<()>> {
        std::future::ready(self.record(sid.service_id_string(), body, ts))
    }

    fn to_group(
        &mut self,
        key: &[u8; 32],
        body: ContentBody,
        ts: u64,
    ) -> impl Future<Output = anyhow::Result<()>> {
        std::future::ready(self.record(format!("g:{}", hex::encode(key)), body, ts))
    }

    async fn upload(&mut self, path: &Path, voice: bool) -> anyhow::Result<Vec<AttachmentPointer>> {
        let data = tokio::fs::read(path).await?;
        let spec = spec_for(path, data.len(), voice);
        let voice_flag = attachment_pointer::Flags::VoiceMessage as u32;
        Ok(vec![AttachmentPointer {
            content_type: Some(spec.content_type),
            file_name: spec.file_name,
            flags: spec.voice_note.map(|_| voice_flag),
            size: Some(u32::try_from(spec.length).unwrap()),
            ..Default::default()
        }])
    }

    async fn download(&self, _ctx: &AdapterContext, att: &Attachment) -> anyhow::Result<PathBuf> {
        self.downloads.notified().await;
        Ok(PathBuf::from(&att.id))
    }

    fn unlink(&mut self) -> impl Future<Output = anyhow::Result<()>> {
        std::future::ready(Ok(()))
    }
}
