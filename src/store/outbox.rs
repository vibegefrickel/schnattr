//! `outbox` table: queued sends for the offline-first worker in the daemon.

use anyhow::{Result, anyhow};
use sqlx::Row;

use super::{
    Store,
    conversations::touch_activity,
    messages::{parse_message, write_message},
};
use crate::model::{ConvId, Delivery, Message};

/// What a queued send carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutboxKind {
    Text,
    /// A file send: `path` is set and `body` is the caption.
    File,
    /// A voice message: a file send that the network shows as a voice note where it can.
    Voice,
}

impl OutboxKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::File => "file",
            Self::Voice => "voice",
        }
    }

    fn parse(s: &str) -> Result<Self> {
        match s {
            "text" => Ok(Self::Text),
            "file" => Ok(Self::File),
            "voice" => Ok(Self::Voice),
            other => Err(anyhow!("unknown outbox kind {other:?}")),
        }
    }
}

/// What the delete of an unsent message found in the outbox (`Store::outbox_cancel`).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Cancel {
    /// The row and its optimistic message of this chat are gone. The network never got the send.
    Removed(ConvId),
    /// The worker gives the send to the network now. A delete cannot stop it.
    Sending,
    /// No row has this local id. The send went out before the delete.
    NotQueued,
}

/// A send to queue: the fields of one `outbox` row.
pub(crate) struct NewSend<'a> {
    pub conv: &'a ConvId,
    pub kind: OutboxKind,
    pub body: &'a str,
    pub path: Option<&'a str>,
    pub reply_to: Option<&'a str>,
}

/// A queued send.
#[derive(Clone, Debug)]
pub(crate) struct OutboxItem {
    pub id: i64,
    pub account: String,
    pub conv: ConvId,
    pub kind: OutboxKind,
    pub body: String,
    pub path: Option<String>,
    pub reply_to: Option<String>,
    pub local_id: String,
    /// Enqueue time in ms. The adapter reuses it as the send key on every attempt.
    pub created: i64,
    pub attempts: i64,
    #[cfg(test)]
    pub state: String,
    #[cfg(test)]
    pub last_error: Option<String>,
}

impl Store {
    /// Queue a send in one write transaction: the outbox row, its local id, the optimistic
    /// message and the chat activity. A worker tick can then never see the row without the
    /// message. `optimistic` builds the message from the local id
    /// `<account>:local:<id>`. Returns the outbox id and the stored message.
    pub(crate) async fn outbox_enqueue(
        &self,
        send: NewSend<'_>,
        optimistic: impl FnOnce(&str) -> Message,
    ) -> Result<(i64, Message)> {
        self.outbox_enqueue_at(send, optimistic, crate::model::now_ms())
            .await
    }

