//! Attaching (the file picker, Tab completion), several pictures in one message and the gallery
//! of a chat.

use super::*;
use crate::{
    model::MediaItem,
    tui::{actions::gallery_folder, frame::Layout},
};

// ---------------------------------------------------------------------------------------------
// Attaching: the file picker and Tab completion

#[test]
fn the_picker_command_comes_from_the_config() {
    use crate::config::AttachPicker;
    use crate::tui::attach::{fill, picker_command};
    let yazi = |name: &str| (name == "yazi").then(|| std::path::PathBuf::from("/opt/bin/yazi"));
    let none = |_: &str| None;
    assert_eq!(
        picker_command(&AttachPicker::Auto, yazi),
        Some(vec![
            "/opt/bin/yazi".to_owned(),
            "--chooser-file={out}".to_owned(),
            "{dir}".to_owned()
        ])
    );
    assert_eq!(
        picker_command(&AttachPicker::Auto, none),
        None,
        "no yazi: type paths"
    );
    assert_eq!(picker_command(&AttachPicker::None, yazi), None);
    let lf = picker_command(
        &AttachPicker::Command("lf  -selection-path={out}".into()),
        none,
    )
    .unwrap();
    assert_eq!(lf, ["lf", "-selection-path={out}"]);
    assert_eq!(
        fill(
            &lf,
            std::path::Path::new("/c/out.txt"),
            std::path::Path::new("/h")
        ),
        ["lf", "-selection-path=/c/out.txt"]
    );
    let auto = picker_command(&AttachPicker::Auto, yazi).unwrap();
    assert_eq!(
        fill(
            &auto,
            std::path::Path::new("/c/o"),
            std::path::Path::new("/home/me")
        ),
        ["/opt/bin/yazi", "--chooser-file=/c/o", "/home/me"]
    );
}

#[test]
fn chosen_files_come_one_per_line_in_order() {
    use crate::tui::attach::chosen;
    assert_eq!(
        chosen("/a/one.png\n\n  /b/two.pdf  \n"),
        [
            std::path::PathBuf::from("/a/one.png"),
            std::path::PathBuf::from("/b/two.pdf")
        ]
    );
    assert!(chosen("").is_empty());
}

#[test]
fn completions_split_filter_and_share_a_prefix() {
    use crate::tui::attach::{common_prefix, completions, split};
    assert_eq!(split("~/Doc"), ("~/", "Doc"));
    assert_eq!(split("notes"), ("", "notes"));
    assert_eq!(split("/a/b/"), ("/a/b/", ""));
    let entries = vec![
        ("photo one.jpg".to_owned(), false),
        ("photos".to_owned(), true),
        (".hidden".to_owned(), false),
        ("report.pdf".to_owned(), false),
    ];
    assert_eq!(
        completions("~/ph", &entries),
        ["~/photo one.jpg", "~/photos/"]
    );
    assert_eq!(
        completions("~/", &entries).len(),
        3,
        "hidden files stay hidden"
    );
    assert_eq!(completions("~/.", &entries), ["~/.hidden"]);
    assert!(completions("~/x", &entries).is_empty());
    assert_eq!(common_prefix(&["~/photo one.jpg", "~/photos/"]), "~/photo");
    assert_eq!(common_prefix(&["ä1", "ä2"]), "ä");
    assert_eq!(common_prefix::<&str>(&[]), "");
}

#[test]
fn tab_completes_cycles_and_reports() {
    let (dir, mut app) = fixture();
    let root = dir.path().join("files");
    std::fs::create_dir_all(root.join("album")).unwrap();
    for f in ["a1.txt", "a2.txt", ".secret"] {
        std::fs::write(root.join(f), b"x").unwrap();
    }
    let base = format!("{}/", root.display());
    app.composer.mode = ComposerMode::Attach;
    app.focus = Focus::Composer;
    let tab = |app: &mut App| handle_key(app, key(KeyCode::Tab));

    app.composer.field.set_text(format!("{base}a"));
    tab(&mut app);
    assert_eq!(
        app.composer.field.text(),
        format!("{base}a"),
        "a1, a2, album share only 'a'"
    );
    assert_eq!(app.status.text, "a1.txt  a2.txt  album/");
    tab(&mut app);
    assert_eq!(app.composer.field.text(), format!("{base}a1.txt"));
    tab(&mut app);
    assert_eq!(app.composer.field.text(), format!("{base}a2.txt"));
    handle_key(&mut app, key(KeyCode::BackTab));
    assert_eq!(app.composer.field.text(), format!("{base}a1.txt"));

    // Editing starts over. A single match completes, and a directory gets its slash.
    app.composer.field.set_text(format!("{base}al"));
    tab(&mut app);
    assert_eq!(app.composer.field.text(), format!("{base}album/"));
    app.composer.field.set_text(format!("{base}.s"));
    tab(&mut app);
    assert_eq!(app.composer.field.text(), format!("{base}.secret"));
    app.composer.field.set_text(format!("{base}zzz"));
    tab(&mut app);
    assert_eq!(app.composer.field.text(), format!("{base}zzz"));
    assert_eq!(app.status.text, "No matching file");
    app.composer.field.set_text("~".into());
    tab(&mut app);
    assert_eq!(app.composer.field.text(), "~/");

    // Outside attach mode Tab types nothing.
    app.composer.mode = ComposerMode::Write;
    app.composer.field.set_text("hi".into());
    compose::end(&mut app);
    tab(&mut app);
    assert_eq!(app.composer.field.text(), "hi");
}

#[tokio::test]
async fn the_picker_sends_every_chosen_file_in_order() {
    let (dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let one = dir.path().join("one.png");
    let two = dir.path().join("two.pdf");
    std::fs::write(&one, b"1").unwrap();
    std::fs::write(&two, b"2").unwrap();
    let gone = dir.path().join("gone.txt");
    app.composer.picker = Some(vec!["fake".into(), "{out}".into(), "{dir}".into()]);
    app.focus = Focus::Timeline;
    press(&mut app, "a");
    assert_eq!(app.composer.pending_picker, Some(conv("signal:alice")));
    assert_eq!(
        app.composer.mode,
        ComposerMode::Write,
        "no path field with a picker"
    );

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let mut seen = Vec::new();
    let chosen = format!("{}\n{}\n{}\n", one.display(), gone.display(), two.display());
    crate::tui::attach::run_pending(
        &mut app,
        &mut terminal,
        &mut |_: &mut Terminal<TestBackend>, args: &[String]| {
            seen = args.to_vec();
            std::fs::write(&args[1], &chosen).unwrap();
            Ok(Ok(String::new()))
        },
    )
    .unwrap();
    assert_eq!(seen[0], "fake");
    assert!(seen[2].len() > 1, "a start directory: {seen:?}");
    assert!(
        !std::path::Path::new(&seen[1]).exists(),
        "the chooser file is cleaned up"
    );
    fake.settle(&mut app).await;
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [
            Request::SendFile { path: a, caption: None, .. },
            Request::SendFile { path: b, caption: None, .. },
        ] if *a == one && *b == two),
        "{reqs:?}"
    );
    assert!(
        app.status.text.contains("not a file, skipped") || app.status.text == "Queued",
        "{}",
        app.status.text
    );
    assert_eq!(app.composer.last_attach_dir.as_deref(), Some(dir.path()));
    assert_eq!(app.composer.pending_picker, None);
}

