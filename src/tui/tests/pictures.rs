//! The picture output of a full screen: the decodes of the first draw and the bytes of the
//! flushes, for a list with ten chat pictures and a message with six tiles.

use super::*;
use crate::{
    pictures::kitty::{Transfer, protocol::temp_file_paths},
    tui::images::avatar_key,
};

/// The open chat with ten chats in the list, each with a picture file, and one message with six
/// pictures on disk. Nothing is decoded yet. Returns the cache keys of the sixteen pictures.
fn ten_chats_and_six_tiles(app: &mut App, dir: &std::path::Path) -> Vec<String> {
    let convs: Vec<Conversation> = (0..10)
        .map(|i| {
            let mut c = with_activity(fixtures::conv(&format!("signal:c{i}")));
            c.title = format!("Chat {i}");
            c.avatar = Some(png(dir, &format!("c{i}.png"), 200, 200));
            c
        })
        .collect();
    let mut keys: Vec<String> = convs.iter().map(|c| avatar_key(&c.id)).collect();
    app.update_convs(|list| *list = convs);
    app.open = Some(conv("signal:c0"));
    let mut m = fixtures::message("t", "signal:c0", 1_700_000_000_000, false, "photos");
    for i in 0..6 {
        let name = format!("t-{i}.png");
        keys.push(format!("t:a{i}"));
        m.attachments.push(Attachment {
            filename: Some(name.clone()),
            width: Some(400),
            height: Some(300),
            local_path: Some(png(dir, &name, 400, 300)),
            ..Attachment::new(format!("t:a{i}"), "image/png")
        });
    }
    app.timeline.messages = vec![m];
    app.timeline.cursor = 0;
    app.timeline.unread_marker = None;
    app.timeline.top_line = None;
    app.focus = Focus::Timeline;
    keys
}

/// The bytes of each flush until no picture waits for a later pass.
fn flush_all(app: &mut App) -> Vec<usize> {
    let mut flushes = Vec::new();
    loop {
        render(app, 120, 50);
        let mut out = Vec::new();
        app.images.flush(&mut out).unwrap();
        for path in temp_file_paths(&out) {
            std::fs::remove_file(path).unwrap();
        }
        flushes.push(out.len());
        if !app.images.pictures_wait() || flushes.len() > 20 {
            return flushes;
        }
    }
}

#[tokio::test]
async fn ten_chat_pictures_and_six_tiles_decode_once_and_go_out_in_one_pass() {
    let (dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let keys = ten_chats_and_six_tiles(&mut app, dir.path());
    render(&mut app, 120, 50);
    let first_draw = app.images.decodes_started();
    for _ in 0..100 {
        fake.settle(&mut app).await;
        render(&mut app, 120, 50);
        if keys.iter().all(|key| app.images.is_ready(key)) {
            break;
        }
    }
    let places = app.images.placed().len();
    let direct = flush_all(&mut app);
    render(&mut app, 120, 50);
    let mut unchanged = Vec::new();
    app.images.flush(&mut unchanged).unwrap();
    app.images.screen_cleared();
    app.images
        .set_backend(KittyBackend::new(Transfer::TempFile));
    let temp_file = flush_all(&mut app);
    assert_eq!(
        first_draw, 16,
        "the first draw asks for each picture, and the header shares the picture of its chat"
    );
    assert_eq!(app.images.decodes_started(), 16, "no picture decodes twice");
    assert_eq!(places, 17, "ten list pictures, the header and six tiles");
    // 2.5 MB of base64 pixels fit the byte cap of one pass.
    assert_eq!(direct.len(), 1, "{direct:?}");
    assert!(direct[0] > 2_000_000, "{direct:?}");
    assert!(unchanged.is_empty(), "an unchanged frame writes nothing");
    // The temp file medium names a file for each picture: about 180 bytes on the pty.
    assert_eq!(temp_file.len(), 1, "{temp_file:?}");
    assert!(temp_file[0] < 17 * 250, "{temp_file:?}");
}

#[test]
fn the_pictures_at_the_bottom_of_the_window_decode_before_the_older_ones() {
    let (dir, mut app) = fixture();
    app.timeline.messages = (0..8_i64)
        .map(|i| {
            let id = format!("p{i}");
            let mut m = fixtures::message(
                &id,
                "signal:alice",
                1_700_000_000_000 + i * 60_000,
                false,
                "photo",
            );
            let name = format!("{id}.png");
            m.attachments.push(Attachment {
                filename: Some(name.clone()),
                width: Some(400),
                height: Some(300),
                local_path: Some(png(dir.path(), &name, 400, 300)),
                ..Attachment::new(format!("{id}:a0"), "image/png")
            });
            m
        })
        .collect();
    app.timeline.cursor = 7;
    app.timeline.unread_marker = None;
    app.timeline.top_line = None;
    app.focus = Focus::Timeline;
    // The layout measures all eight pictures from the top, and the screen shows the last ones.
    // The flush after the draw starts the decodes, as in the event loop.
    render(&mut app, 120, 30);
    app.images.flush(&mut Vec::new()).unwrap();
    assert_eq!(
        app.images.decoding(),
        ["p6:a0", "p7:a0"],
        "the newest pictures take the two workers"
    );
}
