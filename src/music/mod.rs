//! Playing the music files of the time: DOSBox's DRO captures (versions 0.1 and 2.0),
//! HSC-Tracker modules, id Software's IMF and WLF files, Creative Labs' CMF files, Reality
//! AdLib Tracker (`.rad`, v1.0 and v2.1) modules, and VGM logs (plus `.vgz` with the `vgz`
//! Cargo feature).
//!
//! A [`Player`] owns a chip and a song, and fills a game's audio buffers as opal's example
//! player fills its device's.
//!
//! ```
//! use opal_nrp::music::{Format, Player};
//!
//! // An IMF file: a key on, then a fifth of a second (112 ticks at 560 Hz).
//! let song = vec![0x20, 0x01, 0, 0, 0x60, 0xF0, 0, 0, 0xB0, 0x31, 112, 0];
//! let mut player = Player::new("tune.imf", song, 44_100).unwrap();
//! assert_eq!(player.format(), Format::Imf);
//!
//! let mut buffer = [0i16; 2 * 512];
//! while !player.is_finished() {
//!     player.fill(&mut buffer);
//! }
//! ```

mod cmf;
mod dro;
mod hsc;
mod imf;
mod rad;
mod vgm;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::fmt;

use crate::{Opal, clamp_sample_rate};

/// How long the chip plays on after a song that does not loop has ended, in milliseconds.
const TAIL_MS: u32 = 250;

/// The most consecutive steps that move no time a [`Player::fill`] takes before it lets time
/// pass.
const STEP_STALL_LIMIT: u32 = 1024;

/// The kinds of file a [`Player`] reads.
#[non_exhaustive]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    /// DOSBox's raw OPL capture, version 0.1 or 2.0 (a `.dro` file), told by its `"DBRAWOPL"`
    /// signature.
    Dro,
    /// An HSC-Tracker module (a `.hsc` file), told by its name, since it has no signature. It
    /// loops unless capped by [`Player::set_max_loops`].
    Hsc,
    /// id Software's music, as in Wolfenstein 3-D and Commander Keen (a `.imf` or `.wlf`
    /// file), told by its name.
    Imf,
    /// Creative Labs' Creative Music Format (a `.cmf` file), told by its `"CTMF"` signature.
    Cmf,
    /// Video Game Music log (a `.vgm` file, or gzip-compressed `.vgz` when the `vgz` feature
    /// is enabled), told by its `"Vgm "` signature. Loops when its header sets a loop offset.
    Vgm,
    /// Reality AdLib Tracker module, version 1.0 or 2.1 (a `.rad` file), told by its
    /// `"RAD by REALiTY!!"` signature. Loops unless capped by [`Player::set_max_loops`].
    Rad,
}

impl Format {
    /// The format's short uppercase name, as opal's player prints it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Format::Dro => "DRO",
            Format::Hsc => "HSC",
            Format::Imf => "IMF",
            Format::Cmf => "CMF",
            Format::Vgm => "VGM",
            Format::Rad => "RAD",
        }
    }
}

/// Why a [`Player`] could not read a file: it is none of the [`Format`]s.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct UnknownFormat;

impl fmt::Display for UnknownFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a recognized format (DRO, HSC, IMF, CMF, VGM, RAD)")
    }
}

impl core::error::Error for UnknownFormat {}

/// What a song does next.
struct Step {
    /// Frames until the next event; 0 means step again at once.
    frames: u64,
    /// Whether the song has come to its end (for a song that loops, its wrap).
    done: bool,
}

impl Step {
    const fn after(frames: u64) -> Step {
        Step {
            frames,
            done: false,
        }
    }

    const END: Step = Step {
        frames: 0,
        done: true,
    };
}

/// A song being played.
#[derive(Clone)]
enum Song {
    Dro(dro::Dro),
    Hsc(Box<hsc::Hsc>),
    Imf(imf::Imf),
    Cmf(Box<cmf::Cmf>),
    Vgm(vgm::Vgm),
    Rad(Box<rad::Rad>),
}

impl Song {
    fn step(&mut self, chip: &mut Opal) -> Step {
        match self {
            Song::Dro(song) => song.step(chip),
            Song::Hsc(song) => song.step(chip),
            Song::Imf(song) => song.step(chip),
            Song::Cmf(song) => song.step(chip),
            Song::Vgm(song) => song.step(chip),
            Song::Rad(song) => song.step(chip),
        }
    }

    const fn loops(&self) -> bool {
        match self {
            Song::Hsc(_) => true,
            Song::Vgm(song) => song.loops(),
            Song::Rad(song) => song.loops(),
            Song::Dro(_) | Song::Imf(_) | Song::Cmf(_) => false,
        }
    }

    fn set_sample_rate(&mut self, sample_rate: u32) {
        match self {
            Song::Dro(song) => song.set_sample_rate(sample_rate),
            Song::Hsc(song) => song.set_sample_rate(sample_rate),
            Song::Imf(song) => song.set_sample_rate(sample_rate),
            Song::Cmf(song) => song.set_sample_rate(sample_rate),
            Song::Vgm(song) => song.set_sample_rate(sample_rate),
            Song::Rad(song) => song.set_sample_rate(sample_rate),
        }
    }

    fn rewind(&mut self, chip: &mut Opal) {
        match self {
            Song::Dro(song) => song.rewind(chip),
            Song::Hsc(song) => song.rewind(chip),
            Song::Imf(song) => song.rewind(),
            Song::Cmf(song) => song.rewind(chip),
            Song::Vgm(song) => song.rewind(),
            Song::Rad(song) => song.rewind(chip),
        }
    }
}

/// A chip playing a song.
#[derive(Clone)]
pub struct Player {
    chip: Opal,
    song: Song,
    format: Format,
    imf_rate: u32,
    /// Frames until the song's next event.
    wait: u64,
    /// Frames the song is behind, played while its steps moved no time.
    lag: u64,
    /// Frames left to play after the end.
    tail: u64,
    loop_count: u64,
    max_loops: Option<u64>,
    frames_played: u64,
    ended: bool,
    finished: bool,
}

impl fmt::Debug for Player {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Player")
            .field("format", &self.format)
            .field("sample_rate", &self.chip.sample_rate())
            .field("imf_rate", &self.imf_rate)
            .field("loops", &self.loops())
            .field("loop_count", &self.loop_count)
            .field("max_loops", &self.max_loops)
            .field("position_frames", &self.frames_played)
            .field("is_finished", &self.finished)
            .finish_non_exhaustive()
    }
}

const fn tail_frames(sample_rate: u32) -> u64 {
    (TAIL_MS as u64 * sample_rate as u64 + 500) / 1000
}

fn rescale_frames(frames: u64, old_rate: u32, new_rate: u32) -> u64 {
    if old_rate == new_rate || frames == 0 {
        return frames;
    }
    ((u128::from(frames) * u128::from(new_rate) + u128::from(old_rate / 2)) / u128::from(old_rate))
        as u64
}

impl Player {
    /// A player of the file `data`, whose name (or path) is `name`, making samples at
    /// `sample_rate` Hz (0 for the chip's own rate). An IMF file is replayed at 560 Hz, and a
    /// WLF file at 700 Hz.
    ///
    /// # Errors
    ///
    /// [`UnknownFormat`] for a file that is none of the formats.
    pub fn new(name: &str, data: Vec<u8>, sample_rate: u32) -> Result<Player, UnknownFormat> {
        Player::with_imf_rate(name, data, sample_rate, None)
    }

