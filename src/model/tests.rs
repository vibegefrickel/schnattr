use super::*;

#[test]
fn every_network_but_imessage_says_where_to_remove_the_device() {
    for network in [
        Network::Signal,
        Network::Whatsapp,
        Network::Telegram,
        Network::Slack,
    ] {
        assert!(
            network
                .unlink_hint()
                .is_some_and(|hint| hint.contains("remove") || hint.contains("end the session")),
            "{network:?}"
        );
    }
    assert_eq!(
        Network::Slack.unlink_hint(),
        Some("remove the schnattr app from the workspace")
    );
    assert_eq!(Network::Imessage.unlink_hint(), None);
}

#[test]
fn conv_id_round_trips_and_keeps_colons_in_the_remote() {
    let id: ConvId = "signal:g:abc:def".parse().unwrap();
    assert_eq!(id.account, "signal");
    assert_eq!(id.remote, "g:abc:def");
    assert_eq!(id.to_string(), "signal:g:abc:def");
    assert_eq!(id, ConvId::new("signal", "g:abc:def"));
    assert_eq!(id.to_string().parse::<ConvId>().unwrap(), id);
    let slack: ConvId = "slack.acme:C123".parse().unwrap();
    assert_eq!(
        (slack.account.as_str(), slack.remote.as_str()),
        ("slack.acme", "C123"),
        "per-workspace accounts carry a dot"
    );
    assert_eq!(slack.to_string(), "slack.acme:C123");
}

#[test]
fn conv_id_rejects_missing_or_empty_halves() {
    for bad in ["nocolon", ":x", "x:", ":", ""] {
        let err = bad.parse::<ConvId>().unwrap_err();
        assert!(err.contains("account:remote"), "{bad:?}: {err}");
    }
}

#[test]
fn conv_ids_order_by_account_then_remote() {
    let mut ids: Vec<ConvId> = ["telegram:1", "signal:b", "signal:a"]
        .iter()
        .map(|s| s.parse().unwrap())
        .collect();
    ids.sort();
    let sorted: Vec<String> = ids.iter().map(ToString::to_string).collect();
    assert_eq!(sorted, ["signal:a", "signal:b", "telegram:1"]);
}

#[test]
fn conv_kind_parses_its_own_names_only() {
    assert_eq!("group".parse::<ConvKind>().unwrap(), ConvKind::Group);
    assert_eq!("dm".parse::<ConvKind>().unwrap(), ConvKind::Dm);
    assert_eq!(
        ConvKind::Group.as_str().parse::<ConvKind>().unwrap(),
        ConvKind::Group
    );
    assert!("x".parse::<ConvKind>().is_err());
    assert!("DM".parse::<ConvKind>().is_err());
}

#[test]
fn network_names_match_serde_and_are_unique() {
    for n in Network::ALL {
        let json = serde_json::to_string(&n).unwrap();
        assert_eq!(json, format!("\"{}\"", n.name()));
        assert!(!n.icon().is_empty());
    }
    let mut names: Vec<&str> = Network::ALL.iter().map(|n| n.name()).collect();
    names.dedup();
    assert_eq!(names.len(), Network::ALL.len());
}

#[test]
fn human_size_switches_units_at_powers_of_1024() {
    assert_eq!(human_size(0), "0 B");
    assert_eq!(human_size(1023), "1023 B");
    assert_eq!(human_size(1024), "1.0 KB");
    assert_eq!(human_size(1536), "1.5 KB");
    assert_eq!(human_size(1024 * 1024 - 1), "1024.0 KB");
    assert_eq!(human_size(5 * 1024 * 1024), "5.0 MB");
    assert_eq!(human_size(1 << 30), "1.0 GB");
    assert_eq!(human_size(1 << 40), "1.0 TB");
    assert_eq!(human_size(1 << 50), "1024.0 TB", "TB is the largest unit");
}

#[test]
fn attachments_are_images_unless_svg() {
    assert!(Attachment::new("a".into(), "image/heic").is_image());
    assert!(Attachment::new("a".into(), "image/png").is_image());
    assert!(!Attachment::new("a".into(), "image/svg+xml").is_image());
    assert!(!Attachment::new("a".into(), "video/mp4").is_image());
    assert!(!Attachment::new("a".into(), "application/octet-stream").is_image());
}

#[test]
fn the_long_text_of_a_signal_message_is_known_by_its_type() {
    assert!(Attachment::new("a".into(), "text/x-signal-plain").is_long_text());
    assert!(is_long_text_mime("Text/X-Signal-Plain; charset=utf-8"));
    assert!(!is_long_text_mime("text/plain"));
    assert!(!Attachment::new("a".into(), "application/octet-stream").is_long_text());
}

