//! Reality AdLib Tracker modules (`.rad`, signature `"RAD by REALiTY!!"`), versions 1.0
//! (`0x10`, including RAD 1.1) and 2.1 (`0x21`, RAD v2).
//!
//! Supports PAL 50 Hz, 18.2 Hz DOS slow-timer, and RAD v2.1 custom BPM tick rates; up to 31
//! OPL2 instruments in v1.0 and up to 127 two- and four-operator OPL3 instruments in v2.1
//! across bank 0 (`0x000`) and bank 1 (`0x100`); order-list jump/loop markers (`0x80 | dest`);
//! sparse pattern tables; and tracker effects (`0x1`, `0x2`, `0x3`, `0x5`, `0xA`, `0xC`,
//! `0xD`, `0xF`).

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use super::{Step, read_u16_le};
use crate::{Opal, clamp_sample_rate};

const MAGIC: &[u8; 16] = b"RAD by REALiTY!!";
const MIN_HEADER_LEN: usize = 19;
const VERSION_1_0: u8 = 0x10;
const VERSION_2_1: u8 = 0x21;

const CHANNELS: usize = 9;
const PAIRABLE_CHANNELS: usize = 6;
const ROWS: usize = 64;
const MAX_INST_V1: usize = 31;
const MAX_INST_V2: usize = 127;
const MAX_ORDERS: usize = 128;
const PATTERNS_V1: usize = 32;
const MAX_PATTERNS_V2: usize = 100;

const FLAG_SPEED_MASK: u8 = 0x1F;
const FLAG_BPM_PRESENT: u8 = 0x20;
const FLAG_SLOW_TIMER: u8 = 0x40;
const FLAG_HAS_DESCRIPTION: u8 = 0x80;

const DEFAULT_SPEED: u32 = 6;
const DEFAULT_BPM: u16 = 125;
const KEY_OFF_NOTE: u8 = 15;
const ORDER_JUMP_BIT: u8 = 0x80;
const PATTERN_END_V2: u8 = 0xFF;

/// AdLib / Reality 12-semitone F-numbers for `C#` (`1`) through `C` (`12`) within an octave.
const NOTE_F_NUMBER: [u16; 12] = [363, 385, 408, 432, 458, 485, 514, 544, 577, 611, 647, 686];
const MIN_OCTAVE_FNUM: i32 = 343;
const MAX_OCTAVE_FNUM: i32 = 686;
const OCTAVE_SPAN: i32 = MAX_OCTAVE_FNUM - MIN_OCTAVE_FNUM;

/// OPL3 channel register bases (`A0h`/`B0h`/`C0h` offsets) for RAD's 9 tracker channels:
/// channels `0..3` on bank 0 (`0x000..=0x002`), `3..6` on bank 1 (`0x100..=0x102`), and
/// `6..9` on bank 0 (`0x006..=0x008`).
const CHAN_REG_BASE: [u16; CHANNELS] = [
    0x000, 0x001, 0x002, 0x100, 0x101, 0x102, 0x006, 0x007, 0x008,
];

/// First modulator operator register offset for each of the 9 RAD channels; the first carrier
/// is at `+ 3`.
const MOD1_OFFSET: [u16; CHANNELS] = [
    0x000, 0x001, 0x002, 0x100, 0x101, 0x102, 0x010, 0x011, 0x012,
];

/// Second modulator operator register offset for the 6 four-operator-capable channels (`0..6`);
/// the second carrier is at `+ 3`.
const MOD2_OFFSET: [u16; PAIRABLE_CHANNELS] = [0x008, 0x009, 0x00A, 0x108, 0x109, 0x10A];

const OP_REG_GROUPS: [u16; 5] = [0x20, 0x40, 0x60, 0x80, 0xE0];

/// Register bytes for a single OPL operator (`20h`, `40h`, `60h`, `80h`, `E0h`).
#[derive(Clone, Copy, Default)]
struct OperatorRegs {
    avekm: u8,
    ksl_tl: u8,
    ar_dr: u8,
    sl_rr: u8,
    waveform: u8,
}

impl OperatorRegs {
    const fn from_slice(bytes: &[u8]) -> OperatorRegs {
        OperatorRegs {
            avekm: bytes[0],
            ksl_tl: bytes[1],
            ar_dr: bytes[2],
            sl_rr: bytes[3],
            waveform: bytes[4] & 0x07,
        }
    }

