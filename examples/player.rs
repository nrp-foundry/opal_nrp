//! Plays a DRO, IMF, WLF, HSC, CMF, RAD or VGM (or `.vgz`, with `--features vgz`) file into
//! a `.wav` file, as opal's example player plays one to the speakers.
//!
//!   player [--rate <hz>] [--seconds <n>] <song> [<out.wav>]
//!
//!   --rate <hz>     the IMF replay rate (280, 560 or 700, say); by default 700 for .wlf and
//!                   560 for .imf, and ignored by the other formats
//!   --seconds <n>   maximum playback duration in seconds (120 by default, up to 24,347 s)
//!
//! The sound is written at 44,100 Hz, to `<song>.wav` if no name is given.

use std::process::ExitCode;

use opal_nrp::music::Player;

const SAMPLE_RATE: u32 = 44_100;
const BYTES_PER_FRAME: u64 = 4;
const WAV_RIFF_OVERHEAD: u32 = 36;
/// Maximum stereo frames that fit in a standard 32-bit RIFF WAV file (`(u32::MAX - 36) / 4`).
const MAX_WAV_FRAMES: u64 = (u32::MAX - WAV_RIFF_OVERHEAD) as u64 / BYTES_PER_FRAME;
const MAX_SECONDS: u32 = (MAX_WAV_FRAMES / SAMPLE_RATE as u64) as u32;

fn usage() {
    eprintln!("usage: player [--rate <hz>] [--seconds <n>] <song> [<out.wav>]");
    eprintln!("formats: .dro, .imf, .wlf, .hsc, .cmf, .rad, .vgm (and .vgz with --features vgz)");
}

/// A `.wav` file of interleaved 16-bit stereo `samples`, or `None` if `samples` exceeds the
/// 32-bit RIFF size ceiling.
fn wav(samples: &[i16]) -> Option<Vec<u8>> {
    // Only write complete stereo sample pairs.
    let even_len = samples.len() & !1;
    let samples = &samples[..even_len];
    let byte_len = samples.len().checked_mul(2)?;
    let data_len = u32::try_from(byte_len).ok()?;
    let riff_len = WAV_RIFF_OVERHEAD.checked_add(data_len)?;

    let mut out = Vec::with_capacity(44usize.checked_add(byte_len)?);
    out.extend(b"RIFF");
    out.extend(riff_len.to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes()); // PCM
    out.extend(2u16.to_le_bytes()); // stereo
    out.extend(SAMPLE_RATE.to_le_bytes());
    out.extend((SAMPLE_RATE * 4).to_le_bytes());
    out.extend(4u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(data_len.to_le_bytes());
    for sample in samples {
        out.extend(sample.to_le_bytes());
    }
    Some(out)
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let mut imf_rate = None;
    let mut seconds = 120;
    let mut paths = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--rate" | "--seconds" => {
                let Some(value) = args.next().and_then(|value| value.parse::<u32>().ok()) else {
                    eprintln!("player: {arg} needs a number");
                    return ExitCode::FAILURE;
                };
                if arg == "--rate" {
                    if !(1..=0xFFFF).contains(&value) {
                        eprintln!("player: invalid --rate value {value} (expected 1..65535 Hz)");
                        return ExitCode::FAILURE;
                    }
                    imf_rate = Some(value);
                } else {
                    if value > MAX_SECONDS {
                        eprintln!(
                            "player: --seconds value {value} exceeds 32-bit WAV limit ({MAX_SECONDS} s)"
                        );
                        return ExitCode::FAILURE;
                    }
                    seconds = value;
                }
            }
            "-h" | "--help" => {
                usage();
                return ExitCode::SUCCESS;
            }
            _ if arg.starts_with('-') && arg.len() > 1 => {
                eprintln!("player: unknown option '{arg}'");
                usage();
                return ExitCode::FAILURE;
            }
            _ => paths.push(arg),
        }
    }
    let (song, out) = match paths.as_slice() {
        [song] => (song.clone(), format!("{song}.wav")),
        [song, out] => (song.clone(), out.clone()),
        _ => {
            usage();
            return ExitCode::FAILURE;
        }
    };

    let data = match std::fs::read(&song) {
        Ok(data) => data,
        Err(error) => {
            eprintln!("player: cannot read '{song}': {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut player = match Player::with_imf_rate(&song, data, SAMPLE_RATE, imf_rate) {
        Ok(player) => player,
        Err(error) => {
            eprintln!("player: '{song}' is {error}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "player: {song} | {} | {SAMPLE_RATE} Hz",
        player.format().name()
    );
    if player.imf_rate() != 0 {
        let how = if imf_rate.is_some() {
            "forced"
        } else {
            "by extension"
        };
        println!("player: IMF replay rate {} Hz ({how})", player.imf_rate());
    }

    // (A song that does not loop plays to its exact end without buffer-boundary padding;
    // any song stops at the frame limit.)
    let limit = (u64::from(seconds) * u64::from(SAMPLE_RATE)).min(MAX_WAV_FRAMES);
    let mut samples = Vec::new();
    let mut buffer = [0i16; 2 * 1024];
    while !player.is_finished() && (samples.len() as u64 / 2) < limit {
        let remaining = limit - (samples.len() as u64 / 2);
        let chunk = usize::try_from(remaining.min(1024)).unwrap_or(1024);
        let before = player.position_frames();
        player.fill(&mut buffer[..2 * chunk]);
        let produced = (player.position_frames() - before) as usize;
        samples.extend_from_slice(&buffer[..2 * produced]);
    }
    let Some(wav_bytes) = wav(&samples) else {
        eprintln!("player: output exceeds 32-bit WAV size limit");
        return ExitCode::FAILURE;
    };
    if let Err(error) = std::fs::write(&out, wav_bytes) {
        eprintln!("player: cannot write '{out}': {error}");
        return ExitCode::FAILURE;
    }
    println!(
        "player: wrote {:.1} s to {out}",
        samples.len() as f64 / 2.0 / f64::from(SAMPLE_RATE)
    );
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_writes_exact_header_and_no_padding() {
        let samples = [100i16, -100, 200, -200, 300]; // trailing odd sample ignored
        let bytes = wav(&samples).unwrap();
        assert_eq!(bytes.len(), 44 + 8);
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 36 + 8);
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 8);
    }

    #[test]
    fn max_seconds_fits_within_32_bit_riff_wav() {
        assert_eq!(MAX_SECONDS, 24_347);
        let max_bytes = u64::from(MAX_SECONDS) * u64::from(SAMPLE_RATE) * BYTES_PER_FRAME;
        assert!(max_bytes + u64::from(WAV_RIFF_OVERHEAD) <= u64::from(u32::MAX));
        let overflow_bytes = u64::from(MAX_SECONDS + 1) * u64::from(SAMPLE_RATE) * BYTES_PER_FRAME;
        assert!(overflow_bytes + u64::from(WAV_RIFF_OVERHEAD) > u64::from(u32::MAX));
    }
}