#[tokio::test]
async fn a_failed_take_back_of_the_terminal_keeps_the_picked_files_and_says_so() {
    let (dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let one = dir.path().join("one.png");
    std::fs::write(&one, b"1").unwrap();
    app.composer.picker = Some(vec!["fake".into(), "{out}".into()]);
    app.focus = Focus::Timeline;
    press(&mut app, "a");

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    crate::tui::attach::run_pending(
        &mut app,
        &mut terminal,
        &mut |_: &mut Terminal<TestBackend>, args: &[String]| {
            std::fs::write(&args[1], format!("{}\n", one.display())).unwrap();
            Err(tuilibr::terminal::LendError {
                error: std::io::Error::other("no raw mode"),
                value: Some(Ok(String::new())),
            })
        },
    )
    .unwrap();
    fake.settle(&mut app).await;
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [Request::SendFile { path, .. }] if *path == one),
        "{reqs:?}"
    );
    assert!(
        app.status.alert_line().contains("no raw mode"),
        "{}",
        app.status.alert_line()
    );
    assert_ne!(
        app.composer.mode,
        ComposerMode::Attach,
        "no path field: the picker ran"
    );
}

#[tokio::test]
async fn a_picker_without_choice_or_that_fails_falls_back() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.composer.picker = Some(vec!["fake".into(), "{out}".into()]);
    app.focus = Focus::Timeline;
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

    press(&mut app, "a");
    crate::tui::attach::run_pending(
        &mut app,
        &mut terminal,
        &mut |_: &mut Terminal<TestBackend>, _: &[String]| Ok(Ok(String::new())),
    )
    .unwrap();
    assert_eq!(app.status.text, "Nothing attached");
    assert_eq!(app.composer.mode, ComposerMode::Write);

    press(&mut app, "a");
    crate::tui::attach::run_pending(
        &mut app,
        &mut terminal,
        &mut |_: &mut Terminal<TestBackend>, _: &[String]| {
            Ok(Err(anyhow::anyhow!("yazi exited with 1")))
        },
    )
    .unwrap();
    assert!(
        app.status
            .text
            .contains("File picker failed: yazi exited with 1"),
        "{}",
        app.status.text
    );
    assert_eq!(
        (app.composer.mode.clone(), app.focus),
        (ComposerMode::Attach, Focus::Composer),
        "the path field takes over"
    );

    // The terminal does not let go, so the picker does not start.
    app.leave_mode();
    app.focus = Focus::Timeline;
    press(&mut app, "a");
    crate::tui::attach::run_pending(
        &mut app,
        &mut terminal,
        &mut |_: &mut Terminal<TestBackend>, _: &[String]| {
            Err(tuilibr::terminal::LendError {
                error: std::io::Error::other("no cooked mode"),
                value: None,
            })
        },
    )
    .unwrap();
    assert!(
        app.status
            .alert_line()
            .contains("File picker failed: no cooked mode"),
        "{}",
        app.status.alert_line()
    );
    assert_eq!(
        (app.composer.mode.clone(), app.focus),
        (ComposerMode::Attach, Focus::Composer),
        "the path field takes over after a failed release"
    );

    // The picker fails, and the terminal does not come back: both errors show.
    app.leave_mode();
    app.focus = Focus::Timeline;
    press(&mut app, "a");
    crate::tui::attach::run_pending(
        &mut app,
        &mut terminal,
        &mut |_: &mut Terminal<TestBackend>, _: &[String]| {
            Err(tuilibr::terminal::LendError {
                error: std::io::Error::other("no raw mode"),
                value: Some(Err(anyhow::anyhow!("yazi exited with 2"))),
            })
        },
    )
    .unwrap();
    let alerts = app.status.alert_line();
    assert!(
        alerts.contains("yazi exited with 2") && alerts.contains("no raw mode"),
        "{alerts}"
    );
    assert_eq!(app.composer.mode, ComposerMode::Attach);
    fake.settle(&mut app).await;
    assert!(fake.requests().is_empty());

    // A read-only chat never opens the picker.
    app.leave_mode();
    app.focus = Focus::Timeline;
    app.convs[0].can_send = false;
    press(&mut app, "a");
    assert_eq!(app.composer.pending_picker, None);
}

#[tokio::test]
async fn sending_leaves_the_composer_and_keeps_the_chat_focused() {
    let (_dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::History { .. } => Ok(empty_page()),
        _ => Ok(Response::Ok),
    });
    app.focus = Focus::Sidebar;
    app.sidebar_sel = 1;
    actions::open_selected(&mut app);
    fake.settle(&mut app).await;
    assert_eq!(app.open, Some(conv("imessage:chat1")));
    app.update_convs(|convs| {
        for c in convs.iter_mut().filter(|c| c.id == conv("imessage:chat1")) {
            c.can_send = true;
        }
    });
    app.focus = Focus::Composer;
    compose::insert(&mut app, "hi family");

    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!(
        app.focus,
        Focus::Timeline,
        "sending leaves the composer by itself"
    );
    fake.settle(&mut app).await;

    app.tab = Some(Network::Imessage);
    // The daemon's real sequence: the optimistic copy, the re-sorted row, the copy's removal
    // once the adapter accepted the send, then the adapter's echo under the network id.
    let queued = fixtures::message(
        "imessage:chat1:local-1",
        "imessage:chat1",
        1_900_000_000_000,
        true,
        "hi family",
    );
    daemon_push(&mut app, "imessage", Push::Message(queued));
    let mut row = app
        .convs
        .iter()
        .find(|c| c.id == conv("imessage:chat1"))
        .unwrap()
        .clone();
    row.last_activity = 1_900_000_000_000;
    daemon_push(&mut app, "imessage", Push::Conversation(row.clone()));
    daemon_push(
        &mut app,
        "imessage",
        Push::MessageRemoved {
            conv: conv("imessage:chat1"),
            message_id: "imessage:chat1:local-1".into(),
        },
    );
    let sent = fixtures::message(
        "imessage:chat1:new",
        "imessage:chat1",
        1_900_000_000_001,
        true,
        "hi family",
    );
    daemon_push(&mut app, "imessage", Push::Message(sent));
    daemon_push(&mut app, "imessage", Push::Conversation(row));

    assert_eq!(app.focus, Focus::Timeline);
    assert_eq!(app.open, Some(conv("imessage:chat1")));
    assert_eq!(
        app.selected_id(),
        Some(conv("imessage:chat1")),
        "sidebar_sel={} items={:?}",
        app.sidebar_sel,
        app.sidebar_items()
            .iter()
            .map(|c| c.title.as_str())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        app.timeline.cursor,
        app.timeline.messages.len() - 1,
        "cursor on the sent message"
    );
    assert_eq!(
        app.timeline.messages.last().map(|m| m.body.as_str()),
        Some("hi family")
    );
}

