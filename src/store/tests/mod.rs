use super::*;
use crate::model::{
    Attachment, ConvId, ConvKind, Conversation, Message, Network, SearchScope,
    fixtures::{conv, message as msg},
};

mod conversations;
mod merge;
mod messages;
mod outbox;
mod schema;
mod search;

/// A store in a temporary directory. The drop of the directory deletes it.
async fn temp_store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("t.db")).await.unwrap();
    (dir, store)
}

/// Short forms of the writes that nearly every test does. A failure fails the test.
impl Store {
    /// A chat row for `id` with the fixture's defaults.
    async fn put_conv(&self, id: &str) {
        self.put_row(&conv(id)).await;
    }

    async fn put_row(&self, c: &Conversation) {
        self.upsert_conversation(c).await.unwrap();
    }

    async fn put_msg(&self, m: &Message) {
        self.upsert_message(m).await.unwrap();
    }

    /// The stored message `id`, which must exist.
    async fn stored_msg(&self, id: &str) -> Message {
        self.message(id).await.unwrap().unwrap()
    }

    /// A text send in the outbox without its optimistic message. Returns the outbox id.
    async fn queue_text(&self, conv: &ConvId, body: &str, reply_to: Option<&str>) -> i64 {
        let id = sqlx::query(
            "INSERT INTO outbox (account, conv, kind, body, reply_to, local_id, created) VALUES (?, ?, 'text', ?, ?, '', ?)",
        )
        .bind(&conv.account)
        .bind(conv.to_string())
        .bind(body)
        .bind(reply_to)
        .bind(crate::model::now_ms())
        .execute(&self.pool)
        .await
        .unwrap()
        .last_insert_rowid();
        sqlx::query("UPDATE outbox SET local_id = ? WHERE id = ?")
            .bind(format!("{}:local:{id}", conv.account))
            .bind(id)
            .execute(&self.pool)
            .await
            .unwrap();
        id
    }

    /// The stored row of `id`, which must exist.
    async fn stored_row(&self, id: &ConvId) -> Conversation {
        self.conversation(id).await.unwrap().unwrap()
    }

    /// The miss mark of `id` as stored: the clients see only a chat that is gone.
    pub(crate) async fn unlisted_mark(&self, id: &ConvId) -> i64 {
        sqlx::query_scalar("SELECT unlisted FROM conversations WHERE id = ?")
            .bind(id.to_string())
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    /// Move the first miss of `id` back by `SWEEP_CONFIRM`, as after one day.
    pub(crate) async fn age_first_miss(&self, id: &ConvId) {
        let day = i64::try_from(super::conversations::SWEEP_CONFIRM.as_millis()).unwrap();
        sqlx::query("UPDATE conversations SET unlisted_since = unlisted_since - ? WHERE id = ?")
            .bind(day)
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .unwrap();
    }
}

/// Every row of `table` whose `column` starts with `prefix`.
async fn rows_starting(store: &Store, table: &str, column: &str, prefix: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {table} WHERE substr({column}, 1, length(?1)) = ?1"
    )))
    .bind(prefix)
    .fetch_one(&store.pool)
    .await
    .unwrap()
}

/// A store with one message per body, `ts` counting up from 1 in the given order.
async fn search_store(dir: &Path, bodies: &[&str]) -> Store {
    let store = Store::open(&dir.join("search.db")).await.unwrap();
    for (n, body) in (1..).zip(bodies) {
        store
            .put_msg(&msg(
                &format!("signal:alice:{n}"),
                "signal:alice",
                n,
                false,
                body,
            ))
            .await;
    }
    store
}
