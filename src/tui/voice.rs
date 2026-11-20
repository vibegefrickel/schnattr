//! The recorder of voice messages: an `ffmpeg` child reads the default microphone in the
//! background while the TUI draws. It never takes the terminal, unlike the attach picker.
//! Tests give a fake child through `Voice::start`.

use std::{
    io::{self, Read as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use crate::model::{ConvId, Network};

/// A recording stops by itself after 5 minutes: the TUI sends it, and ffmpeg gets `-t` too.
pub(super) const LIMIT: Duration = Duration::from_secs(300);

/// How long ffmpeg gets after SIGINT to write the end of the file.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// ffmpeg exits with 255 after a signal, even after a write of the whole file.
const EXIT_AFTER_SIGNAL: i32 = 255;

/// The file format of a recording, by what the network of the chat plays as a voice message.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Format {
    /// Ogg Opus, mono, 48 kHz, 24 kbit/s.
    Opus,
    /// AAC in M4A, mono, 44.1 kHz, through the `AudioToolbox` encoder of macOS.
    Aac,
}

impl Format {
    /// `WhatsApp` and Telegram play Ogg Opus as voice messages. The others get AAC.
    pub(crate) const fn of(network: Network) -> Self {
        match network {
            Network::Whatsapp | Network::Telegram => Self::Opus,
            Network::Signal | Network::Imessage | Network::Slack => Self::Aac,
        }
    }

    /// The file extension, which also picks the container of ffmpeg.
    pub(crate) const fn extension(self) -> &'static str {
        match self {
            Self::Opus => "ogg",
            Self::Aac => "m4a",
        }
    }

    /// The encoder options of the output: mono, the sample rate, the codec.
    const fn encoder(self) -> &'static [&'static str] {
        match self {
            Self::Opus => &["-ac", "1", "-ar", "48000", "-c:a", "libopus", "-b:a", "24k"],
            Self::Aac => &["-ac", "1", "-ar", "44100", "-c:a", "aac_at"],
        }
    }
}

/// A running recorder process. It is `Send`: a thread waits for its end after enter.
pub(crate) trait Child: Send {
    /// How the process ended, `None` while it records. The error is what ffmpeg wrote to
    /// stderr, else its exit status.
    fn exited(&mut self) -> Option<Result<(), String>>;
    /// Ask the process to finish the file, wait at most `grace`, then kill it.
    fn stop(&mut self, grace: Duration) -> Result<(), String>;
    /// End the process at once. The TUI does not use the file.
    fn kill(&mut self);
}

/// Starts a recorder from the ffmpeg binary, the file to write and its format.
pub(super) type Start = Box<dyn Fn(&Path, &Path, Format) -> io::Result<Box<dyn Child>>>;

/// The recorder of the TUI: where ffmpeg is, how a recording starts, the one that runs.
pub(crate) struct Voice {
    /// The ffmpeg that `tui::run` found on the PATH. Without it, `m` names the install.
    pub ffmpeg: Option<PathBuf>,
    pub start: Start,
    pub recording: Option<Recording>,
}

impl Default for Voice {
    fn default() -> Self {
        Self {
            ffmpeg: None,
            start: Box::new(spawn_ffmpeg),
            recording: None,
        }
    }
}

/// Where the recordings go: `<cache>/voice/`. A file there is one of our voice messages.
pub(super) fn dir(cache_dir: &Path) -> PathBuf {
    cache_dir.join("voice")
}

/// The file of a new recording: `<cache>/voice/<unix ms>.<ogg|m4a>`.
pub(super) fn path_for(cache_dir: &Path, now_ms: i64, format: Format) -> PathBuf {
    dir(cache_dir).join(format!("{now_ms}.{}", format.extension()))
}

/// The line of the stderr of ffmpeg that names the cause: the first one, without the
/// `[AVFoundation indev @ 0x…]` prefix.
pub(super) fn first_error(stderr: &str) -> &str {
    let line = stderr
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("ffmpeg stopped");
    line.strip_prefix('[')
        .and_then(|rest| rest.split_once("] "))
        .map_or(line, |(_, text)| text)
}

/// One recording for `conv` into `path`. If it is dropped without `finish`, it ends the process
/// and deletes the file. Esc, a failure and a quit of the TUI leave nothing behind.
pub(crate) struct Recording {
    pub conv: ConvId,
    pub path: PathBuf,
    pub started: Instant,
    child: Box<dyn Child>,
    keep: bool,
}

impl Recording {
    pub(crate) fn new(
        conv: ConvId,
        path: PathBuf,
        started: Instant,
        child: Box<dyn Child>,
    ) -> Self {
        Self {
            conv,
            path,
            started,
            child,
            keep: false,
        }
    }

    /// How the process ended by itself, `None` while it records.
    pub(crate) fn exited(&mut self) -> Option<Result<(), String>> {
        self.child.exited()
    }

