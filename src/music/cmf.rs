//! Creative Music Format (`.cmf`, signature `"CTMF"`), used by SoundBlaster games and Creative
//! Labs' SBFMDRV driver.
//!
//! A CMF file combines an embedded table of 16-byte SBI OPL2 instrument patches with a
//! single-track MIDI event stream timed at `iTicksPerSecond` Hz.

use alloc::vec::Vec;

use super::{Step, read_u16_le};
use crate::Opal;

const MIN_HEADER_V1_0: usize = 37;
const MIN_HEADER_V1_1: usize = 40;
const SBI_RECORD_LEN: usize = 16;
const MAX_PATCHES: usize = 256;
const MIDI_CHANNELS: usize = 16;
const OPL_MELODY_CHANNELS: usize = 9;
const OPL_RHYTHM_MELODY_CHANNELS: usize = 6;
const DEFAULT_TICK_RATE: u32 = 120;

/// Each OPL2 channel's modulator register offset (`0..9`).
const OPERATOR_BASE: [u16; OPL_MELODY_CHANNELS] =
    [0x00, 0x01, 0x02, 0x08, 0x09, 0x0A, 0x10, 0x11, 0x12];

/// 12-TET frequency numbers at `block = 4` for MIDI notes 60..=72 (C4..=C5), scaled by 256
/// for integer fractional-semitone interpolation (`MIDI 69` = A4 = `580 * 256`).
const F_NUM_BLOCK4_X256: [u32; 13] = [
    88_285, 93_535, 99_097, 104_990, 111_233, 117_847, 124_854, 132_279, 140_144, 148_478, 157_307,
    166_661, 176_571,
];

/// A 16-byte SBI OPL2 instrument entry from a CMF instrument block.
#[derive(Clone, Copy)]
struct SbiPatch {
    mod_char: u8,
    car_char: u8,
    mod_ksl_tl: u8,
    car_ksl_tl: u8,
    mod_ad: u8,
    car_ad: u8,
    mod_sr: u8,
    car_sr: u8,
    mod_ws: u8,
    car_ws: u8,
    feedback_conn: u8,
}

impl SbiPatch {
    const DEFAULT: SbiPatch = SbiPatch {
        mod_char: 0x01,
        car_char: 0x01,
        mod_ksl_tl: 0x10,
        car_ksl_tl: 0x00,
        mod_ad: 0xF2,
        car_ad: 0xF2,
        mod_sr: 0x74,
        car_sr: 0x75,
        mod_ws: 0x00,
        car_ws: 0x00,
        feedback_conn: 0x00,
    };

    const fn from_record(record: &[u8]) -> SbiPatch {
        SbiPatch {
            mod_char: record[0],
            car_char: record[1],
            mod_ksl_tl: record[2],
            car_ksl_tl: record[3],
            mod_ad: record[4],
            car_ad: record[5],
            mod_sr: record[6],
            car_sr: record[7],
            mod_ws: record[8],
            car_ws: record[9],
            feedback_conn: record[10],
        }
    }

    const fn is_additive(&self) -> bool {
        self.feedback_conn & 1 != 0
    }
}

#[derive(Clone, Copy)]
struct MidiChannel {
    patch: u8,
    volume: u8,
    /// Pitch bend centered at 0 (`-8192..=8191`, ±1 semitone in SBFMDRV).
    pitch_bend: i16,
    /// Transpose in 1/128ths of a semitone (`CC 0x68` / `0x69`).
    transpose: i16,
}

#[derive(Clone, Copy)]
struct OplVoice {
    active: bool,
    midi_channel: u8,
    note: u8,
    velocity: u8,
    patch: u8,
    age: u64,
    high_byte: u8,
}

impl OplVoice {
    const IDLE: OplVoice = OplVoice {
        active: false,
        midi_channel: 0,
        note: 0,
        velocity: 0,
        patch: 0xFF,
        age: 0,
        high_byte: 0,
    };
}