// ---------------------------------------------------------------------------------------------
// Several pictures in one message: the grid and `o` showing them together

/// A message with one picture per `(w, h)` in pixels, each a real PNG on disk and already
/// decoded, so the picker of the tests (10×20 px cells) sizes it to ceil(w/10) × ceil(h/20).
fn pictures_message(
    app: &mut App,
    dir: &std::path::Path,
    id: &str,
    sizes: &[(u32, u32)],
    from_me: bool,
) -> Message {
    let mut m = fixtures::message(id, "signal:alice", 1_700_000_000_000, from_me, "photos");
    for (i, &(w, h)) in sizes.iter().enumerate() {
        let key = format!("{id}:a{i}");
        let name = format!("{id}-{i}.png");
        m.attachments.push(Attachment {
            filename: Some(name.clone()),
            width: Some(w),
            height: Some(h),
            local_path: Some(png(dir, &name, w, h)),
            ..Attachment::new(key.clone(), "image/png")
        });
        app.images
            .insert_decoded(key, Some(image::DynamicImage::new_rgb8(w, h)));
    }
    m
}

#[test]
fn two_or_more_pictures_measure_as_square_tiles_of_three_per_row() {
    use crate::tui::ui::timeline::{Picture, Shows, layout::measure_grid};
    let (dir, mut app) = fixture();
    let at = |att, x, y, cols, rows, shows| Picture {
        att,
        x,
        y,
        cols,
        rows,
        shows,
    };
    let tile = |att, x, y| at(att, x, y, 33, 17, Shows::Tile);

    // One picture keeps its aspect: 300×200 px is 30×10 cells.
    let one = pictures_message(&mut app, dir.path(), "a", &[(300, 200)], false);
    let (pictures, height) = measure_grid(&mut app.images, &one, 100, 20);
    assert_eq!(pictures, vec![at(0, 0, 0, 30, 10, Shows::Fitted)]);
    assert_eq!(height, 10);

    // Two: tiles of 100 / 3 = 33 columns without a gap, square in cells of 10×20 px: 17 rows.
    let two = pictures_message(&mut app, dir.path(), "b", &[(300, 200), (40, 90)], false);
    let (pictures, height) = measure_grid(&mut app.images, &two, 100, 20);
    assert_eq!(pictures, vec![tile(0, 0, 0), tile(1, 33, 0)]);
    assert_eq!(height, 17);

    // Three fill one row.
    let three = pictures_message(&mut app, dir.path(), "c", &[(100, 100); 3], false);
    let (pictures, height) = measure_grid(&mut app.images, &three, 100, 20);
    assert_eq!(
        pictures,
        vec![tile(0, 0, 0), tile(1, 33, 0), tile(2, 66, 0)]
    );
    assert_eq!(height, 17);

    // A lower row cap makes the tiles smaller, and they stay square.
    let (pictures, height) = measure_grid(&mut app.images, &three, 100, 10);
    let sizes: Vec<(u16, u16, u16)> = pictures.iter().map(|p| (p.x, p.cols, p.rows)).collect();
    assert_eq!(sizes, [(0, 20, 10), (20, 20, 10), (40, 20, 10)]);
    assert_eq!(height, 10);

    // Six: two full rows, all pictures.
    let six = pictures_message(&mut app, dir.path(), "d", &[(100, 100); 6], false);
    let (pictures, height) = measure_grid(&mut app.images, &six, 100, 20);
    assert_eq!(pictures.len(), 6);
    assert!(pictures.iter().all(|p| p.shows == Shows::Tile));
    assert_eq!(pictures[5], tile(5, 66, 17));
    assert_eq!(height, 34);

    // Seven and twenty: five pictures, then the more tile with the count of the rest.
    for (count, more) in [(7, 2), (20, 15)] {
        let many = pictures_message(&mut app, dir.path(), "e", &vec![(100, 100); count], false);
        let (pictures, height) = measure_grid(&mut app.images, &many, 100, 20);
        assert_eq!(pictures.len(), 6, "{count} pictures");
        assert!(pictures[..5].iter().all(|p| p.shows == Shows::Tile));
        assert_eq!(pictures[5], at(5, 66, 17, 33, 17, Shows::More(more)));
        assert_eq!(height, 34);
    }

    // Own messages pack each row against the right edge.
    let own = pictures_message(&mut app, dir.path(), "o", &[(100, 100); 4], true);
    let (pictures, _) = measure_grid(&mut app.images, &own, 100, 20);
    let places: Vec<(u16, u16)> = pictures.iter().map(|p| (p.x, p.y)).collect();
    assert_eq!(places, [(1, 0), (34, 0), (67, 0), (67, 17)]);
}

/// The pictures of this frame with a key that starts with `prefix`: the tiles of one message,
/// without the pictures of the list and the header.
fn tiles_placed<'a>(app: &'a App, prefix: &str) -> Vec<crate::tui::images::Placed<'a>> {
    let mut placed: Vec<_> = app
        .images
        .placed()
        .into_iter()
        .filter(|tile| tile.key.starts_with(prefix))
        .collect();
    placed.sort_by_key(|tile| (tile.cells.y, tile.cells.x));
    placed
}

/// The open message on its own, with the cursor and the focus on it.
fn open_alone(app: &mut App, m: Message) {
    app.timeline.messages = vec![m];
    app.timeline.cursor = 0;
    app.timeline.unread_marker = None;
    app.focus = Focus::Timeline;
    app.timeline.top_line = None;
}

#[test]
fn a_tile_grid_is_drawn_when_it_fits_and_named_when_it_does_not() {
    use crate::tui::ui::timeline::layout::{measure_grid, tile_size};
    let (dir, mut app) = fixture();
    let m = pictures_message(&mut app, dir.path(), "p", &[(300, 100); 4], false);
    open_alone(&mut app, m.clone());
    let (s, painted) = render_painted(&mut app, 120, 60);
    assert!(!s.contains("(scroll here"), "all four drawn:\n{s}");
    assert!(painted, "the tiles are placed:\n{s}");
    let rect = app.hits.messages[0].0;
    let (cols, rows) = tile_size(app.images.font_size(), rect.width, 60);
    assert_eq!(
        rect.height,
        2 + 2 * rows,
        "header, body and two rows of tiles"
    );
    let (_, grid) = measure_grid(&mut app.images, &m, rect.width, 60);
    assert_eq!(rect.height, 2 + grid, "the measure and the draw agree");

    // Each tile is a square copy: the middle of the picture in a transparent inset.
    let placed = tiles_placed(&app, "p:");
    assert_eq!(placed.len(), 4, "one copy per tile");
    for tile in &placed {
        assert_eq!((tile.cells.width, tile.cells.height), (cols, rows));
        let (width, height) = tile.pixels.dimensions();
        assert_eq!(
            (width, height),
            (u32::from(cols) * 10, u32::from(rows) * 20)
        );
        assert!(width.abs_diff(height) <= 10, "square to a half cell");
        assert!(!tile.rgb, "a transparent inset");
        assert_eq!(tile.pixels.get_pixel(0, 0).0[3], 0, "no pixel at the edge");
        assert_eq!(tile.pixels.get_pixel(width / 2, height / 2).0[3], 255);
    }
    let places: Vec<(u16, u16)> = placed
        .iter()
        .map(|tile| (tile.cells.x - rect.x, tile.cells.y - placed[0].cells.y))
        .collect();
    assert_eq!(
        places,
        [(0, 0), (cols, 0), (2 * cols, 0), (0, rows)],
        "left aligned, the tiles touch in their cells"
    );

    let mut named = false;
    for h in 5..12 {
        app.timeline.top_line = None;
        named |= render(&mut app, 120, h).contains("(scroll here to show the pictures");
    }
    assert!(named, "a short viewport names a cut row");

    // Own tiles are drawn too, flush right.
    app.timeline.messages[0].from_me = true;
    app.timeline.top_line = None;
    let (s, painted) = render_painted(&mut app, 120, 40);
    assert!(!s.contains("(scroll here"), "{s}");
    assert!(painted, "{s}");
    let rect = app.hits.messages[0].0;
    let rights: Vec<u16> = tiles_placed(&app, "p:")
        .iter()
        .map(|tile| tile.cells.right())
        .collect();
    assert_eq!(
        rights[2],
        rect.right(),
        "the full first row ends at the right edge"
    );
    assert_eq!(
        rights[3],
        rect.right(),
        "the lone tile of the second row too"
    );
}

