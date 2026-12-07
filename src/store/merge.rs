//! Merging one conversation into another: a chat that the network re-keyed joins the chat
//! under its new key. On `WhatsApp`, this is the LID chat of a contact once its phone number is
//! known.

use anyhow::Result;
use sqlx::{Row as _, Sqlite, Transaction};

use super::{
    Store,
    conversations::forget,
    messages::{parse_message, write_message},
};
use crate::model::{ConvId, Message, MsgKind};

impl Store {
    /// Move everything of `from` into `into`, all or nothing. The row moves with pin, mute and
    /// activity kept from either, and the messages move with their ids re-keyed. The further
    /// read marker, the newer draft and the queued sends move too. Afterwards, `from` is gone.
    /// A message that `into` already holds stays one row: `merge(new, old)` joins the two as in
    /// `store_message`, and [`moved_is_new`] chooses the roles. Delete markers hold: nothing up
    /// to the marker of either chat moves. A deleted `into` comes back only with something newer
    /// than its marker. Else the store forgets `from`, and `into` stays deleted. `into` keeps
    /// the later marker. If `from` is not stored, returns `false`, and its marker still goes to
    /// `into`.
    pub(crate) async fn merge_conversation(
        &self,
        from: &ConvId,
        into: &ConvId,
        merge: impl Fn(Message, Message) -> Message,
    ) -> Result<bool> {
        // Most merges name a chat that the store never held (`WhatsApp` reports every pair
        // that it learns). A read answers those without the write lock.
        if !self.conversation_exists(from).await? {
            self.carry_delete_marker(from, into).await?;
            return Ok(false);
        }
        let rekey = Rekey::new(from, into);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let upto = delete_marker(&mut tx, &rekey).await?;
        if stays_deleted(&mut tx, &rekey, upto).await? {
            sqlx::query(CARRY_DELETE_MARKER)
                .bind(from.to_string())
                .bind(into.to_string())
                .execute(&mut *tx)
                .await?;
            forget(&mut tx, &from.to_string()).await?;
            tx.commit().await?;
            return Ok(true);
        }
        if !merge_row(&mut tx, &rekey).await? {
            return Ok(false);
        }
        move_messages(&mut tx, &rekey, upto, merge).await?;
        move_rest(&mut tx, &rekey).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// A deleted `from` that is not stored again hands its delete marker to `into`. A re-import
    /// under the new key then stays out, as it did under the old one.
    async fn carry_delete_marker(&self, from: &ConvId, into: &ConvId) -> Result<()> {
        let marker: Option<i64> =
            sqlx::query_scalar("SELECT upto_ts FROM deleted_chats WHERE conv = ?")
                .bind(from.to_string())
                .fetch_optional(&self.pool)
                .await?;
        if marker.is_some() {
            sqlx::query(CARRY_DELETE_MARKER)
                .bind(from.to_string())
                .bind(into.to_string())
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    /// The network re-keyed a blocked chat. The block moves to `into`, and the store forgets
    /// `into` like any blocked chat. `from` is no longer blocked (nothing reaches it any more).
    pub(crate) async fn move_block(&self, from: &ConvId, into: &ConvId) -> Result<()> {
        let (from, into) = (from.to_string(), into.to_string());
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT OR IGNORE INTO blocked (conv, blocked_at)
             VALUES (?2, COALESCE((SELECT blocked_at FROM blocked WHERE conv = ?1), ?3))",
        )
        .bind(&from)
        .bind(&into)
        .bind(crate::model::now_ms())
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM blocked WHERE conv = ?")
            .bind(&from)
            .execute(&mut *tx)
            .await?;
        forget(&mut tx, &into).await?;
        forget(&mut tx, &from).await?;
        tx.commit().await?;
        Ok(())
    }
}

/// `into` takes the delete marker of `from` where it is the later one. What the user deleted
/// under the old key then stays deleted under the new one.
const CARRY_DELETE_MARKER: &str = "INSERT INTO deleted_chats (conv, upto_ts)
     SELECT ?2, upto_ts FROM deleted_chats WHERE conv = ?1
     ON CONFLICT(conv) DO UPDATE SET upto_ts = MAX(deleted_chats.upto_ts, excluded.upto_ts)";

/// The later delete marker of the two chats: no message up to it moves.
async fn delete_marker(tx: &mut Transaction<'_, Sqlite>, rekey: &Rekey<'_>) -> Result<Option<i64>> {
    Ok(
        sqlx::query_scalar("SELECT MAX(upto_ts) FROM deleted_chats WHERE conv IN (?1, ?2)")
            .bind(rekey.from.to_string())
            .bind(rekey.into.to_string())
            .fetch_one(&mut **tx)
            .await?,
    )
}

/// Whether `into` is a deleted chat that is not stored again, and `from` brings nothing newer.
async fn stays_deleted(
    tx: &mut Transaction<'_, Sqlite>,
    rekey: &Rekey<'_>,
    upto: Option<i64>,
) -> Result<bool> {
    let Some(upto) = upto else {
        return Ok(false);
    };
    let row: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM deleted_chats WHERE conv = ?2
           AND NOT EXISTS (SELECT 1 FROM conversations WHERE id = ?2)
           AND NOT EXISTS (SELECT 1 FROM messages WHERE conv = ?1 AND ts > ?3)",
    )
    .bind(rekey.from.to_string())
    .bind(rekey.into.to_string())
    .bind(upto)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.is_some())
}

