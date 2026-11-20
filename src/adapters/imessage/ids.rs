//! Conversation ids (the chat identifier: phone number, e-mail or group guid), message ids and
//! Apple's time stamps (nanoseconds since 2001-01-01).

use super::session::ChatRow;
use crate::{adapter::AdapterContext, adapters::common, model::ConvId};

/// 2001-01-01 in unix milliseconds. chat.db stores nanoseconds since then.
const APPLE_EPOCH_MS: i64 = 978_307_200_000;

pub(super) fn conv_id(ctx: &AdapterContext, chat: &ChatRow) -> ConvId {
    ConvId::new(ctx.account.clone(), chat.identifier.clone())
}

/// `<account>:<chat identifier>:<message guid>`.
pub(super) fn message_id(ctx: &AdapterContext, chat: &ChatRow, guid: &str) -> String {
    common::message_id(&ctx.account, &chat.identifier, guid)
}

/// A chat.db time in unix milliseconds. The math saturates, because a corrupt row must not
/// panic the import.
pub(super) const fn apple_to_unix_ms(raw: i64) -> i64 {
    if raw == 0 {
        return 0;
    }
    if raw.unsigned_abs() > 10_000_000_000 {
        (raw / 1_000_000).saturating_add(APPLE_EPOCH_MS) // nanoseconds
    } else {
        raw.saturating_mul(1000).saturating_add(APPLE_EPOCH_MS) // seconds (very old rows)
    }
}

pub(super) const fn unix_ms_to_apple(ms: i64) -> i64 {
    ms.saturating_sub(APPLE_EPOCH_MS).saturating_mul(1_000_000)
}