#[test]
fn more_than_six_pictures_end_in_a_more_tile() {
    let (dir, mut app) = fixture();
    for (count, more) in [(7, "+2 more"), (20, "+15 more")] {
        let id = format!("m{count}");
        let m = pictures_message(&mut app, dir.path(), &id, &vec![(100, 100); count], false);
        open_alone(&mut app, m);
        let (s, _) = render_painted(&mut app, 120, 40);
        assert!(s.contains(more), "{count} pictures:\n{s}");
        let placed: Vec<(String, bool)> = tiles_placed(&app, &format!("{id}:"))
            .iter()
            .map(|tile| (tile.key.to_owned(), tile.dimmed))
            .collect();
        let expected: Vec<(String, bool)> =
            (0..6).map(|i| (format!("{id}:a{i}"), i == 5)).collect();
        assert_eq!(
            placed, expected,
            "the sixth picture is the dimmed ground of the more tile"
        );
    }

    // Six show all, without a more tile.
    let m = pictures_message(&mut app, dir.path(), "six", &[(100, 100); 6], false);
    open_alone(&mut app, m);
    let (s, _) = render_painted(&mut app, 120, 40);
    assert!(!s.contains(" more"), "{s}");
    assert_eq!(tiles_placed(&app, "six:").len(), 6);
}

#[test]
fn a_video_decodes_only_when_its_card_is_on_screen() {
    let (dir, mut app) = fixture();
    app.images.use_fake_motion(dir.path());
    let clip = dir.path().join("clip.mp4");
    std::fs::write(&clip, b"clip").unwrap();
    let mut first = fixtures::message("v", "signal:alice", 1_700_000_000_000, false, "a clip");
    first.attachments.push(Attachment {
        local_path: Some(clip),
        ..Attachment::new("v:a0".into(), "video/mp4")
    });
    let later = (1..40).map(|n| {
        let ts = 1_700_000_000_000 + n * 60_000;
        fixtures::message(&format!("t{n}"), "signal:alice", ts, false, "text")
    });
    open_alone(&mut app, first);
    app.timeline.messages.extend(later);
    app.timeline.cursor = app.timeline.messages.len() - 1;

    let s = render(&mut app, 120, 30);
    assert!(!s.contains("a clip"), "the video is above the screen:\n{s}");
    assert!(
        !app.images.is_pending("v:a0"),
        "the layout starts no video decode"
    );

    app.timeline.cursor = 0;
    let s = render(&mut app, 120, 30);
    assert!(s.contains("a clip"), "the video is on screen:\n{s}");
    assert!(
        app.images.is_pending("v:a0"),
        "the card on screen starts the first frame"
    );
}