    const fn reg_bytes(self, tl_override: Option<u8>) -> [u8; 5] {
        let ksl_tl = match tl_override {
            Some(tl) => (self.ksl_tl & 0xC0) | (tl & 0x3F),
            None => self.ksl_tl,
        };
        [self.avekm, ksl_tl, self.ar_dr, self.sl_rr, self.waveform]
    }
}

/// A parsed RAD v1.0 or v2.1 instrument patch.
#[derive(Clone, Copy)]
struct Instrument {
    /// `0` = 2-op FM, `1` = 2-op additive, `2..=5` = 4-op, `7` = MIDI (ignored on OPL).
    algorithm: u8,
    fb1: u8,
    fb2: u8,
    pan_bits: u8,
    detune: u8,
    volume: u8,
    /// Operators ordered `[mod1, car1, mod2, car2]`.
    ops: [OperatorRegs; 4],
}

impl Instrument {
    const fn is_midi(&self) -> bool {
        self.algorithm == 7
    }

    const fn is_four_op(&self, ch: usize) -> bool {
        ch < PAIRABLE_CHANNELS && self.algorithm >= 2 && self.algorithm <= 5
    }

    /// Returns `(con1, con2, carrier_mask)` for `ch` (`0..9`).
    const fn routing(&self, ch: usize) -> (u8, u8, u8) {
        if self.is_four_op(ch) {
            match self.algorithm {
                2 => (0, 0, 0b1000),
                3 => (0, 1, 0b1010),
                4 => (1, 0, 0b1001),
                _ => (1, 1, 0b1101),
            }
        } else {
            let con1 = match self.algorithm {
                1 | 3 | 5 => 1,
                _ => 0,
            };
            let mask = if con1 != 0 { 0b0011 } else { 0b0010 };
            (con1, 0, mask)
        }
    }
}

/// One decoded pattern cell (64 rows × 9 channels per pattern).
#[derive(Clone, Copy, Default)]
struct Cell {
    /// `0` = none, `1..=12` = `C#..C`, `15` = key-off.
    note: u8,
    octave: u8,
    /// `0` = none, `1..=127` = 1-based instrument index.
    instrument: u8,
    /// `0xFF` when no effect is present; otherwise `0..=31`.
    effect: u8,
    param: u8,
}

impl Cell {
    const EMPTY: Cell = Cell {
        note: 0,
        octave: 0,
        instrument: 0,
        effect: 0xFF,
        param: 0,
    };
}

type PatternGrid = [[Cell; CHANNELS]; ROWS];

/// Continuous per-tick effect active on a channel during the current row.
#[derive(Clone, Copy, Default)]
enum TickEffect {
    #[default]
    None,
    PortaUp(u8),
    PortaDown(u8),
    TonePorta,
    VolSlide(i8),
    TonePortaVolSlide(i8),
}

/// Playback state for one of the 9 tracker channels.
#[derive(Clone, Copy)]
struct Voice {
    instrument: u8,
    volume: u8,
    f_num: u16,
    block: u8,
    target_f_num: u16,
    target_block: u8,
    tone_speed: u8,
    key_on: bool,
    effect: TickEffect,
}

impl Voice {
    const IDLE: Voice = Voice {
        instrument: 0,
        volume: 63,
        f_num: 0,
        block: 0,
        target_f_num: 0,
        target_block: 0,
        tone_speed: 0,
        key_on: false,
        effect: TickEffect::None,
    };
}

struct ParsedTune {
    initial_speed: u32,
    tick_num: u64,
    tick_den: u64,
    instruments: Vec<Option<Instrument>>,
    orders: Vec<u8>,
    patterns: Vec<Option<Box<PatternGrid>>>,
}

/// A Reality AdLib Tracker module (RAD v1.0 or v2.1).
#[derive(Clone)]
pub(super) struct Rad {
    sample_rate: u32,
    initial_speed: u32,
    tick_num: u64,
    tick_den: u64,
    frac: u64,
    instruments: Vec<Option<Instrument>>,
    orders: Vec<u8>,
    patterns: Vec<Option<Box<PatternGrid>>>,
    voices: [Voice; CHANNELS],
    four_op_mask: u8,
    order_pos: u8,
    row: u8,
    break_row: Option<u8>,
    ticks_per_row: u32,
    ticks_remaining: u32,
    wrapped: bool,
    playable: bool,
}

impl Rad {
    /// Whether `data` is a structurally valid RAD v1.0 (`0x10`) or v2.1 (`0x21`) module.
    pub(super) fn matches(data: &[u8]) -> bool {
        parse_tune(data, false).is_some()
    }

