//! The poll of chat.db every two seconds: new or deleted chats, new rows, reads on the phone and
//! delivery changes on recent outgoing rows. chat.db has no change notifications.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use sqlx::Row;

use super::{
    State,
    ids::{apple_to_unix_ms, conv_id, unix_ms_to_apple},
    import::index_chats,
    names::conv_from_chat,
    session::{
        ChatRow, MESSAGE_SELECT, chats_marker, delivery_final, delivery_tuple, kept_chats,
        load_chats, oldest_unread, read_marks, reads_marker,
    },
};
use crate::{adapter::Event, model::now_ms};

/// How long before the newest seen change a changed row can be sent, in Apple nanoseconds.
/// iMessage allows an edit for 15 minutes after the send and an unsend for 2 minutes, plus one
/// minute for clocks that differ. chat.db has no known index on `date_edited` or `date_retracted`, so
/// the bound on `date` lets SQLite read a date range instead of the whole `message` table.
pub(super) const CHANGE_WINDOW: i64 = 16 * 60 * 1_000_000_000;

/// The filter of `changed_rows`: a send date inside `CHANGE_WINDOW`, then an edit or an unsend
/// inside `CHANGE_WINDOW` before the newest seen change. The order by `date` makes the date
/// index the cheap plan. In `ROWID` order, SQLite scans the table to save the sort.
pub(super) const CHANGED_ROWS: &str = "WHERE m.date > ?1
       AND (m.date_edited > ?2 OR m.date_retracted > ?2) ORDER BY m.date, m.ROWID";

/// The same filter without the date window. It reads the whole `message` table.
const ALL_CHANGED_ROWS: &str = "WHERE m.date_edited > ?2 OR m.date_retracted > ?2 ORDER BY m.ROWID";

/// How often `changed_rows` runs without the date window. Nobody measured on a real chat.db
/// that `date_edited` and `date_retracted` stay inside `CHANGE_WINDOW` after `date`. If Messages
/// writes the arrival time there, this pass still brings a late edit, at most this much later.
pub(super) const FULL_CHANGE_PASS: std::time::Duration = std::time::Duration::from_mins(15);

