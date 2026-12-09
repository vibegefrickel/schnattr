//! `messages` table: JSON `data` plus indexed columns, history paging and search.

use anyhow::Result;
use sqlx::Row;

use super::{
    Store,
    conversations::{relist, touch_activity, write_conversation},
    read_markers::settle_read,
};
use crate::model::{ConvId, Conversation, MediaItem, Message, Receipt, SearchScope, redact};

/// The most rows `complete_edge` adds to a page: far beyond any album, well below a frame.
pub(super) const EDGE_RUN_MAX: usize = 1000;

impl Store {
    #[cfg(test)]
    pub(crate) async fn upsert_message(&self, m: &Message) -> Result<()> {
        write_message(&self.pool, m).await
    }

    /// A row of a shape that this build cannot parse, as a newer build can leave it.
    #[cfg(test)]
    pub(crate) async fn put_unreadable_message(&self, id: &str, conv: &str) {
        sqlx::query(
            "INSERT INTO messages (id, conv, account, ts, from_me, data)
             VALUES (?, ?, substr(?, 1, instr(?, ':') - 1), 1, 0, '{\"shape\":\"unknown\"}')",
        )
        .bind(id)
        .bind(conv)
        .bind(conv)
        .bind(conv)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    /// A message from the event loop, in one write transaction (one commit per message, where
    /// an import stores thousands). If the chat of `m` is unknown, the store adds a placeholder
    /// chat. The row merges with the stored one (`merge(new, old)`), so the store does not
    /// overwrite a change that a download or the media pruner made meanwhile. The activity of
    /// the chat moves to the message, and its `unlisted` mark goes. For our own message, the
    /// read marker moves up to it (nobody answers without reading). Returns the stored row, or
    /// `None` when the merged row equals the stored one: then nothing is written (an import that
    /// replays its whole history rewrites no row).
    pub(crate) async fn store_message(
        &self,
        m: Message,
        placeholder: impl FnOnce(&Message) -> Result<Conversation>,
        merge: impl FnOnce(Message, Message) -> Message,
    ) -> Result<Option<Message>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let known = sqlx::query("SELECT 1 FROM conversations WHERE id = ?")
            .bind(m.conv.to_string())
            .fetch_optional(&mut *tx)
            .await?
            .is_some();
        if !known {
            write_conversation(&mut *tx, &placeholder(&m)?).await?;
        }
        let old = sqlx::query("SELECT data FROM messages WHERE id = ?")
            .bind(&m.id)
            .fetch_optional(&mut *tx)
            .await?;
        let merged = match old.as_ref().and_then(|row| readable(row, &m)) {
            Some(old) => merge(m, old),
            None => m,
        };
        let stored_data = old.as_ref().map(|row| row.get::<String, _>("data"));
        if known && stored_data == Some(serde_json::to_string(&merged)?) {
            return Ok(None);
        }
        write_message(&mut *tx, &merged).await?;
        touch_activity(&mut *tx, &merged.conv, merged.ts).await?;
        relist(&mut *tx, &merged.conv).await?;
        if merged.from_me {
            settle_read(&mut *tx, &merged.conv, merged.ts).await?;
        }
        tx.commit().await?;
        Ok(Some(merged))
    }