    /// Builds a RAD player for `data` (which [`Rad::matches`]) and initializes `chip`.
    pub(super) fn new(data: &[u8], sample_rate: u32, chip: &mut Opal) -> Rad {
        let parsed = parse_tune(data, true).unwrap_or_else(|| ParsedTune {
            initial_speed: DEFAULT_SPEED,
            tick_num: 1,
            tick_den: 50,
            instruments: Vec::new(),
            orders: Vec::new(),
            patterns: Vec::new(),
        });
        let playable = has_playable_pattern(&parsed.orders);
        let rad = Rad {
            sample_rate: clamp_sample_rate(sample_rate),
            initial_speed: parsed.initial_speed,
            tick_num: parsed.tick_num,
            tick_den: parsed.tick_den,
            frac: 0,
            instruments: parsed.instruments,
            orders: parsed.orders,
            patterns: parsed.patterns,
            voices: [Voice::IDLE; CHANNELS],
            four_op_mask: 0,
            order_pos: 0,
            row: 0,
            break_row: None,
            ticks_per_row: parsed.initial_speed,
            ticks_remaining: 1,
            wrapped: false,
            playable,
        };
        Rad::init_chip(chip);
        rad
    }

    pub(super) const fn loops(&self) -> bool {
        self.playable
    }

    pub(super) fn set_sample_rate(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate;
    }

    pub(super) fn rewind(&mut self, chip: &mut Opal) {
        self.frac = 0;
        self.voices = [Voice::IDLE; CHANNELS];
        self.four_op_mask = 0;
        self.order_pos = 0;
        self.row = 0;
        self.break_row = None;
        self.ticks_per_row = self.initial_speed;
        self.ticks_remaining = 1;
        self.wrapped = false;
        Rad::init_chip(chip);
    }

    fn init_chip(chip: &mut Opal) {
        chip.write_buffered(0x105, 0x01);
        chip.write_buffered(0x104, 0x00);
        chip.write_buffered(0x01, 0x20);
        chip.write_buffered(0x08, 0x00);
        chip.write_buffered(0xBD, 0x00);
        chip.flush();
    }

    pub(super) fn step(&mut self, chip: &mut Opal) -> Step {
        if !self.playable {
            return Step::END;
        }
        if self.wrapped && self.ticks_remaining == 1 {
            self.wrapped = false;
            return Step::END;
        }
        self.update_tick(chip);

        let total =
            u128::from(self.sample_rate) * u128::from(self.tick_num) + u128::from(self.frac);
        let den = u128::from(self.tick_den);
        self.frac = (total % den) as u64;
        Step::after((total / den) as u64)
    }

    fn update_tick(&mut self, chip: &mut Opal) {
        self.ticks_remaining = self.ticks_remaining.saturating_sub(1);
        if self.ticks_remaining > 0 {
            for ch in 0..CHANNELS {
                self.step_channel_effect(chip, ch);
            }
            return;
        }

        let Some(pat_idx) = self.resolve_order() else {
            self.playable = false;
            return;
        };
        self.play_row(chip, pat_idx);
        self.ticks_remaining = self.ticks_per_row;

        if let Some(next_row) = self.break_row.take() {
            self.row = next_row;
            self.advance_order();
        } else {
            self.row += 1;
            if usize::from(self.row) >= ROWS {
                self.row = 0;
                self.advance_order();
            }
        }
    }

    fn resolve_order(&mut self) -> Option<u8> {
        if self.orders.is_empty() {
            return None;
        }
        for _ in 0..=self.orders.len() {
            if usize::from(self.order_pos) >= self.orders.len() {
                self.order_pos = 0;
                self.wrapped = true;
            }
            let entry = self.orders[usize::from(self.order_pos)];
            if entry & ORDER_JUMP_BIT == 0 {
                return Some(entry);
            }
            let target = entry & !ORDER_JUMP_BIT;
            if target <= self.order_pos || usize::from(target) >= self.orders.len() {
                self.wrapped = true;
            }
            self.order_pos = if usize::from(target) < self.orders.len() {
                target
            } else {
                0
            };
        }
        None
    }

    fn advance_order(&mut self) {
        self.order_pos = self.order_pos.wrapping_add(1);
        if usize::from(self.order_pos) >= self.orders.len() {
            self.order_pos = 0;
            self.wrapped = true;
        } else {
            let _ = self.resolve_order();
        }
    }

    fn instrument(&self, index: u8) -> Option<&Instrument> {
        if index == 0 {
            return None;
        }
        self.instruments
            .get(usize::from(index))
            .and_then(Option::as_ref)
    }