    /// A player built from a borrowed byte slice `data` for any signature-identified format
    /// (`DRO`, `CMF`, `RAD`, `VGM`, or `.vgz` when the `vgz` feature is enabled), making
    /// samples at `sample_rate` Hz (0 for the chip's own rate).
    ///
    /// Formats without a magic header (`IMF`, `WLF`, and `HSC`) require a filename; use
    /// [`Player::new`] or [`Player::with_imf_rate`] for those.
    ///
    /// # Errors
    ///
    /// [`UnknownFormat`] if `data` does not carry a recognized format signature.
    pub fn from_slice(data: &[u8], sample_rate: u32) -> Result<Player, UnknownFormat> {
        let sample_rate = clamp_sample_rate(sample_rate);
        let mut chip = Opal::new(sample_rate);
        let (song, format) = if dro::Dro::matches(data) {
            (
                Song::Dro(dro::Dro::new(data.to_vec(), sample_rate, &mut chip)),
                Format::Dro,
            )
        } else if cmf::Cmf::matches(data) {
            (
                Song::Cmf(Box::new(cmf::Cmf::new(
                    data.to_vec(),
                    sample_rate,
                    &mut chip,
                ))),
                Format::Cmf,
            )
        } else if rad::Rad::matches(data) {
            (
                Song::Rad(Box::new(rad::Rad::new(data, sample_rate, &mut chip))),
                Format::Rad,
            )
        } else if vgm::Vgm::matches(data) {
            (
                Song::Vgm(vgm::Vgm::new(data.to_vec(), sample_rate)),
                Format::Vgm,
            )
        } else {
            #[cfg(feature = "vgz")]
            if let Some(decompressed) = vgm::Vgm::try_decompress_vgz(data) {
                return Ok(Player::build(
                    chip,
                    Song::Vgm(vgm::Vgm::new(decompressed, sample_rate)),
                    Format::Vgm,
                    0,
                    sample_rate,
                ));
            }
            return Err(UnknownFormat);
        };
        Ok(Player::build(chip, song, format, 0, sample_rate))
    }

    /// As [`Player::new`], with an IMF or WLF file replayed at `imf_rate` Hz where it is
    /// given: the rate belongs to the game rather than to the file, and a few games use
    /// another (280 Hz, say). Other formats ignore it.
    ///
    /// # Errors
    ///
    /// [`UnknownFormat`] for a file that is none of the formats.
    pub fn with_imf_rate(
        name: &str,
        data: Vec<u8>,
        sample_rate: u32,
        imf_rate: Option<u32>,
    ) -> Result<Player, UnknownFormat> {
        let sample_rate = clamp_sample_rate(sample_rate);
        let mut chip = Opal::new(sample_rate);
        let (song, format, imf_rate) = if dro::Dro::matches(&data) {
            let song = dro::Dro::new(data, sample_rate, &mut chip);
            (Song::Dro(song), Format::Dro, 0)
        } else if cmf::Cmf::matches(&data) {
            let song = cmf::Cmf::new(data, sample_rate, &mut chip);
            (Song::Cmf(Box::new(song)), Format::Cmf, 0)
        } else if rad::Rad::matches(&data) {
            let song = rad::Rad::new(&data, sample_rate, &mut chip);
            (Song::Rad(Box::new(song)), Format::Rad, 0)
        } else if vgm::Vgm::matches(&data) {
            let song = vgm::Vgm::new(data, sample_rate);
            (Song::Vgm(song), Format::Vgm, 0)
        } else {
            #[cfg(feature = "vgz")]
            if let Some(decompressed) = vgm::Vgm::try_decompress_vgz(&data) {
                drop(data);
                return Ok(Player::build(
                    chip,
                    Song::Vgm(vgm::Vgm::new(decompressed, sample_rate)),
                    Format::Vgm,
                    0,
                    sample_rate,
                ));
            }
            if hsc::Hsc::matches(name, &data) {
                let song = hsc::Hsc::new(data, sample_rate, &mut chip);
                (Song::Hsc(Box::new(song)), Format::Hsc, 0)
            } else if let Some(rate) = imf::Imf::rate_for(name, &data) {
                let rate = imf_rate.filter(|&rate| rate != 0).unwrap_or(rate);
                (
                    Song::Imf(imf::Imf::new(data, sample_rate, rate)),
                    Format::Imf,
                    rate,
                )
            } else {
                return Err(UnknownFormat);
            }
        };

        Ok(Player::build(chip, song, format, imf_rate, sample_rate))
    }

    fn build(chip: Opal, song: Song, format: Format, imf_rate: u32, sample_rate: u32) -> Player {
        let mut player = Player {
            chip,
            song,
            format,
            imf_rate,
            wait: 0,
            lag: 0,
            tail: tail_frames(sample_rate),
            loop_count: 0,
            max_loops: None,
            frames_played: 0,
            ended: false,
            finished: false,
        };
        player.prime_opening_step();
        player
    }

    fn prime_opening_step(&mut self) {
        // (The song's opening writes land before the first sample.)
        let step = self.song.step(&mut self.chip);
        self.wait = step.frames;
        if step.done {
            if self.can_loop() {
                self.loop_count += 1;
            } else {
                self.ended = true;
                self.chip.flush();
            }
        }
    }

    const fn can_loop(&self) -> bool {
        if !self.song.loops() {
            return false;
        }
        match self.max_loops {
            None => true,
            Some(limit) => self.loop_count < limit,
        }
    }

    /// The file's format.
    #[must_use]
    pub const fn format(&self) -> Format {
        self.format
    }

