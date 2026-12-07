//! The `conversations` table: one row per chat. The query computes the unread count against
//! `read_markers`.

use anyhow::Result;
use sqlx::Row;

use super::Store;
use crate::model::{ConvId, ConvKind, Conversation, Draft, Network};

impl Store {
    /// Store what an adapter announces. `pinned` belongs to the user alone, and this function
    /// never writes it (`set_pinned`). `muted` mirrors the network. If the announce reports it
    /// (`network_muted`), this function writes it. Otherwise, `set_muted` writes it after the
    /// network accepts a change. A `None` avatar keeps the stored picture. Only `avatar_removed`
    /// clears it.
    pub(crate) async fn upsert_conversation(&self, c: &Conversation) -> Result<()> {
        write_conversation(&self.pool, c).await
    }

    #[cfg(test)]
    pub(crate) async fn touch_conversation(&self, conv: &ConvId, ts: i64) -> Result<()> {
        touch_activity(&self.pool, conv, ts).await
    }

    /// Mute or unmute. If the conversation is unknown or already was so, returns false. SQLite
    /// counts matched rows, so the `WHERE` leaves out the unchanged ones.
    pub(crate) async fn set_muted(&self, conv: &ConvId, muted: bool) -> Result<bool> {
        let r = sqlx::query("UPDATE conversations SET muted = ?1 WHERE id = ?2 AND muted <> ?1")
            .bind(i64::from(muted))
            .bind(conv.to_string())
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected() > 0)
    }

    /// Pin or unpin. If the conversation is unknown, returns false.
    pub(crate) async fn set_pinned(&self, conv: &ConvId, pinned: bool) -> Result<bool> {
        let r = sqlx::query("UPDATE conversations SET pinned = ? WHERE id = ?")
            .bind(i64::from(pinned))
            .bind(conv.to_string())
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected() > 0)
    }

    pub(crate) async fn conversations(&self) -> Result<Vec<Conversation>> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{CONV_SELECT} ORDER BY c.last_activity DESC"
        )))
        .fetch_all(&self.pool)
        .await?;
        // A row that does not parse (a newer shape) is left out, so it fails no chat list.
        Ok(rows
            .iter()
            .filter_map(|row| {
                conversation_from_row(row)
                    .inspect_err(|e| {
                        tracing::warn!("a stored chat does not parse, left out: {e:#}");
                    })
                    .ok()
            })
            .collect())
    }

    /// If only existence matters, this is cheaper than `conversation()` (every incoming message
    /// asks).
    pub(crate) async fn conversation_exists(&self, id: &ConvId) -> Result<bool> {
        Ok(sqlx::query("SELECT 1 FROM conversations WHERE id = ?")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?
            .is_some())
    }

    pub(crate) async fn conversation(&self, id: &ConvId) -> Result<Option<Conversation>> {
        let query = sqlx::query(sqlx::AssertSqlSafe(format!("{CONV_SELECT} WHERE c.id = ?")))
            .bind(id.to_string());
        self.fetch_one(query, conversation_from_row).await
    }

    /// Drop conversations without a single message. The adapters re-announce the live ones on
    /// every start. Pinned, muted and drafted ones stay: a re-announce cannot bring back a pin or
    /// a draft. It also cannot bring back a mute that the network reports only once (`WhatsApp`:
    /// at pairing).
    pub(crate) async fn delete_empty_conversations(&self) -> Result<u64> {
        let r = sqlx::query(
            "DELETE FROM conversations WHERE pinned = 0 AND muted = 0
               AND NOT EXISTS (SELECT 1 FROM messages m WHERE m.conv = conversations.id)
               AND NOT EXISTS (SELECT 1 FROM drafts d WHERE d.conv = conversations.id)",
        )
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected())
    }

    pub(crate) async fn conversation_ids(&self, account: &str) -> Result<Vec<ConvId>> {
        let rows = sqlx::query("SELECT id FROM conversations WHERE account = ?")
            .bind(account)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .iter()
            .filter_map(|r| r.get::<String, _>("id").parse().ok())
            .collect())
    }

    /// Every conversation of an account with its last activity, the snapshot that
    /// `delete_unlisted` compares against.
    pub(crate) async fn conversation_activity(&self, account: &str) -> Result<Vec<(ConvId, i64)>> {
        let rows = sqlx::query("SELECT id, last_activity FROM conversations WHERE account = ?")
            .bind(account)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .iter()
            .filter_map(|r| {
                Some((
                    r.get::<String, _>("id").parse().ok()?,
                    r.get("last_activity"),
                ))
            })
            .collect())
    }

    /// Clear the `unlisted` mark of the chats of `account` that a listing names again. Returns
    /// the ids that changed, for a push.
    pub(crate) async fn relist_listed(
        &self,
        account: &str,
        listed: &std::collections::HashSet<ConvId>,
    ) -> Result<Vec<ConvId>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let ids: Vec<String> =
            sqlx::query_scalar("SELECT id FROM conversations WHERE account = ? AND unlisted <> 0")
                .bind(account)
                .fetch_all(&mut *tx)
                .await?;
        let mut relisted = Vec::new();
        for conv in ids.iter().filter_map(|id| id.parse::<ConvId>().ok()) {
            if listed.contains(&conv) {
                relist(&mut *tx, &conv).await?;
                relisted.push(conv);
            }
        }
        tx.commit().await?;
        Ok(relisted)
    }

    /// Like `delete_conversation`, for a chat that the network no longer lists, so that one bad
    /// listing deletes no history. With a snapshot (`seen_activity`), the miss comes from a
    /// listing. The first miss only marks the chat, and a miss at least `SWEEP_CONFIRM` later
    /// removes it. A miss before that changes nothing. A chat that had activity or a message
    /// after the snapshot stays, and so does a chat that is gone already. Without a snapshot,
    /// the network removed the chat, and it goes at once. A pinned chat or a chat with a draft
    /// belongs to the user and stays, with the mark.
    pub(crate) async fn delete_unlisted(
        &self,
        conv: &ConvId,
        seen_activity: Option<i64>,
    ) -> Result<Unlisted> {
        let id = conv.to_string();
        let now = crate::model::now_ms();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row = sqlx::query(
            "SELECT c.pinned != 0 OR EXISTS (SELECT 1 FROM drafts d WHERE d.conv = c.id) AS kept,
                    ?2 IS NULL OR (c.last_activity <= ?2
                      AND NOT EXISTS (SELECT 1 FROM messages m WHERE m.conv = c.id AND m.ts > ?2))
                      AS idle,
                    c.unlisted, c.unlisted_since
               FROM conversations c WHERE c.id = ?1",
        )
        .bind(&id)
        .bind(seen_activity)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row.filter(|r| r.get::<bool, _>("idle")) else {
            return Ok(Unlisted::Untouched);
        };
        let since: i64 = row.get("unlisted_since");
        let step = Miss::of(seen_activity.is_some(), row.get("unlisted"), since, now);
        let (mark, since) = match (step, row.get::<bool, _>("kept")) {
            (Miss::Early, kept) => return Ok(Unlisted::marked_or_kept(kept)),
            (Miss::First, _) => (MISSED_ONCE, now),
            (Miss::Confirmed, true) => (GONE, since),
            (Miss::Confirmed, false) => {
                forget(&mut tx, &id).await?;
                tx.commit().await?;
                return Ok(Unlisted::Removed);
            }
        };
        sqlx::query("UPDATE conversations SET unlisted = ?, unlisted_since = ? WHERE id = ?")
            .bind(mark)
            .bind(since)
            .bind(&id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Unlisted::marked_or_kept(row.get("kept")))
    }

    /// Forget a chat that the network no longer has and that neither a pin nor a draft keeps
    /// any more. The removal works in the same way as in `delete_unlisted`. Returns whether the
    /// chat went. A chat that only one listing missed stays marked, so the next listing decides.
    pub(crate) async fn release_unlisted(&self, conv: &ConvId) -> Result<bool> {
        let id = conv.to_string();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let free = sqlx::query(
            "SELECT 1 FROM conversations c WHERE c.id = ? AND c.unlisted >= ? AND c.pinned = 0
               AND NOT EXISTS (SELECT 1 FROM drafts d WHERE d.conv = c.id)",
        )
        .bind(&id)
        .bind(GONE)
        .fetch_optional(&mut *tx)
        .await?
        .is_some();
        if free {
            forget(&mut tx, &id).await?;
            tx.commit().await?;
        }
        Ok(free)
    }

    /// Remove a conversation with its messages, read marker, draft and queued sends, all or
    /// nothing. It leaves no delete marker. A delete by the user is `forget_conversation`.
    pub(crate) async fn delete_conversation(&self, conv: &ConvId) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        forget(&mut tx, &conv.to_string()).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Forget a blocked conversation with everything queued for it, and remember the block so
    /// that nothing brings it back.
    pub(crate) async fn block_conversation(&self, conv: &ConvId) -> Result<()> {
        let id = conv.to_string();
        let mut tx = self.pool.begin().await?;
        sqlx::query("INSERT OR IGNORE INTO blocked (conv, blocked_at) VALUES (?, ?)")
            .bind(&id)
            .bind(crate::model::now_ms())
            .execute(&mut *tx)
            .await?;
        forget(&mut tx, &id).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Forget a chat that the user deleted, with everything queued for it, and remember up to
    /// when. Nothing up to `upto_ts` can bring it back. A second delete only moves that time on.
    pub(crate) async fn forget_conversation(&self, conv: &ConvId, upto_ts: i64) -> Result<()> {
        let id = conv.to_string();
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO deleted_chats (conv, upto_ts) VALUES (?, ?)
             ON CONFLICT(conv) DO UPDATE SET upto_ts = MAX(upto_ts, excluded.upto_ts)",
        )
        .bind(&id)
        .bind(upto_ts)
        .execute(&mut *tx)
        .await?;
        forget(&mut tx, &id).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Every deleted chat with the time up to which the user deleted it.
    pub(crate) async fn deleted_conversations(&self) -> Result<Vec<(ConvId, i64)>> {
        let rows: Vec<(String, i64)> = sqlx::query_as("SELECT conv, upto_ts FROM deleted_chats")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, upto)| Some((id.parse().ok()?, upto)))
            .collect())
    }

    /// The network ids that an account reported as its own, as of the last refile.
    pub(crate) async fn own_ids(&self, account: &str) -> Result<Vec<String>> {
        Ok(
            sqlx::query_scalar("SELECT id FROM own_ids WHERE account = ? ORDER BY id")
                .bind(account)
                .fetch_all(&self.pool)
                .await?,
        )
    }

    /// Remember the own ids of an account, so that the daemon refiles stored rows once per id
    /// set, not on every reconnect.
    pub(crate) async fn set_own_ids(&self, account: &str, ids: &[String]) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM own_ids WHERE account = ?")
            .bind(account)
            .execute(&mut *tx)
            .await?;
        for id in ids {
            sqlx::query("INSERT INTO own_ids (account, id) VALUES (?, ?)")
                .bind(account)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Forget a block. If the store held no block, returns `false`.
    pub(crate) async fn unblock_conversation(&self, conv: &ConvId) -> Result<bool> {
        let done = sqlx::query("DELETE FROM blocked WHERE conv = ?")
            .bind(conv.to_string())
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    pub(crate) async fn blocked_conversations(&self) -> Result<Vec<ConvId>> {
        let ids: Vec<String> = sqlx::query_scalar("SELECT conv FROM blocked")
            .fetch_all(&self.pool)
            .await?;
        Ok(ids.iter().filter_map(|id| id.parse().ok()).collect())
    }
}

/// Insert or update the row of `c` (`Store::upsert_conversation`). An announce means that the
/// network lists the chat again, so it clears `unlisted`. A group announce without members keeps
/// the stored names: the adapter did not read the member list in this run.
pub(super) async fn write_conversation<'e>(
    executor: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
    c: &Conversation,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO conversations (id, account, network, kind, title, participants, last_activity, muted, can_send, participants_count, avatar)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, COALESCE(?8, 0), ?9, ?10, ?11)
         ON CONFLICT(id) DO UPDATE SET
           title = excluded.title,
           kind = excluded.kind,
           participants = CASE WHEN excluded.kind = 'group' AND excluded.participants = '[]'
             THEN conversations.participants ELSE excluded.participants END,
           last_activity = MAX(conversations.last_activity, excluded.last_activity),
           muted = COALESCE(?8, conversations.muted),
           can_send = excluded.can_send,
           unlisted = 0,
           participants_count = COALESCE(excluded.participants_count, conversations.participants_count),
           avatar = CASE WHEN ?12 THEN NULL ELSE COALESCE(excluded.avatar, conversations.avatar) END",
    )
    .bind(c.id.to_string())
    .bind(&c.id.account)
    .bind(serde_json::to_string(&c.network)?)
    .bind(c.kind.as_str())
    .bind(&c.title)
    .bind(serde_json::to_string(&c.participants)?)
    .bind(c.last_activity)
    .bind(c.network_muted.map(i64::from))
    .bind(i64::from(c.can_send))
    .bind(c.participants_count.map(i64::from))
    .bind(
        c.avatar
            .as_ref()
            .filter(|_| !c.avatar_removed)
            .map(|p| p.to_string_lossy().to_string()),
    )
    .bind(c.avatar_removed)
    .execute(executor)
    .await?;
    Ok(())
}

