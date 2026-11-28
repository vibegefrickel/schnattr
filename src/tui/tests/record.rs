//! Voice messages: `m`, the RECORD mode, enter, esc, the limit and a failed ffmpeg, against a
//! fake recorder.

use std::path::PathBuf;

use super::*;
use crate::tui::{
    app::Mode,
    voice::{Child, Format, LIMIT},
};

/// What the fake recorder saw, and how its process ends.
#[derive(Default)]
struct Recorder {
    started: Vec<(PathBuf, Format)>,
    stopped: usize,
    killed: usize,
    /// `None` while it records.
    exit: Option<Result<(), String>>,
    /// How long ffmpeg takes to finish the file after the stop signal.
    stop_delay: Duration,
}

type Shared = Arc<Mutex<Recorder>>;

/// A recorder process that only reports what `Recorder` says.
struct FakeChild(Shared);

impl Child for FakeChild {
    fn exited(&mut self) -> Option<Result<(), String>> {
        self.0.lock().unwrap().exit.clone()
    }

    fn stop(&mut self, _grace: Duration) -> Result<(), String> {
        let delay = self.0.lock().map_err(|e| e.to_string())?.stop_delay;
        std::thread::sleep(delay);
        let mut recorder = self.0.lock().map_err(|e| e.to_string())?;
        recorder.stopped += 1;
        recorder.exit.clone().unwrap_or(Ok(()))
    }

    fn kill(&mut self) {
        self.0.lock().unwrap().killed += 1;
    }
}

/// The fixture with ffmpeg "found" and a fake recorder that writes the file at its start.
fn recording_fixture() -> (tempfile::TempDir, App, Fake, Shared) {
    let (dir, mut app, fake) = fixture_with_fake(|_| Ok(Response::Ok));
    let recorder = Shared::default();
    let state = Arc::clone(&recorder);
    app.voice.ffmpeg = Some("/fake/ffmpeg".into());
    app.voice.start = Box::new(move |_, path, format| {
        std::fs::write(path, b"voice")?;
        state
            .lock()
            .unwrap()
            .started
            .push((path.to_owned(), format));
        Ok(Box::new(FakeChild(Arc::clone(&state))))
    });
    app.focus = Focus::Timeline;
    (dir, app, fake, recorder)
}

/// The file of the running recording.
fn recorded_path(recorder: &Shared) -> PathBuf {
    recorder.lock().unwrap().started[0].0.clone()
}

/// Apply what comes back until ffmpeg finished the file on its thread, then the answers.
async fn wait_stopped(app: &mut App, fake: &mut Fake) {
    while app.records() {
        let msg = tokio::time::timeout(Duration::from_secs(5), fake.rx.recv())
            .await
            .expect("the stop thread answers")
            .unwrap();
        handle_msg(app, msg);
    }
    fake.settle(app).await;
}

/// The recording began `seconds` ago.
fn back_date(app: &mut App, seconds: u64) {
    let recording = app.voice.recording.as_mut().unwrap();
    recording.started = Instant::now()
        .checked_sub(Duration::from_secs(seconds))
        .unwrap();
}