/// How far before the newest seen change the full pass looks, in Apple nanoseconds. After a
/// sleep of the Mac, Messages can sync an edit after a newer one, more than `CHANGE_WINDOW` apart.
pub(super) const FULL_PASS_REACH: i64 = 24 * 60 * 60 * 1_000_000_000;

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
        let now = std::time::Instant::now();
        let full = now >= self.full_change_pass_at;
        let filter = if full { ALL_CHANGED_ROWS } else { CHANGED_ROWS };
        // Messages can sync an older change after a newer one, so the changes inside the window
        // come again, and `changes_sent` skips the ones that went out already.
        let floor = self.last_change.saturating_sub(CHANGE_WINDOW);
        let change_floor = if full {
            self.last_change.saturating_sub(FULL_PASS_REACH)
        } else {
            floor
        };
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!("{MESSAGE_SELECT} {filter}")))
            .bind(floor)
            .bind(change_floor)
            .fetch_all(&self.pool)
            .await?;
        // The rows come in send order, not in change order, so the cursor moves only after all of
        // them went out. After a failed emit, the next poll sends them again.
        let mut newest = self.last_change;
        for r in &rows {
            let rowid: i64 = r.get("rowid");
            let edited = r.get::<Option<i64>, _>("date_edited").unwrap_or(0);
            let retracted = r.get::<Option<i64>, _>("date_retracted").unwrap_or(0);
            let change = edited.max(retracted);
            if self
                .changes_sent
                .get(&rowid)
                .is_some_and(|sent| *sent >= change)
            {
                continue;
            }
            self.emit_row(r).await?;
            self.changes_sent.insert(rowid, change);
            // A clock that runs ahead must not move the cursor past now, else the window hides
            // every later change until a newer one arrives.
            newest = newest.max(change.min(unix_ms_to_apple(now_ms())));
        }
        self.last_change = newest;
        let reach = newest.saturating_sub(FULL_PASS_REACH);
        self.changes_sent.retain(|_, change| *change > reach);
        if full {
            self.full_change_pass_at = now + FULL_CHANGE_PASS;
        }
        Ok(())
    }

    /// New chats appear with their first message, chats lose all live messages (a delete or an
    /// expiry), and Messages files chats under unknown senders or junk and back
    /// (`is_filtered`). The marker skips the scan while none of that happened. A chat that the
    /// adapter lists from now on brings the messages that it already had.
    async fn refresh_chats(&mut self) -> Result<()> {
        let marker = chats_marker(&self.pool).await?;
        if marker == self.chats_marker {
            return Ok(());
        }
        let now_live: HashSet<i64> = sqlx::query_scalar::<_, i64>(
            "SELECT DISTINCT j.chat_id FROM chat_message_join j JOIN chat c ON c.ROWID = j.chat_id
             WHERE COALESCE(c.is_filtered, 0) = 0",
        )
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .collect();
        if now_live != self.live_ids {
            let fresh = load_chats(&self.pool).await?;
            let kept = kept_chats(&self.pool).await?;
            self.apply_chats(fresh, &kept, now_live).await?;
        }
        // Only after the work: a failed step runs again on the next poll.
        self.chats_marker = marker;
        Ok(())
    }

    /// Remove the chats that the user deleted, then announce the chats that the adapter lists from
    /// now on. The removals go first and `live_ids` moves last, so a failed import of an old chat
    /// row repeats the announcements on the next poll but loses no removal.
    async fn apply_chats(
        &mut self,
        fresh: Vec<ChatRow>,
        kept: &HashMap<i64, String>,
        now_live: HashSet<i64>,
    ) -> Result<()> {
        for gone in self.chats.iter().filter(|c| !now_live.contains(&c.rowid)) {
            // Expired messages leave the chat row, and another chat row can serve the same
            // identifier (SMS vs iMessage).
            if !kept.contains_key(&gone.rowid)
                && !fresh.iter().any(|c| c.identifier == gone.identifier)
            {
                self.ctx
                    .emit(Event::ConversationRemoved {
                        conv: conv_id(&self.ctx, gone),
                    })
                    .await;
            }
        }
        self.chats = fresh;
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
        let mut group_events = HashSet::new();
        for r in &rows {
            let rowid: i64 = r.get("rowid");
            if r.get::<i64, _>("is_from_me") == 1 {
                self.watched.insert(rowid, delivery_tuple(r));
            }
            if matches!(r.get::<i64, _>("item_type"), 1..=3)
                && let Some(chat) = r.get::<Option<i64>, _>("chat_id")
            {
                group_events.insert(chat);
            }
            // The cursor moves only past a row that went out, so a failed emit tries it again.
            self.emit_row(r).await?;
            self.last_rowid = self.last_rowid.max(rowid);
        }
        // shortcut: a failed `load_chats`, or a failed emit after a group event row, loses the
        // event rows, because `last_rowid` moved past them; the title stays old until the next
        // group event or a restart. Keep the ids in `State` if that occurs.
        self.reannounce(&group_events).await
    }

    /// A rename or a member change keeps the chat ids, so `refresh_chats` does not see it. Load
    /// the chats again and announce the changed ones with their members, in their old places.
    async fn reannounce(&mut self, chats: &HashSet<i64>) -> Result<()> {
        if chats.is_empty() {
            return Ok(());
        }
        let fresh = load_chats(&self.pool).await?;
        for fresh in fresh.into_iter().filter(|c| chats.contains(&c.rowid)) {
            let Some(old) = self.chats.iter_mut().find(|c| c.rowid == fresh.rowid) else {
                continue;
            };
            *old = fresh;
            self.ctx
                .emit(Event::Conversation(conv_from_chat(
                    &self.ctx,
                    old,
                    &self.photos,
                )))
                .await;
        }
        Ok(())
    }

    /// Incoming rows read on the phone or in Messages.app since the last poll. The marker skips
    /// the grouped query while no incoming row became read.
    async fn reads(&mut self) -> Result<()> {
        // A new row can arrive read already, and then the unread set does not change.
        let marker = (reads_marker(&self.pool).await?, self.last_rowid);
        if marker == self.reads_marker {
            return Ok(());
        }
        // The next floor comes first: a row that becomes read after this query is still
        // unread here, so the next poll reaches it.
        let next_floor = self.next_read_floor().await?;
        for (chat_id, date) in read_marks(&self.pool, self.read_floor).await? {
            self.note_read(chat_id, date).await;
        }
        self.read_floor = next_floor;
        // Only after the work: a failed query runs again on the next poll.
        self.reads_marker = marker;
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
