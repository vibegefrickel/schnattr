//! Message JSON as schnattr messages: subtypes, files, reactions, text, emoji and names.

use super::*;

#[test]
fn plain_own_and_me_messages_convert_with_names_and_exact_ids() {
    let names = directory();
    let msg = convert(
        &names,
        r#"{"type":"message","user":"U1","text":"hi <@U2> &amp; <#C9>","ts":"1712345678.123456"}"#,
    )
    .unwrap();
    assert_eq!(msg.id, "slack.acme:C1:1712345678.123456");
    assert_eq!(msg.conv, ConvId::new("slack.acme", "C1"));
    assert_eq!(msg.ts, 1_712_345_678_123);
    assert_eq!(
        (msg.sender.as_str(), msg.sender_id.as_str(), msg.from_me),
        ("Alice", "U1", false)
    );
    assert_eq!(
        (msg.kind, msg.body.as_str()),
        (MsgKind::Text, "hi @Bob Brown & #random")
    );
    assert!(msg.reply_to.is_none() && msg.edited_at.is_none() && msg.attachments.is_empty());
    let own = convert(
        &names,
        r#"{"user":"U0456","text":"mine","ts":"1712345679.000100"}"#,
    )
    .unwrap();
    assert!(own.from_me);
    assert_eq!((own.sender.as_str(), own.sender_id.as_str()), (ME, ME));
    let me = convert(
        &names,
        r#"{"subtype":"me_message","user":"U2","text":"waves","ts":"1712345680.000000"}"#,
    )
    .unwrap();
    assert_eq!(
        (me.kind, me.body.as_str(), me.sender.as_str()),
        (MsgKind::Text, "waves", "Bob Brown")
    );
    assert!(convert(&names, r#"{"user":"U1","text":"x","ts":"soon"}"#).is_none());
}

#[test]
fn app_messages_mark_the_app_name_and_take_attachment_text() {
    let names = directory();
    let ci = convert(
        &names,
        r#"{"subtype":"bot_message","bot_id":"B1","username":"CI","text":"build ok",
            "ts":"1712345678.000001"}"#,
    )
    .unwrap();
    assert_eq!(
        (ci.sender.as_str(), ci.sender_id.as_str(), ci.kind),
        ("CI (app)", "B1", MsgKind::Text)
    );
    let app = convert(
        &names,
        r#"{"subtype":"bot_message","bot_id":"B2","bot_profile":{"name":"Jira"},"text":"",
            "attachments":[{"fallback":"[PROJ-1] Fix &lt;it&gt;"}],"ts":"1712345678.000002"}"#,
    )
    .unwrap();
    assert_eq!(
        (app.sender.as_str(), app.body.as_str()),
        ("Jira (app)", "[PROJ-1] Fix <it>")
    );
}

const FILES: &str = r#"[
    {"id":"F1","name":"cat.png","title":"cat","mimetype":"image/png","filetype":"png",
     "mode":"hosted","size":2048,"original_w":640,"original_h":480,
     "url_private":"https://files.slack.com/files-pri/T0-F1/cat.png",
     "url_private_download":"https://files.slack.com/files-pri/T0-F1/download/cat.png",
     "thumb_720":"https://files.slack.com/files-tmb/T0-F1-x/cat_720.png"},
    {"id":"F2","name":"","title":"Spec","filetype":"quip","mode":"hosted",
     "permalink":"https://acme.slack.com/docs/T0/F2"},
    {"id":"F3","mode":"tombstone"},
    {"id":"F4","name":"notes","mimetype":"","size":5,
     "url_private":"https://files.slack.com/files-pri/T0-F4/notes"}
]"#;

#[test]
fn files_become_attachments_with_a_download_handle() {
    let files: Vec<FileJson> = serde_json::from_str(FILES).unwrap();
    let (atts, links) = attachments_of("slack.acme:C1:1712345678.123456", &files);
    assert_eq!(links, ["Spec: https://acme.slack.com/docs/T0/F2"]);
    assert_eq!(
        atts.len(),
        2,
        "the deleted file and the canvas are no attachments"
    );
    let cat = &atts[0];
    assert_eq!(cat.id, "slack.acme:C1:1712345678.123456:a0");
    assert_eq!(
        (cat.mime.as_str(), cat.size, cat.width, cat.height),
        ("image/png", Some(2048), Some(640), Some(480))
    );
    assert_eq!(cat.filename.as_deref(), Some("cat.png"));
    assert_eq!(
        cat.remote_ref.as_deref(),
        Some("F1 https://files.slack.com/files-pri/T0-F1/download/cat.png")
    );
    let notes = &atts[1];
    assert_eq!(notes.id, "slack.acme:C1:1712345678.123456:a1");
    assert_eq!(notes.mime, "application/octet-stream");
    assert_eq!(
        notes.remote_ref.as_deref().and_then(parse_remote_ref),
        Some(("F4", "https://files.slack.com/files-pri/T0-F4/notes")),
        "url_private when there is no download URL"
    );

    let names = directory();
    let shared = format!(
        r#"{{"subtype":"file_share","user":"U1","text":"look","ts":"1712345678.123456","files":{FILES}}}"#
    );
    let msg = convert(&names, &shared).unwrap();
    assert_eq!(msg.kind, MsgKind::Media);
    assert_eq!(msg.body, "look\nSpec: https://acme.slack.com/docs/T0/F2");
    assert_eq!(msg.attachments.len(), 2);
}