    /// Read, change and write one message inside one write transaction, so concurrent
    /// updaters (the dispatcher, a download, the pruner) never lose each other's change.
    /// `change` returns whether to write the row. For an unknown id, returns `None`.
    pub(crate) async fn update_message(
        &self,
        id: &str,
        change: impl FnOnce(&mut Message) -> bool,
    ) -> Result<Option<Message>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row = sqlx::query("SELECT data FROM messages WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(mut m) = row.as_ref().map(parse_message).transpose()? else {
            return Ok(None);
        };
        if change(&mut m) {
            write_message(&mut *tx, &m).await?;
            tx.commit().await?;
        }
        Ok(Some(m))
    }

    pub(crate) async fn message(&self, id: &str) -> Result<Option<Message>> {
        let row = sqlx::query("SELECT data FROM messages WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(parse_message).transpose()
    }

    /// Whether the store holds a row for `id`, also a row that this build cannot parse.
    pub(crate) async fn holds_message(&self, id: &str) -> Result<bool> {
        let row = sqlx::query("SELECT 1 FROM messages WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.is_some())
    }

    /// The rows of `account` with one of `network_ids`, as pairs of network id and row, in
    /// the chats whose remote `in_chat` accepts. A delete that names no chat (Telegram) finds
    /// its rows with it. One query reads each chat once and probes the id index per chat and
    /// id. A row that does not parse is `None` with a log line, so it fails no batch and still
    /// counts as a row.
    pub(crate) async fn messages_with_network_ids(
        &self,
        account: &str,
        network_ids: &[String],
        in_chat: fn(&str) -> bool,
    ) -> Result<Vec<(String, Option<Message>)>> {
        let rows = sqlx::query(
            "SELECT DISTINCT c.id AS conv, j.value AS network_id, m.data
             FROM conversations c JOIN json_each(?) j
             JOIN messages m ON m.id = c.id || ':' || j.value
             WHERE c.account = ?",
        )
        .bind(serde_json::to_string(network_ids)?)
        .bind(account)
        .fetch_all(&self.pool)
        .await?;
        let prefix = format!("{account}:");
        Ok(rows
            .iter()
            .filter_map(|row| {
                let conv: String = row.get("conv");
                let network_id: String = row.get("network_id");
                if !conv.strip_prefix(&prefix).is_some_and(in_chat) {
                    return None;
                }
                let m = parse_message(row)
                    .inspect_err(|e| {
                        tracing::warn!(
                            "stored message {account}:{} {} does not parse, the delete leaves it: {e:#}",
                            redact(conv.strip_prefix(&prefix).unwrap_or_default()),
                            redact(&network_id)
                        );
                    })
                    .ok();
                Some((network_id, m))
            })
            .collect())
    }

    /// Messages of `account` whose stored form contains `needle`. This is a coarse filter, and
    /// the callers match the fields. It uses plain text rather than a LIKE pattern, so ids with
    /// `_` or `%` match literally.
    pub(crate) async fn messages_mentioning(
        &self,
        account: &str,
        needle: &str,
    ) -> Result<Vec<Message>> {
        let rows =
            sqlx::query("SELECT data FROM messages WHERE account = ? AND instr(data, ?) > 0")
                .bind(account)
                .bind(needle)
                .fetch_all(&self.pool)
                .await?;
        Ok(parse_messages(&rows))
    }

    /// Chronological page that ends before `before_ts` (exclusive). For None, the newest page.
    pub(crate) async fn history(
        &self,
        conv: &ConvId,
        before_ts: Option<i64>,
        limit: usize,
    ) -> Result<Vec<Message>> {
        Ok(self.history_page(conv, before_ts, limit).await?.0)
    }

    /// `history` and whether the store filled the page. The raw row count decides, so a row
    /// that does not parse makes no full page look short.
    pub(crate) async fn history_page(
        &self,
        conv: &ConvId,
        before_ts: Option<i64>,
        limit: usize,
    ) -> Result<(Vec<Message>, bool)> {
        let rows = sqlx::query(
            "SELECT data FROM messages WHERE conv = ? AND ts < ? ORDER BY ts DESC, seq DESC LIMIT ?",
        )
        .bind(conv.to_string())
        .bind(before_ts.unwrap_or(i64::MAX))
        .bind(row_limit(limit))
        .fetch_all(&self.pool)
        .await?;
        let full = rows.len() >= limit;
        let mut out = parse_messages(&rows);
        self.complete_edge(conv, &mut out, full, true).await?;
        out.reverse();
        Ok((out, full))
    }

    /// A full page ends inside a run of equal timestamps (albums, imports with second
    /// resolution). Add the rest of that run, so the `ts` cursor of the next page skips nothing.
    /// The function reads the run in the direction of the page (`older`: by descending `seq`,
    /// as `history` pages). The cap is `EDGE_RUN_MAX` rows beyond the page, because Signal
    /// senders choose their timestamps. Without the cap, a flood on one timestamp makes every
    /// page as large as the flood. Paging skips the rest of such a run.
    async fn complete_edge(
        &self,
        conv: &ConvId,
        page: &mut Vec<Message>,
        full: bool,
        older: bool,
    ) -> Result<()> {
        let Some(edge) = page.last().filter(|_| full).map(|m| m.ts) else {
            return Ok(());
        };
        let sql = if older {
            "SELECT data FROM messages WHERE conv = ? AND ts = ? ORDER BY seq DESC LIMIT ?"
        } else {
            "SELECT data FROM messages WHERE conv = ? AND ts = ? ORDER BY seq LIMIT ?"
        };
        let rows = sqlx::query(sql)
            .bind(conv.to_string())
            .bind(edge)
            .bind(i64::try_from(page.len() + EDGE_RUN_MAX).unwrap_or(i64::MAX))
            .fetch_all(&self.pool)
            .await?;
        let held: std::collections::HashSet<String> = page.iter().map(|m| m.id.clone()).collect();
        let rest: Vec<Message> = parse_messages(&rows)
            .into_iter()
            .filter(|m| !held.contains(&m.id))
            .collect();
        page.extend(rest);
        Ok(())
    }

    /// Chronological page starting after `after_ts` (exclusive): paging forward from a view
    /// that does not reach the newest message. The flag says whether the store filled the page,
    /// as in `history_page`.
    pub(crate) async fn history_after(
        &self,
        conv: &ConvId,
        after_ts: i64,
        limit: usize,
    ) -> Result<(Vec<Message>, bool)> {
        let rows = sqlx::query(
            "SELECT data FROM messages WHERE conv = ? AND ts > ? ORDER BY ts, seq LIMIT ?",
        )
        .bind(conv.to_string())
        .bind(after_ts)
        .bind(row_limit(limit))
        .fetch_all(&self.pool)
        .await?;
        let full = rows.len() >= limit;
        let mut out = parse_messages(&rows);
        self.complete_edge(conv, &mut out, full, false).await?;
        Ok((out, full))
    }

    /// Search over message bodies in `scope`, newest first. Every whitespace-separated token
    /// must occur, also inside words. Tokens of three or more characters go through the trigram
    /// index (case and accents folded). Shorter tokens cannot form a trigram and filter with
    /// LIKE, which folds case for ASCII only.
    pub(crate) async fn search(
        &self,
        query: &str,
        limit: usize,
        scope: &SearchScope,
    ) -> Result<Vec<Message>> {
        let tokens: Vec<&str> = query.split_whitespace().collect();
        if tokens.is_empty() {
            return Ok(Vec::new());
        }
        let (indexed, scanned): (Vec<&str>, Vec<&str>) =
            tokens.into_iter().partition(|t| t.chars().count() >= 3);
        let (scope_condition, scope_value) = scope_filter(scope)?;
        let conditions = (!indexed.is_empty())
            .then_some("messages_fts MATCH ?")
            .into_iter()
            .chain(vec!["m.body LIKE ? ESCAPE '\\'"; scanned.len()])
            .chain(scope_condition)
            .collect::<Vec<_>>()
            .join(" AND ");
        let from = if indexed.is_empty() {
            "messages m"
        } else {
            "messages_fts f JOIN messages m ON m.seq = f.rowid"
        };
        // The query sorts and cuts the hits by key alone. Only the `limit` rows that it keeps
        // are read whole. A sort of every matching JSON row of a common word costs more than
        // the search.
        let sql = format!(
            "SELECT data FROM messages WHERE seq IN
               (SELECT m.seq FROM {from} WHERE {conditions} ORDER BY m.ts DESC, m.seq DESC LIMIT ?)
             ORDER BY ts DESC, seq DESC"
        );
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
        if !indexed.is_empty() {
            q = q.bind(match_phrases(&indexed));
        }
        for t in scanned {
            q = q.bind(like_substring(t));
        }
        if let Some(value) = scope_value {
            q = q.bind(value);
        }
        let rows = q.bind(row_limit(limit)).fetch_all(&self.pool).await?;
        Ok(parse_messages(&rows))
    }

    /// Incoming messages in (`after_ts`, `upto_ts`], as the receipts their senders get.
    pub(crate) async fn unreceipted(
        &self,
        conv: &ConvId,
        after_ts: i64,
        upto_ts: i64,
        limit: usize,
    ) -> Result<Vec<Receipt>> {
        // Only the newest `limit`: a receipt pass sends that many, and the daemon gives the
        // older ones up anyway. A long-owed range must not load a whole chat.
        let rows = sqlx::query(
            "SELECT data FROM messages WHERE conv = ? AND from_me = 0 AND ts > ? AND ts <= ?
             ORDER BY ts DESC LIMIT ?",
        )
        .bind(conv.to_string())
        .bind(after_ts)
        .bind(upto_ts)
        .bind(row_limit(limit))
        .fetch_all(&self.pool)
        .await?;
        let mut receipts: Vec<Receipt> = parse_messages(&rows)
            .into_iter()
            .map(|m| Receipt {
                message_id: m.id,
                sender_id: m.sender_id,
                ts: m.ts,
            })
            .collect();
        receipts.reverse();
        Ok(receipts)
    }

    /// Messages with an attachment cached at one of `paths`. The index on `has_local` names the
    /// rows that hold a cached path at all, and the parsed message decides.
    pub(crate) async fn messages_with_local_paths(
        &self,
        paths: &std::collections::HashSet<std::path::PathBuf>,
    ) -> Result<Vec<Message>> {
        let rows = sqlx::query("SELECT data FROM messages WHERE has_local = 1")
            .fetch_all(&self.pool)
            .await?;
        Ok(parse_messages(&rows)
            .into_iter()
            .filter(|m| {
                m.attachments
                    .iter()
                    .any(|a| a.local_path.as_ref().is_some_and(|p| paths.contains(p)))
            })
            .collect())
    }

    /// The cached pictures and videos of `conv`, oldest first, for the gallery of the chat.
    /// The index on `has_local` names the rows that hold a cached file at all.
    pub(crate) async fn chat_media(&self, conv: &ConvId) -> Result<Vec<MediaItem>> {
        let rows = sqlx::query(
            "SELECT data FROM messages WHERE conv = ? AND has_local = 1 ORDER BY ts, seq",
        )
        .bind(conv.to_string())
        .fetch_all(&self.pool)
        .await?;
        Ok(parse_messages(&rows)
            .into_iter()
            .flat_map(|m| {
                m.attachments
                    .into_iter()
                    .enumerate()
                    .filter(|(_, a)| a.is_image() || a.is_video())
                    .filter_map(|(index, a)| {
                        Some(MediaItem {
                            message_id: m.id.clone(),
                            index,
                            path: a.local_path?,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .collect())
    }

    #[cfg(test)]
    pub(crate) async fn delete_message(&self, id: &str) -> Result<bool> {
        let r = sqlx::query("DELETE FROM messages WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected() > 0)
    }
}

/// Insert or replace the row of `m`.
pub(super) async fn write_message<'e>(
    executor: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
    m: &Message,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO messages (id, conv, account, ts, from_me, data, body, has_local)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(id) DO UPDATE SET ts = excluded.ts, from_me = excluded.from_me,
                                       data = excluded.data, body = excluded.body,
                                       has_local = excluded.has_local",
    )
    .bind(&m.id)
    .bind(m.conv.to_string())
    .bind(&m.conv.account)
    .bind(m.ts)
    .bind(i64::from(m.from_me))
    .bind(serde_json::to_string(m)?)
    .bind(&m.body)
    .bind(i64::from(
        m.attachments.iter().any(|a| a.local_path.is_some()),
    ))
    .execute(executor)
    .await?;
    Ok(())
}

/// The messages of `rows`. A row that does not parse (a newer shape) is left out with a log
/// line, so one such row fails no page, search or gallery.
fn parse_messages(rows: &[sqlx::sqlite::SqliteRow]) -> Vec<Message> {
    rows.iter()
        .filter_map(|row| {
            parse_message(row)
                .inspect_err(|e| tracing::warn!("a stored message does not parse, left out: {e:#}"))
                .ok()
        })
        .collect()
}

/// A page size as the `LIMIT` of SQLite. A size above `i64::MAX` asks for all rows.
fn row_limit(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

/// The message stored as JSON in a row's `data` column.
pub(super) fn parse_message(row: &sqlx::sqlite::SqliteRow) -> Result<Message> {
    serde_json::from_str(&row.get::<String, _>("data")).map_err(anyhow::Error::from)
}

/// The stored row of `m`, parsed. A row that no longer parses (a shape that this build cannot
/// read) gives way to `m` with a log line. The store then does not lose the new message with
/// it.
fn readable(row: &sqlx::sqlite::SqliteRow, m: &Message) -> Option<Message> {
    parse_message(row)
        .inspect_err(|e| {
            let prefix = format!("{}:", m.conv);
            let network_id = m.id.strip_prefix(&prefix).unwrap_or_default();
            tracing::warn!(
                "stored message {} {} does not parse, the new one replaces it: {e:#}",
                m.conv.redacted(),
                redact(network_id)
            );
        })
        .ok()
}

/// The WHERE condition and its value for `scope`. A network goes through its conversations
/// (`network` is stored as JSON, like the rows write it), so the `(conv, ts)` index still applies.
fn scope_filter(scope: &SearchScope) -> Result<(Option<&'static str>, Option<String>)> {
    Ok(match scope {
        SearchScope::All => (None, None),
        SearchScope::Network(network) => (
            Some("m.conv IN (SELECT id FROM conversations WHERE network = ?)"),
            Some(serde_json::to_string(network)?),
        ),
        SearchScope::Conversation(conv) => (Some("m.conv = ?"), Some(conv.to_string())),
    })
}

/// FTS5 query with every token as a quoted phrase. A phrase is a substring match under the
/// trigram tokenizer, and FTS operators (`*`, `OR`, `-`) in user input stay literal text.
fn match_phrases(tokens: &[&str]) -> String {
    tokens
        .iter()
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// LIKE pattern for `token` anywhere in the text, with LIKE's own wildcards taken literally.
fn like_substring(token: &str) -> String {
    let escaped = token
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}
