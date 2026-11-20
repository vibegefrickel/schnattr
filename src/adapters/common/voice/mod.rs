//! Voice messages: the container of a recording, and its duration and waveform, measured with
//! `ffprobe` and `ffmpeg` at send time. A retry measures the same file again, so the outbox
//! stores nothing more.

use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow};
use tokio::{io::AsyncReadExt as _, process::Command};

/// How long `ffprobe` or `ffmpeg` can run on one file before the adapter kills the child.
const TOOL_TIMEOUT: Duration = Duration::from_secs(30);

/// The sample rate of the decoded samples: enough for a waveform, small for 5 minutes.
const SAMPLE_RATE: &str = "8000";

/// Where Homebrew puts its tools, for a daemon whose `PATH` does not name them.
const TOOL_DIRS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];

/// How many first bytes [`container`] reads: the Ogg page header with the `OpusHead` packet.
const HEAD_LENGTH: u64 = 64;

/// The loudest value of a `WhatsApp` waveform byte.
const WHATSAPP_TOP: u64 = 100;

/// The loudest value of a Telegram waveform entry: 5 bits.
const TELEGRAM_TOP: u64 = 31;

/// The number of entries in a Telegram waveform, as the Telegram apps record it.
const TELEGRAM_BUCKETS: usize = 100;

/// The adapter sets this after the first warning about a missing tool, so that each run warns
/// once.
static MISSING_WARNED: AtomicBool = AtomicBool::new(false);

/// The container of an audio file, from its first bytes: each network plays one of them as a
/// voice message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Container {
    /// Ogg with an Opus stream (`WhatsApp`, Telegram).
    OggOpus,
    /// MPEG-4 audio, an M4A file (Signal).
    Mp4,
    /// Anything else.
    Other,
}

/// What a voice message carries next to its file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct VoiceInfo {
    /// If `ffprobe` cannot tell, the value is 0.
    pub duration_ms: u32,
    /// Mono samples at 8 kHz. If `ffmpeg` cannot decode the file, the list is empty.
    pub samples: Vec<i16>,
}

impl VoiceInfo {
    /// The duration in whole seconds, as the networks count it: rounded, and at least 1 for a
    /// recording with a known duration. A short note then does not read as unknown.
    pub(crate) fn seconds(&self) -> u32 {
        if self.duration_ms == 0 {
            return 0;
        }
        (self.duration_ms.saturating_add(500) / 1000).max(1)
    }
}

/// The measured voice message of a send. When the file goes out as a plain file, the result is
/// `None`. The cause is a send that is no voice send, or a `network` that plays only `wanted`
/// as a voice message.
pub(crate) async fn voice_send(
    path: &Path,
    voice: bool,
    wanted: Container,
    network: &str,
) -> Option<VoiceInfo> {
    if !voice {
        return None;
    }
    let found = match container(path).await {
        Ok(found) => found,
        Err(e) => {
            tracing::info!(
                "{network}: the voice message {} cannot be read ({e}), so it goes out as a plain \
                 file",
                path.display()
            );
            return None;
        }
    };
    if found != wanted {
        tracing::info!(
            "{network}: a voice message in {found:?} goes out as a plain file, the network \
             plays only {wanted:?} as a voice message"
        );
        return None;
    }
    Some(measure(path).await)
}

/// The container of the file at `path`. A read error stays an error, so the log names the real
/// cause and not a wrong container.
async fn container(path: &Path) -> std::io::Result<Container> {
    let file = tokio::fs::File::open(path).await?;
    let mut head = Vec::new();
    file.take(HEAD_LENGTH).read_to_end(&mut head).await?;
    Ok(container_of(&head))
}

/// The container that the first bytes of a file name.
pub(super) fn container_of(head: &[u8]) -> Container {
    if head.starts_with(b"OggS") && head.windows(8).any(|w| w == b"OpusHead") {
        Container::OggOpus
    } else if head.get(4..8) == Some(b"ftyp".as_slice()) {
        Container::Mp4
    } else {
        Container::Other
    }
}

/// The duration and the samples of `path`. A failure sends the voice message without them, so
/// it logs at `warn`, and a missing tool warns once per run.
pub(super) async fn measure(path: &Path) -> VoiceInfo {
    match probe(path).await {
        Ok(info) => info,
        Err(e) if is_missing_tool(&e) => {
            if !MISSING_WARNED.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    "voice messages go out without duration and waveform: {e:#}. Install \
                     ffmpeg with `brew install ffmpeg`."
                );
            }
            VoiceInfo::default()
        }
        Err(e) => {
            tracing::warn!("voice message without duration and waveform: {e:#}");
            VoiceInfo::default()
        }
    }
}