    /// Stop the process so that it writes the end of the file. The file then stays for the
    /// send, and the chat and the path come back.
    pub(crate) fn finish(mut self) -> Result<(ConvId, PathBuf), String> {
        self.child.stop(STOP_GRACE)?;
        if !self.path.is_file() {
            return Err("ffmpeg wrote no file".to_owned());
        }
        self.keep = true;
        Ok((self.conv.clone(), self.path.clone()))
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        self.child.kill();
        if let Err(e) = std::fs::remove_file(&self.path)
            && e.kind() != io::ErrorKind::NotFound
        {
            tracing::debug!("The recording {} stays: {e}", self.path.display());
        }
    }
}

/// The real recorder: ffmpeg reads the default input of macOS through `AVFoundation`. stdin and
/// stdout are null, and stderr is a pipe for the reason of a failure (`-loglevel error` keeps it
/// short).
fn spawn_ffmpeg(ffmpeg: &Path, path: &Path, format: Format) -> io::Result<Box<dyn Child>> {
    let process = Command::new(ffmpeg)
        .args(["-hide_banner", "-nostats", "-nostdin", "-loglevel", "error"])
        .args(["-f", "avfoundation", "-i", ":default"])
        .args(["-t", &LIMIT.as_secs().to_string()])
        .args(format.encoder())
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    Ok(Box::new(Ffmpeg {
        process,
        interrupted: false,
        outcome: None,
    }))
}

/// An ffmpeg process and how it ended, once it did.
struct Ffmpeg {
    process: std::process::Child,
    /// We sent SIGINT: the exit code 255 then means a whole file.
    interrupted: bool,
    outcome: Option<Result<(), String>>,
}

impl Ffmpeg {
    /// The end of the process, read once: stderr is gone after the first read.
    fn poll(&mut self) -> Option<Result<(), String>> {
        if self.outcome.is_none() {
            let outcome = match self.process.try_wait() {
                Ok(None) => return None,
                Ok(Some(status))
                    if status.success()
                        || (self.interrupted && status.code() == Some(EXIT_AFTER_SIGNAL)) =>
                {
                    Ok(())
                }
                Ok(Some(status)) => Err(self.stderr_or(&status.to_string())),
                Err(e) => Err(format!("waiting for ffmpeg failed: {e}")),
            };
            self.outcome = Some(outcome);
        }
        self.outcome.clone()
    }

    /// What ffmpeg wrote to stderr, else `status`.
    fn stderr_or(&mut self, status: &str) -> String {
        let mut text = String::new();
        if let Some(mut stderr) = self.process.stderr.take()
            && let Err(e) = stderr.read_to_string(&mut text)
        {
            tracing::debug!("Reading the stderr of ffmpeg failed: {e}");
        }
        let text = text.trim();
        if text.is_empty() {
            format!("ffmpeg exited with {status}")
        } else {
            text.to_owned()
        }
    }
}

impl Child for Ffmpeg {
    fn exited(&mut self) -> Option<Result<(), String>> {
        self.poll()
    }

    fn stop(&mut self, grace: Duration) -> Result<(), String> {
        if let Some(outcome) = self.poll() {
            return outcome;
        }
        self.interrupted = true;
        if !super::start::signal(self.process.id(), libc::SIGINT) {
            self.kill();
            return Err("ffmpeg did not take the stop signal".to_owned());
        }
        let deadline = Instant::now() + grace;
        loop {
            if let Some(outcome) = self.poll() {
                return outcome;
            }
            if Instant::now() >= deadline {
                self.kill();
                return Err(format!("ffmpeg did not stop in {} s", grace.as_secs()));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn kill(&mut self) {
        if self.outcome.is_none() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the process can have ended already, so the kill and the reap can fail without harm"
            )]
            let _ = self.process.kill();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the process can have ended already, so the kill and the reap can fail without harm"
            )]
            let _ = self.process.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_network_picks_the_format_and_the_file_name() {
        assert_eq!(Format::of(Network::Telegram), Format::Opus);
        assert_eq!(Format::of(Network::Whatsapp), Format::Opus);
        assert_eq!(Format::of(Network::Signal), Format::Aac);
        assert_eq!(
            path_for(Path::new("/cache"), 1_700_000_000_123, Format::Aac),
            Path::new("/cache/voice/1700000000123.m4a")
        );
        assert_eq!(
            path_for(Path::new("/cache"), 5, Format::Opus),
            Path::new("/cache/voice/5.ogg")
        );
    }

    #[test]
    fn the_first_error_line_loses_the_prefix_of_ffmpeg() {
        assert_eq!(
            first_error(
                "[AVFoundation indev @ 0x7eac14140] Audio device not found\n\
                 Error opening input files: Input/output error"
            ),
            "Audio device not found"
        );
        assert_eq!(first_error("\n  plain reason\n"), "plain reason");
        assert_eq!(first_error(""), "ffmpeg stopped");
    }