#[tokio::test]
async fn a_tgs_sticker_shows_its_still_under_its_emoji_line_as_a_static_sticker() {
    use crate::tui::images::sticker_tests::{gzip, moving_square, sticker};
    let (dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let data = gzip(moving_square(3).as_bytes());
    let mut m = fixtures::message("s", "signal:alice", 1_700_000_000_000, false, "👍");
    m.kind = MsgKind::Sticker;
    m.attachments.push(sticker(
        dir.path(),
        "square.tgs",
        "application/x-tgsticker",
        &data,
    ));
    let key = m.attachments[0].id.clone();
    open_alone(&mut app, m);

    let s = render(&mut app, 120, 30);
    assert!(
        app.images.is_pending(&key),
        "the card on screen starts the still:\n{s}"
    );
    for _ in 0..100 {
        fake.settle(&mut app).await;
        if !app.images.is_pending(&key) {
            break;
        }
    }
    let s = render(&mut app, 120, 30);
    let placed = tiles_placed(&app, &key);
    assert_eq!(placed.len(), 1, "the still shows:\n{s}");
    let emoji_row = s
        .lines()
        .position(|line| line.contains('👍'))
        .expect("the emoji line stays");
    assert!(
        emoji_row < usize::from(placed[0].cells.y),
        "the emoji line is above the picture, as for every sticker:\n{s}"
    );
}

#[test]
fn a_tile_without_its_picture_names_it_and_other_files_stay_cards() {
    let (dir, mut app) = fixture();
    let mut m = pictures_message(&mut app, dir.path(), "p", &[(100, 100)], false);
    let notes = dir.path().join("notes.pdf");
    std::fs::write(&notes, b"%PDF").unwrap();
    m.attachments.push(Attachment {
        filename: Some("far.jpg".into()),
        ..Attachment::new("p:a1".into(), "image/jpeg")
    });
    m.attachments.push(Attachment {
        filename: Some("notes.pdf".into()),
        local_path: Some(notes),
        ..Attachment::new("p:a2".into(), "application/pdf")
    });
    // A PDF shows its first page as a picture. This one has no page, so it stays a card.
    app.images.insert_decoded("p:a2".into(), None);
    open_alone(&mut app, m);
    let (s, _) = render_painted(&mut app, 120, 40);
    assert!(
        s.contains("▣ far.jpg"),
        "the tile names the missing picture:\n{s}"
    );
    assert!(s.contains("(not"), "{s}");
    assert!(s.contains("▣ notes.pdf"), "the file is a card:\n{s}");
    let placed = tiles_placed(&app, "p:");
    assert_eq!(placed.len(), 1, "only the downloaded picture");
    let rect = app.hits.messages[0].0;
    let card_row = s.lines().position(|l| l.contains("▣ notes.pdf")).unwrap();
    let tile_bottom = placed[0].cells.bottom();
    assert_eq!(
        usize::from(tile_bottom),
        card_row,
        "the card is under the grid"
    );
    assert_eq!(rect.bottom(), tile_bottom + 1, "the card is the last row");
}

#[test]
fn a_single_picture_that_the_cache_evicted_says_that_it_loads() {
    let (dir, mut app) = fixture();
    let mut m = fixtures::message("p", "signal:alice", 1_700_000_000_000, false, "photo");
    m.attachments.push(Attachment {
        filename: Some("beach.png".into()),
        local_path: Some(png(dir.path(), "beach.png", 100, 60)),
        ..Attachment::new("p:a0".into(), "image/png")
    });
    // A finished decode leaves the size for the layout. The slot is gone, as after an eviction.
    app.images.ready(
        "p:a0".into(),
        1,
        Some(image::DynamicImage::new_rgb8(100, 60)),
    );
    assert!(!app.images.is_ready("p:a0"));
    open_alone(&mut app, m);
    let (s, painted) = render_painted(&mut app, 120, 40);
    assert!(!painted, "no bitmap yet");
    // The box is 10 columns wide, so the line wraps.
    assert!(
        s.contains("loading") && s.contains("picture…"),
        "the box is not empty:\n{s}"
    );
}

/// Alice with a decoded avatar, and her chat open with a message of one picture and a message
/// of two tiles. Returns the cache key of the avatar.
fn chat_with_three_pictures(app: &mut App, dir: &std::path::Path) -> String {
    use crate::tui::images::avatar_key;
    let alice = conv("signal:alice");
    let avatar = png(dir, "alice.png", 40, 40);
    app.update_convs(|convs| {
        if let Some(c) = convs.iter_mut().find(|c| c.id == alice) {
            c.avatar = Some(avatar);
        }
    });
    let key = avatar_key(&alice);
    app.images
        .insert_decoded(key.clone(), Some(image::DynamicImage::new_rgb8(40, 40)));
    let one = pictures_message(app, dir, "one", &[(100, 100)], false);
    let two = pictures_message(app, dir, "two", &[(100, 100); 2], false);
    open_alone(app, one);
    app.timeline.messages.push(two);
    key
}

/// The form of each picture of the open chat after the last render, `true` for the dimmed
/// copy: the header picture (four rows high), the message picture and the two tiles.
fn chat_forms(app: &App, avatar: &str) -> Vec<(String, bool)> {
    let mut forms: Vec<(String, bool)> = app
        .images
        .placed()
        .iter()
        .filter(|placed| {
            placed.key.starts_with("one:")
                || placed.key.starts_with("two:")
                || (placed.key == avatar && placed.cells.height == 4)
        })
        .map(|placed| (placed.key.to_owned(), placed.dimmed))
        .collect();
    forms.sort();
    forms
}

#[test]
fn the_chat_pictures_dim_with_the_chat_pane_in_both_layouts() {
    let (dir, mut app) = fixture();
    let avatar = chat_with_three_pictures(&mut app, dir.path());
    let all = |dimmed: bool| -> Vec<(String, bool)> {
        let mut forms: Vec<(String, bool)> = ["one:a0", "two:a0", "two:a1", avatar.as_str()]
            .iter()
            .map(|key| ((*key).to_owned(), dimmed))
            .collect();
        forms.sort();
        forms
    };
    for layout in [Layout::Minimal, Layout::Maximal] {
        app.panes = frame::Panes::new(layout, app.panes.list_shown());
        app.panes.show_list();
        app.focus = Focus::Sidebar;
        render(&mut app, 120, 50);
        assert_eq!(
            chat_forms(&app, &avatar),
            all(true),
            "{layout:?}: the list has the focus"
        );
        app.focus = Focus::Timeline;
        render(&mut app, 120, 50);
        assert_eq!(
            chat_forms(&app, &avatar),
            all(false),
            "{layout:?}: the chat has the focus"
        );
        app.focus = Focus::Composer;
        render(&mut app, 120, 50);
        assert_eq!(
            chat_forms(&app, &avatar),
            all(false),
            "{layout:?}: the composer"
        );
        // Without the list, nothing is dimmed.
        app.panes = frame::Panes::new(app.panes.layout(), false);
        app.focus = Focus::Sidebar;
        render(&mut app, 120, 50);
        assert_eq!(chat_forms(&app, &avatar), all(false), "{layout:?}: no list");
    }
}

#[test]
fn a_focus_change_back_and_forth_moves_the_chat_pictures_and_sends_no_pixels() {
    let (dir, mut app) = fixture();
    let avatar = chat_with_three_pictures(&mut app, dir.path());
    // The output of the flush after a render with `focus`, once the four chat pictures show.
    let flushed = |app: &mut App, focus: Focus| {
        app.focus = focus;
        render(app, 120, 50);
        assert_eq!(chat_forms(app, &avatar).len(), 4, "{focus:?}");
        let mut out = Vec::new();
        app.images.flush(&mut out).unwrap();
        String::from_utf8_lossy(&out).into_owned()
    };
    assert!(
        flushed(&mut app, Focus::Timeline).contains("a=T,"),
        "the bright copies"
    );
    assert!(
        flushed(&mut app, Focus::Sidebar).contains("a=T,"),
        "the dimmed copies"
    );
    for focus in [Focus::Timeline, Focus::Sidebar, Focus::Timeline] {
        let out = flushed(&mut app, focus);
        assert!(!out.is_empty(), "{focus:?}: the placements move");
        assert!(
            !out.contains("a=T,"),
            "{focus:?}: the terminal holds both forms"
        );
    }
}

/// `render`, plus whether the render placed a picture on the open message.
fn render_painted(app: &mut App, w: u16, h: u16) -> (String, bool) {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    let buf = terminal.backend().buffer().clone();
    let rect = app.hits.messages[0].0;
    let painted = app
        .images
        .placed()
        .iter()
        .any(|placed| placed.cells.intersects(rect));
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    (out, painted)
}

#[tokio::test]
async fn every_picture_of_a_message_opens_in_one_launch() {
    let (dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let m = pictures_message(&mut app, dir.path(), "p", &[(100, 100); 3], false);
    let paths: Vec<String> = m
        .attachments
        .iter()
        .map(|a| a.local_path.clone().unwrap().display().to_string())
        .collect();
    // A command that cannot exist: the attempt shows up in the status, nothing launches.
    let missing = dir.path().join("no-such-opener").display().to_string();
    app.cfg.open.insert("image/*".into(), missing.clone());
    // The `[open]` entry wins over the gallery.
    app.cfg.gallery = Some(dir.path().join("no-such-gallery").display().to_string());
    app.timeline.messages = vec![m];
    app.timeline.cursor = 0;
    app.focus = Focus::Timeline;
    handle_key(&mut app, key(KeyCode::Enter));
    assert!(
        app.status
            .text
            .starts_with(&format!("{missing} {}: ", paths.join(" "))),
        "one launch with all paths: {}",
        app.status.text
    );
    fake.settle(&mut app).await;
    assert!(fake.requests().is_empty());
}

/// A gallery item of `message_id`.
fn media(message_id: &str, index: usize, path: &std::path::Path) -> MediaItem {
    MediaItem {
        message_id: message_id.into(),
        index,
        path: path.to_owned(),
    }
}

/// The gallery folder of `conv`.
fn gallery_of(app: &App, conv: &str) -> std::path::PathBuf {
    gallery_folder(&app.paths.gallery_dir(), &conv.parse().unwrap())
}

/// The links of the gallery folder of `conv` with their targets, by name.
fn gallery_links(app: &App, conv: &str) -> Vec<(String, std::path::PathBuf)> {
    let mut links: Vec<_> = std::fs::read_dir(gallery_of(app, conv))
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            (name, std::fs::read_link(entry.path()).unwrap())
        })
        .collect();
    links.sort();
    links
}