/// A message from the network shows that it still has the chat: clear its `unlisted` mark.
pub(super) async fn relist<'e>(
    executor: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
    conv: &ConvId,
) -> Result<()> {
    sqlx::query("UPDATE conversations SET unlisted = 0 WHERE id = ? AND unlisted <> 0")
        .bind(conv.to_string())
        .execute(executor)
        .await?;
    Ok(())
}

/// The last activity of the chat moves forward to `ts`, never back.
pub(super) async fn touch_activity<'e>(
    executor: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
    conv: &ConvId,
    ts: i64,
) -> Result<()> {
    sqlx::query("UPDATE conversations SET last_activity = MAX(last_activity, ?) WHERE id = ?")
        .bind(ts)
        .bind(conv.to_string())
        .execute(executor)
        .await?;
    Ok(())
}

/// The value of `conversations.unlisted` for a chat that the network lists.
const LISTED: i64 = 0;
/// The value of `conversations.unlisted` after one listing missed the chat.
const MISSED_ONCE: i64 = 1;
/// The value of `conversations.unlisted` after two listings in a row missed the chat, or after
/// the network removed it. Only this value reaches the clients as `Conversation::unlisted`.
const GONE: i64 = 2;
/// The time from the miss that marks a chat to the earliest miss that removes it. A listing
/// that is short twice in one bad hour, or once more after a reconnect, then deletes nothing.
pub(super) const SWEEP_CONFIRM: std::time::Duration = std::time::Duration::from_hours(24);