    fn load_instrument(&mut self, chip: &mut Opal, ch: usize, inst_idx: u8) {
        self.voices[ch].instrument = inst_idx;
        let Some(&inst) = self.instrument(inst_idx) else {
            return;
        };
        self.voices[ch].volume = inst.volume;
        if inst.is_midi() {
            return;
        }

        if ch < PAIRABLE_CHANNELS {
            let new_mask = if inst.is_four_op(ch) {
                self.four_op_mask | (1 << ch)
            } else {
                self.four_op_mask & !(1 << ch)
            };
            if new_mask != self.four_op_mask {
                self.four_op_mask = new_mask;
                chip.write_buffered(0x104, self.four_op_mask);
            }
        }

        let (con1, con2, carrier_mask) = inst.routing(ch);
        let reg_base = CHAN_REG_BASE[ch];
        chip.write_buffered(0xC0 + reg_base, inst.pan_bits | (inst.fb1 << 1) | con1);
        if inst.is_four_op(ch) {
            chip.write_buffered(0xC0 + reg_base + 3, inst.pan_bits | (inst.fb2 << 1) | con2);
        }

        let vol = self.voices[ch].volume;
        write_op_regs(
            chip,
            MOD1_OFFSET[ch],
            inst.ops[0],
            carrier_mask & 1 != 0,
            vol,
        );
        write_op_regs(
            chip,
            MOD1_OFFSET[ch] + 3,
            inst.ops[1],
            carrier_mask & 2 != 0,
            vol,
        );
        if inst.is_four_op(ch) {
            write_op_regs(
                chip,
                MOD2_OFFSET[ch],
                inst.ops[2],
                carrier_mask & 4 != 0,
                vol,
            );
            write_op_regs(
                chip,
                MOD2_OFFSET[ch] + 3,
                inst.ops[3],
                carrier_mask & 8 != 0,
                vol,
            );
        }
    }

    fn apply_volume(&self, chip: &mut Opal, ch: usize) {
        let Some(&inst) = self.instrument(self.voices[ch].instrument) else {
            return;
        };
        if inst.is_midi() {
            return;
        }
        let (_, _, carrier_mask) = inst.routing(ch);
        let vol = self.voices[ch].volume;
        if carrier_mask & 1 != 0 {
            chip.write_buffered(
                0x40 + MOD1_OFFSET[ch],
                scaled_ksl_tl(inst.ops[0].ksl_tl, vol),
            );
        }
        if carrier_mask & 2 != 0 {
            chip.write_buffered(
                0x40 + MOD1_OFFSET[ch] + 3,
                scaled_ksl_tl(inst.ops[1].ksl_tl, vol),
            );
        }
        if inst.is_four_op(ch) {
            if carrier_mask & 4 != 0 {
                chip.write_buffered(
                    0x40 + MOD2_OFFSET[ch],
                    scaled_ksl_tl(inst.ops[2].ksl_tl, vol),
                );
            }
            if carrier_mask & 8 != 0 {
                chip.write_buffered(
                    0x40 + MOD2_OFFSET[ch] + 3,
                    scaled_ksl_tl(inst.ops[3].ksl_tl, vol),
                );
            }
        }
    }

    fn write_voice_pitch(&self, chip: &mut Opal, ch: usize) {
        let detune = self
            .instrument(self.voices[ch].instrument)
            .map_or(0, |inst| u16::from(inst.detune));
        let voice = &self.voices[ch];
        let f_num = (voice.f_num + detune).min(0x3FF);
        let high = ((voice.block & 7) << 2)
            | ((f_num >> 8) as u8 & 3)
            | if voice.key_on { 0x20 } else { 0 };
        let reg_base = CHAN_REG_BASE[ch];
        chip.write_buffered(0xA0 + reg_base, f_num as u8);
        chip.write_buffered(0xB0 + reg_base, high);
    }

