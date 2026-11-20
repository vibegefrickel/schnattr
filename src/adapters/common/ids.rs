//! Message and attachment ids (`<account>:<remote>:<network id>`, `…:a<index>`) and the
//! placeholder titles made from ids.

use anyhow::{Result, anyhow};

use crate::{adapter::permanent, model::ConvId};

/// `<account>:<remote>:<network id>`, the message id format that every adapter uses.
pub(crate) fn message_id(
    account: &str,
    remote: &str,
    network_id: impl std::fmt::Display,
) -> String {
    format!("{account}:{remote}:{network_id}")
}

/// `<message id>:a<index>`.
pub(crate) fn attachment_id(message_id: &str, index: usize) -> String {
    format!("{message_id}:a{index}")
}

/// `<message id>:a<index>` -> (message id, index), the inverse of [`attachment_id`].
pub(crate) fn attachment_parts(attachment_id: &str) -> Option<(&str, usize)> {
    let (message_id, index) = attachment_id.rsplit_once(":a")?;
    Some((message_id, index.parse().ok()?))
}

/// The network's own id at the end of a schnattr message id.
pub(crate) fn network_id(message_id: &str) -> Option<&str> {
    message_id.rsplit(':').next()
}

/// The network id behind `message_id`, which must be a message of `conv`. Anything else is a
/// wrong id and not worth a retry.
pub(crate) fn network_id_of<'a>(conv: &ConvId, message_id: &'a str) -> Result<&'a str> {
    network_id(message_id)
        .filter(|id| self::message_id(&conv.account, &conv.remote, id) == message_id)
        .ok_or_else(|| permanent(anyhow!("not a message of this chat: {message_id}")))
}

/// Titles that a better name replaces: truncated ids and group placeholders. A group placeholder is
/// `(group)` (Telegram) or `group ` and six hex digits (Signal), so a real title stays.
pub(crate) fn is_placeholder(title: &str) -> bool {
    title == "(group)"
        || (title.ends_with('…') && title.chars().count() <= 9)
        || title
            .strip_prefix("group ")
            .is_some_and(|rest| rest.len() == 6 && rest.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// A title that is only a phone number (`+` and digits): what an adapter shows while it knows no
/// name yet. This happens for example right after a restart. It never replaces a stored name.
pub(crate) fn is_phone_number(title: &str) -> bool {
    let digits = title.strip_prefix('+').unwrap_or(title);
    digits.len() >= 5 && digits.chars().all(|c| c.is_ascii_digit())
}

/// The first characters of a long id, for a name that we have nothing better for.
pub(crate) fn short_id(key: &str) -> String {
    format!("{}…", key.chars().take(8).collect::<String>())
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_bare_phone_number_counts_as_one() {
        assert!(is_phone_number("+4915100000002"));
        assert!(is_phone_number("4915100000002"));
        assert!(!is_phone_number("Alice Example"));
        assert!(!is_phone_number("+49 157"), "spaces make it a name");
        assert!(!is_phone_number("1234"), "too short");
        assert!(!is_phone_number("+"));
    }

    use super::*;
    use crate::adapter::is_permanent;

    #[test]
    fn attachment_ids_split_into_their_parts() {
        let id = attachment_id("telegram:4711:9", 2);
        assert_eq!(attachment_parts(&id), Some(("telegram:4711:9", 2)));
        assert_eq!(attachment_parts("telegram:4711:9"), None, "no suffix");
        assert_eq!(attachment_parts("telegram:4711:9:ax"), None, "no index");
    }

    #[test]
    fn network_id_of_accepts_only_messages_of_the_chat() {
        let conv = ConvId::new("telegram", "4711");
        assert_eq!(network_id_of(&conv, "telegram:4711:9").unwrap(), "9");
        let err = network_id_of(&conv, "telegram:4712:9").unwrap_err();
        assert!(is_permanent(&err), "{err:#}");
        network_id_of(&conv, "9").unwrap_err();
    }

    #[test]
    fn ids_round_trip() {
        let id = message_id("signal", "g:abc", 1700u64);
        assert_eq!(id, "signal:g:abc:1700");
        assert_eq!(network_id(&id), Some("1700"));
        assert_eq!(attachment_id(&id, 2), "signal:g:abc:1700:a2");
        assert_eq!(short_id("a8184d6c-1234"), "a8184d6c…");
        assert_eq!(short_id("ab"), "ab…");
        assert_eq!(short_id("日本語テキスト長い"), "日本語テキスト長…");
        assert!(is_placeholder("(group)"));
        assert!(is_placeholder("group 8d1d50"));
        assert!(!is_placeholder("group therapy"));
        assert!(!is_placeholder("group "));
        assert!(is_placeholder(&short_id("a8184d6c-1234")));
        assert!(!is_placeholder("Long Example Group Name…"));
    }
}
