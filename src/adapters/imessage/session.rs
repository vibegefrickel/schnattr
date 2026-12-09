//! The data source: chat.db opened read-only (never immutable, because immutable hides the
//! WAL), chat rows and the shared message query.

use std::{collections::HashMap, path::Path};

use anyhow::{Context as _, Result};
use sqlx::{
    Row,
    sqlite::{SqliteConnectOptions, SqlitePool, SqliteRow},
};

pub(super) struct ChatRow {
    pub(super) rowid: i64,
    pub(super) guid: String,
    pub(super) identifier: String,
    pub(super) display_name: Option<String>,
    pub(super) style: i64,
    pub(super) service: Option<String>,
    pub(super) participants: Vec<String>,
    pub(super) last_date: i64,
}

/// What we watch on an outgoing row: (date, `date_delivered`, `date_read`, error).
pub(super) type DeliveryState = (i64, i64, i64, i64);

pub(super) fn delivery_tuple(r: &SqliteRow) -> DeliveryState {
    (
        r.get::<i64, _>("date"),
        r.get::<Option<i64>, _>("date_delivered").unwrap_or(0),
        r.get::<Option<i64>, _>("date_read").unwrap_or(0),
        r.get::<Option<i64>, _>("error").unwrap_or(0),
    )
}

/// After a row is read or fails, nothing more can happen to it.
pub(super) const fn delivery_final(s: &DeliveryState) -> bool {
    s.2 > 0 || s.3 != 0
}

pub(crate) async fn open(path: &Path) -> Result<SqlitePool> {
    // Read-only, never immutable: immutable ignores chat.db-wal, and the newest rows live there.
    let opts = SqliteConnectOptions::new().filename(path).read_only(true);
    SqlitePool::connect_with(opts).await.with_context(|| {
        format!(
            "open {} (Full Disk Access granted to the terminal app?)",
            path.display()
        )
    })
}

/// Chats with messages that Messages.app lists. Chats under unknown senders or junk
/// (`is_filtered`, the sender filter of Messages) are not in the list. The chat with ourselves
/// is not in it either, because note to self is out of scope.
pub(super) async fn load_chats(pool: &SqlitePool) -> Result<Vec<ChatRow>> {
    let rows = sqlx::query(
        "SELECT c.ROWID AS rowid, c.guid, c.chat_identifier, c.display_name, c.style, c.service_name,
                c.account_login,
                (SELECT MAX(m.date) FROM chat_message_join j JOIN message m ON m.ROWID = j.message_id
                  WHERE j.chat_id = c.ROWID) AS last_date,
                (SELECT GROUP_CONCAT(h.id, '\u{1f}') FROM chat_handle_join j JOIN handle h ON h.ROWID = j.handle_id
                  WHERE j.chat_id = c.ROWID) AS participants
         FROM chat c
         WHERE COALESCE(c.is_filtered, 0) = 0
           AND EXISTS (SELECT 1 FROM chat_message_join j WHERE j.chat_id = c.ROWID)",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .filter(|r| {
            !is_self_chat(
                r.get::<String, _>("chat_identifier").as_str(),
                r.get::<Option<String>, _>("account_login").as_deref(),
            )
        })
        .map(|r| ChatRow {
            rowid: r.get("rowid"),
            guid: r.get("guid"),
            identifier: r.get("chat_identifier"),
            display_name: r
                .get::<Option<String>, _>("display_name")
                .filter(|s| !s.is_empty()),
            style: r.get("style"),
            service: r.get("service_name"),
            participants: r
                .get::<Option<String>, _>("participants")
                .map_or_default(|s| s.split('\u{1f}').map(str::to_owned).collect()),
            last_date: r.get::<Option<i64>, _>("last_date").unwrap_or(0),
        })
        .collect())
}

/// Chat rows that no user action removed, by rowid, with their identifier. Messages also drops
/// old messages itself ("Keep Messages" for 30 days or 1 year), so a chat without messages can
/// still hold the only copy of its history in our store. A user delete moves the messages into
/// Recently Deleted (`chat_recoverable_message_join`) or drops the chat row, and a junk report
/// sets `is_filtered`.
pub(super) async fn kept_chats(pool: &SqlitePool) -> Result<HashMap<i64, String>> {
    let rows = sqlx::query(
        "SELECT c.ROWID AS rowid, c.chat_identifier, c.account_login FROM chat c
         WHERE COALESCE(c.is_filtered, 0) = 0
           AND NOT EXISTS (SELECT 1 FROM chat_recoverable_message_join r WHERE r.chat_id = c.ROWID)",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            let id: String = r.get("chat_identifier");
            let login: Option<String> = r.get("account_login");
            (!is_self_chat(&id, login.as_deref())).then(|| (r.get("rowid"), id))
        })
        .collect())
}