    fn play_row(&mut self, chip: &mut Opal, pat_idx: u8) {
        let row_idx = usize::from(self.row);
        for ch in 0..CHANNELS {
            self.voices[ch].effect = TickEffect::None;
            let cell = self
                .patterns
                .get(usize::from(pat_idx))
                .and_then(Option::as_ref)
                .map_or(Cell::EMPTY, |grid| grid[row_idx][ch]);

            if cell.instrument != 0 {
                self.load_instrument(chip, ch, cell.instrument);
            }

            let is_tone_porta = cell.effect == 0x03 || cell.effect == 0x05;
            if cell.note == KEY_OFF_NOTE {
                self.voices[ch].key_on = false;
                self.write_voice_pitch(chip, ch);
            } else if (1..=12).contains(&cell.note) {
                let f_num = NOTE_F_NUMBER[usize::from(cell.note - 1)];
                let block = cell.octave & 7;
                if is_tone_porta && self.voices[ch].key_on {
                    self.voices[ch].target_f_num = f_num;
                    self.voices[ch].target_block = block;
                } else {
                    if self.voices[ch].instrument == 0 && self.instrument(1).is_some() {
                        self.load_instrument(chip, ch, 1);
                    }
                    // Key off first so the OPL envelope cleanly restarts on retrigger.
                    if self.voices[ch].key_on {
                        self.voices[ch].key_on = false;
                        self.write_voice_pitch(chip, ch);
                    }
                    self.voices[ch].f_num = f_num;
                    self.voices[ch].block = block;
                    self.voices[ch].target_f_num = f_num;
                    self.voices[ch].target_block = block;
                    self.voices[ch].key_on = true;
                    self.write_voice_pitch(chip, ch);
                }
            }

            if cell.effect != 0xFF {
                self.latch_effect(chip, ch, cell.effect, cell.param);
            }
        }
    }

    fn latch_effect(&mut self, chip: &mut Opal, ch: usize, effect: u8, param: u8) {
        match effect {
            0x01 => self.voices[ch].effect = TickEffect::PortaUp(param),
            0x02 => self.voices[ch].effect = TickEffect::PortaDown(param),
            0x03 => {
                if param != 0 {
                    self.voices[ch].tone_speed = param;
                }
                self.voices[ch].effect = TickEffect::TonePorta;
            }
            0x05 => {
                self.voices[ch].effect = TickEffect::TonePortaVolSlide(decode_vol_slide(param));
            }
            0x0A => {
                self.voices[ch].effect = TickEffect::VolSlide(decode_vol_slide(param));
            }
            0x0C => {
                self.voices[ch].volume = param.min(63);
                self.apply_volume(chip, ch);
            }
            0x0D => {
                self.break_row = Some(if usize::from(param) < ROWS { param } else { 0 });
            }
            0x0F if param > 0 => {
                self.ticks_per_row = u32::from(param);
            }
            _ => {}
        }
    }

    fn step_channel_effect(&mut self, chip: &mut Opal, ch: usize) {
        match self.voices[ch].effect {
            TickEffect::None => {}
            TickEffect::PortaUp(step) => {
                slide_pitch_up(&mut self.voices[ch], i32::from(step));
                self.write_voice_pitch(chip, ch);
            }
            TickEffect::PortaDown(step) => {
                slide_pitch_down(&mut self.voices[ch], i32::from(step));
                self.write_voice_pitch(chip, ch);
            }
            TickEffect::TonePorta => {
                step_tone_portamento(&mut self.voices[ch]);
                self.write_voice_pitch(chip, ch);
            }
            TickEffect::VolSlide(delta) => {
                step_volume(&mut self.voices[ch], delta);
                self.apply_volume(chip, ch);
            }
            TickEffect::TonePortaVolSlide(delta) => {
                step_tone_portamento(&mut self.voices[ch]);
                self.write_voice_pitch(chip, ch);
                step_volume(&mut self.voices[ch], delta);
                self.apply_volume(chip, ch);
            }
        }
    }
}

/// Decodes RAD's `00..99` volume-slide parameter: `1..=49` slides down by `param`, and
/// `51..=99` (or `> 50`) slides up by `param - 50`.
const fn decode_vol_slide(param: u8) -> i8 {
    if param > 50 {
        let up = param - 50;
        (if up > 63 { 63 } else { up }) as i8
    } else if param > 0 && param < 50 {
        -(param as i8)
    } else {
        0
    }
}

fn step_volume(voice: &mut Voice, delta: i8) {
    voice.volume = (i16::from(voice.volume) + i16::from(delta)).clamp(0, 63) as u8;
}

fn slide_pitch_up(voice: &mut Voice, step: i32) {
    let mut f_num = i32::from(voice.f_num) + step;
    let mut block = voice.block;
    while f_num > MAX_OCTAVE_FNUM && block < 7 {
        f_num -= OCTAVE_SPAN;
        block += 1;
    }
    voice.f_num = f_num.clamp(0, 0x3FF) as u16;
    voice.block = block;
}