/// The old and new conversation ids, and what they mean for ids derived from them.
struct Rekey<'a> {
    from: &'a ConvId,
    into: &'a ConvId,
    /// `<from>:` and `<into>:`, the prefixes of message and attachment ids.
    old_prefix: String,
    new_prefix: String,
}

impl<'a> Rekey<'a> {
    fn new(from: &'a ConvId, into: &'a ConvId) -> Self {
        Self {
            from,
            into,
            old_prefix: format!("{from}:"),
            new_prefix: format!("{into}:"),
        }
    }

    /// A message or attachment id under `from`, moved under `into`. Any other id stays.
    fn id(&self, id: &mut String) {
        if let Some(rest) = id.strip_prefix(&self.old_prefix) {
            *id = format!("{}{rest}", self.new_prefix);
        }
    }

    /// In a direct chat, the id of the peer is the remote of the chat, so it changes with it.
    fn sender(&self, sender_id: &mut String) {
        if *sender_id == self.from.remote {
            sender_id.clone_from(&self.into.remote);
        }
    }

    fn message(&self, m: &mut Message) {
        self.id(&mut m.id);
        m.conv = self.into.clone();
        if let Some(reply_to) = &mut m.reply_to {
            self.id(reply_to);
        }
        for att in &mut m.attachments {
            self.id(&mut att.id);
        }
        self.sender(&mut m.sender_id);
        for r in &mut m.reactions {
            self.sender(&mut r.sender_id);
        }
    }
}

/// The row of `into`: the row of `from` where `into` has none, else the two rows with pin,
/// mute, activity and picture joined. If `from` has no row, returns `false`.
async fn merge_row(tx: &mut Transaction<'_, Sqlite>, rekey: &Rekey<'_>) -> Result<bool> {
    let r = sqlx::query(
        "INSERT INTO conversations (id, account, network, kind, title, participants, last_activity, muted, can_send, participants_count, avatar, pinned)
         SELECT ?2, account, network, kind, title, participants, last_activity, muted, can_send, participants_count, avatar, pinned
           FROM conversations WHERE id = ?1
         ON CONFLICT(id) DO UPDATE SET
           last_activity = MAX(conversations.last_activity, excluded.last_activity),
           muted = MAX(conversations.muted, excluded.muted),
           pinned = MAX(conversations.pinned, excluded.pinned),
           avatar = COALESCE(conversations.avatar, excluded.avatar)",
    )
    .bind(rekey.from.to_string())
    .bind(rekey.into.to_string())
    .execute(&mut **tx)
    .await?;
    Ok(r.rows_affected() > 0)
}

/// Re-key every message of `from` newer than `upto` into `into`, and drop the others. A message
/// that `into` already holds stays a single row. A row that does not parse stays (`readable`).
async fn move_messages(
    tx: &mut Transaction<'_, Sqlite>,
    rekey: &Rekey<'_>,
    upto: Option<i64>,
    merge: impl Fn(Message, Message) -> Message,
) -> Result<()> {
    if let Some(upto) = upto {
        sqlx::query("DELETE FROM messages WHERE conv = ? AND ts <= ?")
            .bind(rekey.from.to_string())
            .bind(upto)
            .execute(&mut **tx)
            .await?;
    }
    let rows = sqlx::query("SELECT seq, data FROM messages WHERE conv = ?")
        .bind(rekey.from.to_string())
        .fetch_all(&mut **tx)
        .await?;
    for row in &rows {
        let seq: i64 = row.get("seq");
        let Some(mut m) = readable(row, rekey.from) else {
            continue;
        };
        let old_id = m.id.clone();
        rekey.message(&mut m);
        let stored = if m.id == old_id {
            None
        } else {
            sqlx::query("SELECT data FROM messages WHERE id = ?")
                .bind(&m.id)
                .fetch_optional(&mut **tx)
                .await?
        };
        if let Some(stored) = stored {
            let Some(stored) = readable(&stored, rekey.into) else {
                continue;
            };
            let kept = if moved_is_new(&m, &stored) {
                merge(m, stored)
            } else {
                merge(stored, m)
            };
            write_message(&mut **tx, &kept).await?;
            sqlx::query("DELETE FROM messages WHERE seq = ?")
                .bind(seq)
                .execute(&mut **tx)
                .await?;
        } else {
            sqlx::query("UPDATE messages SET id = ?, conv = ?, data = ? WHERE seq = ?")
                .bind(&m.id)
                .bind(m.conv.to_string())
                .bind(serde_json::to_string(&m)?)
                .bind(seq)
                .execute(&mut **tx)
                .await?;
        }
    }
    Ok(())
}

