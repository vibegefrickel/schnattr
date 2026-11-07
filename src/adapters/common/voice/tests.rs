//! Tests of the voice helpers: containers, the parsing of the tool answers and the waveforms,
//! with synthetic samples.

use super::*;

/// The first page of an Ogg Opus file: page header, one segment, then the `OpusHead` packet.
fn ogg_opus_head() -> Vec<u8> {
    let mut head = b"OggS".to_vec();
    head.resize(27, 0);
    head.push(19);
    head.extend_from_slice(b"OpusHead\x01\x01");
    head
}

/// The first box of an M4A file.
const M4A_HEAD: &[u8] = b"\x00\x00\x00\x20ftypM4A \x00\x00\x00\x00";

/// Unpack a Telegram waveform as the Telegram apps read it.
fn unpack_5_bits(packed: &[u8], count: usize) -> Vec<u8> {
    (0..count)
        .map(|i| {
            let (byte, shift) = (i * 5 / 8, (i * 5) % 8);
            let low = u16::from(packed[byte]);
            let high = u16::from(packed.get(byte + 1).copied().unwrap_or(0));
            u8::try_from(((high << 8 | low) >> shift) & 0x1f).unwrap()
        })
        .collect()
}

#[test]
fn containers_come_from_the_first_bytes() {
    assert_eq!(container_of(&ogg_opus_head()), Container::OggOpus);
    let mut vorbis = ogg_opus_head();
    vorbis[28..36].copy_from_slice(b"\x01vorbis\x00");
    assert_eq!(container_of(&vorbis), Container::Other);
    assert_eq!(container_of(M4A_HEAD), Container::Mp4);
    assert_eq!(container_of(b"ID3\x04"), Container::Other);
    assert_eq!(container_of(b""), Container::Other);
}

#[tokio::test]
async fn a_voice_file_in_the_wrong_container_goes_out_plain() {
    let dir = tempfile::tempdir().unwrap();
    let ogg = dir.path().join("voice.ogg");
    std::fs::write(&ogg, ogg_opus_head()).unwrap();
    let m4a = dir.path().join("voice.m4a");
    std::fs::write(&m4a, M4A_HEAD).unwrap();

    assert_eq!(voice_send(&ogg, true, Container::Mp4, "signal").await, None);
    assert_eq!(
        voice_send(&m4a, true, Container::OggOpus, "whatsapp").await,
        None
    );
    assert_eq!(
        voice_send(&ogg, false, Container::OggOpus, "telegram").await,
        None
    );
    let missing = dir.path().join("gone.ogg");
    assert_eq!(
        voice_send(&missing, true, Container::OggOpus, "telegram").await,
        None
    );
    // The right container with a body that no tool decodes still goes out as a voice message.
    assert_eq!(
        voice_send(&ogg, true, Container::OggOpus, "telegram").await,
        Some(VoiceInfo::default())
    );
}

#[test]
fn ffprobe_durations_become_milliseconds() {
    assert_eq!(duration_ms_of("7.250000\n").unwrap(), 7_250);
    assert_eq!(duration_ms_of("0.0004").unwrap(), 0);
    assert!(duration_ms_of("N/A").is_err());
    assert!(duration_ms_of("-1.5").is_err());
    assert!(duration_ms_of("inf").is_err());
}

#[test]
fn seconds_round_and_keep_a_short_note() {
    let seconds = |duration_ms| {
        VoiceInfo {
            duration_ms,
            samples: Vec::new(),
        }
        .seconds()
    };
    assert_eq!([0, 300, 1_499, 1_500, 7_250].map(seconds), [0, 1, 1, 2, 7]);
}

#[test]
fn samples_are_signed_little_endian_pairs() {
    assert_eq!(
        samples_of(&[1, 0, 0xff, 0xff, 0x00, 0x80, 9]),
        [1, -1, i16::MIN]
    );
}

#[test]
fn levels_scale_the_loudest_part_to_the_top() {
    let mut samples = vec![0_i16; 400];
    samples.extend(std::iter::repeat_n(1_000, 400));
    samples.extend([500, -500].repeat(200));
    assert_eq!(levels(&samples, 3, 100), [0, 100, 50]);
    assert_eq!(levels(&[0; 50], 4, 100), [0; 4]);
    assert_eq!(levels(&[], 4, 31), [0; 4]);
    // Fewer samples than buckets: the empty buckets are silent.
    assert_eq!(levels(&[i16::MIN, i16::MAX], 4, 31), [0, 31, 0, 30]);
}

#[test]
fn the_whatsapp_waveform_has_64_bytes_up_to_100() {
    let samples: Vec<i16> = (0..6_400).map(|i| i16::try_from(i * 5).unwrap()).collect();
    let waveform = waveform_64(&samples);
    assert_eq!(waveform[63], 100);
    assert!(waveform.windows(2).all(|w| w[0] <= w[1]), "{waveform:?}");
    assert_eq!(waveform_64(&[]), [0; 64]);
}

#[test]
fn five_bit_values_pack_little_endian() {
    assert_eq!(pack_5_bits(&[31]), [0x1f]);
    assert_eq!(pack_5_bits(&[1, 1]), [0x21, 0x00]);
    assert_eq!(pack_5_bits(&[0, 31]), [0xe0, 0x03]);
    assert_eq!(pack_5_bits(&[0, 0, 31]), [0x00, 0x7c]);
    // The packing removes the bits above the fifth.
    assert_eq!(pack_5_bits(&[0xff]), [0x1f]);
}

#[test]
fn the_telegram_waveform_packs_100_values_into_63_bytes() {
    let samples: Vec<i16> = (0..10_000)
        .map(|i| i16::try_from(i % 3_000).unwrap())
        .collect();
    let packed = waveform_telegram(&samples);
    assert_eq!(packed.len(), 63);
    let values = levels(&samples, 100, 31);
    assert_eq!(unpack_5_bits(&packed, 100), values);
    assert!(values.contains(&31), "{values:?}");
    assert_eq!(waveform_telegram(&[]), [0; 63]);
}

#[tokio::test]
async fn a_tool_that_is_not_installed_is_told_apart_from_a_failing_one() {
    let missing = run(Command::new("schnattr-no-such-tool"))
        .await
        .unwrap_err();
    assert!(is_missing_tool(&missing), "{missing:#}");
    assert!(
        missing.to_string().contains("schnattr-no-such-tool"),
        "{missing:#}"
    );

    let failing = run(Command::new("/usr/bin/false")).await.unwrap_err();
    assert!(!is_missing_tool(&failing), "{failing:#}");
    assert!(failing.to_string().contains("failed"), "{failing:#}");

    let mut echo = Command::new("/bin/echo");
    echo.arg("7.250000");
    let answer = run(echo).await.unwrap();
    assert_eq!(
        duration_ms_of(&String::from_utf8_lossy(&answer)).unwrap(),
        7_250
    );
}

#[tokio::test]
async fn a_file_that_cannot_be_read_is_an_error_and_no_container() {
    let dir = tempfile::tempdir().unwrap();
    let err = container(&dir.path().join("gone.ogg")).await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::NotFound);
}