    /// A stand-in for ffmpeg: a shell script that takes the arguments of ffmpeg. It has the
    /// output file as `$out` (the last argument) and does what `body` says.
    fn fake_ffmpeg(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join("ffmpeg");
        std::fs::write(&path, format!("#!/bin/sh\nfor out; do :; done\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// A script that writes `start` into the file and then records until SIGINT, after which
    /// it writes `end` and exits as ffmpeg does.
    const RECORDS: &str = "trap 'printf end >> \"$out\"; exit 255' INT\n\
                           printf start > \"$out\"\n\
                           while :; do sleep 0.02; done";

    /// Waits until `what` holds, at most five seconds.
    fn soon(mut what: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !what() {
            assert!(Instant::now() < deadline, "in time");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The end of `child`, polled until it comes.
    fn wait_end(child: &mut dyn Child) -> Result<(), String> {
        let mut outcome = None;
        soon(|| {
            outcome = child.exited();
            outcome.is_some()
        });
        outcome.unwrap()
    }

    #[test]
    fn the_real_child_records_until_sigint_and_counts_255_as_a_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let ffmpeg = fake_ffmpeg(dir.path(), RECORDS);
        let out = dir.path().join("rec.m4a");
        let mut child = spawn_ffmpeg(&ffmpeg, &out, Format::Aac).unwrap();
        soon(|| out.is_file());
        assert!(child.exited().is_none(), "it records");
        assert_eq!(child.stop(STOP_GRACE), Ok(()));
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "startend");
        assert_eq!(child.exited(), Some(Ok(())), "the outcome is kept");
        child.kill();
        assert_eq!(
            child.exited(),
            Some(Ok(())),
            "a kill after the end changes nothing"
        );
    }

    #[test]
    fn the_real_child_reports_the_stderr_of_a_failed_start_once() {
        let dir = tempfile::tempdir().unwrap();
        let ffmpeg = fake_ffmpeg(
            dir.path(),
            "echo '[AVFoundation indev @ 0x1] Audio device not found' >&2\nexit 1",
        );
        let out = dir.path().join("rec.ogg");
        let mut child = spawn_ffmpeg(&ffmpeg, &out, Format::Opus).unwrap();
        let reason = "[AVFoundation indev @ 0x1] Audio device not found".to_owned();
        assert_eq!(wait_end(child.as_mut()), Err(reason.clone()));
        assert_eq!(first_error(&reason), "Audio device not found");
        // The code reads stderr once: a stop after the end gives the same answer, without a signal.
        assert_eq!(child.stop(STOP_GRACE), Err(reason));
    }

    #[test]
    fn the_real_child_names_the_exit_status_when_ffmpeg_says_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let ffmpeg = fake_ffmpeg(dir.path(), "exit 3");
        let out = dir.path().join("rec.m4a");
        let mut child = spawn_ffmpeg(&ffmpeg, &out, Format::Aac).unwrap();
        assert_eq!(
            wait_end(child.as_mut()),
            Err("ffmpeg exited with exit status: 3".to_owned())
        );
    }

    #[test]
    fn a_child_that_ignores_sigint_is_killed_after_the_grace() {
        let dir = tempfile::tempdir().unwrap();
        let ffmpeg = fake_ffmpeg(
            dir.path(),
            "trap '' INT\nprintf x > \"$out\"\nwhile :; do sleep 0.02; done",
        );
        let out = dir.path().join("rec.m4a");
        let mut child = spawn_ffmpeg(&ffmpeg, &out, Format::Aac).unwrap();
        soon(|| out.is_file());
        assert_eq!(
            child.stop(Duration::from_millis(200)),
            Err("ffmpeg did not stop in 0 s".to_owned())
        );
        let after = child.exited().expect("killed");
        assert!(
            after.as_ref().is_err_and(|e| e.contains("signal: 9")),
            "{after:?}"
        );
    }

    #[test]
    fn a_recording_dropped_unsent_kills_the_child_and_deletes_the_file_and_finish_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let ffmpeg = fake_ffmpeg(dir.path(), RECORDS);
        let conv: ConvId = "signal:+1".parse().unwrap();
        let out = dir.path().join("1.m4a");
        let child = spawn_ffmpeg(&ffmpeg, &out, Format::Aac).unwrap();
        soon(|| out.is_file());
        drop(Recording::new(
            conv.clone(),
            out.clone(),
            Instant::now(),
            child,
        ));
        assert!(!out.exists(), "esc leaves nothing behind");

        let out = dir.path().join("2.m4a");
        let child = spawn_ffmpeg(&ffmpeg, &out, Format::Aac).unwrap();
        soon(|| out.is_file());
        let recording = Recording::new(conv.clone(), out.clone(), Instant::now(), child);
        assert_eq!(recording.finish(), Ok((conv, out.clone())));
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "startend");
    }
}