#[test]
fn remote_refs_attachment_ids_and_ts_order_parse_back() {
    let url = "https://files.slack.com/files-pri/T0-F0AB/download/a.pdf";
    assert_eq!(
        parse_remote_ref(&remote_ref("F0AB", url)),
        Some(("F0AB", url))
    );
    assert_eq!(parse_remote_ref("F0AB "), Some(("F0AB", "")));
    assert_eq!(parse_remote_ref("F0AB"), Some(("F0AB", "")));
    assert_eq!(parse_remote_ref(" "), None);
    assert!(is_newer("1712345678.000010", "1712345678.000009"));
    assert!(is_newer("1712345679", "1712345678.999999"));
    assert!(is_newer("1.0", "") && !is_newer("", "1.0") && !is_newer("1.0", "1.000000"));
    assert_eq!(thread_parent("2.0", "1.0"), Some("1.0"));
    assert_eq!(thread_parent("1.0", "1.0"), None);
    assert_eq!(thread_parent("2.0", ""), None);
}

#[test]
fn thread_replies_point_at_their_parent_and_broadcasts_do_not_duplicate() {
    let names = directory();
    let parent = convert(
        &names,
        r#"{"user":"U1","text":"q","ts":"1712345600.000100","thread_ts":"1712345600.000100",
            "reply_count":2}"#,
    )
    .unwrap();
    assert!(parent.reply_to.is_none());
    let reply = convert(
        &names,
        r#"{"user":"U2","text":"a","ts":"1712345601.000200","thread_ts":"1712345600.000100",
            "parent_user_id":"U1"}"#,
    )
    .unwrap();
    assert_eq!(reply.reply_to.as_deref(), Some(parent.id.as_str()));
    // The history shows a broadcast with its subtype, the thread lists the same reply.
    let in_history = convert(
        &names,
        r#"{"subtype":"thread_broadcast","user":"U2","text":"also here","ts":"1712345602.000300",
            "thread_ts":"1712345600.000100"}"#,
    )
    .unwrap();
    let in_thread = convert(
        &names,
        r#"{"user":"U2","text":"also here","ts":"1712345602.000300","thread_ts":"1712345600.000100"}"#,
    )
    .unwrap();
    assert_eq!(in_history.id, in_thread.id, "one message, not two");
    assert_eq!(in_history.reply_to, in_thread.reply_to);
    assert_eq!(in_history.kind, MsgKind::Text);
}

#[test]
fn edits_and_deletes_become_edited_messages_and_tombstones() {
    let names = directory();
    let changed = convert(
        &names,
        r#"{"type":"message","subtype":"message_changed","hidden":true,"ts":"1712345700.000000",
            "message":{"type":"message","user":"U1","text":"fixed","ts":"1712345678.123456",
                       "edited":{"user":"U1","ts":"1712345690.500000"}},
            "previous_message":{"type":"message","user":"U1","text":"fxied","ts":"1712345678.123456"}}"#,
    )
    .unwrap();
    assert_eq!(changed.id, "slack.acme:C1:1712345678.123456");
    assert_eq!(
        (changed.body.as_str(), changed.edited_at),
        ("fixed", Some(1_712_345_690_500))
    );
    let deleted = convert(
        &names,
        r#"{"subtype":"message_deleted","hidden":true,"deleted_ts":"1712345678.123456",
            "ts":"1712345800.000000",
            "previous_message":{"user":"U0456","text":"oops","ts":"1712345678.123456"}}"#,
    )
    .unwrap();
    assert_eq!(deleted.id, "slack.acme:C1:1712345678.123456");
    assert_eq!(deleted.kind, MsgKind::Deleted);
    assert!(deleted.from_me && deleted.body.is_empty());
    assert_eq!(deleted.ts, 1_712_345_678_123);
    let parent_gone = convert(
        &names,
        r#"{"subtype":"tombstone","user":"USLACKBOT","text":"This message was deleted.",
            "ts":"1712345600.000100","thread_ts":"1712345600.000100","reply_count":1}"#,
    )
    .unwrap();
    assert_eq!(parent_gone.kind, MsgKind::Deleted);
    assert!(
        convert(
            &names,
            r#"{"subtype":"message_replied","ts":"1712345601.000000","hidden":true,
                "message":{"user":"U1","text":"q","ts":"1712345600.000100","reply_count":3}}"#
        )
        .is_none()
    );
}