/// Converts a MIDI note (`0..=127`), 14-bit pitch bend (`-8192..=8191`), and 1/128-semitone
/// transpose into an OPL `(block, f_number)` pair using pure integer math.
fn midi_pitch_to_opl(note: u8, pitch_bend: i16, transpose: i16) -> (u8, u16) {
    let cents_128 = ((i32::from(note) << 7) + (i32::from(pitch_bend) >> 6) + i32::from(transpose))
        .clamp(0, 127 << 7);
    let semitones = cents_128 >> 7;
    let frac_128 = (cents_128 & 127) as u32;
    let octave = semitones / 12;
    let degree = (semitones % 12) as usize;
    let low = F_NUM_BLOCK4_X256[degree];
    let high = F_NUM_BLOCK4_X256[degree + 1];
    let f_scaled = low + ((high - low) * frac_128) / 128;

    if octave <= 1 {
        let shifted = f_scaled >> (1 - octave);
        (0, ((shifted + 128) >> 8).min(1023) as u16)
    } else if octave <= 8 {
        let block = (octave - 1) as u8;
        (block, ((f_scaled + 128) >> 8).min(1023) as u16)
    } else {
        let shifted = f_scaled << (octave - 8);
        (7, ((shifted + 128) >> 8).min(1023) as u16)
    }
}

/// Scales an operator's `KSL | TL` byte by MIDI `velocity` (`0..=127`) and `volume` (`0..=127`).
fn scale_total_level(ksl_tl: u8, velocity: u8, volume: u8) -> u8 {
    let ksl = ksl_tl & 0xC0;
    let base_tl = u32::from(ksl_tl & 0x3F);
    let gain = (u32::from(velocity) * u32::from(volume)) / 127;
    if gain == 0 {
        return ksl | 0x3F;
    }
    if gain >= 127 {
        return ksl_tl;
    }
    // Each octave below 128 adds 8 steps (6 dB) of attenuation.
    let lz = (gain << 25).leading_zeros();
    let shifted = (gain << lz) & 0x7F; // top mantissa bits below the leading 1
    let frac = ((127 - shifted) * 8) >> 7;
    let extra = lz * 8 + frac;
    ksl | (base_tl + extra).min(63) as u8
}

/// A Creative Music Format song.
#[derive(Clone)]
pub(super) struct Cmf {
    data: Vec<u8>,
    music_offset: usize,
    at: usize,
    sample_rate: u32,
    tick_rate: u32,
    frac: u32,
    patches: Vec<SbiPatch>,
    midi: [MidiChannel; MIDI_CHANNELS],
    voices: [OplVoice; OPL_MELODY_CHANNELS],
    voice_clock: u64,
    running_status: u8,
    pending_event: bool,
    rhythm_mode: bool,
    depth_bits: u8,
    rhythm_keys: u8,
}

impl Cmf {
    pub(super) fn matches(data: &[u8]) -> bool {
        if data.len() < MIN_HEADER_V1_0 || !data.starts_with(b"CTMF") {
            return false;
        }
        let minor = data[4];
        let major = data[5];
        let min_len = if minor == 0 {
            MIN_HEADER_V1_0
        } else {
            MIN_HEADER_V1_1
        };
        if major != 1 || data.len() < min_len {
            return false;
        }
        let inst_offset = usize::from(read_u16_le(data, 6));
        let music_offset = usize::from(read_u16_le(data, 8));
        inst_offset <= data.len() && music_offset <= data.len()
    }

    pub(super) fn new(data: Vec<u8>, sample_rate: u32, chip: &mut Opal) -> Cmf {
        let minor = data[4];
        let inst_offset = usize::from(read_u16_le(&data, 6));
        let music_offset = usize::from(read_u16_le(&data, 8));
        let raw_tick_rate = u32::from(read_u16_le(&data, 12));
        let tick_rate = if raw_tick_rate == 0 {
            DEFAULT_TICK_RATE
        } else {
            raw_tick_rate
        };
        let raw_count = if minor == 0 {
            usize::from(data[36])
        } else {
            usize::from(read_u16_le(&data, 36))
        };
        let available = (data.len().saturating_sub(inst_offset)) / SBI_RECORD_LEN;
        let count = raw_count.min(available).min(MAX_PATCHES);
        let mut patches = Vec::with_capacity(count);
        for i in 0..count {
            let start = inst_offset + i * SBI_RECORD_LEN;
            patches.push(SbiPatch::from_record(&data[start..start + SBI_RECORD_LEN]));
        }

        let cmf = Cmf {
            data,
            music_offset,
            at: music_offset,
            sample_rate,
            tick_rate,
            frac: 0,
            patches,
            midi: core::array::from_fn(|ch| MidiChannel {
                patch: ch as u8,
                volume: 127,
                pitch_bend: 0,
                transpose: 0,
            }),
            voices: [OplVoice::IDLE; OPL_MELODY_CHANNELS],
            voice_clock: 0,
            running_status: 0,
            pending_event: false,
            rhythm_mode: false,
            depth_bits: 0xC0,
            rhythm_keys: 0,
        };
        cmf.init_chip(chip);
        cmf
    }

