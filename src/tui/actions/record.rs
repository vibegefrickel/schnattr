//! Voice messages: `m` records the microphone in the background (RECORD), enter sends the file,
//! esc drops it. The composer draft stays as it is. ffmpeg finishes the file on a thread of its
//! own, so the UI draws while it waits.

use std::{path::PathBuf, time::Instant};

use crate::{
    ipc::Request,
    macos,
    model::{ConvId, now_ms},
};

use super::send::{refusal, show_newest_after_send};
use crate::tui::{
    App, Focus,
    app::ComposerMode,
    drafts,
    tasks::Msg,
    voice::{self, Format, Recording},
};

/// The status line of `m` without ffmpeg.
pub(crate) const NO_FFMPEG: &str = "Install ffmpeg (brew install ffmpeg) to record voice messages";

/// `m`: record the default microphone for the open chat, in the format of its network.
pub(crate) fn start_recording(app: &mut App) {
    if let Some(refused) = refusal(app) {
        app.status.text = refused.into();
        return;
    }
    if app.composer.mode != ComposerMode::Write {
        return;
    }
    let Some(conv) = app.open_conv() else { return };
    let (conv, format) = (conv.id.clone(), Format::of(conv.network));
    let Some(ffmpeg) = app.voice.ffmpeg.clone() else {
        app.status.alert(NO_FFMPEG);
        return;
    };
    let path = voice::path_for(&app.paths.cache_dir, now_ms(), format);
    let started = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| (app.voice.start)(&ffmpeg, &path, format));
    let child = match started {
        Ok(child) => child,
        Err(e) => {
            app.status.alert(format!("Recording failed: {e}"));
            return;
        }
    };
    // The TUI saves the draft first. A quit while the mode holds it saves the saved one.
    drafts::save(app);
    app.voice.recording = Some(Recording::new(conv, path, Instant::now(), child));
    app.composer.mode = ComposerMode::Record {
        seconds: 0,
        stopping: false,
    };
    app.focus = Focus::Composer;
}

/// Enter while recording, and the limit: ffmpeg gets SIGINT and finishes the file on a thread,
/// and the mode shows "stopping" until `recording_stopped` sends it.
pub(crate) fn send_recording(app: &mut App) {
    let Some(recording) = app.voice.recording.take() else {
        return;
    };
    if let ComposerMode::Record { stopping, .. } = &mut app.composer.mode {
        *stopping = true;
    }
    let tx = app.tasks.sender();
    let spawned = std::thread::Builder::new()
        .name("stop the recording".to_owned())
        .spawn(move || {
            #[expect(clippy::let_underscore_must_use, reason = "the event loop drops the receiver only when the TUI quits, and then nobody reads the message")]
            let _ = tx.send(Msg::RecordingStopped(recording.finish()));
        });
    if let Err(e) = spawned {
        // The closure went with the failed spawn: its recording killed ffmpeg and deleted the
        // file.
        end_mode(app);
        app.status.alert(format!("Recording failed: {e}"));
    }
}

/// ffmpeg finished: the whole file goes to the outbox as a voice message, else the reason
/// shows.
pub(crate) fn recording_stopped(app: &mut App, result: Result<(ConvId, PathBuf), String>) {
    end_mode(app);
    let (conv, path) = match result {
        Ok(done) => done,
        Err(reason) => return failed(app, &reason),
    };
    app.status.notice("Sending…");
    let req = Request::SendFile {
        conv,
        path,
        caption: None,
        reply_to: None,
        voice: true,
    };
    app.tasks
        .request_or_report(req, "sending the voice message", |_| {
            Some(Msg::Status("Queued".into()))
        });
    show_newest_after_send(app);
}

/// Esc while recording: the TUI kills ffmpeg at once, and the file goes (`Recording` on drop).
pub(crate) fn cancel_recording(app: &mut App) {
    if app.voice.recording.take().is_none() {
        return;
    }
    end_mode(app);
    app.status.notice("Recording discarded");
}

/// From the tick: count the seconds and send at the limit. If ffmpeg failed, end the mode. When
/// the screen changed, it returns true.
pub(crate) fn tick_recording(app: &mut App, now: Instant) -> bool {
    let Some(recording) = app.voice.recording.as_mut() else {
        return false;
    };
    let started = recording.started;
    match recording.exited() {
        Some(Err(reason)) => {
            app.voice.recording = None;
            end_mode(app);
            failed(app, &reason);
            return true;
        }
        // ffmpeg stopped at its own limit (`-t`): the file is whole.
        Some(Ok(())) => {
            send_recording(app);
            return true;
        }
        None => {}
    }
    let elapsed = now.saturating_duration_since(started);
    if elapsed >= voice::LIMIT {
        send_recording(app);
        return true;
    }
    let shown = ComposerMode::Record {
        seconds: elapsed.as_secs(),
        stopping: false,
    };
    if app.composer.mode == shown {
        return false;
    }
    app.composer.mode = shown;
    true
}

/// Back to the timeline. The composer text is the draft, untouched by the recording, so it
/// stays as it is.
fn end_mode(app: &mut App) {
    app.composer.mode = ComposerMode::Write;
    app.focus = Focus::Timeline;
}

/// A recording without a file: a refused microphone names its permission and its pane. Any
/// other failure shows the reason of ffmpeg.
fn failed(app: &mut App, reason: &str) {
    if macos::microphone_denied(reason) {
        app.status.alert(macos::microphone_hint());
    } else {
        app.status
            .alert(format!("Recording failed: {}", voice::first_error(reason)));
    }
}
