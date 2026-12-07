//! Attachment kinds, ids and the fetch policy.

use super::*;

/// Static, animated and video stickers are attachments with their emoji as text. Only the
/// animated and the video ones move. A sticker of another type stays text.
#[test]
fn stickers_are_attachments_and_animated_unless_static() {
    let sticker = |mime: &str| {
        let mut sticker = msg(11, false);
        sticker.text.clear();
        sticker.media = Some(TelegramMedia::Sticker {
            emoji: "🐈".into(),
            mime: Some(mime.into()),
            size: Some(20_000),
            width: Some(512),
            height: Some(480),
        });
        to_message("telegram", &sticker, None).unwrap()
    };
    let s = sticker("image/webp");
    assert_eq!((s.kind, s.body.as_str()), (MsgKind::Sticker, "🐈"));
    let att = &s.attachments[0];
    assert_eq!(
        (att.id.as_str(), att.mime.as_str(), att.filename.as_deref()),
        ("telegram:4711:11:a0", "image/webp", None)
    );
    assert_eq!(
        (att.size, att.width, att.height, att.remote_ref.as_deref()),
        (Some(20_000), Some(512), Some(480), Some("11"))
    );
    assert!(!att.animated);
    for moving in ["application/x-tgsticker", "video/webm"] {
        let s = sticker(moving);
        assert_eq!(
            (s.kind, s.body.as_str()),
            (MsgKind::Sticker, "🐈"),
            "{moving}"
        );
        let att = &s.attachments[0];
        assert_eq!(att.mime, moving);
        assert!(att.animated, "{moving}");
    }
    let s = sticker("application/x-unknown");
    assert_eq!(s.body, "🐈 (sticker)");
    assert!(s.attachments.is_empty());
}

#[test]
fn attachment_ids_split_into_their_parts() {
    assert_eq!(message_parts("telegram:4711:9:a0").unwrap(), ("4711", 9));
    assert_eq!(
        message_parts("telegram:-1000000000456:12:a1").unwrap(),
        ("-1000000000456", 12)
    );
    message_parts("telegram").unwrap_err();
    message_parts("telegram:4711:12").unwrap_err();
    message_parts("telegram:9:a0").unwrap_err();
    message_parts("telegram:4711:x:a0").unwrap_err();
}

fn document_media(
    mime: &str,
    attributes: Vec<tl::enums::DocumentAttribute>,
) -> tl::enums::MessageMedia {
    let document = tl::types::Document {
        id: 7,
        access_hash: 8,
        file_reference: Vec::new(),
        date: 0,
        mime_type: mime.into(),
        size: 1234,
        thumbs: None,
        video_thumbs: None,
        dc_id: 2,
        attributes,
    };
    tl::types::MessageMediaDocument {
        nopremium: false,
        spoiler: false,
        video: false,
        round: false,
        voice: false,
        document: Some(document.into()),
        alt_documents: None,
        video_cover: None,
        video_timestamp: None,
        ttl_seconds: None,
    }
    .into()
}

fn video_attributes() -> Vec<tl::enums::DocumentAttribute> {
    vec![
        tl::types::DocumentAttributeFilename {
            file_name: "clip.mp4".into(),
        }
        .into(),
        tl::types::DocumentAttributeVideo {
            round_message: false,
            supports_streaming: false,
            nosound: false,
            duration: 2.5,
            w: 640,
            h: -1,
            preload_prefix_size: None,
            video_start_ts: None,
            video_codec: None,
        }
        .into(),
    ]
}

