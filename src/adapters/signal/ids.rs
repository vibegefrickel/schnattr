//! presage `Thread`s <-> schnattr conversation remotes, and message ids.
//! Contacts use the ACI service id, and groups use `g:<master key hex>`.

use anyhow::{Result, anyhow};
use presage::{libsignal_service::protocol::ServiceId, store::Thread};

use crate::adapters::common;

/// The conversation remote of a thread: the service id, or `g:` and the master key in hex.
pub(super) fn thread_remote(t: &Thread) -> String {
    match t {
        Thread::Contact(sid) => sid.service_id_string(),
        Thread::Group(key) => format!("g:{}", hex::encode(key)),
    }
}

/// The thread behind a remote. A group key that is not 32 bytes of hex is an error.
pub(super) fn parse_remote(remote: &str) -> Result<Thread> {
    if let Some(hexkey) = remote.strip_prefix("g:") {
        let bytes = hex::decode(hexkey)?;
        let key: [u8; 32] = bytes
            .try_into()
            .map_err(|b: Vec<u8>| anyhow!("group key must be 32 bytes, got {}", b.len()))?;
        Ok(Thread::Group(key))
    } else {
        ServiceId::parse_from_service_id_string(remote)
            .map(Thread::Contact)
            .ok_or_else(|| anyhow!("not a Signal service id: {remote}"))
    }
}

/// The sent timestamp is the key of a Signal message.
pub(super) fn message_id(account: &str, remote: &str, ts: u64) -> String {
    common::message_id(account, remote, ts)
}

/// A Signal timestamp as the time of the store. A crafted value above `i64::MAX` saturates.
pub(super) fn stored_ts(ts: u64) -> i64 {
    i64::try_from(ts).unwrap_or(i64::MAX)
}

/// A time of the store as a Signal timestamp. A time before 1970 becomes 0.
pub(super) fn signal_ts(ts: i64) -> u64 {
    u64::try_from(ts).unwrap_or(0)
}

/// The clock of the Mac as a Signal timestamp, for the sent timestamp of a new message.
pub(super) fn now_ts() -> u64 {
    signal_ts(crate::model::now_ms())
}