#[tokio::test]
async fn m_refuses_a_read_only_chat_and_a_mac_without_ffmpeg() {
    let (_dir, mut app, fake, recorder) = recording_fixture();
    app.convs[0].can_send = false;
    press(&mut app, "m");
    assert_eq!(app.status.text, "This chat is read-only");
    assert_eq!(app.mode(), Mode::Normal);

    app.convs[0].can_send = true;
    app.voice.ffmpeg = None;
    press(&mut app, "m");
    assert_eq!(app.status.text, actions::NO_FFMPEG);
    assert_eq!(app.mode(), Mode::Normal);
    assert!(recorder.lock().unwrap().started.is_empty());
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn the_mode_block_counts_the_seconds_and_the_draft_stays() {
    let (dir, mut app, _fake, recorder) = recording_fixture();
    app.focus = Focus::Composer;
    compose::insert(&mut app, "half a thought");
    app.focus = Focus::Timeline;
    press(&mut app, "m");
    assert_eq!(app.mode(), Mode::Record);
    let (path, format) = recorder.lock().unwrap().started[0].clone();
    assert_eq!(format, Format::Aac, "Signal gets AAC");
    assert!(path.starts_with(dir.path().join("cache").join("voice")));
    assert_eq!(path.extension().unwrap(), "m4a");

    back_date(&mut app, 7);
    assert!(actions::tick_recording(&mut app, Instant::now()));
    assert!(!actions::tick_recording(&mut app, Instant::now()));
    let screen = render(&mut app, 100, 30);
    assert!(screen.contains(" ● 0:07 "), "{screen}");
    assert!(screen.contains("enter sends  esc cancels"), "{screen}");
    assert!(
        screen.contains("half a thought"),
        "the draft stays: {screen}"
    );
    insta::assert_snapshot!(screen);
    let narrow = render(&mut app, 50, 24);
    assert!(narrow.contains(" ●7 "), "{narrow}");

    // Every other key does nothing. The draft is unchanged.
    press(&mut app, "xq:i");
    handle_key(&mut app, ctrl('a'));
    assert_eq!(app.mode(), Mode::Record);
    assert!(!app.quit);
    assert_eq!(app.composer.field.text(), "half a thought");
}

#[tokio::test]
async fn enter_sends_the_file_as_a_voice_message() {
    let (_dir, mut app, mut fake, recorder) = recording_fixture();
    app.focus = Focus::Composer;
    compose::insert(&mut app, "draft");
    app.focus = Focus::Timeline;
    press(&mut app, "m");
    let path = recorded_path(&recorder);
    handle_key(&mut app, key(KeyCode::Enter));
    wait_stopped(&mut app, &mut fake).await;
    assert_eq!(app.mode(), Mode::Normal);
    assert_eq!(app.composer.field.text(), "draft");
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [Request::SendFile {
            conv: c, path: p, caption: None, reply_to: None, voice: true,
        }] if *c == conv("signal:alice") && *p == path),
        "{reqs:?}"
    );
    assert!(path.is_file(), "the sent file stays for the outbox");
    assert_eq!(recorder.lock().unwrap().stopped, 1);
    assert_eq!(recorder.lock().unwrap().killed, 0);
    assert_eq!(app.status.text, "Queued");
}

#[tokio::test]
async fn a_late_ffmpeg_finishes_off_the_ui_thread_and_the_mode_shows_it() {
    let (_dir, mut app, mut fake, recorder) = recording_fixture();
    recorder.lock().unwrap().stop_delay = Duration::from_millis(300);
    press(&mut app, "m");
    back_date(&mut app, 7);
    actions::tick_recording(&mut app, Instant::now());
    let path = recorded_path(&recorder);
    let pressed = Instant::now();
    handle_key(&mut app, key(KeyCode::Enter));
    assert!(
        pressed.elapsed() < Duration::from_millis(200),
        "enter does not wait for ffmpeg"
    );
    assert_eq!(app.mode(), Mode::Record);
    let screen = render(&mut app, 100, 30);
    assert!(screen.contains(" ■ 0:07 stopping "), "{screen}");
    assert!(screen.contains("finishing the recording"), "{screen}");
    assert!(render(&mut app, 50, 24).contains(" ■7 "));

    // No key acts while ffmpeg finishes: esc does not delete the file that will be sent.
    handle_key(&mut app, key(KeyCode::Esc));
    handle_key(&mut app, key(KeyCode::Enter));
    assert_eq!(app.mode(), Mode::Record);
    assert!(path.is_file());

    wait_stopped(&mut app, &mut fake).await;
    assert_eq!(app.mode(), Mode::Normal);
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [Request::SendFile { voice: true, path: p, .. }] if *p == path),
        "{reqs:?}"
    );
    assert_eq!(recorder.lock().unwrap().stopped, 1);
}

#[tokio::test]
async fn esc_kills_the_recorder_deletes_the_file_and_sends_nothing() {
    let (_dir, mut app, mut fake, recorder) = recording_fixture();
    press(&mut app, "m");
    let path = recorded_path(&recorder);
    assert!(path.is_file());
    handle_key(&mut app, key(KeyCode::Esc));
    assert_eq!(app.mode(), Mode::Normal);
    assert!(!path.exists(), "esc deletes the recording");
    assert_eq!(
        recorder.lock().unwrap().stopped,
        0,
        "no grace for a dropped file"
    );
    assert_eq!(recorder.lock().unwrap().killed, 1);
    fake.settle(&mut app).await;
    assert!(fake.requests().is_empty());
    assert_eq!(app.status.text, "Recording discarded");
}

