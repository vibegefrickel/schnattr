//! Client-side rate limits of the Web API: a token bucket per method below its Slack tier. The
//! background backfill gets half of it (docs/slack.md, section 6.1).

use std::{collections::HashMap, sync::Mutex as StdMutex, time::Duration};

use tokio::time::Instant;

use crate::adapters::common;

/// The share of the tier of a method that the steady rate uses. The rest is the burst that a
/// bucket holds, so no one-minute window ever sees more than the tier allows.
const RATE_SHARE: f64 = 0.8;

/// The Socket Mode ticket method, the one Tier-1 call.
pub(super) const CONNECTIONS_OPEN: &str = "apps.connections.open";

/// The requests per minute that Slack allows a method for one workspace and app (its tier). A
/// method that is not in the list counts as Tier 3.
fn per_minute(method: &str) -> f64 {
    match method {
        CONNECTIONS_OPEN => 1.0,
        "conversations.list" | "users.list" | "emoji.list" | "reactions.remove" => 20.0,
        "users.info"
        | "conversations.members"
        | "files.getUploadURLExternal"
        | "files.completeUploadExternal" => 100.0,
        // Special tier: about one message per second (and channel).
        "chat.postMessage" => 60.0,
        _ => 50.0,
    }
}

/// Who waits for a call: the user (sends, the start-up import, downloads) or the background
/// backfill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Priority {
    User,
    /// Counts double and never takes a bucket below half. The backfill gets at most half of the
    /// rate of a method, and a user action always finds a burst left.
    Background,
}

/// Token buckets per method at [`RATE_SHARE`] of its tier, so Slack's 429 stays the exception.
#[derive(Default)]
pub(super) struct Limiter {
    buckets: StdMutex<HashMap<String, Bucket>>,
}

/// What is left of the budget of one method, and the time of that count.
struct Bucket {
    tokens: f64,
    at: Instant,
}

impl Limiter {
    /// Wait until the limiter allows a call of `method` at `priority`. Then count the call.
    pub(super) async fn acquire_as(&self, method: &str, priority: Priority) {
        while let Some(wait) = self.take(method, priority, Instant::now()) {
            tokio::time::sleep(wait).await;
        }
    }

    /// Count a call at `now`, or say how long until the bucket allows one.
    fn take(&self, method: &str, priority: Priority, now: Instant) -> Option<Duration> {
        let per_minute = per_minute(method);
        let rate = per_minute * RATE_SHARE / 60.0;
        // A bucket holds at least one call: a fifth of Tier 1's minute fits none.
        let capacity = (per_minute * (1.0 - RATE_SHARE)).max(1.0);
        let (cost, reserve) = match priority {
            Priority::User => (1.0, 0.0),
            Priority::Background => (2.0, capacity / 2.0),
        };
        let mut buckets = common::lock(&self.buckets);
        let bucket = buckets.entry(method.to_owned()).or_insert(Bucket {
            tokens: capacity,
            at: now,
        });
        let refill = now.saturating_duration_since(bucket.at).as_secs_f64() * rate;
        bucket.tokens = (bucket.tokens + refill).min(capacity);
        bucket.at = now;
        // A small margin, so that a wait computed to the token does not end in another tiny one.
        // A cost above what the bucket holds (a background call on Tier 1) becomes a debt that
        // the bucket pays off. The call does not wait forever.
        let needed = (cost + reserve).min(capacity);
        if bucket.tokens >= needed - 1e-9 {
            bucket.tokens -= cost;
            return None;
        }
        Some(Duration::from_secs_f64((needed - bucket.tokens) / rate))
    }
}
