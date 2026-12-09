//! Rows shared by the daemon and store tests: a Signal DM with Alice.

use super::{ConvKind, Conversation, Delivery, ME, Member, Message, MsgKind, Network, Receipt};

/// A receipt for the message `<sender>:<ts>`.
pub(crate) fn receipt(sender: &str, ts: i64) -> Receipt {
    Receipt {
        message_id: format!("{sender}:{ts}"),
        sender_id: sender.to_owned(),
        ts,
    }
}

/// Members without network ids, as a store row from before version 11 holds them.
pub(crate) fn members(names: &[&str]) -> Vec<Member> {
    names.iter().map(|name| Member::new("", *name)).collect()
}

/// The names of `members`, for tests that do not look at the ids.
pub(crate) fn names_of(members: &[Member]) -> Vec<&str> {
    members.iter().map(|m| m.name.as_str()).collect()
}

pub(crate) fn conv(id: &str) -> Conversation {
    Conversation::new(
        id.parse().expect("conversation id"),
        Network::Signal,
        ConvKind::Dm,
        "Alice",
    )
}

pub(crate) fn message(id: &str, conv: &str, ts: i64, from_me: bool, body: &str) -> Message {
    let (sender, sender_id) = if from_me {
        (ME, ME)
    } else {
        ("Alice", "alice-uuid")
    };
    Message {
        id: id.into(),
        conv: conv.parse().expect("conversation id"),
        ts,
        sender: sender.into(),
        sender_id: sender_id.into(),
        from_me,
        kind: MsgKind::Text,
        body: body.into(),
        reply_to: None,
        attachments: Vec::new(),
        reactions: Vec::new(),
        edited_at: None,
        delivery: Delivery::Delivered,
        poll: None,
    }
}