fn slide_pitch_down(voice: &mut Voice, step: i32) {
    let mut f_num = i32::from(voice.f_num) - step;
    let mut block = voice.block;
    while f_num < MIN_OCTAVE_FNUM && block > 0 {
        f_num += OCTAVE_SPAN;
        block -= 1;
    }
    voice.f_num = f_num.clamp(0, 0x3FF) as u16;
    voice.block = block;
}

fn step_tone_portamento(voice: &mut Voice) {
    let speed = i32::from(voice.tone_speed);
    if speed == 0 {
        return;
    }
    let current = (voice.block, voice.f_num);
    let target = (voice.target_block, voice.target_f_num);
    if current < target {
        slide_pitch_up(voice, speed);
        if (voice.block, voice.f_num) > target {
            voice.block = target.0;
            voice.f_num = target.1;
        }
    } else if current > target {
        slide_pitch_down(voice, speed);
        if (voice.block, voice.f_num) < target {
            voice.block = target.0;
            voice.f_num = target.1;
        }
    }
}

fn scaled_ksl_tl(base_ksl_tl: u8, volume: u8) -> u8 {
    let base_tl = u16::from(base_ksl_tl & 0x3F);
    let extra = u16::from(63u8.saturating_sub(volume.min(63)));
    (base_ksl_tl & 0xC0) | (base_tl + extra).min(63) as u8
}

fn write_op_regs(chip: &mut Opal, offset: u16, op: OperatorRegs, is_carrier: bool, volume: u8) {
    let tl_override = is_carrier.then(|| scaled_ksl_tl(op.ksl_tl, volume) & 0x3F);
    for (group, val) in OP_REG_GROUPS.into_iter().zip(op.reg_bytes(tl_override)) {
        chip.write_buffered(group + offset, val);
    }
}

fn has_playable_pattern(orders: &[u8]) -> bool {
    orders.iter().any(|&entry| entry & ORDER_JUMP_BIT == 0)
}

/// Validates and (when `decode_bodies` is `true`) decodes a RAD v1.0 or v2.1 byte slice.
fn parse_tune(data: &[u8], decode_bodies: bool) -> Option<ParsedTune> {
    if data.len() < MIN_HEADER_LEN || &data[..16] != MAGIC {
        return None;
    }
    let version = data[16];
    if version != VERSION_1_0 && version != VERSION_2_1 {
        return None;
    }
    let flags = data[17];
    let raw_speed = u32::from(flags & FLAG_SPEED_MASK);
    let initial_speed = if raw_speed == 0 {
        DEFAULT_SPEED
    } else {
        raw_speed
    };

    let mut at = 18;
    let mut bpm = DEFAULT_BPM;
    if version == VERSION_2_1 && flags & FLAG_BPM_PRESENT != 0 {
        if at + 2 > data.len() {
            return None;
        }
        let raw_bpm = read_u16_le(data, at);
        if raw_bpm > 0 {
            bpm = raw_bpm;
        }
        at += 2;
    }

    let (tick_num, tick_den) = if flags & FLAG_SLOW_TIMER != 0 {
        // 18.2 Hz DOS timer (91 / 5 Hz).
        (5u64, 91u64)
    } else if version == VERSION_2_1 && flags & FLAG_BPM_PRESENT != 0 {
        // Custom BPM timer (`2 * bpm / 5` Hz; 125 BPM == 50 Hz).
        (5u64, 2 * u64::from(bpm))
    } else {
        // Standard 50 Hz PAL timer.
        (1u64, 50u64)
    };

    if version == VERSION_2_1 || flags & FLAG_HAS_DESCRIPTION != 0 {
        let nul_rel = data.get(at..)?.iter().position(|&b| b == 0)?;
        at += nul_rel + 1;
    }

    let instruments = if version == VERSION_1_0 {
        parse_instruments_v1(data, &mut at, decode_bodies)?
    } else {
        parse_instruments_v2(data, &mut at, decode_bodies)?
    };

    let order_len = usize::from(*data.get(at)?);
    at += 1;
    if order_len > MAX_ORDERS || at + order_len > data.len() {
        return None;
    }
    let orders = if decode_bodies {
        data[at..at + order_len].to_vec()
    } else {
        Vec::new()
    };
    at += order_len;

    let patterns = if version == VERSION_1_0 {
        parse_patterns_v1(data, &mut at, decode_bodies)?
    } else {
        parse_patterns_v2(data, &mut at, decode_bodies)?
    };

    Some(ParsedTune {
        initial_speed,
        tick_num,
        tick_den,
        instruments,
        orders,
        patterns,
    })
}