/// What one more miss does with a chat, from its mark and the time of its first miss.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Miss {
    /// The first listing that misses the chat: mark it and note the time.
    First,
    /// A listing before `SWEEP_CONFIRM` passed since the first miss: nothing changes.
    Early,
    /// The second miss in time, or a removal by the network: the chat goes.
    Confirmed,
}

impl Miss {
    /// The step for a miss at `now`. `listing` is false for a removal by the network.
    fn of(listing: bool, mark: i64, since: i64, now: i64) -> Self {
        if !listing {
            return Self::Confirmed;
        }
        let confirm = i64::try_from(SWEEP_CONFIRM.as_millis()).unwrap_or(i64::MAX);
        match mark {
            LISTED => Self::First,
            MISSED_ONCE if now.saturating_sub(since) < confirm => Self::Early,
            _ => Self::Confirmed,
        }
    }
}

/// What `delete_unlisted` did with a chat that the network no longer lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unlisted {
    /// The chat is gone, with its messages.
    Removed,
    /// One listing missed the chat. It stays with its messages and a mark that the clients do
    /// not see. A listing that misses it `SWEEP_CONFIRM` later removes it.
    Marked,
    /// The chat is pinned or holds a draft, so it stays, whatever the network says.
    Kept,
    /// The chat had activity after the snapshot, or it is gone already.
    Untouched,
}

