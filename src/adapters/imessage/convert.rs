//! chat.db rows -> schnattr messages and reactions, the typedstream `attributedBody` included.

use anyhow::Result;
use sqlx::{
    Row,
    sqlite::{SqlitePool, SqliteRow},
};

use crate::{
    adapter::{AdapterContext, Event},
    model::{Author, Delivery, Message, MsgKind, Reaction},
};

use crabstep::TypedStreamDeserializer;

use super::{
    ids::{apple_to_unix_ms, conv_id, message_id},
    media::load_attachments,
    session::ChatRow,
};

pub(super) async fn convert(
    ctx: &AdapterContext,
    pool: &SqlitePool,
    chat: &ChatRow,
    r: &SqliteRow,
) -> Result<Vec<Event>> {
    let conv = conv_id(ctx, chat);
    let guid: String = r.get("guid");
    let from_me = r.get::<i64, _>("is_from_me") == 1;
    let handle: Option<String> = r.get("handle");
    let name = handle
        .as_deref()
        .map_or_else(|| "?".into(), |h| ctx.contacts.display(h));
    let author = Author::of(from_me, name, handle.unwrap_or_default());
    let ts = apple_to_unix_ms(r.get("date"));

    // Tapbacks are reactions on another message, never messages of their own.
    let assoc_type = int(r, "assoc_type");
    if is_tapback(assoc_type) {
        let assoc_guid: Option<String> = r.get("assoc_guid");
        let assoc_emoji: Option<String> = r.get("assoc_emoji");
        let Some((emoji, removed, target)) =
            tapback(assoc_type, assoc_guid.as_deref(), assoc_emoji.as_deref())
        else {
            return Ok(vec![]);
        };
        return Ok(vec![Event::Reaction {
            conv,
            message_id: message_id(ctx, chat, &target),
            reaction: Reaction::new(emoji, author, ts),
            removed,
        }]);
    }

    let text_col: Option<String> = r.get("text");
    let blob: Option<Vec<u8>> = r.get("body");
    let text = body_text(text_col, blob.as_deref()).unwrap_or_default();
    let text = text.replace('\u{fffc}', "").trim().to_owned(); // object replacement chars mark attachment slots

    let item_type: i64 = r.get("item_type");
    let group_action = int(r, "group_action_type");
    let mut kind = MsgKind::Text;
    let mut body = text;
    if item_type != 0 || group_action != 0 {
        kind = MsgKind::System;
        if body.is_empty() {
            let title: Option<String> = r.get("group_title");
            body = system_text(item_type, group_action, title.as_deref());
        }
    }

    let id = message_id(ctx, chat, &guid);
    let retracted = int(r, "date_retracted") > 0;
    let attachments = if retracted || r.get::<i64, _>("has_att") != 1 {
        Vec::new()
    } else {
        load_attachments(pool, &ctx.media_dir, &id, r.get("rowid")).await?
    };
    if retracted {
        // Unsent in Messages: keep a tombstone, so that the timeline shows that something was here.
        kind = MsgKind::Deleted;
        body.clear();
    } else if kind == MsgKind::Text && body.is_empty() && !attachments.is_empty() {
        kind = MsgKind::Media;
    } else if kind == MsgKind::Text && body.is_empty() && attachments.is_empty() {
        return Ok(vec![]); // nothing we can show (for example, an undecodable balloon payload)
    }

    let delivery = if from_me {
        delivery(
            int(r, "error"),
            int(r, "date_read"),
            int(r, "date_delivered"),
            int(r, "is_sent"),
        )
    } else {
        Delivery::Delivered
    };
    let edited = int(r, "date_edited");
    let reply_to: Option<String> = r.get("reply_to");

    Ok(vec![Event::Message(Message {
        reply_to: reply_to.map(|g| message_id(ctx, chat, &g)),
        attachments,
        edited_at: (edited > 0).then(|| apple_to_unix_ms(edited)),
        delivery,
        ..Message::new(id, conv, ts, author, kind, body)
    })])
}

/// A nullable integer column, NULL as 0.
fn int(r: &SqliteRow, column: &str) -> i64 {
    r.get::<Option<i64>, _>(column).unwrap_or(0)
}

/// `associated_message_type` 2000-2006 adds a tapback, 3000-3006 removes one.
pub(super) fn is_tapback(assoc_type: i64) -> bool {
    (2000..=2006).contains(&assoc_type) || (3000..=3006).contains(&assoc_type)
}

/// A tapback row as (emoji, removed, target message guid). `assoc_guid` looks like `p:0/GUID`
/// or `bp:GUID`. Custom emoji tapbacks (type 6) carry the emoji in `assoc_emoji`.
pub(super) fn tapback(
    assoc_type: i64,
    assoc_guid: Option<&str>,
    assoc_emoji: Option<&str>,
) -> Option<(String, bool, String)> {
    if !is_tapback(assoc_type) {
        return None;
    }
    let target = assoc_guid?;
    let target = target.rsplit(['/', ':']).next().unwrap_or(target);
    let emoji = match assoc_type % 1000 {
        0 => "❤️",
        1 => "👍",
        2 => "👎",
        3 => "😂",
        4 => "‼️",
        5 => "❓",
        _ => assoc_emoji?,
    };
    Some((emoji.to_owned(), assoc_type >= 3000, target.to_owned()))
}

/// Body of a group event row that has no text of its own.
pub(super) fn system_text(item_type: i64, group_action: i64, group_title: Option<&str>) -> String {
    match (item_type, group_action) {
        (2, _) => format!("renamed the group to {}", group_title.unwrap_or_default()),
        (1, 0) => "added a participant".to_owned(),
        (1, 1) => "removed a participant".to_owned(),
        (3, _) => "left the group".to_owned(),
        _ => format!("group event {item_type}/{group_action}"),
    }
}

/// Delivery state of an outgoing row from its error, read, delivered and sent columns.
pub(super) fn delivery(error: i64, date_read: i64, date_delivered: i64, is_sent: i64) -> Delivery {
    if error != 0 {
        Delivery::Failed(format!("error {error}"))
    } else if date_read > 0 {
        Delivery::Read
    } else if date_delivered > 0 {
        Delivery::Delivered
    } else if is_sent == 1 {
        Delivery::Sent
    } else {
        Delivery::Pending
    }
}

/// The text from the `attributedBody` typedstream, or the legacy `text` column without a
/// typedstream.
pub fn body_text(text: Option<String>, blob: Option<&[u8]>) -> Option<String> {
    if let Some(bytes) = blob {
        let mut ts = TypedStreamDeserializer::new(bytes);
        if let Ok(iter) = ts.iter_root() {
            for prop in iter {
                if let Some(s) = prop.as_string() {
                    return Some(s.to_owned());
                }
            }
        }
    }
    text
}