#[test]
fn grammers_media_map_to_attachment_kinds() {
    let (st, client, _rx, _dir) = harness();
    let media = |m| {
        st.extract(&with_media(text(&client, 1, now_s(), ""), m))
            .media
    };

    assert!(matches!(
        media(photo_media(2048)),
        Some(TelegramMedia::Photo { size: Some(2048) })
    ));
    let Some(TelegramMedia::Document {
        name,
        mime,
        size,
        width,
        height,
        duration_ms,
        animated,
    }) = media(document_media("video/mp4", video_attributes()))
    else {
        panic!("not a document");
    };
    assert!(!animated, "a plain video");
    let mut gif = video_attributes();
    gif.push(tl::enums::DocumentAttribute::Animated);
    assert!(matches!(
        media(document_media("video/mp4", gif)),
        Some(TelegramMedia::Document { animated: true, .. })
    ));
    assert_eq!(
        (name.as_deref(), mime.as_deref()),
        (Some("clip.mp4"), Some("video/mp4"))
    );
    assert_eq!(
        (size, width, height, duration_ms),
        (Some(1234), Some(640), Some(0), Some(2500))
    );
    let unnamed = vec![
        tl::types::DocumentAttributeFilename {
            file_name: String::new(),
        }
        .into(),
    ];
    assert!(matches!(
        media(document_media("application/pdf", unnamed)),
        Some(TelegramMedia::Document {
            name: None,
            width: None,
            ..
        })
    ));
    let sticker = vec![
        tl::types::DocumentAttributeImageSize { w: 512, h: 480 }.into(),
        tl::types::DocumentAttributeSticker {
            mask: false,
            alt: "🐈".into(),
            stickerset: tl::enums::InputStickerSet::Empty,
            mask_coords: None,
        }
        .into(),
    ];
    let Some(TelegramMedia::Sticker {
        emoji,
        mime,
        size,
        width,
        height,
    }) = media(document_media("image/webp", sticker.clone()))
    else {
        panic!("not a sticker");
    };
    assert_eq!(
        (emoji.as_str(), mime.as_deref()),
        ("🐈", Some("image/webp"))
    );
    assert_eq!((size, width, height), (Some(1234), Some(512), Some(480)));
    for animated in ["application/x-tgsticker", "video/webm"] {
        assert!(matches!(
            media(document_media(animated, sticker.clone())),
            Some(TelegramMedia::Sticker { mime: Some(m), .. }) if m == animated
        ));
    }
    let contact = tl::types::MessageMediaContact {
        phone_number: "+49".into(),
        first_name: "Anna".into(),
        last_name: String::new(),
        vcard: String::new(),
        user_id: 1,
    };
    assert!(matches!(
        media(contact.into()),
        Some(TelegramMedia::Other("contact"))
    ));
    let geo = tl::types::MessageMediaGeo {
        geo: tl::types::GeoPoint {
            long: 13.4,
            lat: 52.5,
            access_hash: 0,
            accuracy_radius: None,
        }
        .into(),
    };
    assert!(matches!(
        media(geo.into()),
        Some(TelegramMedia::Other("location"))
    ));
    let dice = tl::types::MessageMediaDice {
        value: 3,
        emoticon: "🎲".into(),
        game_outcome: None,
    };
    assert!(matches!(
        media(dice.into()),
        Some(TelegramMedia::Other("dice"))
    ));
}

#[test]
fn small_photos_load_on_import_documents_only_live() {
    let attachment = |mime: &str, size| {
        let mut att = Attachment::new("a".into(), mime);
        att.size = size;
        att
    };
    let photo = |size| attachment("image/jpeg", size);
    assert!(fetch_now(&photo(Some(1024)), false));
    assert!(!fetch_now(&photo(Some(3 * 1024 * 1024)), false));
    assert!(fetch_now(&photo(Some(3 * 1024 * 1024)), true));
    assert!(
        !fetch_now(&photo(Some(1536 * 1024 * 1024)), true),
        "a large nameless document that says it is a JPEG"
    );
    assert!(
        !fetch_now(&photo(None), true),
        "the media of the message tells a real photo"
    );
    assert!(
        !fetch_now(&photo(None), false),
        "unknown size counts as large"
    );
    let mut scan = photo(Some(10));
    scan.filename = Some("scan.jpg".into());
    assert!(!fetch_now(&scan, false), "a named JPEG is a document");
    assert!(
        fetch_now(&attachment("image/webp", Some(20_000)), false),
        "static stickers load like photos"
    );
    let gif = |size| Attachment {
        animated: true,
        ..attachment("video/mp4", size)
    };
    assert!(fetch_now(&gif(Some(1024)), false), "GIFs load on import");
    assert!(!fetch_now(&gif(Some(3 * 1024 * 1024)), false));
    assert!(fetch_now(&gif(Some(3 * 1024 * 1024)), true));
    assert!(!fetch_now(&gif(Some(30 * 1024 * 1024)), true));
    assert!(!fetch_now(&gif(None), true), "unknown size counts as large");
    assert!(
        !fetch_now(&attachment("video/mp4", Some(1024)), false),
        "videos load only live"
    );
    let doc = attachment("application/pdf", Some(1024));
    assert!(!fetch_now(&doc, false));
    assert!(fetch_now(&doc, true));
    assert!(!fetch_now(
        &attachment("application/pdf", Some(30 * 1024 * 1024)),
        true
    ));
}

#[tokio::test]
async fn a_live_photo_without_a_size_still_loads() {
    let (st, client, _rx, _dir) = harness();
    let mut media = photo_media(10);
    if let tl::enums::MessageMedia::Photo(p) = &mut media
        && let Some(tl::enums::Photo::Photo(photo)) = &mut p.photo
    {
        photo.sizes.clear();
    }
    let m = with_media(text(&client, 9, now_s(), ""), media);
    let msg = to_message("telegram", &st.extract(&m), None).unwrap();
    assert_eq!(msg.attachments[0].size, None);
    st.with_media(&client, &m, msg, true).await;
    assert!(st.ctx.media_dir.is_dir(), "the fetch ran");
}

