//! The pure helpers of convert, ids, session and names.

use super::*;

#[test]
fn apple_dates_convert_both_ways() {
    // The sample value is 2026-10-04 09:20:52 UTC.
    let raw: i64 = 812_798_452_000_000_000;
    let ms = apple_to_unix_ms(raw);
    assert_eq!(ms, 1_791_105_652_000);
    assert_eq!(unix_ms_to_apple(ms), raw);
    assert_eq!(apple_to_unix_ms(0), 0);
    // Very old rows hold seconds.
    assert_eq!(apple_to_unix_ms(812_798_452), 1_791_105_652_000);
    // Corrupt rows: no overflow (a panic in debug builds).
    for raw in [i64::MIN, i64::MAX, -10_000_000_000, 10_000_000_000] {
        let _ = apple_to_unix_ms(raw);
    }
    assert_eq!(unix_ms_to_apple(i64::MAX), i64::MAX);
}

#[test]
fn body_text_prefers_blob_and_falls_back() {
    assert_eq!(
        body_text(Some("legacy".into()), None).as_deref(),
        Some("legacy")
    );
    assert_eq!(
        body_text(Some("legacy".into()), Some(b"not a typedstream")).as_deref(),
        Some("legacy")
    );
    assert_eq!(body_text(None, Some(b"nope")), None);
}

#[test]
fn self_chat_is_detected_from_account_login() {
    assert!(is_self_chat("me@example.org", Some("E:me@example.org")));
    assert!(is_self_chat("+4912345", Some("P:+4912345")));
    assert!(!is_self_chat("+4912345", Some("E:me@example.org")));
    assert!(!is_self_chat("+4912345", None));
}

#[test]
fn tapbacks_map_to_emoji_and_target() {
    assert!(is_tapback(2000) && is_tapback(3006));
    assert!(!is_tapback(0) && !is_tapback(2007) && !is_tapback(1000));
    assert_eq!(
        tapback(2000, Some("p:0/ABC-123"), None),
        Some(("❤️".into(), false, "ABC-123".into()))
    );
    assert_eq!(
        tapback(3001, Some("bp:DEF"), None),
        Some(("👍".into(), true, "DEF".into()))
    );
    assert_eq!(
        tapback(2006, Some("p:0/X"), Some("🦀")),
        Some(("🦀".into(), false, "X".into()))
    );
    assert_eq!(
        tapback(2006, Some("p:0/X"), None),
        None,
        "custom without emoji"
    );
    for (code, emoji) in [
        (2001, "👍"),
        (2002, "👎"),
        (2003, "😂"),
        (2004, "‼️"),
        (2005, "❓"),
    ] {
        assert_eq!(
            tapback(code, Some("p:0/T"), None),
            Some((emoji.into(), false, "T".into())),
            "{code}"
        );
        assert!(tapback(code + 1000, Some("p:0/T"), None).is_some_and(|(_, removed, _)| removed));
    }
    assert_eq!(
        tapback(2001, Some("T"), None).map(|(_, _, target)| target),
        Some("T".into()),
        "a target without a prefix stays whole"
    );
    assert_eq!(tapback(2000, None, None), None, "no target");
    assert_eq!(tapback(0, Some("p:0/X"), None), None, "not a tapback");
}

#[test]
fn system_text_names_group_events() {
    assert_eq!(system_text(2, 0, Some("Team")), "renamed the group to Team");
    assert_eq!(system_text(1, 0, None), "added a participant");
    assert_eq!(system_text(1, 1, None), "removed a participant");
    assert_eq!(system_text(3, 0, None), "left the group");
    assert_eq!(system_text(7, 9, None), "group event 7/9");
}

#[test]
fn delivery_prefers_error_then_read_then_delivered() {
    assert_eq!(delivery(22, 5, 5, 1), Delivery::Failed("error 22".into()));
    assert_eq!(delivery(0, 5, 5, 1), Delivery::Read);
    assert_eq!(delivery(0, 0, 5, 1), Delivery::Delivered);
    assert_eq!(delivery(0, 0, 0, 1), Delivery::Sent);
    assert_eq!(delivery(0, 0, 0, 0), Delivery::Pending);
}