impl Unlisted {
    /// A chat that stays after a miss: it belongs to the user, or it is only marked.
    const fn marked_or_kept(kept: bool) -> Self {
        if kept { Self::Kept } else { Self::Marked }
    }
}

/// Drop the row, messages, read marker, draft and queued sends of one conversation inside `tx`.
/// A send to a chat that the network no longer lists only recreates a placeholder.
pub(super) async fn forget(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>, id: &str) -> Result<()> {
    for sql in [
        "DELETE FROM messages WHERE conv = ?",
        "DELETE FROM read_markers WHERE conv = ?",
        "DELETE FROM drafts WHERE conv = ?",
        "DELETE FROM outbox WHERE conv = ?",
        "DELETE FROM conversations WHERE id = ?",
    ] {
        sqlx::query(sql).bind(id).execute(&mut **tx).await?;
    }
    Ok(())
}

const CONV_SELECT: &str = "SELECT c.*, (SELECT COUNT(*) FROM messages m
                              WHERE m.conv = c.id AND m.from_me = 0
                                AND m.ts > COALESCE((SELECT upto_ts FROM read_markers r WHERE r.conv = c.id), 0)) AS unread,
                           d.body AS draft_body, d.reply_to AS draft_reply_to
                           FROM conversations c LEFT JOIN drafts d ON d.conv = c.id";