fn parse_instruments_v1(
    data: &[u8],
    at: &mut usize,
    decode_bodies: bool,
) -> Option<Vec<Option<Instrument>>> {
    let mut instruments = if decode_bodies {
        vec![None; MAX_INST_V1 + 1]
    } else {
        Vec::new()
    };
    loop {
        let inst_id = usize::from(*data.get(*at)?);
        *at += 1;
        if inst_id == 0 {
            return Some(instruments);
        }
        if inst_id > MAX_INST_V1 || *at + 11 > data.len() {
            return None;
        }
        if decode_bodies {
            let b = &data[*at..*at + 11];
            let volume = 63 - (b[2] & 0x3F);
            let mod1 = OperatorRegs {
                avekm: b[1],
                ksl_tl: b[3],
                ar_dr: b[5],
                sl_rr: b[7],
                waveform: b[10] & 0x07,
            };
            let car1 = OperatorRegs {
                avekm: b[0],
                ksl_tl: b[2] & 0xC0,
                ar_dr: b[4],
                sl_rr: b[6],
                waveform: b[9] & 0x07,
            };
            instruments[inst_id] = Some(Instrument {
                algorithm: b[8] & 0x01,
                fb1: (b[8] >> 1) & 0x07,
                fb2: 0,
                pan_bits: 0x30,
                detune: 0,
                volume,
                ops: [mod1, car1, OperatorRegs::default(), OperatorRegs::default()],
            });
        }
        *at += 11;
    }
}

fn parse_instruments_v2(
    data: &[u8],
    at: &mut usize,
    decode_bodies: bool,
) -> Option<Vec<Option<Instrument>>> {
    let mut instruments = if decode_bodies {
        vec![None; MAX_INST_V2 + 1]
    } else {
        Vec::new()
    };
    loop {
        let inst_id = usize::from(*data.get(*at)?);
        *at += 1;
        if inst_id == 0 {
            return Some(instruments);
        }
        if inst_id > MAX_INST_V2 {
            return None;
        }
        let name_len = usize::from(*data.get(*at)?);
        *at += 1;
        if *at + name_len >= data.len() {
            return None;
        }
        *at += name_len;

        let alg_byte = *data.get(*at)?;
        let algorithm = alg_byte & 0x07;
        let has_riff = alg_byte & 0x80 != 0;

        if algorithm == 7 {
            // MIDI instrument body (6 bytes total including `alg_byte`).
            if *at + 6 > data.len() {
                return None;
            }
            *at += 6;
            if decode_bodies {
                instruments[inst_id] = Some(Instrument {
                    algorithm: 7,
                    fb1: 0,
                    fb2: 0,
                    pan_bits: 0x30,
                    detune: 0,
                    volume: 63,
                    ops: [OperatorRegs::default(); 4],
                });
            }
        } else {
            // OPL FM/Additive instrument body (24 bytes total including `alg_byte`).
            if *at + 24 > data.len() {
                return None;
            }
            if decode_bodies {
                let b = &data[*at..*at + 24];
                let pan_bits = match (alg_byte >> 3) & 0x03 {
                    1 => 0x10,
                    2 => 0x20,
                    _ => 0x30,
                };
                instruments[inst_id] = Some(Instrument {
                    algorithm,
                    fb1: b[1] & 0x07,
                    fb2: (b[1] >> 4) & 0x07,
                    pan_bits,
                    detune: b[2] & 0x0F,
                    volume: b[3].min(63),
                    ops: [
                        OperatorRegs::from_slice(&b[4..9]),
                        OperatorRegs::from_slice(&b[9..14]),
                        OperatorRegs::from_slice(&b[14..19]),
                        OperatorRegs::from_slice(&b[19..24]),
                    ],
                });
            }
            *at += 24;
        }

        if has_riff {
            if *at + 2 > data.len() {
                return None;
            }
            let riff_len = usize::from(read_u16_le(data, *at));
            *at += 2;
            if *at + riff_len > data.len() {
                return None;
            }
            *at += riff_len;
        }
    }
}

fn parse_patterns_v1(
    data: &[u8],
    at: &mut usize,
    decode_bodies: bool,
) -> Option<Vec<Option<Box<PatternGrid>>>> {
    if *at + PATTERNS_V1 * 2 > data.len() {
        return None;
    }
    let table_at = *at;
    *at += PATTERNS_V1 * 2;

    let mut patterns = Vec::new();
    if decode_bodies {
        patterns.reserve_exact(PATTERNS_V1);
    }
    for p in 0..PATTERNS_V1 {
        let offset = usize::from(read_u16_le(data, table_at + p * 2));
        if offset == 0 {
            if decode_bodies {
                patterns.push(None);
            }
            continue;
        }
        if offset >= data.len() {
            return None;
        }
        if decode_bodies {
            patterns.push(Some(decode_pattern_v1(&data[offset..])));
        }
    }
    Some(patterns)
}