#[tokio::test]
async fn o_on_a_picture_opens_the_gallery_of_the_whole_chat_in_chat_order() {
    let answer: Arc<Mutex<Vec<MediaItem>>> = Arc::default();
    let (dir, mut app, mut fake) = fixture_with_fake({
        let answer = Arc::clone(&answer);
        move |req| match req {
            Request::ChatMedia { conv } if conv.to_string() == "signal:alice" => {
                Ok(Response::ChatMedia(answer.lock().unwrap().clone()))
            }
            _ => Ok(Response::Ok),
        }
    });
    // A command that cannot exist: the attempt shows up in the status, nothing launches.
    let gallery = dir.path().join("no-such-gallery").display().to_string();
    app.cfg.gallery = Some(gallery.clone());
    let m = pictures_message(&mut app, dir.path(), "p", &[(100, 100); 2], false);
    let pictures: Vec<_> = m
        .attachments
        .iter()
        .map(|a| a.local_path.clone().unwrap())
        .collect();
    let older = dir.path().join("Older.JPG");
    let clip = dir.path().join("clip.mp4");
    std::fs::write(&older, b"jpg").unwrap();
    std::fs::write(&clip, b"mp4").unwrap();
    *answer.lock().unwrap() = vec![
        media("o", 0, &older),
        media("p", 0, &pictures[0]),
        media("p", 1, &pictures[1]),
        media("n", 2, &clip),
    ];
    app.timeline.messages = vec![m];
    app.timeline.cursor = 0;
    app.focus = Focus::Timeline;
    press(&mut app, "o");
    fake.settle(&mut app).await;

    let folder = gallery_of(&app, "signal:alice");
    assert_eq!(
        launched_paths(&app.status.text, &gallery),
        [folder.join("00002.png").display().to_string()],
        "the first picture of the message is the selected one"
    );
    let name = |n: &str| n.to_owned();
    assert_eq!(
        gallery_links(&app, "signal:alice"),
        [
            (name("00001.jpg"), older),
            (name("00002.png"), pictures[0].clone()),
            (name("00003.png"), pictures[1].clone()),
            (name("00004.mp4"), clip),
        ]
    );
    assert!(
        matches!(&fake.requests()[..], [Request::ChatMedia { conv }] if conv.to_string() == "signal:alice"),
        "{:?}",
        fake.requests()
    );

    // The next open writes the folder again, so no link of the last one stays. The answer
    // lacks the opened picture, so its link comes last.
    *answer.lock().unwrap() = vec![media("p", 1, &pictures[1])];
    press(&mut app, "o");
    fake.settle(&mut app).await;
    assert_eq!(
        launched_paths(&app.status.text, &gallery),
        [folder.join("00002.png").display().to_string()]
    );
    assert_eq!(
        gallery_links(&app, "signal:alice"),
        [
            (name("00001.png"), pictures[1].clone()),
            (name("00002.png"), pictures[0].clone()),
        ]
    );
    let left: Vec<_> = std::fs::read_dir(app.paths.gallery_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(left, [folder], "no temporary folder stays");
}

#[tokio::test]
async fn a_missing_picture_downloads_first_then_the_gallery_opens() {
    let fetched = std::path::PathBuf::from("/tmp/schnattr-test/fetched.jpg");
    let (dir, mut app, mut fake) = fixture_with_fake({
        let fetched = fetched.clone();
        move |req| match req {
            Request::Download { .. } => Ok(Response::Path(fetched.clone())),
            Request::ChatMedia { .. } => Ok(Response::ChatMedia(vec![media("p", 0, &fetched)])),
            _ => Ok(Response::Ok),
        }
    });
    let gallery = dir.path().join("no-such-gallery").display().to_string();
    app.cfg.gallery = Some(gallery.clone());
    let mut m = fixtures::message("p", "signal:alice", 1_700_000_000_000, false, "");
    m.attachments.push(Attachment {
        filename: Some("beach.jpg".into()),
        // The cache trim removed the file, and the loaded message still names it.
        local_path: Some(dir.path().join("evicted.jpg")),
        remote_ref: Some("r".into()),
        ..Attachment::new("p:a0".into(), "image/jpeg")
    });
    app.timeline.messages = vec![m];
    app.timeline.cursor = 0;
    app.focus = Focus::Timeline;
    press(&mut app, "o");
    assert_eq!(app.status.text, "Downloading beach.jpg…");
    fake.settle(&mut app).await;

    let folder = gallery_of(&app, "signal:alice");
    assert_eq!(
        launched_paths(&app.status.text, &gallery),
        [folder.join("00001.jpg").display().to_string()]
    );
    assert_eq!(
        gallery_links(&app, "signal:alice"),
        [("00001.jpg".to_owned(), fetched)]
    );
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [
            Request::Download { message_id, attachment_id },
            Request::ChatMedia { conv },
        ] if message_id == "p" && attachment_id == "p:a0" && conv.to_string() == "signal:alice"),
        "{reqs:?}"
    );
}

#[tokio::test]
async fn a_failed_download_is_reported_and_the_other_pictures_still_show() {
    let (dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::Download { attachment_id, .. } if attachment_id == "p:a2" => {
            anyhow::bail!("gone from the server")
        }
        Request::Download { attachment_id, .. } => Ok(Response::Path(std::path::PathBuf::from(
            format!("/tmp/schnattr-test/{attachment_id}.jpg"),
        ))),
        _ => Ok(Response::Ok),
    });
    let mut m = pictures_message(&mut app, dir.path(), "p", &[(100, 100); 1], false);
    for i in 2..4 {
        m.attachments.push(Attachment {
            remote_ref: Some("r".into()),
            ..Attachment::new(format!("p:a{i}"), "image/jpeg")
        });
    }
    let missing = dir.path().join("no-such-opener").display().to_string();
    app.cfg.open.insert("image/*".into(), missing.clone());
    app.timeline.messages = vec![m];
    app.timeline.cursor = 0;
    app.focus = Focus::Timeline;
    press(&mut app, "o");
    fake.settle(&mut app).await;
    let opened = launched_paths(&app.status.text, &missing);
    assert_eq!(
        opened.len(),
        2,
        "the one on disk and the one that arrived: {opened:?}"
    );

    // The launch line took the status. The failure stays in the alert queue.
    assert!(
        app.status
            .alert_line()
            .contains("Download failed: gone from the server"),
        "{}",
        app.status.alert_line()
    );
}