/// The message of a row, or `None` with a log line. A row of a newer shape stays as it is,
/// and its partner stays under `from`: a re-key of the id and conv columns without the data
/// would leave the two out of step, and a merge with it would drop the data that it holds.
fn readable(row: &sqlx::sqlite::SqliteRow, conv: &ConvId) -> Option<Message> {
    parse_message(row)
        .inspect_err(|e| {
            tracing::warn!(
                "a stored message of {} does not parse, the merge leaves it: {e:#}",
                conv.redacted()
            );
        })
        .ok()
}

/// Whether the moved copy of a message stored under both keys plays "new" in `merge(new, old)`.
/// A tombstone on either side wins, then the later edit. Otherwise the copy under the new key
/// wins, because that is what the network sends now.
fn moved_is_new(moved: &Message, stored: &Message) -> bool {
    let (moved_gone, stored_gone) = (
        moved.kind == MsgKind::Deleted,
        stored.kind == MsgKind::Deleted,
    );
    if moved_gone != stored_gone {
        return moved_gone;
    }
    moved.edited_at > stored.edited_at
}

/// The read marker (the further read, the further owed range, and the receipts that either side
/// still owes, so the merge drops no owed receipt), the draft (the newer one) and the delete
/// marker (the later one) move to `into`. The queued sends move too, with their replies
/// re-keyed. The rows of `from` go. The delete marker of `from` stays too, so a late event under
/// the old key stays out.
async fn move_rest(tx: &mut Transaction<'_, Sqlite>, rekey: &Rekey<'_>) -> Result<()> {
    for sql in [
        CARRY_DELETE_MARKER,
        "INSERT INTO read_markers (conv, upto_ts, receipted_upto, owed_upto, receipt_attempts)
         SELECT ?2, upto_ts, receipted_upto, owed_upto, receipt_attempts FROM read_markers WHERE conv = ?1
         ON CONFLICT(conv) DO UPDATE SET
           upto_ts = MAX(read_markers.upto_ts, excluded.upto_ts),
           receipted_upto = CASE
             WHEN read_markers.receipted_upto < read_markers.owed_upto
              AND excluded.receipted_upto < excluded.owed_upto
               THEN MIN(read_markers.receipted_upto, excluded.receipted_upto)
             WHEN read_markers.receipted_upto < read_markers.owed_upto
               THEN read_markers.receipted_upto
             WHEN excluded.receipted_upto < excluded.owed_upto THEN excluded.receipted_upto
             ELSE MAX(read_markers.receipted_upto, excluded.receipted_upto) END,
           owed_upto = MAX(read_markers.owed_upto, excluded.owed_upto)",
        "INSERT INTO drafts (conv, body, reply_to, updated_at)
         SELECT ?2, body, reply_to, updated_at FROM drafts WHERE conv = ?1
         ON CONFLICT(conv) DO UPDATE SET
           body = excluded.body, reply_to = excluded.reply_to, updated_at = excluded.updated_at
         WHERE excluded.updated_at > drafts.updated_at",
        "UPDATE outbox SET conv = ?2 WHERE conv = ?1",
        "UPDATE drafts SET reply_to = ?4 || substr(reply_to, length(?3) + 1)
         WHERE conv = ?2 AND substr(reply_to, 1, length(?3)) = ?3",
        "UPDATE outbox SET reply_to = ?4 || substr(reply_to, length(?3) + 1)
         WHERE conv = ?2 AND substr(reply_to, 1, length(?3)) = ?3",
        "DELETE FROM read_markers WHERE conv = ?1",
        "DELETE FROM drafts WHERE conv = ?1",
        "DELETE FROM conversations WHERE id = ?1",
    ] {
        sqlx::query(sql)
            .bind(rekey.from.to_string())
            .bind(rekey.into.to_string())
            .bind(&rekey.old_prefix)
            .bind(&rekey.new_prefix)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