#[tokio::test]
async fn the_import_takes_a_cached_file_and_an_edit_fetches_again() {
    let (st, client, _rx, _dir) = harness();
    let m = with_media(text(&client, 9, now_s(), ""), photo_media(10));
    let msg = to_message("telegram", &st.extract(&m), None).unwrap();
    let cached = st.cache_path(&msg.attachments[0]);
    std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
    std::fs::write(&cached, b"jpeg").unwrap();
    // The fake client fails each download, so only the cached file can give the path.
    let imported = st.with_media(&client, &m, msg.clone(), false).await;
    assert_eq!(
        imported.attachments[0].local_path.as_deref(),
        Some(cached.as_path())
    );
    let edited = st.with_media(&client, &m, msg, true).await;
    assert_eq!(edited.attachments[0].local_path, None, "the edit fetched");
}

#[tokio::test]
async fn media_fetches_fail_softly_and_downloads_report() {
    let (st, client, _rx, _dir) = harness();
    let m = with_media(text(&client, 9, now_s(), ""), photo_media(10));
    let msg = to_message("telegram", &st.extract(&m), None).unwrap();
    let msg = st.with_media(&client, &m, msg, true).await;
    assert_eq!(msg.attachments[0].local_path, None, "the download failed");
    assert!(st.ctx.media_dir.is_dir(), "the cache directory exists");

    let plain = text(&client, 10, now_s(), "hi");
    let msg = to_message("telegram", &st.extract(&plain), None).unwrap();
    let msg = st.with_media(&client, &plain, msg, true).await;
    assert!(msg.attachments.is_empty());
    let video = with_media(
        text(&client, 11, now_s(), ""),
        document_media("video/mp4", video_attributes()),
    );
    let msg = to_message("telegram", &st.extract(&video), None).unwrap();
    let msg = st.with_media(&client, &video, msg, false).await;
    assert_eq!(msg.attachments[0].local_path, None, "fetched on demand");

    let photo = Attachment::new("telegram:4711:9:a0".into(), "image/jpeg");
    let err = st.download(&client, &photo).await.unwrap_err();
    assert!(err.to_string().contains("Telegram chat 4711"), "{err:#}");
    know(&st, CHAT).await;
    st.download(&client, &photo).await.unwrap_err();
    let bad = Attachment::new("bad".into(), "image/jpeg");
    st.download(&client, &bad).await.unwrap_err();
    let mut huge = Attachment::new("telegram:4711:9:a0".into(), "video/mp4");
    huge.size = Some(common::EXPLICIT_DOWNLOAD_LIMIT + 1);
    let err = st.download(&client, &huge).await.unwrap_err();
    assert!(is_permanent(&err), "above the explicit cap: {err:#}");

    let photo = with_media(text(&client, 9, now_s(), ""), photo_media(10));
    media_of(vec![None, Some(photo)], 9).unwrap();
    let err = media_of(vec![Some(text(&client, 9, now_s(), "edited"))], 9).unwrap_err();
    assert_eq!(err.to_string(), "message 9 has no media any more");
    assert!(media_of(Vec::new(), 9).is_err(), "deleted");

    // A download that completes is quarantined for Gatekeeper, a failed one is reported, and
    // neither leaves a temporary file.
    let path = st.ctx.media_dir.join("9-a0.pdf");
    let part = common::PartFile::beside(&path).await.unwrap();
    let download = tokio::fs::write(part.temporary().to_owned(), b"%PDF");
    quarantined(part, async { download.await.map_err(InvocationError::Io) })
        .await
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"%PDF");
    assert!(
        common::quarantine_of(&path).is_some_and(|value| value.ends_with(";schnattr;")),
        "Gatekeeper checks the downloaded file"
    );
    let cut = st.ctx.media_dir.join("10-a0.pdf");
    let part = common::PartFile::beside(&cut).await.unwrap();
    std::fs::write(part.temporary(), b"%P").unwrap();
    let reset = async { Err(InvocationError::Io(std::io::Error::other("reset"))) };
    let err = quarantined(part, reset).await.unwrap_err();
    assert_eq!(err.to_string(), "download: request error: reset");
    assert!(!cut.exists(), "a cut download never looks complete");
    let names: Vec<_> = std::fs::read_dir(&st.ctx.media_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["9-a0.pdf"], "no temporary file is left");
}