#[tokio::test]
async fn o_downloads_the_missing_pictures_then_shows_them_all() {
    let (dir, mut app, mut fake) = fixture_with_fake(|req| match req {
        Request::Download { attachment_id, .. } => Ok(Response::Path(std::path::PathBuf::from(
            format!("/tmp/schnattr-test/{attachment_id}.jpg"),
        ))),
        _ => Ok(Response::Ok),
    });
    let mut m = pictures_message(&mut app, dir.path(), "p", &[(100, 100); 2], false);
    let ready: Vec<std::path::PathBuf> = m
        .attachments
        .iter()
        .filter_map(|a| a.local_path.clone())
        .collect();
    for i in 2..4 {
        m.attachments.push(Attachment {
            remote_ref: Some("r".into()),
            ..Attachment::new(format!("p:a{i}"), "image/jpeg")
        });
    }
    // Not a picture: left alone.
    m.attachments.push(Attachment {
        local_path: Some(dir.path().join("notes.zip")),
        ..Attachment::new("p:a4".into(), "application/zip")
    });
    let missing = dir.path().join("no-such-opener").display().to_string();
    app.cfg.open.insert("image/*".into(), missing.clone());
    app.timeline.messages = vec![m];
    app.timeline.cursor = 0;
    app.focus = Focus::Timeline;
    press(&mut app, "l");
    assert_eq!(app.status.text, "Downloading 2 of 4 pictures…");

    let first = tokio::time::timeout(Duration::from_secs(2), fake.rx.recv())
        .await
        .unwrap()
        .unwrap();
    handle_msg(&mut app, first);
    assert_eq!(
        app.status.text, "downloaded 1 of 2 pictures…",
        "the first reply alone opens nothing"
    );
    let second = tokio::time::timeout(Duration::from_secs(2), fake.rx.recv())
        .await
        .unwrap()
        .unwrap();
    handle_msg(&mut app, second);
    let view = launched_paths(&app.status.text, &missing);
    let ready: Vec<String> = ready.iter().map(|p| p.display().to_string()).collect();
    assert_eq!(
        view[..2],
        ready[..],
        "the ones on disk first: {}",
        app.status.text
    );
    let downloaded: Vec<String> = view[2..].to_vec();

    assert_eq!(downloaded.len(), 2);
    for id in ["p:a2", "p:a3"] {
        assert!(
            downloaded.contains(&format!("/tmp/schnattr-test/{id}.jpg")),
            "{downloaded:?}"
        );
    }
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 2, "{reqs:?}");
    assert!(
        reqs.iter().all(
            |r| matches!(r, Request::Download { message_id, attachment_id }
            if message_id == "p" && attachment_id.starts_with("p:a"))
        ),
        "{reqs:?}"
    );

    // Nothing on disk and nothing to fetch: the old answer.
    app.timeline.messages[0].attachments.truncate(4);
    for a in &mut app.timeline.messages[0].attachments {
        a.local_path = None;
        a.remote_ref = None;
    }
    press(&mut app, "o");
    assert_eq!(app.status.text, "Attachment is not available");
}

/// The paths a failed `launch` of `opener` reported in `status` (`<opener> <paths>: <error>`).
/// The error can hold a `: ` too (`start <program>: <reason>` of `tuilibr::programs::launch`),
/// and the temporary paths hold none, so the first `: ` ends the paths.
fn launched_paths(status: &str, opener: &str) -> Vec<String> {
    let rest = status
        .strip_prefix(&format!("{opener} "))
        .unwrap_or_else(|| panic!("not a launch of {opener}: {status}"));
    let (paths, _) = rest.split_once(": ").unwrap();
    paths.split(' ').map(str::to_owned).collect()
}

#[tokio::test]
async fn more_pictures_on_screen_than_the_cache_holds_all_show_and_stay() {
    let (dir, mut app, mut fake) = fixture_with_fake(|_| Ok(Response::Ok));
    // About seventy chats in the list, each with its shared icon.
    let base = app.convs[0].clone();
    let extra: Vec<Conversation> = (0..70)
        .map(|n| {
            let mut c = base.clone();
            c.id = format!("signal:extra{n}").parse().unwrap();
            c.title = format!("Chat {n}");
            c.last_activity -= i64::from(n) + 1;
            c
        })
        .collect();
    app.update_convs(|convs| convs.extend(extra));
    // Two messages with six photos each: twelve tiles. With the list and the header, more
    // than the 48 bitmaps of the cache are on screen at once.
    let messages: Vec<Message> = ["photos", "more"]
        .into_iter()
        .zip([1_700_000_000_000, 1_700_000_060_000])
        .map(|(id, ts)| {
            let mut m = fixtures::message(id, "signal:alice", ts, false, "photos");
            for i in 0..6 {
                let name = format!("{id}-{i}.png");
                m.attachments.push(Attachment {
                    filename: Some(name.clone()),
                    local_path: Some(png(dir.path(), &name, 30, 20)),
                    ..Attachment::new(format!("{id}:a{i}"), "image/png")
                });
            }
            m
        })
        .collect();
    let keys: Vec<String> = messages
        .iter()
        .flat_map(|m| m.attachments.iter().map(|a| a.id.clone()))
        .collect();
    app.timeline.messages = messages;
    app.timeline.cursor = 0;
    app.timeline.unread_marker = None;
    app.focus = Focus::Timeline;
    let ready = |app: &App| keys.iter().filter(|k| app.images.is_ready(k)).count();
    for _ in 0..60 {
        render(&mut app, 160, 120);
        fake.settle(&mut app).await;
        if ready(&app) == keys.len() {
            break;
        }
    }
    let missing: Vec<(String, bool)> = keys
        .iter()
        .filter(|k| !app.images.is_ready(k))
        .map(|k| (k.clone(), app.images.is_pending(k)))
        .collect();
    assert_eq!(
        ready(&app),
        keys.len(),
        "every photo on screen is decoded: {missing:?}"
    );
    let shown = app.hits.messages.len();
    assert_eq!(shown, 2, "both messages are on screen");
    let on_screen = app.images.placed().len();
    assert!(
        on_screen > 48,
        "more pictures than the cache holds: {on_screen}"
    );
    // The next frames keep them and decode nothing again.
    for _ in 0..3 {
        render(&mut app, 160, 120);
        assert_eq!(fake.settle(&mut app).await, 0, "no decode started again");
    }
    assert_eq!(ready(&app), keys.len(), "the photos stay");
}

// ---------------------------------------------------------------------------------------------
// `S`: save every attachment of the message to Downloads