#[test]
fn joins_and_topics_are_system_lines_and_blocks_stand_in_for_missing_text() {
    let names = directory();
    let join = convert(
        &names,
        r#"{"subtype":"channel_join","user":"U1","text":"<@U1> has joined the channel",
            "ts":"1712345678.000001"}"#,
    )
    .unwrap();
    assert_eq!(
        (join.kind, join.body.as_str()),
        (MsgKind::System, "@Alice has joined the channel")
    );
    let topic = convert(
        &names,
        r#"{"subtype":"channel_topic","user":"U2","text":"set the channel topic: Launch :rocket:",
            "topic":"Launch","ts":"1712345678.000002"}"#,
    )
    .unwrap();
    assert_eq!(
        (topic.kind, topic.body.as_str()),
        (MsgKind::System, "set the channel topic: Launch 🚀")
    );
    let rich = convert(
        &names,
        r#"{"user":"U1","text":"","ts":"1712345678.000003","blocks":[{"type":"rich_text",
            "block_id":"b1","elements":[
              {"type":"rich_text_section","elements":[{"type":"text","text":"Hello "},
                {"type":"user","user_id":"U2"},{"type":"text","text":" see "},
                {"type":"link","url":"https://example.com"},{"type":"emoji","name":"wave"}]},
              {"type":"rich_text_list","style":"bullet","elements":[
                {"type":"rich_text_section","elements":[{"type":"text","text":"one"}]},
                {"type":"rich_text_section","elements":[{"type":"text","text":"two"}]}]}]}]}"#,
    )
    .unwrap();
    assert_eq!(
        rich.body,
        "Hello @Bob Brown see https://example.com👋\n- one\n- two"
    );
    let section = convert(
        &names,
        r#"{"bot_id":"B1","subtype":"bot_message","text":"","ts":"1712345678.000004","blocks":[
            {"type":"header","text":{"type":"plain_text","text":"Release"}},
            {"type":"section","text":{"type":"mrkdwn","text":"*v2* is out <https://x.org/r|notes>"}}]}"#,
    )
    .unwrap();
    assert_eq!(section.body, "Release\n*v2* is out notes (https://x.org/r)");
    assert!(
        convert(
            &names,
            r#"{"user":"U1","text":"","ts":"1712345678.000005"}"#
        )
        .is_none(),
        "nothing to show"
    );
}

#[test]
fn reactions_carry_skin_tones_our_own_and_custom_names() {
    let names = directory();
    let msg = convert(
        &names,
        r#"{"user":"U1","text":"ship it","ts":"1712345678.123456","reactions":[
            {"name":"+1::skin-tone-3","users":["U2","U0456"],"count":2},
            {"name":"partyparrot","users":["U1"],"count":1},
            {"name":"shipit","users":["U2"],"count":1}]}"#,
    )
    .unwrap();
    let thumbs = "\u{1F44D}\u{1F3FC}";
    let squirrel = emoji_of(&names, "squirrel");
    let got: Vec<(&str, &str, &str)> = msg
        .reactions
        .iter()
        .map(|r| (r.emoji.as_str(), r.sender.as_str(), r.sender_id.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            (thumbs, "Bob Brown", "U2"),
            (thumbs, ME, ME),
            (":partyparrot:", "Alice", "U1"),
            (squirrel.as_str(), "Bob Brown", "U2"),
        ]
    );
    assert!(msg.reactions.iter().all(|r| r.ts == msg.ts));
}

