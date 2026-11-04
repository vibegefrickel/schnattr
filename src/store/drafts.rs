//! `drafts` table: the composer text left in a chat. A table of its own, so adapter upserts of
//! `conversations` never touch it; rows go with their conversation (`forget`).

use anyhow::Result;

use super::Store;
use crate::model::{ConvId, Draft, now_ms};

impl Store {
    /// Keep `draft` for `conv`, or drop it when it holds nothing; false when the conversation
    /// is unknown.
    pub async fn set_draft(&self, conv: &ConvId, draft: &Draft) -> Result<bool> {
        if draft.is_empty() {
            self.drop_draft(conv).await?;
            return self.conversation_exists(conv).await;
        }
        let r = sqlx::query(
            "INSERT INTO drafts (conv, body, reply_to, updated_at)
             SELECT id, ?2, ?3, ?4 FROM conversations WHERE id = ?1
             ON CONFLICT(conv) DO UPDATE SET
               body = excluded.body,
               reply_to = excluded.reply_to,
               updated_at = excluded.updated_at",
        )
        .bind(conv.to_string())
        .bind(&draft.body)
        .bind(draft.reply_to.as_deref())
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected() > 0)
    }

    /// Forget `conv`'s draft (it was sent); true when there was one.
    pub async fn drop_draft(&self, conv: &ConvId) -> Result<bool> {
        let r = sqlx::query("DELETE FROM drafts WHERE conv = ?")
            .bind(conv.to_string())
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected() > 0)
    }
}
