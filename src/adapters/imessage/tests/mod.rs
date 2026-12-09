//! Tests of the iMessage adapter: the pure chat.db helpers, and the adapter against a fixture
//! chat.db. The fixture is a temporary SQLite file with the part of the Apple schema that the
//! adapter reads.

mod commands;
mod convert;
mod import;
mod media;
mod updates;

use std::{path::Path, sync::Arc};

use sqlx::sqlite::{SqliteConnectOptions, SqlitePool};
use tokio::sync::{mpsc, oneshot};

use super::{
    ImessageAdapter, MAX_POLL_FAILURES, State,
    convert::{body_text, delivery, is_tapback, system_text, tapback},
    ids::{apple_to_unix_ms, unix_ms_to_apple},
    media::{add_motion, cache_copy, is_inside, load_attachments, place},
    names::{SharedPhotos, conv_from_chat, handle_records},
    open,
    send::{Payload, Target, can_send, osascript_error, run_limited, script, send, target_of},
    session::{ChatRow, MESSAGE_SELECT, READS_MARKER, is_self_chat},
    updates::{CHANGE_WINDOW, CHANGED_ROWS},
};
use crate::{
    adapter::{
        Adapter as _, AdapterContext, AdapterEvent, Command, Event, SendFile, SendText,
        conversations, is_permanent, messages,
    },
    adapters::{common::Commands as _, contacts::Contacts},
    macos::applescript_string,
    model::{ConnState, ConvKind, Delivery, MsgKind, Network, now_ms},
};

const ALICE: &str = "+4917000000001";
const BOB: &str = "+4917000000002";
const OWN_MAIL: &str = "me@example.org";
const HOUR: i64 = 3_600_000;

/// A temporary chat.db with a writer pool, plus the fake adapter context that reads from it.
struct Fixture {
    dir: tempfile::TempDir,
    path: std::path::PathBuf,
    writer: SqlitePool,
    ctx: AdapterContext,
    rx: mpsc::Receiver<AdapterEvent>,
}

const SCHEMA: &str = "
    CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, guid TEXT NOT NULL, chat_identifier TEXT NOT NULL,
        display_name TEXT, style INTEGER NOT NULL, service_name TEXT, account_login TEXT,
        is_filtered INTEGER);
    CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT NOT NULL);
    CREATE TABLE chat_handle_join (chat_id INTEGER NOT NULL, handle_id INTEGER NOT NULL);
    CREATE TABLE message (ROWID INTEGER PRIMARY KEY, guid TEXT NOT NULL, text TEXT, attributedBody BLOB,
        date INTEGER NOT NULL, is_from_me INTEGER NOT NULL, is_sent INTEGER, handle_id INTEGER,
        cache_has_attachments INTEGER NOT NULL DEFAULT 0, associated_message_type INTEGER,
        associated_message_guid TEXT, associated_message_emoji TEXT, thread_originator_guid TEXT,
        item_type INTEGER NOT NULL DEFAULT 0, group_action_type INTEGER, group_title TEXT, service TEXT,
        date_delivered INTEGER, date_read INTEGER, date_edited INTEGER, date_retracted INTEGER,
        error INTEGER, is_read INTEGER);
    CREATE TABLE chat_message_join (chat_id INTEGER NOT NULL, message_id INTEGER NOT NULL);
    CREATE TABLE chat_recoverable_message_join (chat_id INTEGER, message_id INTEGER,
        delete_date INTEGER, PRIMARY KEY (chat_id, message_id));
    CREATE TABLE attachment (ROWID INTEGER PRIMARY KEY, filename TEXT, mime_type TEXT,
        transfer_name TEXT, total_bytes INTEGER, uti TEXT);
    CREATE TABLE message_attachment_join (message_id INTEGER NOT NULL, attachment_id INTEGER NOT NULL);
";

/// One `message` row as the tests describe it. Dates are unix milliseconds, and 0 means
/// NULL-ish.
#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors chat.db's flag columns"
)]
struct Row {
    rowid: i64,
    guid: &'static str,
    text: Option<&'static str>,
    date_ms: i64,
    from_me: bool,
    is_sent: bool,
    handle_id: Option<i64>,
    has_attachments: bool,
    assoc_type: i64,
    assoc_guid: Option<&'static str>,
    assoc_emoji: Option<&'static str>,
    reply_to: Option<&'static str>,
    item_type: i64,
    group_action_type: i64,
    group_title: Option<&'static str>,
    date_delivered_ms: i64,
    date_read_ms: i64,
    date_edited_ms: i64,
    date_retracted_ms: i64,
    error: i64,
    is_read: bool,
}

impl Row {
    fn incoming(rowid: i64, guid: &'static str, text: &'static str, date_ms: i64) -> Self {
        Self {
            rowid,
            guid,
            text: Some(text),
            date_ms,
            handle_id: Some(1),
            ..Self::default()
        }
    }

    fn outgoing(rowid: i64, guid: &'static str, text: &'static str, date_ms: i64) -> Self {
        Self {
            from_me: true,
            is_sent: true,
            handle_id: None,
            ..Self::incoming(rowid, guid, text, date_ms)
        }
    }
}