#[test]
fn a_popular_reaction_counts_the_reactors_slack_did_not_list() {
    let names = directory();
    let msg = convert(
        &names,
        r#"{"user":"U1","text":"wow","ts":"1712345678.123456","reactions":[
            {"name":"+1","users":["U2"],"count":4},
            {"name":"shipit","users":["U2"],"count":1}]}"#,
    )
    .unwrap();
    let got: Vec<(&str, &str)> = msg
        .reactions
        .iter()
        .map(|r| (r.sender.as_str(), r.sender_id.as_str()))
        .collect();
    assert_eq!(
        got,
        [("Bob Brown", "U2"), ("+3 more", "?+1"), ("Bob Brown", "U2")],
        "one stand-in per emoji, its id unique per emoji"
    );
}

#[test]
fn mrkdwn_becomes_plain_text() {
    let names = directory();
    for (text, plain) in [
        ("<@U1> and <@U7>", "@Alice and @U7"),
        ("<@U7|carol>", "@carol"),
        ("<#C9> <#C8|general> <#C7|>", "#random #general #C7"),
        (
            "<!here> <!channel> <!everyone> <!here|here>",
            "@here @channel @everyone @here",
        ),
        ("<!subteam^S0123|@devs> <!subteam^S0456>", "@devs @group"),
        ("<!date^1392734382^{date_num}|2014-02-18>", "2014-02-18"),
        (
            "<https://example.com|example.com> <https://example.com/a?b=1&amp;c=2|the docs>",
            "example.com the docs (https://example.com/a?b=1&c=2)",
        ),
        (
            "<https://x.org> <mailto:a@b.de|a@b.de>",
            "https://x.org a@b.de",
        ),
        ("a &lt;b&gt; &amp;amp; c", "a <b> &amp; c"),
        ("*bold _it_* ~gone~ `code`", "*bold _it_* ~gone~ `code`"),
        (
            "nice :+1: at 12:30:00 :partyparrot: :thumbsup::skin-tone-4: :shipit:",
            "nice \u{1F44D} at 12:30:00 :partyparrot: \u{1F44D}\u{1F3FD} \u{1F43F}\u{FE0F}",
        ),
        ("1 <2", "1 <2"),
    ] {
        assert_eq!(plain_text(&names, text), plain, "{text}");
    }
}

#[test]
fn shortcodes_become_emoji_with_skin_tones() {
    let names = directory();
    for (name, emoji) in [
        ("thumbsup", "\u{1F44D}"),
        ("+1::skin-tone-2", "\u{1F44D}\u{1F3FB}"),
        ("v::skin-tone-6", "\u{270C}\u{1F3FF}"),
        (
            "man-shrugging::skin-tone-3",
            "\u{1F937}\u{1F3FC}\u{200D}\u{2642}\u{FE0F}",
        ),
        ("thumbsup::skin-tone-9", "\u{1F44D}"),
        ("partyparrot", ":partyparrot:"),
        ("unknown_thing::skin-tone-2", ":unknown_thing::skin-tone-2:"),
    ] {
        assert_eq!(emoji_of(&names, name), emoji, "{name}");
    }
    assert_eq!(
        emoji_of(&names, "shipit"),
        emoji_of(&names, "squirrel"),
        "alias"
    );
}

#[test]
fn names_prefer_contacts_then_what_slack_shows() {
    let contacts = Contacts::default();
    contacts.insert("carol@example.com", "Carol from Contacts");
    let names = Directory::default();
    let user = |json: &str| serde_json::from_str::<UserJson>(json).unwrap();
    names.remember_user(
        &user(r#"{"id":"U3","name":"carol","profile":{"display_name":"cc","email":"carol@example.com"}}"#),
        &contacts,
    );
    assert_eq!(names.user_name("U3"), "Carol from Contacts");
    names.remember_user(
        &user(r#"{"id":"U4","name":"dan","profile":{"display_name":"Dan","email":"dan@example.com"}}"#),
        &contacts,
    );
    assert_eq!(names.user_name("U4"), "Dan");
    assert_eq!(
        display_name(&user(
            r#"{"id":"U5","name":"eve","real_name":"Eve E","profile":{"display_name":" ","real_name":""}}"#
        )),
        "Eve E"
    );
    assert_eq!(display_name(&user(r#"{"id":"U6"}"#)), "U6");
    assert_eq!(names.user_name("U9"), "U9", "unknown ids stay ids");
    assert!(!names.knows_user("U9"));
    names.not_found("U9");
    assert!(names.knows_user("U9"), "asked once");
    assert_eq!(mpim_title("mpdm-me--alice--bob-1", "me"), "alice, bob");
    assert_eq!(mpim_title("mpdm-alice--bob-12", "carol"), "alice, bob");
}

#[test]
fn user_ids_collect_authors_mentions_and_reactors() {
    let m: MessageJson = serde_json::from_str(
        r#"{"user":"U1","text":"hi <@U2> and <@U3|c>","reactions":[{"name":"x","users":["U4"]}],
            "ts":"1.0"}"#,
    )
    .unwrap();
    assert_eq!(
        user_ids(&m),
        BTreeSet::from(["U1", "U2", "U3", "U4"].map(String::from))
    );
    // Rich-text blocks name users as elements, at any depth.
    let m: MessageJson = serde_json::from_str(
        r#"{"user":"U1","text":"","ts":"1.0","blocks":[{"type":"rich_text","elements":[
            {"type":"rich_text_section","elements":[{"type":"user","user_id":"U5"}]},
            {"type":"rich_text_quote","elements":[{"type":"text","text":"x"},
                {"type":"user","user_id":"U6"}]}]}]}"#,
    )
    .unwrap();
    assert_eq!(
        user_ids(&m),
        BTreeSet::from(["U1", "U5", "U6"].map(String::from))
    );
}