#[tokio::test]
async fn a_removed_chat_ends_its_recording() {
    let (_dir, mut app, _fake, recorder) = recording_fixture();
    press(&mut app, "m");
    let path = recorded_path(&recorder);
    let conv = app.open.clone().unwrap();
    daemon_push(&mut app, "signal", Push::ConversationRemoved { conv });
    assert!(app.voice.recording.is_none());
    assert!(!path.exists(), "the drop deletes the recording");
    assert_eq!(recorder.lock().unwrap().killed, 1);
    assert!(!actions::tick_recording(&mut app, Instant::now()));
    assert_eq!(app.mode(), Mode::Normal);
}

#[tokio::test]
async fn the_limit_sends_by_itself() {
    let (_dir, mut app, mut fake, recorder) = recording_fixture();
    press(&mut app, "m");
    back_date(&mut app, LIMIT.as_secs());
    assert!(actions::tick_recording(&mut app, Instant::now()));
    wait_stopped(&mut app, &mut fake).await;
    assert_eq!(app.mode(), Mode::Normal);
    let reqs = fake.requests();
    assert!(
        matches!(&reqs[..], [Request::SendFile { voice: true, path, .. }]
            if *path == recorded_path(&recorder)),
        "{reqs:?}"
    );
}

#[tokio::test]
async fn an_immediate_failure_ends_the_mode_with_the_reason() {
    let (_dir, mut app, mut fake, recorder) = recording_fixture();
    press(&mut app, "m");
    let path = recorded_path(&recorder);
    recorder.lock().unwrap().exit = Some(Err(
        "[AVFoundation indev @ 0x1] Audio device not found\nError opening input files".into(),
    ));
    assert!(actions::tick_recording(&mut app, Instant::now()));
    assert_eq!(app.mode(), Mode::Normal);
    assert_eq!(app.status.text, "Recording failed: Audio device not found");
    assert!(!path.exists(), "a failed recording leaves no file");

    recorder.lock().unwrap().exit = Some(Err(
        "[AVFoundation indev @ 0x1] Failed to create AV capture input device: Cannot use \
         MacBook Pro Microphone"
            .into(),
    ));
    press(&mut app, "m");
    actions::tick_recording(&mut app, Instant::now());
    assert!(
        app.status
            .text
            .ends_with("to use the microphone (System Settings → Privacy & Security → Microphone)"),
        "{}",
        app.status.text
    );
    fake.settle(&mut app).await;
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn a_quit_kills_the_recorder_and_deletes_the_file() {
    let (_dir, mut app, _fake, recorder) = recording_fixture();
    press(&mut app, "m");
    let path = recorded_path(&recorder);
    handle_key(&mut app, ctrl('c'));
    assert!(app.quit);
    drop(app);
    assert_eq!(recorder.lock().unwrap().killed, 1);
    assert!(!path.exists());
}

#[test]
fn an_audio_card_with_a_length_or_our_recording_is_a_voice_message() {
    let (dir, mut app) = fixture();
    let mut voice = fixtures::message("v1", "signal:alice", 1_700_000_500_000, false, "");
    voice.kind = MsgKind::Media;
    voice.attachments.push(Attachment {
        size: Some(2048),
        duration_ms: Some(7_400),
        remote_ref: Some("r".into()),
        ..Attachment::new("v1:a0".into(), "audio/aac")
    });
    let mut sent = fixtures::message("v2", "signal:alice", 1_700_000_600_000, true, "");
    sent.kind = MsgKind::Media;
    sent.attachments.push(Attachment {
        local_path: Some("/tmp/1.m4a".into()),
        ..Attachment::new("v2:a0".into(), "audio/mp4")
    });
    let mut pending = fixtures::message("v3", "signal:alice", 1_700_000_700_000, true, "");
    pending.kind = MsgKind::Media;
    pending.delivery = Delivery::Pending;
    pending.attachments.push(Attachment {
        local_path: Some(dir.path().join("cache/voice/1700000700000.m4a")),
        ..Attachment::new("v3:a0".into(), "audio/m4a")
    });
    app.timeline.messages = vec![voice, sent, pending];
    app.timeline.cursor = 1;
    let screen = render(&mut app, 100, 30);
    assert!(
        screen.contains("▣ voice message 0:07 2.0 KB (not downloaded)"),
        "{screen}"
    );
    assert!(screen.contains("▣ 1.m4a"), "no length, the file: {screen}");
    assert!(
        screen.contains("▣ voice message \n") || screen.contains("▣ voice message  "),
        "our pending recording before its echo: {screen}"
    );
    assert!(!screen.contains("1700000700000.m4a"), "{screen}");
}