#[test]
fn attachment_display_name_prefers_filename_then_path_then_mime() {
    let named = Attachment {
        filename: Some("holiday.jpg".into()),
        local_path: Some("/tmp/x/IMG_1.HEIC".into()),
        ..Attachment::new("a".into(), "image/heic")
    };
    assert_eq!(named.display_name(), "holiday.jpg");
    let from_path = Attachment {
        local_path: Some("/tmp/x/IMG_1.HEIC".into()),
        ..Attachment::new("a".into(), "image/heic")
    };
    assert_eq!(from_path.display_name(), "IMG_1.HEIC");
    assert_eq!(
        Attachment::new("a".into(), "application/pdf").display_name(),
        "application/pdf"
    );
}

#[test]
fn new_attachment_knows_only_id_and_mime() {
    let a = Attachment::new("signal:x:1:a0".into(), "image/png");
    assert_eq!(a.id, "signal:x:1:a0");
    assert_eq!(a.mime, "image/png");
    assert!(a.size.is_none() && a.filename.is_none() && a.local_path.is_none());
    assert!(a.width.is_none() && a.height.is_none() && a.duration_ms.is_none());
    assert!(a.thumbnail.is_none() && a.remote_ref.is_none());
}

#[test]
fn own_messages_are_text_or_media_by_attachments() {
    let conv: ConvId = "signal:+49".parse().unwrap();
    let text = Message::own(
        conv.clone(),
        "signal:+49:1".into(),
        10,
        "hi".into(),
        None,
        vec![],
    );
    assert_eq!(text.kind, MsgKind::Text);
    assert!(text.from_me);
    assert_eq!(text.sender, ME);
    assert_eq!(text.sender_id, ME);
    assert_eq!(text.delivery, Delivery::Sent);
    assert!(text.reactions.is_empty() && text.edited_at.is_none());
    let media = Message::own(
        conv,
        "signal:+49:2".into(),
        11,
        String::new(),
        Some("signal:+49:1".into()),
        vec![Attachment::new("signal:+49:2:a0".into(), "image/png")],
    );
    assert_eq!(media.kind, MsgKind::Media);
    assert_eq!(media.reply_to.as_deref(), Some("signal:+49:1"));
    assert_eq!(media.attachments.len(), 1);
}

#[test]
fn tombstones_keep_the_network_sender_unless_from_me() {
    let conv: ConvId = "signal:+49".parse().unwrap();
    let theirs = Message::tombstone(
        "signal:+49:1".into(),
        conv.clone(),
        10,
        Author::of(false, "Alice", "alice-uuid"),
    );
    assert_eq!(theirs.kind, MsgKind::Deleted);
    assert_eq!(theirs.sender, "Alice");
    assert_eq!(theirs.sender_id, "alice-uuid");
    assert_eq!(theirs.delivery, Delivery::Delivered);
    assert!(theirs.body.is_empty() && theirs.attachments.is_empty());
    let mine = Message::tombstone(
        "signal:+49:2".into(),
        conv,
        11,
        Author::of(true, "Me", "own-network-id"),
    );
    assert!(mine.from_me);
    assert_eq!(
        (mine.sender.as_str(), mine.sender_id.as_str()),
        (ME, ME),
        "ours dedupe under the ME key, whatever the network called us"
    );
    assert_eq!(mine.delivery, Delivery::Sent);
}

#[test]
fn authors_decide_sender_ownership_and_delivery() {
    let conv: ConvId = "signal:+49".parse().unwrap();
    let theirs = Message::new(
        "signal:+49:1".into(),
        conv.clone(),
        10,
        Author::of(false, "Alice", "alice-uuid"),
        MsgKind::Text,
        "hi".into(),
    );
    assert_eq!(
        (
            theirs.sender.as_str(),
            theirs.sender_id.as_str(),
            theirs.from_me
        ),
        ("Alice", "alice-uuid", false)
    );
    assert_eq!(theirs.delivery, Delivery::Delivered);
    assert!(theirs.reply_to.is_none() && theirs.edited_at.is_none());
    let mine = Message::new(
        "signal:+49:2".into(),
        conv,
        11,
        Author::Me,
        MsgKind::Text,
        "yo".into(),
    );
    assert!(mine.from_me && mine.sender_id == ME && mine.delivery == Delivery::Sent);
    let r = Reaction::new("👍", Author::of(true, "anything", "own-aci"), 5);
    assert_eq!((r.sender.as_str(), r.sender_id.as_str(), r.ts), (ME, ME, 5));
    let r = Reaction::new("👍", Author::of(false, "Bob", "bob-id"), 6);
    assert_eq!((r.sender.as_str(), r.sender_id.as_str()), ("Bob", "bob-id"));
}

#[test]
fn new_conversation_is_writable_and_quiet() {
    let c = fixtures::conv("signal:+49");
    assert_eq!(c.id.to_string(), "signal:+49");
    assert!(c.can_send && !c.muted);
    assert_eq!((c.unread, c.last_activity), (0, 0));
    assert!(c.participants.is_empty() && c.participants_count.is_none() && c.avatar.is_none());
}

#[test]
fn now_ms_is_a_recent_unix_millisecond_timestamp() {
    let t = now_ms();
    assert!(t > 1_700_000_000_000, "{t}");
    assert!(now_ms() >= t);
}