    /// The effective output sample rate, in Hz.
    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.chip.sample_rate()
    }

    /// Changes the output sample rate, in Hz (0 for [`OPL3_SAMPLE_RATE`](crate::OPL3_SAMPLE_RATE)),
    /// keeping the chip, the song's timing, and any remaining wait/tail frames synchronized.
    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let old_rate = self.chip.sample_rate();
        let new_rate = clamp_sample_rate(sample_rate);
        self.chip.set_sample_rate(new_rate);
        self.song.set_sample_rate(new_rate);
        self.wait = rescale_frames(self.wait, old_rate, new_rate);
        self.lag = rescale_frames(self.lag, old_rate, new_rate);
        self.tail = if self.ended {
            rescale_frames(self.tail, old_rate, new_rate)
        } else {
            tail_frames(new_rate)
        };
    }

    /// The rate an IMF or WLF file is replayed at, in Hz (0 for the other formats).
    #[must_use]
    pub const fn imf_rate(&self) -> u32 {
        self.imf_rate
    }

    /// Whether the song has a loop (an HSC or RAD module, or a VGM file with a loop offset).
    #[must_use]
    pub const fn loops(&self) -> bool {
        self.song.loops()
    }

    /// How many times a looping song has wrapped back to its loop point so far.
    #[must_use]
    pub const fn loop_count(&self) -> u64 {
        self.loop_count
    }

    /// The configured loop limit (`None` to loop forever).
    #[must_use]
    pub const fn max_loops(&self) -> Option<u64> {
        self.max_loops
    }

    /// Caps how many times a looping song (`HSC`, `RAD`, or looping `VGM`) wraps before ending
    /// and playing out its 250 ms tail (`None` loops forever; `Some(0)` plays through once
    /// without looping; `Some(n)` allows `n` wraps).
    pub fn set_max_loops(&mut self, max_loops: Option<u64>) {
        self.max_loops = max_loops;
    }

    /// How many active and tail output frames have been rendered since the start (or since the
    /// last [`Player::rewind`]). Stops advancing once [`Player::is_finished`] becomes `true`.
    #[must_use]
    pub const fn position_frames(&self) -> u64 {
        self.frames_played
    }

    /// Rewinds the song and resets the chip back to frame 0, preserving [`sample_rate`](Self::sample_rate),
    /// [`max_loops`](Self::max_loops), and any channel mutes set on the chip.
    pub fn rewind(&mut self) {
        let mute_mask = self.chip.mute_mask();
        let sample_rate = self.chip.sample_rate();
        self.chip.reset();
        self.chip.set_mute_mask(mute_mask);
        self.song.rewind(&mut self.chip);
        self.wait = 0;
        self.lag = 0;
        self.tail = tail_frames(sample_rate);
        self.loop_count = 0;
        self.frames_played = 0;
        self.ended = false;
        self.finished = false;
        self.prime_opening_step();
    }

    /// Seeks to `target_frame` (in output frames from the start of the song).
    ///
    /// If `target_frame` is earlier than [`Player::position_frames`], the player rewinds to
    /// frame 0 first and advances forward. If the song ends before `target_frame`, playback
    /// stops cleanly at [`Player::is_finished`].
    pub fn seek_frames(&mut self, target_frame: u64) {
        if target_frame == 0 {
            self.rewind();
            return;
        }
        if target_frame < self.frames_played {
            self.rewind();
        }
        let mut remaining = target_frame - self.frames_played;
        while remaining > 0 && !self.finished {
            let frames_chunk = usize::try_from(remaining).unwrap_or(usize::MAX);
            let before = self.frames_played;
            self.advance_chunks(frames_chunk, |chip, _, count| {
                if let Some(chip) = chip {
                    chip.skip_frames(count as u64);
                }
            });
            let advanced = self.frames_played - before;
            if advanced == 0 {
                break;
            }
            remaining -= advanced;
        }
    }

    /// Whether the song has ended and its last notes have died away (a quarter of a second
    /// after the end); [`Player::fill`] gives silence from then on.
    #[must_use]
    pub const fn is_finished(&self) -> bool {
        self.finished
    }

    /// The chip the song plays on, as it is now.
    #[must_use]
    pub const fn chip(&self) -> &Opal {
        &self.chip
    }

    /// The chip the song plays on, to pan or mute its channels.
    ///
    /// To change the output sample rate, call [`Player::set_sample_rate`] rather than
    /// `chip_mut().set_sample_rate(...)` so the song's event timing stays synchronized.
    pub const fn chip_mut(&mut self) -> &mut Opal {
        &mut self.chip
    }

    /// Fills `out` with the song's next stereo samples, left then right in turn (a trailing
    /// odd sample is left as it is).
    pub fn fill(&mut self, out: &mut [i16]) {
        let frames = out.len() / 2;
        self.advance_chunks(frames, |chip, start, count| {
            let slice = &mut out[2 * start..2 * (start + count)];
            if let Some(chip) = chip {
                chip.fill(slice);
            } else {
                slice.fill(0);
            }
        });
    }

    /// Fills `out` with the song's next stereo samples as floats from -1 to 1, left then right
    /// in turn (a trailing odd sample is left as it is).
    pub fn fill_f32(&mut self, out: &mut [f32]) {
        let frames = out.len() / 2;
        self.advance_chunks(frames, |chip, start, count| {
            let slice = &mut out[2 * start..2 * (start + count)];
            if let Some(chip) = chip {
                chip.fill_f32(slice);
            } else {
                slice.fill(0.0);
            }
        });
    }

    /// Fills separate `left` and `right` planar buffers with the song's next float samples
    /// from -1 to 1 (`left.len().min(right.len())` frames; excess trailing elements in the
    /// longer slice are left untouched).
    pub fn fill_planar_f32(&mut self, left: &mut [f32], right: &mut [f32]) {
        let frames = left.len().min(right.len());
        self.advance_chunks(frames, |chip, start, count| {
            let l = &mut left[start..start + count];
            let r = &mut right[start..start + count];
            if let Some(chip) = chip {
                chip.fill_planar_f32(l, r);
            } else {
                l.fill(0.0);
                r.fill(0.0);
            }
        });
    }

    /// Advances `frames` output frames in contiguous spans between song events, matching
    /// frame-by-frame playback sample for sample.
    fn advance_chunks(
        &mut self,
        frames: usize,
        mut on_span: impl FnMut(Option<&mut Opal>, usize, usize),
    ) {
        let mut stalled_steps = 0;
        let mut k = 0;
        while k < frames {
            while self.wait == 0 && !self.ended && stalled_steps < STEP_STALL_LIMIT {
                let step = self.song.step(&mut self.chip);
                if step.done {
                    if self.can_loop() {
                        self.loop_count += 1;
                    } else {
                        self.ended = true;
                        self.chip.flush();
                    }
                }
                let absorbed = step.frames.min(self.lag);
                self.lag -= absorbed;
                self.wait += step.frames - absorbed;
                if self.wait == 0 {
                    stalled_steps += 1;
                } else {
                    stalled_steps = 0;
                }
            }

            let remaining = frames - k;
            if self.wait > 0 {
                let run = remaining.min(usize::try_from(self.wait).unwrap_or(usize::MAX));
                self.wait -= run as u64;
                self.frames_played += run as u64;
                on_span(Some(&mut self.chip), k, run);
                k += run;
            } else if !self.ended {
                self.lag += remaining as u64;
                self.frames_played += remaining as u64;
                on_span(Some(&mut self.chip), k, remaining);
                k += remaining;
            } else if self.tail > 0 {
                let run = remaining.min(usize::try_from(self.tail).unwrap_or(usize::MAX));
                self.tail -= run as u64;
                self.frames_played += run as u64;
                on_span(Some(&mut self.chip), k, run);
                k += run;
            } else {
                self.finished = true;
                on_span(None, k, remaining);
                break;
            }
        }
    }
}

/// Whether `name` ends in `extension` (with its dot), in either case.
fn has_extension(name: &str, extension: &str) -> bool {
    name.len() >= extension.len()
        && name.as_bytes()[name.len() - extension.len()..]
            .eq_ignore_ascii_case(extension.as_bytes())
}