/// Unix milliseconds as chat.db stores them. Zero stays zero (an unset column).
fn apple(ms: i64) -> i64 {
    if ms == 0 { 0 } else { unix_ms_to_apple(ms) }
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.db");
        let writer = SqlitePool::connect_with(
            SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true),
        )
        .await
        .unwrap();
        sqlx::raw_sql(SCHEMA).execute(&writer).await.unwrap();
        let (tx, rx) = mpsc::channel(1024);
        let ctx = AdapterContext {
            account: "imessage".into(),
            network: Network::Imessage,
            media_dir: dir.path().join("media"),
            events: tx,
            contacts: Arc::new(Contacts::default()),
            stored_chats: Arc::default(),
        };
        Self {
            dir,
            path,
            writer,
            ctx,
            rx,
        }
    }

    async fn chat(&self, rowid: i64, identifier: &str, display_name: Option<&str>, style: i64) {
        sqlx::query(
            "INSERT INTO chat (ROWID, guid, chat_identifier, display_name, style, service_name, account_login)
             VALUES (?, ?, ?, ?, ?, 'iMessage', ?)",
        )
        .bind(rowid)
        .bind(format!("iMessage;-;{identifier}"))
        .bind(identifier)
        .bind(display_name)
        .bind(style)
        .bind(format!("E:{OWN_MAIL}"))
        .execute(&self.writer)
        .await
        .unwrap();
    }

    async fn handle(&self, rowid: i64, id: &str, chats: &[i64]) {
        sqlx::query("INSERT INTO handle (ROWID, id) VALUES (?, ?)")
            .bind(rowid)
            .bind(id)
            .execute(&self.writer)
            .await
            .unwrap();
        for chat in chats {
            sqlx::query("INSERT INTO chat_handle_join (chat_id, handle_id) VALUES (?, ?)")
                .bind(chat)
                .bind(rowid)
                .execute(&self.writer)
                .await
                .unwrap();
        }
    }

    async fn message(&self, chat: i64, row: Row) {
        sqlx::query(
            "INSERT INTO message (ROWID, guid, text, date, is_from_me, is_sent, handle_id,
                cache_has_attachments, associated_message_type, associated_message_guid,
                associated_message_emoji, thread_originator_guid, item_type, group_action_type,
                group_title, date_delivered, date_read, date_edited, date_retracted, error, is_read)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(row.rowid)
        .bind(row.guid)
        .bind(row.text)
        .bind(apple(row.date_ms))
        .bind(i64::from(row.from_me))
        .bind(i64::from(row.is_sent))
        .bind(row.handle_id)
        .bind(i64::from(row.has_attachments))
        .bind(row.assoc_type)
        .bind(row.assoc_guid)
        .bind(row.assoc_emoji)
        .bind(row.reply_to)
        .bind(row.item_type)
        .bind(row.group_action_type)
        .bind(row.group_title)
        .bind(apple(row.date_delivered_ms))
        .bind(apple(row.date_read_ms))
        .bind(apple(row.date_edited_ms))
        .bind(apple(row.date_retracted_ms))
        .bind(row.error)
        .bind(i64::from(row.is_read))
        .execute(&self.writer)
        .await
        .unwrap();
        sqlx::query("INSERT INTO chat_message_join (chat_id, message_id) VALUES (?, ?)")
            .bind(chat)
            .bind(row.rowid)
            .execute(&self.writer)
            .await
            .unwrap();
    }

    async fn attachment(
        &self,
        message: i64,
        rowid: i64,
        filename: Option<&str>,
        mime: Option<&str>,
    ) {
        sqlx::query(
            "INSERT INTO attachment (ROWID, filename, mime_type, transfer_name, total_bytes, uti)
             VALUES (?, ?, ?, 'photo.heic', 2048, 'public.heic')",
        )
        .bind(rowid)
        .bind(filename)
        .bind(mime)
        .execute(&self.writer)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO message_attachment_join (message_id, attachment_id) VALUES (?, ?)",
        )
        .bind(message)
        .bind(rowid)
        .execute(&self.writer)
        .await
        .unwrap();
    }

    async fn update(&self, sql: &str, rowid: i64) {
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(rowid)
            .execute(&self.writer)
            .await
            .unwrap();
    }

    /// Alice's DM (chat 1), the group with Alice and Bob (chat 2), the note-to-self thread
    /// (chat 3) and an empty chat (chat 4). Every chat except the empty chat has a message.
    async fn seed(&self, now: i64) {
        self.chat(1, ALICE, None, 45).await;
        self.chat(2, "chat123", Some("Team"), 43).await;
        self.chat(3, OWN_MAIL, None, 45).await;
        self.chat(4, BOB, None, 45).await;
        self.handle(1, ALICE, &[1, 2]).await;
        self.handle(2, BOB, &[2]).await;
        self.message(1, Row::incoming(1, "M1", "hi", now - 3 * HOUR))
            .await;
        self.message(3, Row::outgoing(2, "SELF", "note", now - HOUR))
            .await;
    }

    /// The adapter's state after `load` and `import`, with the start-up events drained.
    async fn imported(&mut self) -> State {
        let pool = open(&self.path).await.unwrap();
        let mut state = State::load(self.ctx.clone(), pool, SharedPhotos::default())
            .await
            .unwrap();
        state.import().await.unwrap();
        self.drain();
        state
    }

    fn drain(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        while let Ok(e) = self.rx.try_recv() {
            out.push(e.event);
        }
        out
    }
}

fn read_markers(events: &[Event]) -> Vec<(String, i64)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Read { conv, upto_ts } => Some((conv.remote.clone(), *upto_ts)),
            _ => None,
        })
        .collect()
}

fn chat_row(identifier: &str, style: i64, service: Option<&str>, last_date: i64) -> ChatRow {
    ChatRow {
        rowid: 1,
        guid: format!("iMessage;-;{identifier}"),
        identifier: identifier.to_owned(),
        display_name: None,
        style,
        service: service.map(str::to_owned),
        participants: Vec::new(),
        last_date,
    }
}