fn conversation_from_row(r: &sqlx::sqlite::SqliteRow) -> Result<Conversation> {
    let id: String = r.get("id");
    let kind: String = r.get("kind");
    let network: String = r.get("network");
    let participants: String = r.get("participants");
    Ok(Conversation {
        id: id.parse::<ConvId>().map_err(anyhow::Error::msg)?,
        network: serde_json::from_str::<Network>(&network)?,
        kind: kind.parse::<ConvKind>().map_err(anyhow::Error::msg)?,
        title: r.get("title"),
        participants: serde_json::from_str(&participants)?,
        last_activity: r.get("last_activity"),
        unread: count_of(r.get("unread")),
        muted: r.get::<i64, _>("muted") != 0,
        can_send: r.get::<i64, _>("can_send") != 0,
        participants_count: r.get::<Option<i64>, _>("participants_count").map(count_of),
        avatar: r
            .get::<Option<String>, _>("avatar")
            .map(std::path::PathBuf::from),
        pinned: r.get::<i64, _>("pinned") != 0,
        draft: r.get::<Option<String>, _>("draft_body").map(|body| Draft {
            body,
            reply_to: r.get("draft_reply_to"),
        }),
        unlisted: r.get::<i64, _>("unlisted") >= GONE,
        network_muted: None,
        avatar_removed: false,
    })
}

/// A count of the store as the `u32` of a row. A negative count becomes 0, a count above
/// `u32::MAX` saturates.
fn count_of(n: i64) -> u32 {
    u32::try_from(n.max(0)).unwrap_or(u32::MAX)
}