#[test]
fn every_person_is_a_chat_and_a_dm_is_filed_under_its_person() {
    let listed: Vec<ChannelJson> = serde_json::from_str(
        r#"[{"id":"C2","name":"random","is_channel":true},
            {"id":"D1","is_im":true,"user":"U1"},
            {"id":"G2","name":"secret","is_group":true,"is_private":true},
            {"id":"G1","name":"mpdm-me--alice--bob-1","is_mpim":true,"is_private":true},
            {"id":"DB","is_im":true,"user":"B1"}]"#,
    )
    .unwrap();
    let mut ranked = listed.clone();
    ranked.sort_by_key(rank);
    let ids: Vec<&str> = ranked.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids,
        ["D1", "DB", "G1", "G2", "C2"],
        "DMs, group DMs, private, public"
    );
    let remotes: Vec<&str> = listed.iter().map(remote_of_listed).collect();
    assert_eq!(
        remotes,
        ["C2", "U1", "G2", "G1", "DB"],
        "a DM under its person, a bot's under its channel"
    );

    let members: Vec<UserJson> = serde_json::from_str(
        r#"[{"id":"U1","name":"alice"},
            {"id":"U2","name":"bob"},
            {"id":"U0456","name":"me"},
            {"id":"U3","name":"gone","deleted":true},
            {"id":"B1","name":"bot","is_bot":true},
            {"id":"U4","name":"app","is_app_user":true},
            {"id":"USLACKBOT","name":"slackbot"},
            {"id":"W5","name":"enterprise"}]"#,
    )
    .unwrap();
    let shown: Vec<&str> = people(&members, &listed, "U0456")
        .iter()
        .map(|u| u.id.as_str())
        .collect();
    assert_eq!(
        shown,
        ["U2", "W5"],
        "people without a DM yet: no us, no bots, apps, Slackbot or deactivated"
    );
}

#[test]
fn a_thread_parent_deleted_live_becomes_a_tombstone() {
    let names = directory();
    let m = convert(
        &names,
        r#"{"type":"message","subtype":"message_changed","hidden":true,"ts":"1712345999.000000",
            "message":{"subtype":"tombstone","text":"This message was deleted.","user":"USLACKBOT",
                       "ts":"1712345600.000100","thread_ts":"1712345600.000100","reply_count":2},
            "previous_message":{"user":"U1","text":"question","ts":"1712345600.000100"}}"#,
    )
    .unwrap();
    assert_eq!(m.kind, MsgKind::Deleted);
    assert_eq!(m.id, "slack.acme:C1:1712345600.000100");
}

#[test]
fn block_kit_links_keep_distinct_urls_and_people_and_channels_read_as_labels() {
    let blocks = serde_json::json!([{
        "type": "rich_text",
        "elements": [{
            "type": "rich_text_section",
            "elements": [
                {"type": "link", "url": "https://docs.example.org/a", "text": "the docs"},
                {"type": "text", "text": " "},
                {"type": "link", "url": "https://x.example.org"},
                {"type": "text", "text": " "},
                {"type": "link", "url": "https://example.com/", "text": "example.com"},
                {"type": "text", "text": " "},
                {"type": "user", "user_id": "U1"},
                {"type": "text", "text": " "},
                {"type": "channel", "channel_id": "C9"},
                {"type": "text", "text": " "},
                {"type": "channel", "channel_id": "C0"}
            ]
        }]
    }]);
    let blocks = blocks.as_array().unwrap();
    assert_eq!(
        text::blocks_text(&directory(), blocks),
        "the docs (https://docs.example.org/a) https://x.example.org example.com @Alice #random #C0"
    );
}
