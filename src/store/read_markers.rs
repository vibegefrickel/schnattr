//! The `read_markers` table holds three positions per conversation. The first is the newest
//! timestamp that the user read. `owed_upto` is how far the user read here. `receipted_upto` is
//! how far the read receipts for that reached the network. Receipts are owed for
//! (`receipted_upto`, `owed_upto`].

use anyhow::Result;
use sqlx::Row as _;

use super::Store;
use crate::model::ConvId;

/// The upsert of a read that owes no receipts. The marker moves forward, the owed range never
/// grows, and the receipted position follows where `$follows` holds.
macro_rules! settled_upsert {
    ($follows:literal) => {
        concat!(
            " ON CONFLICT(conv) DO UPDATE SET
            upto_ts = MAX(read_markers.upto_ts, excluded.upto_ts),
            receipted_upto = CASE WHEN ",
            $follows,
            " THEN MAX(read_markers.receipted_upto, excluded.upto_ts)
                ELSE read_markers.receipted_upto END"
        )
    };
}

/// A conversation whose reads here are ahead of the receipts that the network got. Receipts
/// are owed for (`receipted_upto`, `owed_upto`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwedReceipts {
    pub conv: ConvId,
    pub receipted_upto: i64,
    pub owed_upto: i64,
}

impl Store {
    /// The user read `conv` here: the marker and the owed range move forward (never back). The
    /// update is one statement, so it starts as a write, and two concurrent reads cannot
    /// interleave. Returns what is owed now. When the network already has it all, returns `None`.
    pub(crate) async fn mark_read(
        &self,
        conv: &ConvId,
        upto_ts: i64,
    ) -> Result<Option<OwedReceipts>> {
        let row = sqlx::query(
            "INSERT INTO read_markers (conv, upto_ts, owed_upto) VALUES (?1, ?2, ?2)
             ON CONFLICT(conv) DO UPDATE SET
                 upto_ts = MAX(read_markers.upto_ts, excluded.upto_ts),
                 owed_upto = MAX(read_markers.owed_upto, excluded.owed_upto)
             RETURNING receipted_upto, owed_upto",
        )
        .bind(conv.to_string())
        .bind(upto_ts)
        .fetch_one(&self.pool)
        .await?;
        let owed = OwedReceipts {
            conv: conv.clone(),
            receipted_upto: row.get("receipted_upto"),
            owed_upto: row.get("owed_upto"),
        };
        Ok((owed.receipted_upto < owed.owed_upto).then_some(owed))
    }

    /// Read elsewhere (another device, or our own message passed it): the marker moves, and no
    /// receipts become owed. A read that covers the whole owed range settles it: the network
    /// knows about it from there.
    pub(crate) async fn mark_read_settled(&self, conv: &ConvId, upto_ts: i64) -> Result<()> {
        settle_read(&self.pool, conv, upto_ts).await
    }

    /// The receipts up to `upto_ts` reached the network (or the daemon gave them up). The
    /// receipted position moves there (never back), and the failed attempts start over.
    pub(crate) async fn receipted(&self, conv: &ConvId, upto_ts: i64) -> Result<()> {
        sqlx::query(
            "UPDATE read_markers SET receipted_upto = MAX(receipted_upto, ?2), receipt_attempts = 0
             WHERE conv = ?1",
        )
        .bind(conv.to_string())
        .bind(upto_ts)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// A resend of the owed receipts of `conv` failed once more. Returns how often in a row.
    pub(crate) async fn receipt_failed(&self, conv: &ConvId) -> Result<i64> {
        let n: Option<i64> = sqlx::query_scalar(
            "UPDATE read_markers SET receipt_attempts = receipt_attempts + 1 WHERE conv = ?
             RETURNING receipt_attempts",
        )
        .bind(conv.to_string())
        .fetch_optional(&self.pool)
        .await?;
        Ok(n.unwrap_or(0))
    }

    /// Up to `limit` conversations of `account` that still owe read receipts, most recently
    /// read first.
    pub(crate) async fn owed_receipts(
        &self,
        account: &str,
        limit: usize,
    ) -> Result<Vec<OwedReceipts>> {
        let rows = sqlx::query(
            "SELECT conv, receipted_upto, owed_upto FROM read_markers
             WHERE receipted_upto < owed_upto AND substr(conv, 1, length(?1) + 1) = ?1 || ':'
             ORDER BY owed_upto DESC LIMIT ?2",
        )
        .bind(account)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .filter_map(|r| {
                Some(OwedReceipts {
                    conv: r.get::<String, _>("conv").parse().ok()?,
                    receipted_upto: r.get("receipted_upto"),
                    owed_upto: r.get("owed_upto"),
                })
            })
            .collect())
    }

    /// Move every conversation's read marker (optionally of one account) to its newest incoming
    /// message. This is local only: nothing sends or owes receipts, and what reads here still
    /// owe stays owed. The sender picks a ts, so the marker stops at now: else a message from
    /// the future hides the unread count of the next real ones. Returns the number of markers
    /// that it wrote.
    pub(crate) async fn mark_all_read(&self, account: Option<&str>) -> Result<u64> {
        let r = sqlx::query(concat!(
            "INSERT INTO read_markers (conv, upto_ts, receipted_upto)
             SELECT conv, MIN(MAX(ts), ?2), MIN(MAX(ts), ?2) FROM messages
             WHERE from_me = 0 AND (?1 IS NULL OR account = ?1) GROUP BY conv",
            settled_upsert!("read_markers.receipted_upto >= read_markers.owed_upto")
        ))
        .bind(account)
        .bind(crate::model::now_ms())
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected())
    }

    #[cfg(test)]
    pub(crate) async fn read_marker(&self, conv: &ConvId) -> Result<i64> {
        let v: Option<i64> = sqlx::query_scalar("SELECT upto_ts FROM read_markers WHERE conv = ?")
            .bind(conv.to_string())
            .fetch_optional(&self.pool)
            .await?;
        Ok(v.unwrap_or(0))
    }

    #[cfg(test)]
    pub(crate) async fn receipted_marker(&self, conv: &ConvId) -> Result<i64> {
        let v: Option<i64> =
            sqlx::query_scalar("SELECT receipted_upto FROM read_markers WHERE conv = ?")
                .bind(conv.to_string())
                .fetch_optional(&self.pool)
                .await?;
        Ok(v.unwrap_or(0))
    }
}

/// `Store::mark_read_settled` on any executor (inside a message's write transaction).
pub(super) async fn settle_read<'e>(
    executor: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
    conv: &ConvId,
    upto_ts: i64,
) -> Result<()> {
    sqlx::query(concat!(
        "INSERT INTO read_markers (conv, upto_ts, receipted_upto) VALUES (?1, ?2, ?2)",
        settled_upsert!("excluded.upto_ts >= read_markers.owed_upto")
    ))
    .bind(conv.to_string())
    .bind(upto_ts)
    .execute(executor)
    .await?;
    Ok(())
}