fn read_u16_le(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn read_u32_le(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::vec;
    use alloc::vec::Vec;

    use super::*;

    /// An IMF file: a voice keyed on, held, keyed off.
    fn tune() -> Vec<u8> {
        let mut song = vec![0, 0, 0, 0];
        for (register, value, delay) in [
            (0x20u8, 0x01u8, 0u16),
            (0x60, 0xF0, 0),
            (0x23, 0x01, 0),
            (0x63, 0xF0, 0),
            (0xA0, 0x44, 0),
            (0xB0, 0x32, 280),
            (0xB0, 0x12, 56),
        ] {
            song.extend([register, value]);
            song.extend(delay.to_le_bytes());
        }
        song
    }

    #[test]
    fn floats_follow_the_samples() {
        let mut ints = Player::new("tune.imf", tune(), 22_050).unwrap();
        let mut floats = Player::new("tune.imf", tune(), 22_050).unwrap();
        let (mut a, mut b) = ([0i16; 2 * 700], [0f32; 2 * 700]);
        while !ints.is_finished() {
            ints.fill(&mut a);
            floats.fill_f32(&mut b);
            for (&int, &float) in a.iter().zip(&b) {
                assert_eq!((f32::from(int) / 32768.0).to_bits(), float.to_bits());
            }
        }
        assert!(floats.is_finished());
    }

    #[test]
    fn a_song_ends_a_quarter_second_after_its_last_event() {
        let mut player = Player::new("TUNE.IMF", tune(), 10_000).unwrap();
        assert_eq!(
            (player.format(), player.imf_rate(), player.loops()),
            (Format::Imf, 560, false)
        );
        let mut frames = 0;
        let mut frame = [0i16; 2];
        while !player.is_finished() {
            player.fill(&mut frame);
            frames += 1;
        }
        // Half a second and a tenth (336 ticks at 560 Hz), the quarter second after, and the
        // frame that finds it finished.
        assert_eq!(frames, 6000 + 2500 + 1);
        assert_eq!(player.position_frames(), 8500);
    }

    #[test]
    fn other_files_are_refused() {
        assert_eq!(
            Player::new("tune.mid", tune(), 44_100).err(),
            Some(UnknownFormat)
        );
        assert!(Player::new("tune.hsc", tune(), 44_100).is_err());
        assert_eq!(
            Player::from_slice(&tune(), 44_100).err(),
            Some(UnknownFormat)
        );
        assert_eq!(
            Player::with_imf_rate("tune.wlf", tune(), 44_100, Some(280)).map(|p| p.imf_rate()),
            Ok(280)
        );
    }

    #[test]
    fn large_buffer_never_freezes_after_many_zero_delay_writes() {
        // 1,600 zero-delay register writes separated into 200 bursts of 8 writes + 2-tick delay.
        // Previously `stalled_steps` accumulated across the entire `fill` call and froze after
        // 1,024 zero-delay steps!
        let mut song = vec![0, 0, 0, 0];
        for step in 0..200u16 {
            for (reg, val) in [
                (0x20u8, 0x01u8),
                (0x40, 0x10),
                (0x60, 0xF0),
                (0x80, 0x77),
                (0x23, 0x01),
                (0x63, 0xF0),
                (0x83, 0x77),
                (0xA0, (step as u8).wrapping_mul(7).wrapping_add(0x20)),
            ] {
                song.extend([reg, val, 0, 0]);
            }
            song.extend([0xB0, 0x32]);
            song.extend(2u16.to_le_bytes());
        }

        let mut single_call = Player::new("long.imf", song.clone(), 8_000).unwrap();
        let mut chunked = Player::new("long.imf", song, 8_000).unwrap();

        let total_frames = 10_000;
        let mut big_buf = vec![0i16; 2 * total_frames];
        single_call.fill(&mut big_buf);
        assert!(single_call.is_finished());

        let mut chunk_buf = vec![0i16; 2 * total_frames];
        for chunk in chunk_buf.chunks_mut(2 * 64) {
            chunked.fill(chunk);
        }
        assert!(chunked.is_finished());
        assert_eq!(big_buf, chunk_buf);
    }

    #[test]
    fn sample_rate_clamping_and_set_sample_rate_stay_in_sync() {
        let mut player = Player::new("tune.imf", tune(), u32::MAX).unwrap();
        assert_eq!(player.sample_rate(), player.chip().sample_rate());
        assert_eq!(
            player.sample_rate(),
            i32::MAX as u32 - crate::OPL3_SAMPLE_RATE
        );

        player.set_sample_rate(22_050);
        assert_eq!(player.sample_rate(), 22_050);
        assert_eq!(player.chip().sample_rate(), 22_050);

        let dbg = format!("{player:?}");
        assert!(dbg.contains("Imf"));
        assert!(dbg.contains("22050"));
    }

    #[test]
    fn dro_v2_and_version_matching_work() {
        // Reject bogus DRO versions such as v0.2 or v2.2.
        let mut bad = b"DBRAWOPL".to_vec();
        bad.extend(0u16.to_le_bytes());
        bad.extend(2u16.to_le_bytes());
        bad.resize(28, 0);
        assert!(Player::from_slice(&bad, 44_100).is_err());

        // Construct a valid DRO v2.0 capture with codemap, bank 1 OPL3 enable, note on,
        // short delay, and long delay.
        let codemap = [0x05u8, 0x20, 0x60, 0x23, 0x63, 0xA0, 0xB0, 0xC0];
        let pairs: &[[u8; 2]] = &[
            [0x80, 0x01], // bank 1 codemap[0] = 0x105 -> OPL3 mode on
            [0x01, 0x01], // 0x20 = 0x01
            [0x02, 0xF0], // 0x60 = 0xF0
            [0x03, 0x01], // 0x23 = 0x01
            [0x04, 0xF0], // 0x63 = 0xF0
            [0x07, 0x30], // 0xC0 = both speakers
            [0x05, 0x44], // 0xA0 = 0x44
            [0x06, 0x32], // 0xB0 = key on
            [0xFE, 9],    // short delay: (9 + 1) = 10 ms
            [0xFF, 0],    // long delay: (0 + 1) << 8 = 256 ms
            [0x06, 0x12], // key off
        ];
        let mut data = b"DBRAWOPL".to_vec();
        data.extend(2u16.to_le_bytes()); // major = 2
        data.extend(0u16.to_le_bytes()); // minor = 0
        data.extend((pairs.len() as u32).to_le_bytes());
        data.extend(266u32.to_le_bytes());
        data.push(2); // hardware = OPL3
        data.push(0); // interleaved
        data.push(0); // uncompressed
        data.push(0xFE); // short delay code
        data.push(0xFF); // long delay code
        data.push(codemap.len() as u8);
        data.extend_from_slice(&codemap);
        for pair in pairs {
            data.extend_from_slice(pair);
        }

        let mut player = Player::from_slice(&data, 10_000).unwrap();
        assert_eq!(player.format(), Format::Dro);
        assert!(player.chip().is_opl3_mode());
        let mut samples = vec![0i16; 2 * 6000];
        player.fill(&mut samples);
        assert!(player.is_finished());
        assert!(samples.iter().any(|&s| s != 0));
        // 266 ms song (2,660 frames at 10 kHz) + 250 ms tail (2,500 frames) = 5,160 frames.
        assert_eq!(player.position_frames(), 5160);
    }

    #[test]
    fn cmf_plays_melody_and_rhythm() {
        let mut data = vec![0u8; 40];
        data[..4].copy_from_slice(b"CTMF");
        data[4] = 1; // minor 1
        data[5] = 1; // major 1
        let inst_offset = 40u16;
        let music_offset = 56u16;
        data[6..8].copy_from_slice(&inst_offset.to_le_bytes());
        data[8..10].copy_from_slice(&music_offset.to_le_bytes());
        data[10..12].copy_from_slice(&48u16.to_le_bytes()); // ticks per quarter
        data[12..14].copy_from_slice(&100u16.to_le_bytes()); // 100 ticks/s
        data[36..38].copy_from_slice(&1u16.to_le_bytes()); // 1 instrument
        data[38..40].copy_from_slice(&120u16.to_le_bytes());

        // 16-byte SBI instrument (loud electric piano).
        data.extend_from_slice(&[
            0x01, 0x01, 0x10, 0x00, 0xF2, 0xF2, 0x74, 0x75, 0x00, 0x00, 0x06, 0, 0, 0, 0, 0,
        ]);

        // MIDI stream: select patch 0, note on A4 (69), pitch bend, rhythm mode on + snare, end.
        data.extend_from_slice(&[
            0x00, 0xC0, 0x00, // delta 0: program 0 on ch 0
            0x00, 0x90, 69, 127, // delta 0: note on A4
            0x0A, 0xE0, 0x00, 0x50, // delta 10 (100 ms): pitch bend up
            0x0A, 0xB0, 0x67, 0x01, // delta 10: enable rhythm mode
            0x00, 0x9C, 60, 127, // delta 0: snare drum on MIDI ch 12 (0-based)
            0x0A, 0x80, 69, 0, // delta 10: note off A4
            0x00, 0xFF, 0x2F, 0x00, // delta 0: end of track
        ]);

        let mut player = Player::from_slice(&data, 10_000).unwrap();
        assert_eq!(player.format(), Format::Cmf);
        let mut buf = vec![0i16; 2 * 6000];
        player.fill(&mut buf);
        assert!(player.is_finished());
        assert!(buf.iter().any(|&s| s.abs() > 500));
        assert_eq!(player.position_frames(), 3000 + 2500);
    }

    fn sample_vgm(looping: bool) -> Vec<u8> {
        let mut vgm = vec![0u8; 0x80];
        vgm[..4].copy_from_slice(b"Vgm ");
        vgm[0x08..0x0C].copy_from_slice(&0x0000_0151u32.to_le_bytes()); // v1.51
        vgm[0x34..0x38].copy_from_slice(&(0x80u32 - 0x34).to_le_bytes()); // data at 0x80
        vgm[0x5C..0x60].copy_from_slice(&14_318_180u32.to_le_bytes()); // YMF262 clock
        let loop_pos = vgm.len();
        if looping {
            vgm[0x1C..0x20].copy_from_slice(&((loop_pos - 0x1C) as u32).to_le_bytes());
        }
        vgm.extend_from_slice(&[
            0x5F, 0x05, 0x01, // bank 1 reg 0x05 = 1 (OPL3 mode)
            0x5E, 0x20, 0x01, // port 0 reg 0x20 = 0x01
            0x5E, 0x60, 0xF0, // port 0 reg 0x60 = 0xF0
            0x5E, 0x23, 0x01, // port 0 reg 0x23 = 0x01
            0x5E, 0x63, 0xF0, // port 0 reg 0x63 = 0xF0
            0x5E, 0xC0, 0x30, // both speakers
            0x5E, 0xA0, 0x44, // 440 Hz
            0x5E, 0xB0, 0x32, // key on
            0x62, // wait 735 samples (1/60 s)
            0x63, // wait 882 samples (1/50 s)
            0x7F, // wait 16 samples
            0x61, 0x10, 0x01, // wait 272 samples
            0x66, // end / loop
        ]);
        let eof_rel = (vgm.len() - 4) as u32;
        vgm[0x04..0x08].copy_from_slice(&eof_rel.to_le_bytes());
        vgm
    }

    #[test]
    fn vgm_plays_and_respects_loop_offset_and_max_loops() {
        let data = sample_vgm(true);
        let mut player = Player::from_slice(&data, 44_100).unwrap();
        assert_eq!(player.format(), Format::Vgm);
        assert!(player.loops());
        player.set_max_loops(Some(2));

        let mut buf = vec![0i16; 2 * 20_000];
        player.fill(&mut buf);
        assert!(player.is_finished());
        assert_eq!(player.loop_count(), 2);
        assert!(buf.iter().any(|&s| s != 0));
    }

    #[cfg(feature = "vgz")]
    #[test]
    fn vgz_decompresses_and_plays_identically_to_vgm() {
        use miniz_nrp::{Format as MzFormat, Level, Options, Strategy, compress_with};

        let raw = sample_vgm(false);
        let gz = compress_with(
            &raw,
            &Options::from_level(Level::DEFAULT, MzFormat::Gzip, Strategy::Default),
        );

        let mut from_vgm = Player::from_slice(&raw, 22_050).unwrap();
        let mut from_vgz = Player::from_slice(&gz, 22_050).unwrap();
        assert_eq!(from_vgz.format(), Format::Vgm);

        let (mut a, mut b) = (vec![0i16; 2 * 8000], vec![0i16; 2 * 8000]);
        from_vgm.fill(&mut a);
        from_vgz.fill(&mut b);
        assert_eq!(a, b);
        assert!(from_vgz.is_finished());
    }

    #[test]
    fn hsc_max_loops_terminates_cleanly() {
        // Minimal 1-pattern HSC module that jumps immediately back to order 0 on pattern break.
        let mut hsc_data = vec![0u8; 128 * 12 + 51 + 64 * 9 * 2];
        hsc_data[4] = 0xF0; // patch 0 carrier fast attack
        hsc_data[5] = 0xF0; // patch 0 modulator fast attack
        hsc_data[128 * 12] = 0x00; // order 0 -> pattern 0
        hsc_data[128 * 12 + 1] = 0xFF; // order 1 -> end/loop marker
        let first_cell = 128 * 12 + 51;
        hsc_data[first_cell] = 25; // note on ch 0
        hsc_data[first_cell + 1] = 0x01; // pattern break after row 0

        let mut player = Player::new("mini.hsc", hsc_data, 8_000).unwrap();
        assert!(player.loops());
        player.set_max_loops(Some(1));
        let mut buf = vec![0i16; 2 * 8_000];
        player.fill(&mut buf);
        assert!(player.is_finished());
        assert_eq!(player.loop_count(), 1);
    }

    #[test]
    fn rewind_and_seek_frames_are_sample_exact() {
        let mut reference = Player::new("tune.imf", tune(), 22_050).unwrap();
        let mut full = vec![0i16; 2 * 20_000];
        reference.fill(&mut full);
        let total = reference.position_frames() as usize;

        // Rewind reproduces frame 0..total bit-for-bit.
        reference.rewind();
        assert_eq!(reference.position_frames(), 0);
        assert!(!reference.is_finished());
        let mut replayed = vec![0i16; 2 * 20_000];
        reference.fill(&mut replayed);
        assert_eq!(full, replayed);

        // Forward and backward seek_frames match exact slices of `full`.
        let mut seeker = Player::new("tune.imf", tune(), 22_050).unwrap();
        seeker.seek_frames(4_321);
        assert_eq!(seeker.position_frames(), 4_321);
        let mut slice_a = [0i16; 2 * 500];
        seeker.fill(&mut slice_a);
        assert_eq!(&slice_a[..], &full[2 * 4_321..2 * (4_321 + 500)]);

        // Seek backwards to 1_234.
        seeker.seek_frames(1_234);
        assert_eq!(seeker.position_frames(), 1_234);
        let mut slice_b = [0i16; 2 * 500];
        seeker.fill(&mut slice_b);
        assert_eq!(&slice_b[..], &full[2 * 1_234..2 * (1_234 + 500)]);

        // Seeking past the end of a non-looping song finishes cleanly without hanging.
        seeker.seek_frames(u64::MAX);
        assert!(seeker.is_finished());
        assert_eq!(seeker.position_frames(), total as u64);

        // Planar f32 output matches interleaved f32 output on Player too.
        seeker.rewind();
        let mut inter = [0f32; 2 * 128];
        let (mut left, mut right) = ([0f32; 128], [0f32; 128]);
        let mut copy = seeker.clone();
        seeker.fill_f32(&mut inter);
        copy.fill_planar_f32(&mut left, &mut right);
        for i in 0..128 {
            assert_eq!(left[i].to_bits(), inter[2 * i].to_bits());
            assert_eq!(right[i].to_bits(), inter[2 * i + 1].to_bits());
        }
    }

    #[test]
    fn truncated_and_malformed_new_formats_never_panic() {
        // Truncated CMF with out-of-range instrument count, SysEx, meta events, and cut VLQ.
        let mut cmf = vec![0u8; 40];
        cmf[..4].copy_from_slice(b"CTMF");
        cmf[4] = 1;
        cmf[5] = 1;
        cmf[6..8].copy_from_slice(&40u16.to_le_bytes());
        cmf[8..10].copy_from_slice(&40u16.to_le_bytes());
        cmf[12..14].copy_from_slice(&0u16.to_le_bytes()); // 0 tick rate -> fallback
        cmf[36..38].copy_from_slice(&999u16.to_le_bytes());
        cmf.extend_from_slice(&[0x00, 0xF0, 0x05, 1, 2, 0x80, 0x80, 0x80, 0x80]);
        let mut p = Player::from_slice(&cmf, 8_000).unwrap();
        let mut buf = [0i16; 2 * 512];
        while !p.is_finished() {
            p.fill(&mut buf);
        }

        // VGM with data block 0x67 larger than file and multi-chip opcodes.
        let mut vgm = vec![0u8; 0x40];
        vgm[..4].copy_from_slice(b"Vgm ");
        vgm[0x08..0x0C].copy_from_slice(&0x0000_0101u32.to_le_bytes());
        vgm.extend_from_slice(&[
            0x50, 0x10, // PSG 1-byte
            0x52, 0x28, 0x00, // YM2612 2-byte
            0xC0, 1, 2, 3, // Sega PCM 3-byte
            0xE0, 1, 2, 3, 4, // PCM seek 4-byte
            0x5A, 0x20, 0x01, // YM3812 write
            0x67, 0x66, 0x00, 0xFF, 0xFF, 0xFF, 0x7F, // oversized data block -> clamped
        ]);
        let mut vp = Player::from_slice(&vgm, 8_000).unwrap();
        while !vp.is_finished() {
            vp.fill(&mut buf);
        }
    }

    /// Builds a valid RAD v1.0 (`0x10`) module exercising notes, instrument recall, key-off,
    /// portamento up/down, tone portamento, volume override & slides, set speed, pattern break,
    /// and `0x80` order loop jump.
    fn sample_rad_v1(slow_timer: bool) -> Vec<u8> {
        let mut rad = Vec::new();
        rad.extend_from_slice(b"RAD by REALiTY!!");
        rad.push(0x10);
        let flags = 0x80 | if slow_timer { 0x40 } else { 0x00 } | 0x04; // desc + speed 4
        rad.push(flags);
        rad.extend_from_slice(b"RAD v1.0 test tune\0");

        // Instrument 1: FM lead (car_20, mod_20, car_40, mod_40, car_60, mod_60, car_80, mod_80, fb_con, car_e0, mod_e0).
        rad.push(1);
        rad.extend_from_slice(&[
            0x01, 0x01, 0x00, 0x10, 0xF2, 0xF2, 0x74, 0x74, 0x06, 0x00, 0x00,
        ]);
        // Instrument 2: Additive organ (`fb_con = 0x01`).
        rad.push(2);
        rad.extend_from_slice(&[
            0x01, 0x02, 0x04, 0x08, 0xF3, 0xF3, 0x65, 0x65, 0x01, 0x01, 0x02,
        ]);
        // Instrument 20 (> 15, exercises 5-bit `inst_hi` bit in v1.0 cell!).
        rad.push(20);
        rad.extend_from_slice(&[
            0x01, 0x01, 0x00, 0x12, 0xF4, 0xF4, 0x55, 0x55, 0x04, 0x00, 0x00,
        ]);
        rad.push(0); // end of instruments

        // Order list: pattern 0, pattern 1, then jump back to order 0 (`0x80`).
        rad.push(3);
        rad.extend_from_slice(&[0x00, 0x01, 0x80]);

        let table_pos = rad.len();
        rad.resize(table_pos + 32 * 2, 0);

        let v1_cell = |last_ch: bool, ch: u8, note: u8, oct: u8, inst: u8, fx: u8, param: u8| {
            let mut out = Vec::with_capacity(4);
            out.push((if last_ch { 0x80 } else { 0 }) | ch);
            out.push(((inst & 0x10) << 3) | ((oct & 0x07) << 4) | (note & 0x0F));
            out.push(((inst & 0x0F) << 4) | (fx & 0x0F));
            if fx != 0 {
                out.push(param);
            }
            out
        };

        // Pattern 0 (4 rows at speed 4 = 16 ticks, then breaks to row 2 of pattern 1).
        let pat0_off = rad.len() as u16;
        rad.push(0); // row 0
        rad.extend(v1_cell(false, 0, 9, 4, 1, 0, 0)); // ch 0: A-4, inst 1
        rad.extend(v1_cell(false, 1, 1, 4, 2, 0xC, 40)); // ch 1: C#4, inst 2, set vol 40
        rad.extend(v1_cell(true, 4, 5, 3, 20, 0, 0)); // ch 4 (bank 1): F-3, inst 20
        rad.push(1); // row 1
        rad.extend(v1_cell(false, 0, 0, 0, 0, 0x1, 12)); // ch 0: porta up
        rad.extend(v1_cell(true, 1, 0, 0, 0, 0xA, 5)); // ch 1: vol slide down (-5/tick)
        rad.push(2); // row 2
        rad.extend(v1_cell(false, 0, 12, 4, 0, 0x3, 30)); // ch 0: C-5 target, tone porta (recall inst)
        rad.extend(v1_cell(true, 1, 0, 0, 0, 0xA, 58)); // ch 1: vol slide up (+8/tick)
        rad.push(0x80 | 3); // row 3 (last row)
        rad.extend(v1_cell(true, 0, 0, 0, 0, 0xD, 2)); // pattern break to row 2 of next pattern

        // Pattern 1 (starts at row 2, sets speed 2 -> 2 rows * 2 ticks = 4 ticks, then breaks).
        let pat1_off = rad.len() as u16;
        rad.push(2); // row 2
        rad.extend(v1_cell(false, 0, 0, 0, 0, 0x2, 10)); // ch 0: porta down
        rad.extend(v1_cell(false, 1, 5, 4, 0, 0x5, 54)); // ch 1: tone porta + vol slide (+4/tick)
        rad.extend(v1_cell(true, 2, 7, 4, 1, 0xF, 2)); // ch 2: G-4, set speed = 2
        rad.push(0x80 | 3); // row 3 (last row)
        rad.extend(v1_cell(false, 0, 15, 0, 0, 0, 0)); // ch 0: key-off
        rad.extend(v1_cell(false, 1, 15, 0, 0, 0, 0)); // ch 1: key-off
        rad.extend(v1_cell(true, 2, 15, 0, 0, 0xD, 0)); // ch 2: key-off + pattern break to row 0

        rad[table_pos..table_pos + 2].copy_from_slice(&pat0_off.to_le_bytes());
        rad[table_pos + 2..table_pos + 4].copy_from_slice(&pat1_off.to_le_bytes());
        rad
    }

    /// Builds a valid RAD v2.1 (`0x21`) module with custom 250 BPM (100 Hz), 2-op, 4-op OPL3,
    /// and MIDI instruments (with embedded riff data), bank 0 & bank 1 channel routing, octave-
    /// crossing portamento, and `0x81` loop jump to order 1.
    fn sample_rad_v2() -> Vec<u8> {
        let mut rad = Vec::new();
        rad.extend_from_slice(b"RAD by REALiTY!!");
        rad.push(0x21);
        rad.push(0x20 | 0x03); // BPM present + initial speed 3
        rad.extend_from_slice(&250u16.to_le_bytes()); // 250 BPM -> 100 Hz tick rate
        rad.extend_from_slice(b"RAD v2.1 OPL3 test\0");

        // Instrument 1: 2-op FM, panned left (`(1 << 3) | 0 = 0x08`).
        rad.push(1);
        rad.push(4);
        rad.extend_from_slice(b"Lead");
        let mut body1 = [0u8; 24];
        body1[0] = 0x08; // alg 0 (2-op FM), left speaker only
        body1[1] = 0x06; // fb1 = 6
        body1[2] = 0x01; // detune = 1
        body1[3] = 0x3F; // volume = 63
        body1[4..9].copy_from_slice(&[0x01, 0x10, 0xF2, 0x54, 0x00]); // mod1
        body1[9..14].copy_from_slice(&[0x01, 0x00, 0xF4, 0x44, 0x01]); // car1
        rad.extend_from_slice(&body1);

        // Instrument 42: 4-op FM-FM (`alg = 2`) with embedded riff (`0x80 | 0x02`).
        rad.push(42);
        rad.push(6);
        rad.extend_from_slice(b"FourOp");
        let mut body42 = [0u8; 24];
        body42[0] = 0x80 | 0x02; // has_riff + alg 2 (4-op FM-FM), both speakers
        body42[1] = 0x35; // fb1 = 5, fb2 = 3
        body42[3] = 60; // volume = 60
        body42[4..9].copy_from_slice(&[0x01, 0x14, 0xF2, 0x64, 0x00]); // mod1
        body42[9..14].copy_from_slice(&[0x01, 0x0C, 0xF2, 0x64, 0x00]); // car1
        body42[14..19].copy_from_slice(&[0x02, 0x10, 0xF3, 0x54, 0x02]); // mod2
        body42[19..24].copy_from_slice(&[0x01, 0x00, 0xF4, 0x45, 0x00]); // car2
        rad.extend_from_slice(&body42);
        rad.extend_from_slice(&3u16.to_le_bytes()); // 3-byte riff payload
        rad.extend_from_slice(&[0x80, 0x80, 0x00]);

        // Instrument 127: MIDI instrument (`alg = 7`), safely ignored by OPL synth.
        rad.push(127);
        rad.push(4);
        rad.extend_from_slice(b"Midi");
        rad.extend_from_slice(&[0x07, 0, 0, 0, 1, 63]);

        rad.push(0); // end of instruments

        // Order list: order 0 (intro pattern 0), order 1 (looped pattern 1), order 2 (`0x81` -> jump to order 1).
        rad.push(3);
        rad.extend_from_slice(&[0x00, 0x01, 0x81]);

        // Pattern 0 (2 rows at speed 3 = 6 ticks at 100 Hz = 60 ms).
        let mut pat0 = Vec::new();
        pat0.push(0); // row 0
        // ch 0: note C-4 (`note=12, oct=4`), inst 1
        pat0.extend_from_slice(&[0x40 | 0x20, 0x4C, 1]);
        // ch 3 (bank 1 OPL ch 9..12): note A-4 (`note=9, oct=4`), 4-op inst 42
        pat0.extend_from_slice(&[0x40 | 0x20 | 0x03, 0x49, 42]);
        // ch 7 (bank 0 OPL ch 7): note E-4 (`note=4, oct=4`), inst 1, fx 0xC vol 32
        pat0.extend_from_slice(&[0x80 | 0x40 | 0x20 | 0x10 | 0x07, 0x44, 1, 0x0C, 32]);
        pat0.push(0x80 | 0x01); // row 1 (last)
        // ch 0: slide up across octave (`686 + 20` -> octave 5!), ch 8: MIDI inst 127 + break
        pat0.extend_from_slice(&[0x10, 0x01, 20]);
        pat0.extend_from_slice(&[0x80 | 0x40 | 0x20 | 0x10 | 0x08, 0x49, 127, 0x0D, 0]);

        rad.push(0);
        rad.extend_from_slice(&(pat0.len() as u16).to_le_bytes());
        rad.extend_from_slice(&pat0);

        // Pattern 1 (2 rows at speed 3 = 6 ticks at 100 Hz = 60 ms per loop).
        let mut pat1 = Vec::new();
        pat1.push(0); // row 0: ch 3 slides down across octave from C#4 (`363 - 25` -> octave 3)
        pat1.extend_from_slice(&[0x80 | 0x40 | 0x10 | 0x03, 0x41, 0x02, 25]);
        pat1.push(0x80 | 0x01); // row 1 (last): key-off ch 3 + pattern break
        pat1.extend_from_slice(&[0x80 | 0x40 | 0x10 | 0x03, 0x0F, 0x0D, 0]);

        rad.push(1);
        rad.extend_from_slice(&(pat1.len() as u16).to_le_bytes());
        rad.extend_from_slice(&pat1);

        rad.push(0xFF); // end of patterns
        rad.push(0xFF); // end of riffs
        rad
    }

    #[test]
    fn rad_v1_plays_effects_breaks_loops_and_seeks_exact() {
        let data = sample_rad_v1(false);
        let mut player = Player::from_slice(&data, 10_000).unwrap();
        assert_eq!(player.format(), Format::Rad);
        assert_eq!(player.format().name(), "RAD");
        assert!(player.loops());
        player.set_max_loops(Some(0));

        // 20 ticks at 50 Hz = 4,000 frames + 2,500 tail frames = 6,500 frames.
        let mut once = vec![0i16; 2 * 10_000];
        player.fill(&mut once);
        assert!(player.is_finished());
        assert_eq!(player.loop_count(), 0);
        assert_eq!(player.position_frames(), 6_500);
        assert!(once[..2 * 4_000].iter().any(|&s| s.abs() > 500));

        // Rewind and seek_frames reproduce exact samples.
        player.rewind();
        let mut replayed = vec![0i16; 2 * 10_000];
        player.fill(&mut replayed);
        assert_eq!(once, replayed);

        let mut seeker = Player::new("track.rad", data.clone(), 10_000).unwrap();
        seeker.set_max_loops(Some(0));
        seeker.seek_frames(2_345);
        let mut chunk = [0i16; 2 * 400];
        seeker.fill(&mut chunk);
        assert_eq!(&chunk[..], &once[2 * 2_345..2 * (2_345 + 400)]);
        seeker.seek_frames(500);
        seeker.fill(&mut chunk);
        assert_eq!(&chunk[..], &once[2 * 500..2 * (500 + 400)]);

        // With `set_max_loops(Some(2))`, wraps twice via `0x80` order jump:
        // Pass 0 = 20 ticks (4,000 frames); pattern 1 sets speed = 2 via `0xF`, so loops 1 & 2
        // each run 6 rows * 2 ticks = 12 ticks (2,400 frames) + 2,500 tail = 11,300 frames.
        let mut looping = Player::from_slice(&data, 10_000).unwrap();
        looping.set_max_loops(Some(2));
        let mut multi = vec![0i16; 2 * 20_000];
        looping.fill(&mut multi);
        assert!(looping.is_finished());
        assert_eq!(looping.loop_count(), 2);
        assert_eq!(looping.position_frames(), 4_000 + 2 * 2_400 + 2_500);

        // Slow-timer flag (`0x40`) switches tick rate from 50 Hz to 18.2 Hz (`5 / 91` s/tick).
        let slow = sample_rad_v1(true);
        let mut slow_player = Player::from_slice(&slow, 9_100).unwrap();
        slow_player.set_max_loops(Some(0));
        let mut slow_buf = vec![0i16; 2 * 20_000];
        slow_player.fill(&mut slow_buf);
        assert!(slow_player.is_finished());
        // 20 ticks * (9100 * 5 / 91 = 500 frames/tick) = 10,000 + 2,275 tail = 12,275 frames.
        assert_eq!(slow_player.position_frames(), 12_275);
    }

    #[test]
    fn rad_v2_plays_opl3_four_op_custom_bpm_and_order_jumps() {
        let data = sample_rad_v2();
        let mut player = Player::from_slice(&data, 10_000).unwrap();
        assert_eq!(player.format(), Format::Rad);
        assert!(player.chip().is_opl3_mode());

        // Advance 1 tick into pattern 0 so buffered opening row writes have landed on the chip.
        let mut tick_buf = [0i16; 2 * 100];
        player.fill(&mut tick_buf);

        // RAD ch 0 -> OPL ch 0 (left speaker only); RAD ch 3 -> OPL ch 9..12 (4-op pair bit 3).
        assert_eq!(player.chip().four_op_mask(), 1 << 3);
        let ch0 = player.chip().channel_state(0).unwrap();
        assert!(ch0.key_on && ch0.left_enabled && !ch0.right_enabled);
        let ch9 = player.chip().channel_state(9).unwrap();
        assert!(ch9.is_four_op && ch9.key_on);

        // Rewind, allow 2 loops (`0x81` jumps back to order 1, skipping intro order 0!):
        // Pass 0: order 0 (6 ticks) + order 1 (6 ticks) = 12 ticks
        // Loop 1: order 1 (6 ticks)
        // Loop 2: order 1 (6 ticks)
        // Total = 24 ticks at 100 Hz (2,400 frames) + 2,500 tail = 4,900 frames.
        player.rewind();
        player.set_max_loops(Some(2));
        let mut out = vec![0i16; 2 * 8_000];
        player.fill(&mut out);
        assert!(player.is_finished());
        assert_eq!(player.loop_count(), 2);
        assert_eq!(player.position_frames(), 4_900);
        assert!(out[..2 * 2_400].iter().any(|&s| s.abs() > 500));
    }

    #[test]
    fn rad_rejects_malformed_and_truncated_headers_cleanly() {
        let valid_v1 = sample_rad_v1(false);
        let valid_v2 = sample_rad_v2();

        // Every strict prefix smaller than the header/table boundary is rejected without panicking,
        // and any prefix that happens to form a valid sub-container plays cleanly to completion.
        for len in 0..valid_v1.len() {
            if let Ok(mut p) = Player::from_slice(&valid_v1[..len], 8_000) {
                p.set_max_loops(Some(0));
                let mut buf = [0i16; 2 * 256];
                while !p.is_finished() {
                    p.fill(&mut buf);
                }
            }
        }
        for len in 0..valid_v2.len() {
            if let Ok(mut p) = Player::from_slice(&valid_v2[..len], 8_000) {
                p.set_max_loops(Some(0));
                let mut buf = [0i16; 2 * 256];
                while !p.is_finished() {
                    p.fill(&mut buf);
                }
            }
        }

        // Unsupported version bytes.
        for bad_ver in [0x00u8, 0x11, 0x20, 0x22, 0xFF] {
            let mut bad = valid_v2.clone();
            bad[16] = bad_ver;
            assert_eq!(Player::from_slice(&bad, 44_100).err(), Some(UnknownFormat));
        }

        // Truncated BPM word in v2.1 (`flags = 0x26`, only 19 bytes).
        let mut cut_bpm = b"RAD by REALiTY!!\x21\x26".to_vec();
        cut_bpm.push(0xFA);
        assert!(Player::from_slice(&cut_bpm, 44_100).is_err());

        // Unterminated description string.
        let no_nul = b"RAD by REALiTY!!\x10\x84unterminated".to_vec();
        assert!(Player::from_slice(&no_nul, 44_100).is_err());

        // Out-of-range instrument ID (`32` in v1.0, `128` in v2.1).
        let mut bad_inst_v1 = b"RAD by REALiTY!!\x10\x06".to_vec();
        bad_inst_v1.push(32);
        bad_inst_v1.extend_from_slice(&[0u8; 80]);
        assert!(Player::from_slice(&bad_inst_v1, 44_100).is_err());

        let mut bad_inst_v2 = b"RAD by REALiTY!!\x21\x06\x00".to_vec();
        bad_inst_v2.push(128);
        bad_inst_v2.extend_from_slice(&[0u8; 40]);
        assert!(Player::from_slice(&bad_inst_v2, 44_100).is_err());

        // Order list consisting solely of cyclic jump markers (`[0x81, 0x80]`) never hangs.
        let mut jump_cycle = b"RAD by REALiTY!!\x21\x06\x00".to_vec();
        jump_cycle.push(0); // 0 instruments
        jump_cycle.push(2); // 2 orders
        jump_cycle.extend_from_slice(&[0x81, 0x80]);
        jump_cycle.push(0xFF); // 0 patterns
        let mut cycle_player = Player::from_slice(&jump_cycle, 8_000).unwrap();
        assert!(!cycle_player.loops());
        let mut buf = [0i16; 2 * 3_000];
        cycle_player.fill(&mut buf);
        assert!(cycle_player.is_finished());
        assert_eq!(cycle_player.position_frames(), 2_000);
    }
}