fn parse_patterns_v2(
    data: &[u8],
    at: &mut usize,
    decode_bodies: bool,
) -> Option<Vec<Option<Box<PatternGrid>>>> {
    let mut patterns = if decode_bodies {
        vec![None; MAX_PATTERNS_V2]
    } else {
        Vec::new()
    };
    loop {
        let pat_id = *data.get(*at)?;
        *at += 1;
        if pat_id == PATTERN_END_V2 {
            return Some(patterns);
        }
        let idx = usize::from(pat_id);
        if idx >= MAX_PATTERNS_V2 || *at + 2 > data.len() {
            return None;
        }
        let size = usize::from(read_u16_le(data, *at));
        *at += 2;
        if *at + size > data.len() {
            return None;
        }
        if decode_bodies {
            patterns[idx] = Some(decode_pattern_v2(&data[*at..*at + size]));
        }
        *at += size;
    }
}

fn decode_pattern_v1(slice: &[u8]) -> Box<PatternGrid> {
    let mut grid = Box::new([[Cell::EMPTY; CHANNELS]; ROWS]);
    let mut at = 0;
    while let Some(&line_hdr) = slice.get(at) {
        at += 1;
        let last_line = line_hdr & 0x80 != 0;
        let row = usize::from(line_hdr & 0x7F);
        loop {
            let Some(&ch_hdr) = slice.get(at) else {
                return grid;
            };
            let Some(&b1) = slice.get(at + 1) else {
                return grid;
            };
            let Some(&b2) = slice.get(at + 2) else {
                return grid;
            };
            at += 3;

            let last_ch = ch_hdr & 0x80 != 0;
            let ch = usize::from(ch_hdr & 0x7F);
            let note = b1 & 0x0F;
            let octave = (b1 >> 4) & 0x07;
            let instrument = ((b1 & 0x80) >> 3) | ((b2 >> 4) & 0x0F);
            let raw_fx = b2 & 0x0F;
            let (effect, param) = if raw_fx != 0 {
                let Some(&p) = slice.get(at) else {
                    return grid;
                };
                at += 1;
                (raw_fx, p)
            } else {
                (0xFF, 0)
            };

            if row < ROWS && ch < CHANNELS {
                grid[row][ch] = Cell {
                    note,
                    octave,
                    instrument,
                    effect,
                    param,
                };
            }
            if last_ch {
                break;
            }
        }
        if last_line {
            break;
        }
    }
    grid
}

fn decode_pattern_v2(slice: &[u8]) -> Box<PatternGrid> {
    let mut grid = Box::new([[Cell::EMPTY; CHANNELS]; ROWS]);
    let mut at = 0;
    while let Some(&line_hdr) = slice.get(at) {
        at += 1;
        let last_line = line_hdr & 0x80 != 0;
        let row = usize::from(line_hdr & 0x7F);
        loop {
            let Some(&ch_hdr) = slice.get(at) else {
                return grid;
            };
            at += 1;
            let last_ch = ch_hdr & 0x80 != 0;
            let ch = usize::from(ch_hdr & 0x0F);

            let mut cell = Cell::EMPTY;
            if ch_hdr & 0x40 != 0 {
                let Some(&nb) = slice.get(at) else {
                    return grid;
                };
                at += 1;
                cell.note = nb & 0x0F;
                cell.octave = (nb >> 4) & 0x07;
            }
            if ch_hdr & 0x20 != 0 {
                let Some(&ib) = slice.get(at) else {
                    return grid;
                };
                at += 1;
                cell.instrument = ib & 0x7F;
            }
            if ch_hdr & 0x10 != 0 {
                let Some(&fb) = slice.get(at) else {
                    return grid;
                };
                let Some(&pb) = slice.get(at + 1) else {
                    return grid;
                };
                at += 2;
                cell.effect = fb & 0x1F;
                cell.param = pb & 0x7F;
            }

            if row < ROWS && ch < CHANNELS {
                grid[row][ch] = cell;
            }
            if last_ch {
                break;
            }
        }
        if last_line {
            break;
        }
    }
    grid
}
