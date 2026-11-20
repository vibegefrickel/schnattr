//! The first unread message of a loaded page, for the "new" rule.

use crate::model::Message;

/// How many of `unread` incoming messages lie before `messages`, beyond the oldest loaded one.
pub(crate) fn unread_before(messages: &[Message], unread: u32) -> u32 {
    let incoming = messages.iter().filter(|m| !m.from_me).count();
    unread.saturating_sub(u32::try_from(incoming).unwrap_or(u32::MAX))
}

/// The first of the last `unread` incoming messages. When fewer are loaded, the oldest loaded
/// one, because the rest of the unread ones lie before it.
pub(crate) fn first_unread(messages: &[Message], unread: u32) -> Option<&Message> {
    let n = (unread as usize).checked_sub(1)?;
    messages
        .iter()
        .rev()
        .filter(|m| !m.from_me)
        .nth(n)
        .or_else(|| messages.first())
}