    fn init_chip(&self, chip: &mut Opal) {
        chip.write_buffered(0x01, 0x20);
        chip.write_buffered(0xBD, self.depth_bits);
        chip.flush();
    }

    pub(super) fn set_sample_rate(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate;
    }

    pub(super) fn rewind(&mut self, chip: &mut Opal) {
        self.at = self.music_offset;
        self.frac = 0;
        self.midi = core::array::from_fn(|ch| MidiChannel {
            patch: ch as u8,
            volume: 127,
            pitch_bend: 0,
            transpose: 0,
        });
        self.voices = [OplVoice::IDLE; OPL_MELODY_CHANNELS];
        self.voice_clock = 0;
        self.running_status = 0;
        self.pending_event = false;
        self.rhythm_mode = false;
        self.depth_bits = 0xC0;
        self.rhythm_keys = 0;
        self.init_chip(chip);
    }

    fn patch(&self, index: u8) -> SbiPatch {
        self.patches
            .get(usize::from(index))
            .copied()
            .or_else(|| self.patches.first().copied())
            .unwrap_or(SbiPatch::DEFAULT)
    }

    fn read_byte(&mut self) -> Option<u8> {
        let byte = *self.data.get(self.at)?;
        self.at += 1;
        Some(byte)
    }

    fn read_vlq(&mut self) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..4 {
            let byte = self.read_byte()?;
            value = (value << 7) | u32::from(byte & 0x7F);
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        Some(value)
    }

    fn write_bd(&self, chip: &mut Opal) {
        let rhythm_flag = if self.rhythm_mode { 0x20 } else { 0 };
        let keys = if self.rhythm_mode {
            self.rhythm_keys & 0x1F
        } else {
            0
        };
        chip.write_buffered(0xBD, self.depth_bits | rhythm_flag | keys);
    }

    fn melody_limit(&self) -> usize {
        if self.rhythm_mode {
            OPL_RHYTHM_MELODY_CHANNELS
        } else {
            OPL_MELODY_CHANNELS
        }
    }

    fn allocate_voice(&self, midi_channel: u8, note: u8) -> usize {
        let limit = self.melody_limit();
        // Retrigger existing voice on the same MIDI channel & note if active.
        if let Some(ch) = (0..limit).find(|&ch| {
            self.voices[ch].active
                && self.voices[ch].midi_channel == midi_channel
                && self.voices[ch].note == note
        }) {
            return ch;
        }
        // Prefer the oldest inactive channel, otherwise steal the oldest active channel.
        if let Some(ch) = (0..limit)
            .filter(|&ch| !self.voices[ch].active)
            .min_by_key(|&ch| self.voices[ch].age)
        {
            return ch;
        }
        (0..limit)
            .min_by_key(|&ch| self.voices[ch].age)
            .unwrap_or(0)
    }