#[test]
fn shared_photos_map_handles_to_their_png_in_the_nickname_cache() {
    use plist::{Dictionary, Uid, Value};
    // An NSKeyedArchiver archive of {"+4917000": "ab/cd=="}, as Messages writes it.
    let mut root = Dictionary::new();
    root.insert(
        "NS.keys".into(),
        Value::Array(vec![Value::Uid(Uid::new(2))]),
    );
    root.insert(
        "NS.objects".into(),
        Value::Array(vec![Value::Uid(Uid::new(3))]),
    );
    let mut top = Dictionary::new();
    top.insert("root".into(), Value::Uid(Uid::new(1)));
    let mut archive = Dictionary::new();
    archive.insert("$top".into(), Value::Dictionary(top));
    archive.insert(
        "$objects".into(),
        Value::Array(vec![
            Value::String("$null".into()),
            Value::Dictionary(root),
            Value::String("+4917000".into()),
            Value::String("ab/cd==".into()),
        ]),
    );
    let mut bytes = Vec::new();
    Value::Dictionary(archive)
        .to_writer_binary(&mut bytes)
        .unwrap();
    let records = handle_records(&bytes).unwrap();
    assert_eq!(records.get("+4917000").map(String::as_str), Some("ab/cd=="));
    assert!(handle_records(b"not a plist").is_none());

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("ab_cd==-ad"), b"png").unwrap();
    let photos = SharedPhotos::from_records(dir.path(), &records);
    let media = dir.path().join("media");
    let cached = photos.photo_file("+4917000", &media).unwrap();
    assert!(cached.starts_with(media.join("avatars")));
    assert_eq!(std::fs::read(&cached).unwrap(), b"png");
    assert_eq!(
        photos.photo_file("+4900000", &media),
        None,
        "no record, no photo"
    );
}

/// A `nicknameRecordsStore.db` archive that maps `handle` to `record`, as Messages writes it.
fn nickname_archive(handle: &str, record: &str) -> Vec<u8> {
    use plist::{Dictionary, Uid, Value};
    let mut root = Dictionary::new();
    root.insert(
        "NS.keys".into(),
        Value::Array(vec![Value::Uid(Uid::new(2))]),
    );
    root.insert(
        "NS.objects".into(),
        Value::Array(vec![Value::Uid(Uid::new(3))]),
    );
    let mut top = Dictionary::new();
    top.insert("root".into(), Value::Uid(Uid::new(1)));
    let mut archive = Dictionary::new();
    archive.insert("$top".into(), Value::Dictionary(top));
    archive.insert(
        "$objects".into(),
        Value::Array(vec![
            Value::String("$null".into()),
            Value::Dictionary(root),
            Value::String(handle.into()),
            Value::String(record.into()),
        ]),
    );
    let mut bytes = Vec::new();
    Value::Dictionary(archive)
        .to_writer_binary(&mut bytes)
        .unwrap();
    bytes
}

#[tokio::test]
async fn shared_photos_load_from_the_nickname_store_and_reach_direct_chats_only() {
    let f = Fixture::new().await;
    let dir = f.dir.path();
    let media = &f.ctx.media_dir;
    let has_photo = |photos: &SharedPhotos| photos.photo_file(ALICE, media).is_some();
    assert!(!has_photo(&SharedPhotos::load(dir).await), "no store");

    let store = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(dir.join("nicknameRecordsStore.db"))
            .create_if_missing(true),
    )
    .await
    .unwrap();
    assert!(!has_photo(&SharedPhotos::load(dir).await), "no table");
    sqlx::raw_sql("CREATE TABLE kvtable (key TEXT NOT NULL, value BLOB)")
        .execute(&store)
        .await
        .unwrap();
    assert!(!has_photo(&SharedPhotos::load(dir).await), "no record");
    sqlx::query("INSERT INTO kvtable (key, value) VALUES ('activeNicknameRecords', ?)")
        .bind(nickname_archive(ALICE, "ab/cd=="))
        .execute(&store)
        .await
        .unwrap();
    std::fs::write(dir.join("ab_cd==-ad"), b"png").unwrap();
    let photos = SharedPhotos::load(dir).await;
    assert!(has_photo(&photos));

    let dm = conv_from_chat(&f.ctx, &chat_row(ALICE, 45, Some("iMessage"), 1), &photos);
    let avatar = dm.avatar.unwrap();
    assert!(avatar.starts_with(media.join("avatars")), "{avatar:?}");
    let group = conv_from_chat(&f.ctx, &chat_row(ALICE, 43, Some("iMessage"), 1), &photos);
    assert_eq!(group.avatar, None, "groups have no picture in chat.db");
}
