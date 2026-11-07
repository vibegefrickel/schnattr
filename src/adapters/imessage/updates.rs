//! The poll of chat.db every two seconds: new or deleted chats, new rows, reads on the phone and
//! delivery changes on recent outgoing rows. chat.db has no change notifications.

use std::collections::HashSet;

use anyhow::Result;
use sqlx::Row;

use super::{
    State,
    ids::{apple_to_unix_ms, conv_id, unix_ms_to_apple},
    import::index_chats,
    names::conv_from_chat,
    session::{
        MESSAGE_SELECT, chats_marker, delivery_final, delivery_tuple, load_chats, oldest_unread,
        read_marks, reads_marker,
    },
};
use crate::{adapter::Event, model::now_ms};

impl State {
    pub(super) async fn poll(&mut self) -> Result<()> {
        self.refresh_chats().await?;
        self.new_rows().await?;
        self.changed_rows().await?;
        self.reads().await?;
        self.deliveries().await
    }

    /// Rows edited or unsent in place since the last poll. `ROWID` does not move for those.
    async fn changed_rows(&mut self) -> Result<()> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{MESSAGE_SELECT} WHERE m.date_edited > ? OR m.date_retracted > ? ORDER BY m.ROWID"
        )))
        .bind(self.last_change)
        .bind(self.last_change)
        .fetch_all(&self.pool)
        .await?;
        for r in &rows {
            let edited = r.get::<Option<i64>, _>("date_edited").unwrap_or(0);
            let retracted = r.get::<Option<i64>, _>("date_retracted").unwrap_or(0);
            self.last_change = self.last_change.max(edited).max(retracted);
            self.emit_row(r).await?;
        }
        Ok(())
    }

    /// New chats appear with their first message, deleted chats lose all live messages, and
    /// Messages files chats under unknown senders or junk and back (`is_filtered`). The marker
    /// skips the scan while none of that happened. A chat that the adapter lists from now on
    /// brings the messages that it already had.
    async fn refresh_chats(&mut self) -> Result<()> {
        let marker = chats_marker(&self.pool).await?;
        if marker == self.chats_marker {
            return Ok(());
        }
        self.chats_marker = marker;
        let now_live: HashSet<i64> = sqlx::query_scalar::<_, i64>(
            "SELECT DISTINCT j.chat_id FROM chat_message_join j JOIN chat c ON c.ROWID = j.chat_id
             WHERE COALESCE(c.is_filtered, 0) = 0",
        )
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .collect();
        if now_live == self.live_ids {
            return Ok(());
        }
        let old_chats = std::mem::take(&mut self.chats);
        self.chats = load_chats(&self.pool).await?;
        self.chat_by_rowid = index_chats(&self.chats);
        for c in &self.chats {
            if !self.live_ids.contains(&c.rowid) {
                self.ctx
                    .emit(Event::Conversation(conv_from_chat(
                        &self.ctx,
                        c,
                        &self.photos,
                    )))
                    .await;
                self.emit_existing(c.rowid).await?;
            }
        }
        for gone in old_chats.iter().filter(|c| !now_live.contains(&c.rowid)) {
            // Another chat row can still serve the same identifier (SMS vs iMessage).
            if !self.chats.iter().any(|c| c.identifier == gone.identifier) {
                self.ctx
                    .emit(Event::ConversationRemoved {
                        conv: conv_id(&self.ctx, gone),
                    })
                    .await;
            }
        }
        self.live_ids = now_live;
        Ok(())
    }

    /// The rows that a chat which the adapter lists from now on already has (a chat that
    /// Messages took out of unknown senders or junk). The first row of a brand-new chat is past
    /// the cursor and comes with the new rows.
    async fn emit_existing(&self, chat_id: i64) -> Result<()> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{MESSAGE_SELECT} WHERE m.ROWID <= ? AND m.ROWID IN
                (SELECT message_id FROM chat_message_join WHERE chat_id = ?) ORDER BY m.ROWID"
        )))
        .bind(self.last_rowid)
        .bind(chat_id)
        .fetch_all(&self.pool)
        .await?;
        for r in &rows {
            self.emit_row(r).await?;
        }
        Ok(())
    }

    async fn new_rows(&mut self) -> Result<()> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{MESSAGE_SELECT} WHERE m.ROWID > ? ORDER BY m.ROWID"
        )))
        .bind(self.last_rowid)
        .fetch_all(&self.pool)
        .await?;
        for r in &rows {
            let rowid: i64 = r.get("rowid");
            self.last_rowid = self.last_rowid.max(rowid);
            if r.get::<i64, _>("is_from_me") == 1 {
                self.watched.insert(rowid, delivery_tuple(r));
            }
            self.emit_row(r).await?;
        }
        Ok(())
    }

    /// Incoming rows read on the phone or in Messages.app since the last poll. The marker skips
    /// the grouped query while no incoming row became read.
    async fn reads(&mut self) -> Result<()> {
        let marker = reads_marker(&self.pool).await?;
        if marker == self.reads_marker {
            return Ok(());
        }
        self.reads_marker = marker;
        // The next floor comes first: a row that becomes read after this query is still
        // unread here, so the next poll reaches it.
        let next_floor = self.next_read_floor().await?;
        for (chat_id, date) in read_marks(&self.pool, self.read_floor).await? {
            self.note_read(chat_id, date).await;
        }
        self.read_floor = next_floor;
        Ok(())
    }

    /// Where the next read poll starts: the oldest unread row of a listed chat. Late rows can
    /// carry an older date, so the floor stays at least seven days back.
    pub(super) async fn next_read_floor(&self) -> Result<i64> {
        let week = unix_ms_to_apple(now_ms() - 7 * 86_400_000);
        oldest_unread(&self.pool, week).await
    }

    /// Report a chat read up to `date` (Apple epoch) unless we already reported that far.
    pub(super) async fn note_read(&mut self, chat_id: i64, date: i64) {
        if self
            .read_marks
            .get(&chat_id)
            .is_some_and(|prev| *prev >= date)
        {
            return;
        }
        self.read_marks.insert(chat_id, date);
        if let Some(i) = self.chat_by_rowid.get(&chat_id) {
            self.ctx
                .emit(Event::Read {
                    conv: conv_id(&self.ctx, &self.chats[*i]),
                    upto_ts: apple_to_unix_ms(date),
                })
                .await;
        }
    }

    /// Delivery/read updates on recent outgoing rows.
    async fn deliveries(&mut self) -> Result<()> {
        if self.watched.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = self.watched.keys().map(ToString::to_string).collect();
        let q = format!("{MESSAGE_SELECT} WHERE m.ROWID IN ({})", ids.join(","));
        for r in sqlx::query(sqlx::AssertSqlSafe(q))
            .fetch_all(&self.pool)
            .await?
        {
            let rowid: i64 = r.get("rowid");
            let now = delivery_tuple(&r);
            if self.watched.get(&rowid) != Some(&now) {
                self.watched.insert(rowid, now);
                self.emit_row(&r).await?;
            }
            if delivery_final(&now) {
                self.watched.remove(&rowid);
            }
        }
        let cutoff = unix_ms_to_apple(now_ms() - 3_600_000);
        self.watched.retain(|_, s| s.0 > cutoff);
        Ok(())
    }
}