    fn apply_melody_patch(
        &mut self,
        chip: &mut Opal,
        opl_ch: usize,
        patch_idx: u8,
        velocity: u8,
        volume: u8,
    ) {
        let patch = self.patch(patch_idx);
        let mod_off = OPERATOR_BASE[opl_ch];
        let car_off = mod_off + 3;
        if self.voices[opl_ch].patch != patch_idx {
            self.voices[opl_ch].patch = patch_idx;
            chip.write_buffered(0x20 + mod_off, patch.mod_char);
            chip.write_buffered(0x20 + car_off, patch.car_char);
            chip.write_buffered(0x60 + mod_off, patch.mod_ad);
            chip.write_buffered(0x60 + car_off, patch.car_ad);
            chip.write_buffered(0x80 + mod_off, patch.mod_sr);
            chip.write_buffered(0x80 + car_off, patch.car_sr);
            chip.write_buffered(0xE0 + mod_off, patch.mod_ws);
            chip.write_buffered(0xE0 + car_off, patch.car_ws);
            chip.write_buffered(0xC0 + opl_ch as u16, patch.feedback_conn);
        }
        let mod_tl = if patch.is_additive() {
            scale_total_level(patch.mod_ksl_tl, velocity, volume)
        } else {
            patch.mod_ksl_tl
        };
        let car_tl = scale_total_level(patch.car_ksl_tl, velocity, volume);
        chip.write_buffered(0x40 + mod_off, mod_tl);
        chip.write_buffered(0x40 + car_off, car_tl);
    }

    fn note_on_percussion(&mut self, chip: &mut Opal, midi_ch: usize, note: u8, velocity: u8) {
        let patch = self.patch(self.midi[midi_ch].patch);
        let volume = self.midi[midi_ch].volume;
        let (block, f_num) = midi_pitch_to_opl(
            note,
            self.midi[midi_ch].pitch_bend,
            self.midi[midi_ch].transpose,
        );
        let high = (block << 2) | ((f_num >> 8) as u8 & 3);

        // MIDI channels 11..=15 (0-based) map to Bass Drum, Snare, Tom-Tom, Top Cymbal, Hi-Hat.
        let (key_bit, freq_ch) = match midi_ch {
            11 => {
                // Bass Drum: OPL channel 6 (modulator 0x10, carrier 0x13).
                self.apply_melody_patch(chip, 6, self.midi[midi_ch].patch, velocity, volume);
                (0x10u8, 6u16)
            }
            12 => {
                // Snare Drum: OPL channel 7 carrier (register offset 0x14), from SBI modulator.
                self.write_single_percussion_op(chip, 0x14, &patch, velocity, volume);
                (0x08, 7)
            }
            13 => {
                // Tom-Tom: OPL channel 8 modulator (register offset 0x12), from SBI modulator.
                self.write_single_percussion_op(chip, 0x12, &patch, velocity, volume);
                (0x04, 8)
            }
            14 => {
                // Top Cymbal: OPL channel 8 carrier (register offset 0x15), from SBI modulator.
                self.write_single_percussion_op(chip, 0x15, &patch, velocity, volume);
                (0x02, 8)
            }
            _ => {
                // Hi-Hat: OPL channel 7 modulator (register offset 0x11), from SBI modulator.
                self.write_single_percussion_op(chip, 0x11, &patch, velocity, volume);
                (0x01, 7)
            }
        };
        // Key off then re-key on the rhythm bit so the percussive envelope restarts.
        self.rhythm_keys &= !key_bit;
        self.write_bd(chip);
        chip.write_buffered(0xA0 + freq_ch, f_num as u8);
        chip.write_buffered(0xB0 + freq_ch, high);
        self.rhythm_keys |= key_bit;
        self.write_bd(chip);
    }

    #[allow(clippy::unused_self)]
    fn write_single_percussion_op(
        &self,
        chip: &mut Opal,
        reg_off: u16,
        patch: &SbiPatch,
        velocity: u8,
        volume: u8,
    ) {
        chip.write_buffered(0x20 + reg_off, patch.mod_char);
        chip.write_buffered(
            0x40 + reg_off,
            scale_total_level(patch.mod_ksl_tl, velocity, volume),
        );
        chip.write_buffered(0x60 + reg_off, patch.mod_ad);
        chip.write_buffered(0x80 + reg_off, patch.mod_sr);
        chip.write_buffered(0xE0 + reg_off, patch.mod_ws);
    }