#[tokio::test]
async fn capital_s_saves_each_file_of_the_message_to_downloads_and_numbers_a_taken_name() {
    use crate::adapters::common::quarantine_of;
    let fetched = std::path::PathBuf::from("/tmp/schnattr-test/fetched-for-downloads.jpg");
    std::fs::create_dir_all(fetched.parent().unwrap()).unwrap();
    std::fs::write(&fetched, b"jpeg").unwrap();
    let (dir, mut app, mut fake) = fixture_with_fake({
        let fetched = fetched.clone();
        move |req| match req {
            Request::Download { .. } => Ok(Response::Path(fetched.clone())),
            _ => Ok(Response::Ok),
        }
    });
    let on_disk = dir.path().join("cache/invoice.pdf");
    std::fs::create_dir_all(on_disk.parent().unwrap()).unwrap();
    std::fs::write(&on_disk, b"pdf").unwrap();
    assert!(
        std::process::Command::new("/usr/bin/xattr")
            .args(["-w", "com.apple.quarantine", "0081;0;schnattr;"])
            .arg(&on_disk)
            .status()
            .unwrap()
            .success()
    );
    let mut m = fixtures::message("p", "signal:alice", 1_700_000_000_000, false, "");
    m.attachments.push(Attachment {
        filename: Some("Invoice 2026.pdf".into()),
        local_path: Some(on_disk),
        ..Attachment::new("p:a0".into(), "application/pdf")
    });
    m.attachments.push(Attachment {
        filename: Some("beach.jpg".into()),
        remote_ref: Some("r".into()),
        ..Attachment::new("p:a1".into(), "image/jpeg")
    });
    m.attachments.push(Attachment {
        filename: Some("lost.bin".into()),
        ..Attachment::new("p:a2".into(), "application/octet-stream")
    });
    m.attachments.push(Attachment {
        remote_ref: Some("r".into()),
        ..Attachment::new("p:a3".into(), "text/x-signal-plain")
    });
    app.timeline.messages = vec![m];
    app.timeline.cursor = 0;
    app.focus = Focus::Timeline;

    press(&mut app, "S");
    assert_eq!(
        app.status.text, "Downloading 1 of 3 files…",
        "the long text does not count"
    );
    fake.settle(&mut app).await;
    assert_eq!(
        app.status.text,
        "Saved 2 of 3 files to Downloads: lost.bin is not available"
    );
    let downloads = app.paths.downloads_dir.clone();
    let saved = |names: &[&str]| {
        let mut got: Vec<String> = std::fs::read_dir(&downloads)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        got.sort();
        assert_eq!(got, names);
    };
    saved(&["Invoice 2026.pdf", "beach.jpg"]);
    assert_eq!(
        std::fs::read(downloads.join("Invoice 2026.pdf")).unwrap(),
        b"pdf"
    );
    assert_eq!(std::fs::read(downloads.join("beach.jpg")).unwrap(), b"jpeg");
    assert_eq!(
        quarantine_of(&downloads.join("Invoice 2026.pdf")).as_deref(),
        Some("0081;0;schnattr;"),
        "the copy keeps the quarantine attribute"
    );
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [Request::Download { message_id, attachment_id }]
            if message_id == "p" && attachment_id == "p:a1"),
        "the long text never downloads: {reqs:?}"
    );

    // A second save keeps the first copies.
    press(&mut app, "S");
    fake.settle(&mut app).await;
    saved(&[
        "Invoice 2026 2.pdf",
        "Invoice 2026.pdf",
        "beach 2.jpg",
        "beach.jpg",
    ]);
}

#[test]
fn capital_s_without_an_attachment_says_so_and_download_names_stay_plain() {
    use crate::tui::actions::{download_name, free_name};
    let (_dir, mut app) = fixture();
    app.timeline.messages = vec![fixtures::message(
        "p",
        "signal:alice",
        1_700_000_000_000,
        false,
        "text only",
    )];
    app.timeline.cursor = 0;
    app.focus = Focus::Timeline;
    press(&mut app, "S");
    assert_eq!(app.status.text, "No attachment to save");

    assert_eq!(download_name("Invoice 2026.pdf"), "Invoice 2026.pdf");
    assert_eq!(download_name("../etc/passwd"), "passwd");
    assert_eq!(download_name("a:b.txt"), "b.txt");
    assert_eq!(download_name(".hidden"), "hidden");
    assert_eq!(download_name(" . "), "attachment");
    assert_eq!(download_name("image/jpeg"), "jpeg");

    let dir = tempfile::tempdir().unwrap();
    assert_eq!(free_name(dir.path(), "a.txt"), dir.path().join("a.txt"));
    std::fs::write(dir.path().join("a.txt"), b"").unwrap();
    std::fs::write(dir.path().join("a 2.txt"), b"").unwrap();
    assert_eq!(free_name(dir.path(), "a.txt"), dir.path().join("a 3.txt"));
    std::fs::write(dir.path().join("noext"), b"").unwrap();
    assert_eq!(free_name(dir.path(), "noext"), dir.path().join("noext 2"));
    std::fs::write(dir.path().join(".rc"), b"").unwrap();
    assert_eq!(free_name(dir.path(), ".rc"), dir.path().join(".rc 2"));
}

#[tokio::test]
async fn o_downloads_a_file_that_the_cache_trim_removed() {
    let (dir, mut app, _fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let gone = Some(dir.path().join("trimmed"));
    let file = Attachment {
        local_path: gone.clone(),
        remote_ref: Some("r".into()),
        ..Attachment::new("f:a0".into(), "application/zip")
    };
    let mut m = fixtures::message("f", "signal:alice", 0, false, "");
    m.attachments = vec![file];
    let missing = dir.path().join("no-such-opener").display().to_string();
    app.cfg
        .open
        .insert("application/zip".into(), missing.clone());
    app.cfg.open.insert("image/*".into(), missing);
    app.cfg.gallery = None;
    app.timeline.messages = vec![m];
    app.timeline.cursor = 0;
    app.focus = Focus::Timeline;
    press(&mut app, "o");
    assert!(
        app.status.text.starts_with("Downloading "),
        "{}",
        app.status.text
    );

    app.timeline.messages[0].attachments = vec![Attachment {
        local_path: gone,
        remote_ref: Some("r".into()),
        ..Attachment::new("f:a1".into(), "image/jpeg")
    }];
    press(&mut app, "o");
    assert_eq!(app.status.text, "Downloading 1 of 1 pictures…");
}

#[tokio::test]
async fn a_picker_choice_that_sends_nothing_keeps_the_reply_target() {
    let (dir, mut app, _fake) = fixture_with_fake(|_| Ok(Response::Ok));
    app.composer.reply_to = Some("signal:alice:m1".into());
    let conv: crate::model::ConvId = "signal:alice".parse().unwrap();
    crate::tui::attach::send_files(&mut app, &conv, vec![dir.path().join("gone.png")]);
    assert_eq!(app.composer.reply_to.as_deref(), Some("signal:alice:m1"));
}

#[test]
fn a_dropped_path_with_an_escaped_space_or_quotes_is_the_file() {
    let (dir, mut app) = fixture();
    let file = dir.path().join("Screen Shot.png");
    std::fs::write(&file, b"png").unwrap();
    let path = file.display().to_string();
    app.composer.mode = ComposerMode::Attach;
    for dropped in [
        path.replace(' ', "\\ "),
        format!("'{path}' "),
        format!("\"{path}\""),
    ] {
        compose::paste(&mut app, &dropped);
        assert_eq!(app.composer.field.text(), path, "{dropped}");
    }
    compose::paste(&mut app, "'not a file'");
    assert_eq!(app.composer.field.text(), "'not a file'", "stays as pasted");
}
