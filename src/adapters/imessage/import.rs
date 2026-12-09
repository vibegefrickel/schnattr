//! Start-up: announce every chat, then import the whole chat.db history oldest first.

use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::Result;
use sqlx::{
    Row,
    sqlite::{SqlitePool, SqliteRow},
};

use super::{
    State,
    convert::convert,
    ids::unix_ms_to_apple,
    names::{SharedPhotos, conv_from_chat},
    session::{ChatRow, MESSAGE_SELECT, Marker, kept_chats, load_chats, read_marks},
    updates::FULL_CHANGE_PASS,
};
use crate::{adapter::AdapterContext, adapter::Event, model::ConvId};

/// The message rows that the import reads from chat.db per query.
const IMPORT_PAGE: i64 = 1000;

/// chat.db chat rowid -> index into `chats`, so a message row finds its chat without a scan.
pub(super) fn index_chats(chats: &[ChatRow]) -> HashMap<i64, usize> {
    chats
        .iter()
        .enumerate()
        .map(|(i, c)| (c.rowid, i))
        .collect()
}

impl State {
    pub(super) async fn load(
        ctx: AdapterContext,
        pool: SqlitePool,
        photos: SharedPhotos,
    ) -> Result<Self> {
        let chats = load_chats(&pool).await?;
        let chat_by_rowid = index_chats(&chats);
        let live_ids: HashSet<i64> = chats.iter().map(|c| c.rowid).collect();
        for c in &chats {
            ctx.emit(Event::Conversation(conv_from_chat(&ctx, c, &photos)))
                .await;
        }
        let last_rowid = sqlx::query_scalar("SELECT COALESCE(MAX(ROWID), 0) FROM message")
            .fetch_one(&pool)
            .await?;
        let last_change = unix_ms_to_apple(crate::model::now_ms());
        Ok(Self {
            ctx,
            pool,
            photos,
            chats,
            chat_by_rowid,
            live_ids,
            last_rowid,
            last_change,
            changes_sent: HashMap::new(),
            watched: HashMap::new(),
            read_marks: HashMap::new(),
            read_floor: 0, // the import sets it
            // Zero markers make the first poll run the full queries once.
            chats_marker: Marker::default(),
            reads_marker: (Marker::default(), 0),
            full_change_pass_at: std::time::Instant::now() + FULL_CHANGE_PASS,
            failures: 0,
        })
    }

    pub(super) async fn import(&mut self) -> Result<()> {
        let mut imported = 0usize;
        let mut after = 0i64;
        // In pages by ROWID, so that memory never holds a large chat.db at once.
        while let Some(page) = self.page_after(after, IMPORT_PAGE).await? {
            for r in &page {
                imported += self.emit_row(r).await?;
            }
            after = page.last().map_or(after, |r| r.get("rowid"));
        }
        // One read marker per chat instead of one per imported row. This also seeds the poll.
        // The floor comes first, so the first poll does not ask for every read row again.
        self.read_floor = self.next_read_floor().await?;
        for (chat_id, date) in read_marks(&self.pool, 0).await? {
            self.note_read(chat_id, date).await;
        }
        self.ctx
            .emit(Event::Log(format!(
                "imessage: imported {imported} items from {} chats",
                self.chats.len()
            )))
            .await;
        // A chat row whose messages expired still lists its chat, so the sweep keeps our copy.
        let kept = kept_chats(&self.pool).await?;
        let remotes: BTreeSet<String> = self
            .chats
            .iter()
            .map(|c| c.identifier.clone())
            .chain(kept.into_values())
            .collect();
        let ids = remotes
            .into_iter()
            .map(|remote| ConvId::new(self.ctx.account.clone(), remote))
            .collect();
        self.ctx.emit(Event::ConversationsComplete { ids }).await;
        Ok(())
    }

    /// The next `limit` message rows after `rowid`, or `None` past the last one.
    pub(super) async fn page_after(
        &self,
        rowid: i64,
        limit: i64,
    ) -> Result<Option<Vec<SqliteRow>>> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{MESSAGE_SELECT} WHERE m.ROWID > ? ORDER BY m.ROWID LIMIT ?"
        )))
        .bind(rowid)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok((!rows.is_empty()).then_some(rows))
    }

    /// Convert and emit one message row. Rows of chats that we do not list give nothing.
    pub(super) async fn emit_row(&self, r: &SqliteRow) -> Result<usize> {
        let Some(chat) = self.chat_for(r) else {
            return Ok(0);
        };
        let events = convert(&self.ctx, &self.pool, chat, r).await?;
        let count = events.len();
        for ev in events {
            self.ctx.emit(ev).await;
        }
        Ok(count)
    }

    /// The chat of a message row. It is `None` for a chat that we do not list.
    fn chat_for(&self, r: &SqliteRow) -> Option<&ChatRow> {
        let chat_id = r.get::<Option<i64>, _>("chat_id")?;
        self.chat_by_rowid.get(&chat_id).map(|i| &self.chats[*i])
    }
}