    fn note_on(&mut self, chip: &mut Opal, midi_ch: usize, note: u8, velocity: u8) {
        if self.rhythm_mode && midi_ch >= 11 {
            self.note_on_percussion(chip, midi_ch, note, velocity);
            return;
        }
        let opl_ch = self.allocate_voice(midi_ch as u8, note);
        // Key off previous note on this OPL channel first so the envelope re-attacks.
        chip.write_buffered(0xB0 + opl_ch as u16, self.voices[opl_ch].high_byte);
        let patch_idx = self.midi[midi_ch].patch;
        let volume = self.midi[midi_ch].volume;
        self.apply_melody_patch(chip, opl_ch, patch_idx, velocity, volume);

        let (block, f_num) = midi_pitch_to_opl(
            note,
            self.midi[midi_ch].pitch_bend,
            self.midi[midi_ch].transpose,
        );
        let high = (block << 2) | ((f_num >> 8) as u8 & 3);
        chip.write_buffered(0xA0 + opl_ch as u16, f_num as u8);
        chip.write_buffered(0xB0 + opl_ch as u16, high | 0x20);

        self.voice_clock += 1;
        self.voices[opl_ch] = OplVoice {
            active: true,
            midi_channel: midi_ch as u8,
            note,
            velocity,
            patch: patch_idx,
            age: self.voice_clock,
            high_byte: high,
        };
    }

    fn note_off(&mut self, chip: &mut Opal, midi_ch: usize, note: u8) {
        if self.rhythm_mode && midi_ch >= 11 {
            let key_bit = match midi_ch {
                11 => 0x10,
                12 => 0x08,
                13 => 0x04,
                14 => 0x02,
                _ => 0x01,
            };
            self.rhythm_keys &= !key_bit;
            self.write_bd(chip);
            return;
        }
        let limit = self.melody_limit();
        for (opl_ch, voice) in self.voices[..limit].iter_mut().enumerate() {
            if voice.active && voice.midi_channel == midi_ch as u8 && voice.note == note {
                voice.active = false;
                self.voice_clock += 1;
                voice.age = self.voice_clock;
                chip.write_buffered(0xB0 + opl_ch as u16, voice.high_byte);
            }
        }
    }

    fn refresh_channel_pitch(&mut self, chip: &mut Opal, midi_ch: usize) {
        let limit = self.melody_limit();
        let bend = self.midi[midi_ch].pitch_bend;
        let transpose = self.midi[midi_ch].transpose;
        for (opl_ch, voice) in self.voices[..limit].iter_mut().enumerate() {
            if voice.active && voice.midi_channel == midi_ch as u8 {
                let (block, f_num) = midi_pitch_to_opl(voice.note, bend, transpose);
                let high = (block << 2) | ((f_num >> 8) as u8 & 3);
                voice.high_byte = high;
                chip.write_buffered(0xA0 + opl_ch as u16, f_num as u8);
                chip.write_buffered(0xB0 + opl_ch as u16, high | 0x20);
            }
        }
    }

    fn refresh_channel_volume(&mut self, chip: &mut Opal, midi_ch: usize) {
        let limit = self.melody_limit();
        let volume = self.midi[midi_ch].volume;
        for opl_ch in 0..limit {
            if self.voices[opl_ch].active && self.voices[opl_ch].midi_channel == midi_ch as u8 {
                let patch_idx = self.voices[opl_ch].patch;
                let velocity = self.voices[opl_ch].velocity;
                self.apply_melody_patch(chip, opl_ch, patch_idx, velocity, volume);
            }
        }
    }

    fn control_change(&mut self, chip: &mut Opal, midi_ch: usize, controller: u8, value: u8) {
        match controller {
            0x07 => {
                self.midi[midi_ch].volume = value & 0x7F;
                self.refresh_channel_volume(chip, midi_ch);
            }
            0x63 => {
                self.depth_bits = if value != 0 { 0xC0 } else { 0x00 };
                self.write_bd(chip);
            }
            0x67 => {
                let enabled = value != 0;
                if enabled != self.rhythm_mode {
                    if enabled {
                        // Release melody channels 6..9 before repurposing them for percussion.
                        for (opl_ch, voice) in self
                            .voices
                            .iter_mut()
                            .enumerate()
                            .skip(OPL_RHYTHM_MELODY_CHANNELS)
                        {
                            *voice = OplVoice::IDLE;
                            chip.write_buffered(0xB0 + opl_ch as u16, 0);
                        }
                    } else {
                        self.rhythm_keys = 0;
                    }
                    self.rhythm_mode = enabled;
                    self.write_bd(chip);
                }
            }
            0x68 => {
                self.midi[midi_ch].transpose = i16::from(value & 0x7F);
                self.refresh_channel_pitch(chip, midi_ch);
            }
            0x69 => {
                self.midi[midi_ch].transpose = -i16::from(value & 0x7F);
                self.refresh_channel_pitch(chip, midi_ch);
            }
            0x78 | 0x7B => {
                let limit = self.melody_limit();
                for (opl_ch, voice) in self.voices[..limit].iter_mut().enumerate() {
                    if voice.active && voice.midi_channel == midi_ch as u8 {
                        voice.active = false;
                        chip.write_buffered(0xB0 + opl_ch as u16, voice.high_byte);
                    }
                }
            }
            // 0x66 (song marker) and unmapped MIDI controllers are ignored.
            _ => {}
        }
    }