/// The duration through `ffprobe` and the decoded samples through `ffmpeg`.
pub(super) async fn probe(path: &Path) -> Result<VoiceInfo> {
    let mut duration = Command::new(tool("ffprobe"));
    duration
        .args(["-v", "error", "-show_entries", "format=duration"])
        .args(["-of", "csv=p=0"])
        .arg(path);
    let duration_ms = duration_ms_of(&String::from_utf8_lossy(&run(duration).await?))?;
    let mut decode = Command::new(tool("ffmpeg"));
    decode.args(["-v", "error", "-i"]).arg(path).args([
        "-f",
        "s16le",
        "-ac",
        "1",
        "-ar",
        SAMPLE_RATE,
        "-",
    ]);
    let samples = samples_of(&run(decode).await?);
    Ok(VoiceInfo {
        duration_ms,
        samples,
    })
}

/// The Homebrew copy of `name`, or `name` through `PATH` without such a copy.
fn tool(name: &str) -> PathBuf {
    TOOL_DIRS
        .iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

/// Run `command` with null stdin, wait at most [`TOOL_TIMEOUT`] and return its stdout. On a
/// timeout, `kill_on_drop` kills the child.
async fn run(mut command: Command) -> Result<Vec<u8>> {
    let program = command
        .as_std()
        .get_program()
        .to_string_lossy()
        .into_owned();
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("run {program}"))?;
    let Ok(output) = tokio::time::timeout(TOOL_TIMEOUT, child.wait_with_output()).await else {
        return Err(anyhow!(
            "{program} did not finish within {} s",
            TOOL_TIMEOUT.as_secs()
        ));
    };
    let output = output.with_context(|| format!("wait for {program}"))?;
    if !output.status.success() {
        return Err(anyhow!(
            "{program} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

/// Whether `error` says that a tool is not installed: its start found no file.
fn is_missing_tool(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == ErrorKind::NotFound)
}

/// The duration in milliseconds from the `ffprobe` answer in seconds (`7.250000`).
pub(super) fn duration_ms_of(answer: &str) -> Result<u32> {
    let seconds: f64 = answer
        .trim()
        .parse()
        .with_context(|| format!("ffprobe duration {:?}", answer.trim()))?;
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(anyhow!("ffprobe duration {seconds}"));
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the value is finite and between 0 and u32::MAX"
    )]
    let milliseconds = (seconds * 1000.0).round().min(f64::from(u32::MAX)) as u32;
    Ok(milliseconds)
}

/// Signed 16-bit little-endian samples, as `ffmpeg -f s16le` writes them. A trailing odd byte
/// is no sample.
pub(super) fn samples_of(bytes: &[u8]) -> Vec<i16> {
    let (pairs, _) = bytes.as_chunks::<2>();
    pairs.iter().map(|&pair| i16::from_le_bytes(pair)).collect()
}

/// The `WhatsApp` waveform: 64 bytes from 0 to 100, the loudest part at 100.
pub(crate) fn waveform_64(samples: &[i16]) -> [u8; 64] {
    let mut waveform = [0; 64];
    waveform.copy_from_slice(&levels(samples, 64, WHATSAPP_TOP));
    waveform
}

/// The Telegram waveform: 100 values of 5 bits, packed little-endian, value `i` at bit `i * 5`
/// (63 bytes), as the Telegram apps write it.
pub(crate) fn waveform_telegram(samples: &[i16]) -> Vec<u8> {
    pack_5_bits(&levels(samples, TELEGRAM_BUCKETS, TELEGRAM_TOP))
}

/// The RMS of `buckets` equal parts of `samples`, scaled so that the loudest part is `top`. Silence
/// and an empty input give zeros.
pub(super) fn levels(samples: &[i16], buckets: usize, top: u64) -> Vec<u8> {
    let length = samples.len();
    let rms: Vec<u64> = (0..buckets)
        .map(|i| root_mean_square(&samples[i * length / buckets..(i + 1) * length / buckets]))
        .collect();
    let loudest = rms.iter().copied().max().unwrap_or(0);
    rms.iter()
        .map(|&level| {
            let scaled = (level * top).checked_div(loudest).unwrap_or(0);
            u8::try_from(scaled).unwrap_or(u8::MAX)
        })
        .collect()
}

/// The root mean square of `part`, 0 for an empty part.
fn root_mean_square(part: &[i16]) -> u64 {
    let sum: u64 = part
        .iter()
        .map(|&s| u64::from(s.unsigned_abs()).pow(2))
        .sum();
    sum.checked_div(part.len() as u64).unwrap_or(0).isqrt()
}

/// Values of 5 bits (without the higher bits) packed little-endian, value `i` at bit `i * 5`.
pub(super) fn pack_5_bits(values: &[u8]) -> Vec<u8> {
    let mut packed = vec![0; (values.len() * 5).div_ceil(8)];
    for (i, &value) in values.iter().enumerate() {
        let bits = u16::from(value & 0x1f) << ((i * 5) % 8);
        let byte = i * 5 / 8;
        let [low, high] = bits.to_le_bytes();
        packed[byte] |= low;
        if let Some(next) = packed.get_mut(byte + 1) {
            *next |= high;
        }
    }
    packed
}

#[cfg(test)]
mod tests;