    /// `outbox_enqueue` at the time `now`. The key (`created`) is at least one more than the
    /// newest key of the account. Signal names a message by it, so two sends in one millisecond
    /// must not share it.
    pub(super) async fn outbox_enqueue_at(
        &self,
        send: NewSend<'_>,
        optimistic: impl FnOnce(&str) -> Message,
        now: i64,
    ) -> Result<(i64, Message)> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        // The key is unique only against the rows still in the outbox. A finished send leaves
        // it, so a later key can match the key of a send that is gone. A send takes longer than
        // 1 ms, so a later enqueue time is past that key. The exception is a clock that went
        // back.
        let row = sqlx::query(
            "INSERT INTO outbox (account, conv, kind, body, path, reply_to, local_id, created)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, '',
                     MAX(?7, COALESCE((SELECT MAX(created) + 1 FROM outbox WHERE account = ?1), ?7)))",
        )
        .bind(&send.conv.account)
        .bind(send.conv.to_string())
        .bind(send.kind.as_str())
        .bind(send.body)
        .bind(send.path)
        .bind(send.reply_to)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        let id = row.last_insert_rowid();
        let local_id = format!("{}:local:{id}", send.conv.account);
        sqlx::query("UPDATE outbox SET local_id = ? WHERE id = ?")
            .bind(&local_id)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let message = optimistic(&local_id);
        write_message(&mut *tx, &message).await?;
        touch_activity(&mut *tx, &message.conv, message.ts).await?;
        tx.commit().await?;
        Ok((id, message))
    }

    /// Pending items of an account whose backoff ended, oldest first. An item waits while an
    /// older one of its chat waits for its backoff, so sends keep their order across passes.
    pub(crate) async fn outbox_due(&self, account: &str, now: i64) -> Result<Vec<OutboxItem>> {
        let rows = sqlx::query(
            "SELECT * FROM outbox AS o WHERE account = ? AND state = 'pending' AND next_attempt <= ?
             AND NOT EXISTS (SELECT 1 FROM outbox AS e WHERE e.conv = o.conv AND e.id < o.id
                             AND e.state = 'pending' AND e.next_attempt > ?)
             ORDER BY id",
        )
        .bind(account)
        .bind(now)
        .bind(now)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(outbox_from_row).collect()
    }

    /// The files that queued sends still need, so the cache trim keeps them.
    pub(crate) async fn outbox_paths(&self) -> Result<Vec<String>> {
        let paths = sqlx::query_scalar("SELECT path FROM outbox WHERE path IS NOT NULL")
            .fetch_all(&self.pool)
            .await?;
        Ok(paths)
    }

    #[cfg(test)]
    pub(crate) async fn outbox_item(&self, id: i64) -> Result<Option<OutboxItem>> {
        let query = sqlx::query("SELECT * FROM outbox WHERE id = ?").bind(id);
        self.fetch_one(query, outbox_from_row).await
    }

    pub(crate) async fn outbox_by_local_id(&self, local_id: &str) -> Result<Option<OutboxItem>> {
        let query = sqlx::query("SELECT * FROM outbox WHERE local_id = ?").bind(local_id);
        self.fetch_one(query, outbox_from_row).await
    }

    /// Take a pending item for one attempt. A delete can remove the row after the due scan.
    /// Then the result is `false`, and nothing goes to the network.
    pub(crate) async fn outbox_claim(&self, id: i64) -> Result<bool> {
        let r =
            sqlx::query("UPDATE outbox SET state = 'sending' WHERE id = ? AND state = 'pending'")
                .bind(id)
                .execute(&self.pool)
                .await?;
        Ok(r.rows_affected() > 0)
    }

    /// Delete a send that did not go out, with its optimistic message, in one write. A claimed
    /// item stays, because its attempt runs.
    pub(crate) async fn outbox_cancel(&self, local_id: &str) -> Result<Cancel> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row = sqlx::query("SELECT conv, state FROM outbox WHERE local_id = ?")
            .bind(local_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = row else {
            return Ok(Cancel::NotQueued);
        };
        if row.get::<String, _>("state") == "sending" {
            return Ok(Cancel::Sending);
        }
        let conv = row.get::<String, _>("conv");
        let conv = conv.parse::<ConvId>().map_err(anyhow::Error::msg)?;
        for delete in [
            "DELETE FROM outbox WHERE local_id = ?",
            "DELETE FROM messages WHERE id = ?",
        ] {
            sqlx::query(delete).bind(local_id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(Cancel::Removed(conv))
    }

    /// Record a failed attempt. `permanent` parks the item, else it becomes due at
    /// `next_attempt`. A parked item marks its optimistic message failed in the same
    /// transaction. Then a crash never leaves a message pending whose send the worker gave up.
    /// Returns the message that it marked, or `None`.
    pub(crate) async fn outbox_fail(
        &self,
        id: i64,
        error: &str,
        permanent: bool,
        next_attempt: i64,
    ) -> Result<Option<Message>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let local_id: Option<String> = sqlx::query_scalar(
            "UPDATE outbox SET attempts = attempts + 1, last_error = ?, state = ?, next_attempt = ?
             WHERE id = ? RETURNING local_id",
        )
        .bind(error)
        .bind(if permanent { "failed" } else { "pending" })
        .bind(next_attempt)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let failed = match local_id {
            Some(local_id) if permanent => mark_failed(&mut tx, &local_id, error).await?,
            _ => None,
        };
        tx.commit().await?;
        Ok(failed)
    }

    /// Put a failed item back in the queue for an immediate attempt. Only a failed item: a reset
    /// of a claimed item lets `outbox_cancel` pass while its send runs. Returns whether it did.
    pub(crate) async fn outbox_retry(&self, id: i64) -> Result<bool> {
        let done = sqlx::query("UPDATE outbox SET state = 'pending', attempts = 0, next_attempt = 0, last_error = NULL WHERE id = ? AND state = 'failed'")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Drop a sent item and its optimistic message in one transaction, so a crash between the
    /// two never leaves the message pending. Returns whether the message was still there.
    pub(crate) async fn outbox_finish(&self, id: i64, local_id: &str) -> Result<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM outbox WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let removed = sqlx::query("DELETE FROM messages WHERE id = ?")
            .bind(local_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(removed.rows_affected() > 0)
    }

    /// Items left in `sending` by a crashed daemon go back to pending at startup.
    pub(crate) async fn outbox_recover(&self) -> Result<u64> {
        let r = sqlx::query("UPDATE outbox SET state = 'pending' WHERE state = 'sending'")
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected())
    }
}

/// The optimistic message of a given-up send shows the error. If the message is gone, returns
/// `None`.
async fn mark_failed(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    local_id: &str,
    error: &str,
) -> Result<Option<Message>> {
    let row = sqlx::query("SELECT data FROM messages WHERE id = ?")
        .bind(local_id)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(mut m) = row.as_ref().map(parse_message).transpose()? else {
        return Ok(None);
    };
    m.delivery = Delivery::Failed(error.to_owned());
    write_message(&mut **tx, &m).await?;
    Ok(Some(m))
}

fn outbox_from_row(r: &sqlx::sqlite::SqliteRow) -> Result<OutboxItem> {
    let conv: String = r.get("conv");
    Ok(OutboxItem {
        id: r.get("id"),
        account: r.get("account"),
        conv: conv.parse::<ConvId>().map_err(anyhow::Error::msg)?,
        kind: OutboxKind::parse(&r.get::<String, _>("kind"))?,
        body: r.get("body"),
        path: r.get("path"),
        reply_to: r.get("reply_to"),
        local_id: r.get("local_id"),
        created: r.get("created"),
        attempts: r.get("attempts"),
        #[cfg(test)]
        state: r.get("state"),
        #[cfg(test)]
        last_error: r.get("last_error"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outbox_kinds_round_trip_and_an_unknown_kind_is_an_error() {
        for kind in [OutboxKind::Text, OutboxKind::File, OutboxKind::Voice] {
            assert_eq!(OutboxKind::parse(kind.as_str()).unwrap(), kind);
        }
        OutboxKind::parse("video").unwrap_err();
    }
}