    /// Reads and executes one MIDI event at `self.at`; returns `false` if the track has ended.
    fn execute_event(&mut self, chip: &mut Opal) -> bool {
        let Some(first) = self.read_byte() else {
            return false;
        };
        if first == 0xFF {
            let Some(meta_type) = self.read_byte() else {
                return false;
            };
            let Some(len) = self.read_vlq() else {
                return false;
            };
            self.at = self.at.saturating_add(len as usize).min(self.data.len());
            return meta_type != 0x2F;
        }
        if first == 0xF0 || first == 0xF7 {
            self.running_status = 0;
            let Some(len) = self.read_vlq() else {
                return false;
            };
            self.at = self.at.saturating_add(len as usize).min(self.data.len());
            return true;
        }
        if first >= 0xF8 {
            // Real-time single-byte system message.
            return true;
        }
        if first >= 0xF1 {
            self.running_status = 0;
            let skip = match first {
                0xF2 => 2,
                0xF1 | 0xF3 => 1,
                _ => 0,
            };
            self.at = self.at.saturating_add(skip).min(self.data.len());
            return true;
        }

        let (status, data1) = if first & 0x80 != 0 {
            self.running_status = first;
            let Some(d1) = self.read_byte() else {
                return false;
            };
            (first, d1)
        } else {
            if self.running_status < 0x80 {
                return false;
            }
            (self.running_status, first)
        };

        let midi_ch = usize::from(status & 0x0F);
        match status & 0xF0 {
            0x80 => {
                let _ = self.read_byte();
                self.note_off(chip, midi_ch, data1 & 0x7F);
            }
            0x90 => {
                let Some(velocity) = self.read_byte() else {
                    return false;
                };
                let vel = velocity & 0x7F;
                if vel == 0 {
                    self.note_off(chip, midi_ch, data1 & 0x7F);
                } else {
                    self.note_on(chip, midi_ch, data1 & 0x7F, vel);
                }
            }
            0xA0 => {
                let _ = self.read_byte();
            }
            0xB0 => {
                let Some(value) = self.read_byte() else {
                    return false;
                };
                self.control_change(chip, midi_ch, data1 & 0x7F, value & 0x7F);
            }
            0xC0 => {
                self.midi[midi_ch].patch = data1;
            }
            0xD0 => {}
            0xE0 => {
                let Some(msb) = self.read_byte() else {
                    return false;
                };
                let raw = (i16::from(msb & 0x7F) << 7) | i16::from(data1 & 0x7F);
                self.midi[midi_ch].pitch_bend = raw - 8192;
                self.refresh_channel_pitch(chip, midi_ch);
            }
            _ => return false,
        }
        true
    }

    pub(super) fn step(&mut self, chip: &mut Opal) -> Step {
        loop {
            if self.at >= self.data.len() {
                return Step::END;
            }
            if !self.pending_event {
                let Some(delta) = self.read_vlq() else {
                    return Step::END;
                };
                if delta > 0 {
                    self.pending_event = true;
                    let total =
                        u64::from(delta) * u64::from(self.sample_rate) + u64::from(self.frac);
                    self.frac = (total % u64::from(self.tick_rate)) as u32;
                    let frames = total / u64::from(self.tick_rate);
                    if frames > 0 {
                        return Step::after(frames);
                    }
                }
            }
            self.pending_event = false;
            if !self.execute_event(chip) {
                return Step::END;
            }
        }
    }
}
