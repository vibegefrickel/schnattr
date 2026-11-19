//! Telegram messages and reactions into the model.

use super::*;

#[test]
#[expect(clippy::many_single_char_names, reason = "fixture messages")]
fn maps_text_media_actions_and_delivery() {
    let m = to_message("telegram", &msg(5, false), None).unwrap();
    assert_eq!(m.id, "telegram:4711:5");
    assert_eq!(m.conv.to_string(), "telegram:4711");
    assert_eq!(
        (m.body.as_str(), m.kind, m.sender.as_str()),
        ("hello", MsgKind::Text, "Bea")
    );
    assert_eq!(m.delivery, Delivery::Delivered);

    let own = to_message("telegram", &msg(6, true), Some(6)).unwrap();
    assert_eq!(
        (own.sender.as_str(), own.delivery.clone()),
        ("me", Delivery::Read)
    );
    assert_eq!(
        to_message("telegram", &msg(7, true), Some(6))
            .unwrap()
            .delivery,
        Delivery::Sent
    );

    let mut reply = msg(8, false);
    reply.reply_to = Some(5);
    reply.edited_ms = Some(9_999);
    let r = to_message("telegram", &reply, None).unwrap();
    assert_eq!(r.reply_to.as_deref(), Some("telegram:4711:5"));
    assert_eq!(r.edited_at, Some(9_999));

    let mut photo = msg(9, false);
    photo.text.clear();
    photo.media = Some(TelegramMedia::Photo { size: Some(42) });
    let p = to_message("telegram", &photo, None).unwrap();
    assert_eq!(p.kind, MsgKind::Media);
    assert_eq!(p.attachments[0].id, "telegram:4711:9:a0");
    assert_eq!(p.attachments[0].mime, "image/jpeg");
    assert_eq!(p.attachments[0].remote_ref.as_deref(), Some("9"));

    let mut doc = msg(10, false);
    doc.media = Some(TelegramMedia::Document {
        name: Some("a.pdf".into()),
        mime: None,
        size: Some(1),
        width: None,
        height: None,
        duration_ms: None,
        animated: false,
    });
    let d = to_message("telegram", &doc, None).unwrap();
    assert_eq!(d.kind, MsgKind::Text, "caption keeps it a text message");
    assert_eq!(d.attachments[0].mime, "application/octet-stream");
    assert_eq!(d.attachments[0].filename.as_deref(), Some("a.pdf"));

    let mut poll = msg(12, false);
    poll.text.clear();
    poll.media = Some(TelegramMedia::Other("poll"));
    assert_eq!(to_message("telegram", &poll, None).unwrap().body, "[poll]");

    let mut action = msg(13, false);
    action.action = Some("renamed the group to X".into());
    let a = to_message("telegram", &action, None).unwrap();
    assert_eq!(
        (a.kind, a.body.as_str()),
        (MsgKind::System, "renamed the group to X")
    );

    let mut hidden = msg(14, false);
    hidden.action = Some(String::new());
    assert!(
        to_message("telegram", &hidden, None).is_none(),
        "unknown service messages are skipped"
    );

    let mut empty = msg(15, false);
    empty.text.clear();
    assert!(to_message("telegram", &empty, None).is_none());
}

#[test]
fn service_messages_are_described_or_hidden() {
    use grammers_client::tl::{enums::MessageAction as A, types};
    assert_eq!(
        describe_action(&A::ChatEditTitle(types::MessageActionChatEditTitle {
            title: "Example Group".into()
        })),
        "renamed the group to Example Group"
    );
    assert_eq!(describe_action(&A::PinMessage), "pinned a message");
    let create = A::ChatCreate(types::MessageActionChatCreate {
        title: "Crew".into(),
        users: Vec::new(),
    });
    assert_eq!(describe_action(&create), "created the group Crew");
    let add = A::ChatAddUser(types::MessageActionChatAddUser { users: vec![1] });
    assert_eq!(describe_action(&add), "added members");
    let remove = A::ChatDeleteUser(types::MessageActionChatDeleteUser { user_id: 1 });
    assert_eq!(describe_action(&remove), "removed a member");
    let join = A::ChatJoinedByLink(types::MessageActionChatJoinedByLink { inviter_id: 1 });
    assert_eq!(describe_action(&join), "joined via invite link");
    assert_eq!(
        describe_action(&A::HistoryClear),
        "",
        "unknown actions render as the empty string, which hides them"
    );
}

#[test]
fn reactions_name_who_reacted_and_count_the_rest() {
    let name = |id: i64| (id == 7).then(|| "Bob".to_owned());
    // Bob and two people that Telegram only counts gave 👍. Someone we cannot name gave 🔥.
    let raw = reactions(
        vec![counted("👍", 3, false), counted("🔥", 1, false)],
        Some(vec![reacted(7, "👍"), reacted(8, "🔥")]),
    );
    let got = reactions_of(&raw, ME, 5, name);
    assert_eq!(
        shown(&got),
        ["👍 Bob 7", "👍 +2 more ?👍", "🔥 +1 more ?🔥"]
    );
    assert_eq!((got[0].ts, got[1].ts), (2_000, 5), "the undated take `ts`");

    // A big group: counts only, nobody named.
    let big = reactions(vec![counted("❤️", 120, false)], None);
    assert_eq!(
        shown(&reactions_of(&big, ME, 5, name)),
        ["❤️ +120 more ?❤️"]
    );

    let other = |r: tl::enums::Reaction| {
        reactions(
            vec![
                tl::types::ReactionCount {
                    chosen_order: None,
                    reaction: r,
                    count: 1,
                }
                .into(),
            ],
            None,
        )
    };
    let custom = tl::types::ReactionCustomEmoji { document_id: 1 }.into();
    assert_eq!(
        shown(&reactions_of(&other(custom), ME, 5, name)),
        ["(custom) +1 more ?(custom)"]
    );
    assert_eq!(
        shown(&reactions_of(
            &other(tl::enums::Reaction::Paid),
            ME,
            5,
            name
        )),
        ["⭐ +1 more ?⭐"]
    );
    assert!(reactions_of(&other(tl::enums::Reaction::Empty), ME, 5, name).is_empty());
}

#[test]
fn our_own_reaction_is_me_however_telegram_marks_it() {
    let name = |_: i64| Some("Bob".to_owned());
    // Chosen by us but not listed (a big group): ours, and nobody else.
    let chosen = reactions(vec![counted("👍", 1, true)], None);
    assert_eq!(shown(&reactions_of(&chosen, ME, 5, name)), ["👍 me me"]);

    // Listed with the `my` flag and chosen: one entry, with its date.
    let mut mine = reacted(ME, "👍");
    let tl::enums::MessagePeerReaction::Reaction(r) = &mut mine;
    r.my = true;
    let listed = reactions(
        vec![counted("👍", 2, true)],
        Some(vec![mine, reacted(7, "👍")]),
    );
    let got = reactions_of(&listed, ME, 5, name);
    assert_eq!(shown(&got), ["👍 me me", "👍 Bob 7"]);
    assert_eq!(got[0].ts, 2_000);

    // A `min` list carries no flags. Our user id still says it is ours.
    let mut min = reactions(vec![counted("😂", 1, false)], Some(vec![reacted(ME, "😂")]));
    min.min = true;
    assert_eq!(shown(&reactions_of(&min, ME, 5, name)), ["😂 me me"]);
}