/// `account_login` is the own handle with a service prefix (`E:mail`, `P:+49…`). A chat whose
/// identifier is that handle is the note-to-self thread of Messages.
pub(super) fn is_self_chat(identifier: &str, account_login: Option<&str>) -> bool {
    account_login
        .and_then(|l| l.split_once(':'))
        .is_some_and(|(_, own)| own.eq_ignore_ascii_case(identifier))
}

/// Two aggregates that are cheap enough for every poll. While they stay equal, the full query
/// that they guard returns what it did last time.
pub(super) type Marker = (i64, i64);

/// The rows in `chat_message_join` and the sum of their chat ids (one covering index scan,
/// `chat_message_join_idx_chat_id`). The sum also adds a checksum of the `is_filtered` flags
/// of the chats (`chat_idx_is_filtered`). When a deleted chat and a new message elsewhere both
/// happen between two polls, the sum tells them apart. The checksum notices a move of a chat by
/// Messages under unknown senders or junk, or back, without a new message.
pub(super) async fn chats_marker(pool: &SqlitePool) -> Result<Marker> {
    let r = sqlx::query(
        "SELECT (SELECT COUNT(*) FROM chat_message_join) AS n,
                (SELECT COALESCE(SUM(chat_id), 0) FROM chat_message_join)
                + (SELECT COALESCE(SUM(ROWID * COALESCE(is_filtered, 0)), 0) * 1000003 FROM chat) AS s",
    )
    .fetch_one(pool)
    .await?;
    Ok((r.get("n"), r.get("s")))
}

/// The query of `reads_marker`. The index `message_idx_is_read (is_read, is_from_me,
/// is_finished)` covers it, because each index entry holds the `ROWID`. A filter on the read rows
/// instead reads every read incoming row, and a `date_read` sends each of them to the table.
pub(super) const READS_MARKER: &str =
    "SELECT COUNT(*) AS n, COALESCE(SUM(ROWID), 0) AS s FROM message
     WHERE is_read = 0 AND is_from_me = 0";

/// The unread incoming rows: their count and the sum of their ids. A row that becomes read
/// leaves the set, and new rows have higher ids, so each change moves the sum.
pub(super) async fn reads_marker(pool: &SqlitePool) -> Result<Marker> {
    let r = sqlx::query(READS_MARKER).fetch_one(pool).await?;
    Ok((r.get("n"), r.get("s")))
}

/// A date immediately before the oldest unread incoming row of a listed chat. If `fallback` is
/// earlier, the result is `fallback`. A row that becomes read later is newer, so the next read
/// poll can start there. The adapter does not list chats that Messages files under unknown
/// senders or junk, so their rows do not count.
pub(super) async fn oldest_unread(pool: &SqlitePool, fallback: i64) -> Result<i64> {
    let oldest: Option<i64> = sqlx::query_scalar(
        "SELECT MIN(m.date) FROM message m
         JOIN chat_message_join j ON j.message_id = m.ROWID
         JOIN chat c ON c.ROWID = j.chat_id
         WHERE m.is_read = 0 AND m.is_from_me = 0 AND COALESCE(c.is_filtered, 0) = 0",
    )
    .fetch_one(pool)
    .await?;
    Ok(oldest.map_or(fallback, |date| fallback.min(date - 1)))
}

/// Newest read incoming message per chat, as (chat rowid, Apple date), for rows after `since`.
pub(super) async fn read_marks(pool: &SqlitePool, since_apple: i64) -> Result<Vec<(i64, i64)>> {
    let rows = sqlx::query(
        "SELECT j.chat_id AS chat_id, MAX(m.date) AS d FROM message m
         JOIN chat_message_join j ON j.message_id = m.ROWID
         WHERE m.is_from_me = 0 AND m.is_read = 1 AND m.date > ? GROUP BY j.chat_id",
    )
    .bind(since_apple)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|r| (r.get("chat_id"), r.get("d")))
        .collect())
}

pub(super) const MESSAGE_SELECT: &str = "SELECT m.ROWID AS rowid, m.guid, m.text, m.attributedBody AS body, m.date, m.is_from_me,
        m.is_sent, h.id AS handle, m.cache_has_attachments AS has_att, m.associated_message_type AS assoc_type,
        m.associated_message_guid AS assoc_guid, m.associated_message_emoji AS assoc_emoji,
        m.thread_originator_guid AS reply_to, m.item_type, m.group_action_type, m.group_title, m.service,
        m.date_delivered, m.date_read, m.date_edited, m.date_retracted, m.error, m.is_read,
        (SELECT chat_id FROM chat_message_join j WHERE j.message_id = m.ROWID LIMIT 1) AS chat_id
     FROM message m LEFT JOIN handle h ON h.ROWID = m.handle_id";
