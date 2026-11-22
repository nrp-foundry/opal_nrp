//! DOSBox's raw OPL captures, version 0.1 / 1.0 (opal's `format_dro.c`) and version 2.0.
//!
//! In version 0.1 captures, DOSBox writes registers 00h-04h and 104h without the format's
//! escape, and opens each capture with a dump of the registers; both are detected, as opal
//! detects them. Version 2.0 captures map register indices through a header codemap table,
//! switch banks with bit 7 of the code byte, and use header-configured short and long delay
//! opcodes.

use alloc::vec::Vec;

use super::{Step, read_u16_le, read_u32_le};
use crate::Opal;

const HEADER_LEN_V1: usize = 24;
/// The early v0.1 header, with a one-byte hardware type and no padding.
const HEADER_LEN_V1_EARLY: usize = 21;
const HEADER_LEN_V2: usize = 26;
const HARDWARE_OFFSET: usize = 20;

const V1_HARDWARE_OPL3: u8 = 1;
const V1_HARDWARE_DUAL_OPL2: u8 = 2;

const V2_HARDWARE_DUAL_OPL2: u8 = 1;
const V2_HARDWARE_OPL3: u8 = 2;
const MAX_CODEMAP_LEN: usize = 128;

/// What the next command of a capture is.
#[derive(Clone, Copy)]
enum Event {
    End,
    None,
    /// A delay, in milliseconds.
    Delay(u32),
    Write {
        bank: u16,
        register: u8,
        value: u8,
    },
}

/// Where a reading of a version 0.1 capture is.
#[derive(Clone, Copy)]
struct CursorV1 {
    at: usize,
    bank: u16,
    /// The last register of the opening dump, once there is one.
    last_dump_register: Option<u8>,
    in_dump: bool,
    escapes: bool,
    two_arrays: bool,
}

impl CursorV1 {
    const fn start(two_arrays: bool) -> CursorV1 {
        CursorV1 {
            at: 0,
            bank: 0,
            last_dump_register: None,
            in_dump: true,
            escapes: false,
            two_arrays,
        }
    }

    /// Whether a register is past the last of the dump so far.
    fn beyond_dump(&self, register: u8) -> bool {
        self.last_dump_register.is_none_or(|last| register > last)
    }

    const fn is_escape(&self, next: u8) -> bool {
        self.escapes
            || if self.bank == 0 {
                next <= 0x04
            } else {
                next == 0x04
            }
    }

    fn next(&mut self, data: &[u8]) -> Event {
        let size = data.len();
        if self.at >= size {
            return Event::End;
        }

        let command = data[self.at];
        if self.in_dump
            && self.bank == 0
            && self.last_dump_register.is_none()
            && (command == 0x00 || (command == 0x03 && self.two_arrays))
        {
            self.in_dump = false;
            self.escapes = true;
        }
        if self.in_dump && command != 0x04 {
            if (command == 0x02 || command == 0x03) && !self.beyond_dump(command) {
                self.at += 1;
                self.bank = if command == 0x03 { 0x100 } else { 0 };
                self.last_dump_register = None;
                self.in_dump = command == 0x03;
                return Event::None;
            }
            if self.beyond_dump(command) {
                if self.at + 1 >= size {
                    self.at = size;
                    return Event::End;
                }
                self.last_dump_register = Some(command);
                self.at += 2;
                return Event::Write {
                    bank: self.bank,
                    register: command,
                    value: data[self.at - 1],
                };
            }
            self.in_dump = false;
        }

        self.at += 1;
        match command {
            0x00 => {
                if self.at >= size {
                    return Event::End;
                }
                self.at += 1;
                Event::Delay(u32::from(data[self.at - 1]) + 1)
            }
            0x01 => {
                if self.at + 1 >= size {
                    self.at = size;
                    return Event::End;
                }
                let ms = u32::from(read_u16_le(data, self.at)) + 1;
                self.at += 2;
                Event::Delay(ms)
            }
            0x02 | 0x03 => {
                self.bank = if command == 0x03 { 0x100 } else { 0 };
                Event::None
            }
            _ => {
                if self.at >= size {
                    return Event::End;
                }
                let mut register = command;
                if command == 0x04 && self.is_escape(data[self.at]) {
                    if self.at + 1 >= size {
                        self.at = size;
                        return Event::End;
                    }
                    self.escapes = self.escapes || self.bank == 0;
                    self.in_dump = false;
                    register = data[self.at];
                    self.at += 1;
                }
                if self.in_dump && self.beyond_dump(register) {
                    self.last_dump_register = Some(register);
                }
                self.at += 1;
                Event::Write {
                    bank: self.bank,
                    register,
                    value: data[self.at - 1],
                }
            }
        }
    }
}

/// Where a reading of a version 2.0 capture is.
#[derive(Clone, Copy)]
struct CursorV2 {
    at: usize,
    short_delay_code: u8,
    long_delay_code: u8,
    codemap_len: u8,
    codemap: [u8; MAX_CODEMAP_LEN],
}

impl CursorV2 {
    fn next(&mut self, data: &[u8]) -> Event {
        if self.at + 1 >= data.len() {
            self.at = data.len();
            return Event::End;
        }
        let code = data[self.at];
        let value = data[self.at + 1];
        self.at += 2;
        if code == self.short_delay_code {
            Event::Delay(u32::from(value) + 1)
        } else if code == self.long_delay_code {
            Event::Delay((u32::from(value) + 1) << 8)
        } else {
            let bank = if code & 0x80 != 0 { 0x100 } else { 0 };
            let idx = usize::from(code & 0x7F);
            if idx < usize::from(self.codemap_len) {
                Event::Write {
                    bank,
                    register: self.codemap[idx],
                    value,
                }
            } else {
                Event::None
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Cursor {
    V1 {
        initial: CursorV1,
        current: CursorV1,
    },
    V2(CursorV2),
}

impl Cursor {
    fn reset(&mut self) {
        match self {
            Cursor::V1 { initial, current } => *current = *initial,
            Cursor::V2(cursor) => cursor.at = 0,
        }
    }

    fn next(&mut self, data: &[u8]) -> Event {
        match self {
            Cursor::V1 { current, .. } => current.next(data),
            Cursor::V2(cursor) => cursor.next(data),
        }
    }
}

/// A DRO capture (version 0.1 or version 2.0).
#[derive(Clone)]
pub(super) struct Dro {
    data: Vec<u8>,
    cursor: Cursor,
    sample_rate: u32,
    /// The remainder of the frames counted so far, in thousandths.
    frac: u32,
    /// Whether C0h writes need both speakers turned on (a capture of an OPL2).
    stereo_c0: bool,
    dual_opl2: bool,
}

impl Dro {
    /// Whether `data` is a version 0.1 (`0.1`) or version 2.0 (`2.0`) capture.
    pub(super) fn matches(data: &[u8]) -> bool {
        if data.len() < HEADER_LEN_V1_EARLY || !data.starts_with(b"DBRAWOPL") {
            return false;
        }
        let major = read_u16_le(data, 8);
        let minor = read_u16_le(data, 10);
        match (major, minor) {
            (0, 1) => true,
            (2, 0) => {
                data.len() >= HEADER_LEN_V2
                    && data[21] == 0
                    && data[22] == 0
                    && usize::from(data[25]) <= MAX_CODEMAP_LEN
                    && data.len() >= HEADER_LEN_V2 + usize::from(data[25])
            }
            _ => false,
        }
    }

    /// A capture of `data`, which [`Dro::matches`]; turns on the chip's OPL3 mode where the
    /// capture needs it.
    pub(super) fn new(mut data: Vec<u8>, sample_rate: u32, chip: &mut Opal) -> Dro {
        let major = read_u16_le(&data, 8);
        let dro = if major == 2 {
            Dro::new_v2(data, sample_rate)
        } else {
            let size = data.len();
            let length = read_u32_le(data.as_slice(), 16) as usize;
            let header_len = if length > 0 && length == size - HEADER_LEN_V1_EARLY {
                HEADER_LEN_V1_EARLY
            } else if length > 0 && size >= HEADER_LEN_V1 && length == size - HEADER_LEN_V1 {
                HEADER_LEN_V1
            } else if size < HEADER_LEN_V1 || read_u32_le(data.as_slice(), 20) & 0xFFFF_FF00 != 0 {
                HEADER_LEN_V1_EARLY
            } else {
                HEADER_LEN_V1
            };
            let mut data_len = size - header_len;
            if length > 0 && length <= data_len {
                data_len = length;
            }

            let hardware = data[HARDWARE_OFFSET];
            let start =
                CursorV1::start(hardware == V1_HARDWARE_OPL3 || hardware == V1_HARDWARE_DUAL_OPL2);
            data.truncate(header_len + data_len);
            data.drain(..header_len);
            Dro {
                data,
                cursor: Cursor::V1 {
                    initial: start,
                    current: start,
                },
                sample_rate,
                frac: 0,
                stereo_c0: hardware != V1_HARDWARE_OPL3,
                dual_opl2: hardware == V1_HARDWARE_DUAL_OPL2,
            }
        };
        dro.init_chip(chip);
        dro
    }

    fn new_v2(mut data: Vec<u8>, sample_rate: u32) -> Dro {
        let length_pairs = read_u32_le(&data, 12) as usize;
        let hardware = data[HARDWARE_OFFSET];
        let short_delay_code = data[23];
        let long_delay_code = data[24];
        let codemap_len = data[25];
        let mut codemap = [0u8; MAX_CODEMAP_LEN];
        let map_end = HEADER_LEN_V2 + usize::from(codemap_len);
        codemap[..usize::from(codemap_len)].copy_from_slice(&data[HEADER_LEN_V2..map_end]);

        let available = data.len() - map_end;
        let pair_bytes = length_pairs.saturating_mul(2);
        let data_len = if pair_bytes > 0 && pair_bytes <= available {
            pair_bytes
        } else {
            available
        };
        data.truncate(map_end + data_len);
        data.drain(..map_end);

        Dro {
            data,
            cursor: Cursor::V2(CursorV2 {
                at: 0,
                short_delay_code,
                long_delay_code,
                codemap_len,
                codemap,
            }),
            sample_rate,
            frac: 0,
            stereo_c0: hardware != V2_HARDWARE_OPL3,
            dual_opl2: hardware == V2_HARDWARE_DUAL_OPL2,
        }
    }

    fn init_chip(&self, chip: &mut Opal) {
        if self.dual_opl2 || self.snapshot_enables_opl3() {
            chip.write(0x105, 0x01);
        }
    }

    pub(super) fn set_sample_rate(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate;
    }

    pub(super) fn rewind(&mut self, chip: &mut Opal) {
        self.cursor.reset();
        self.frac = 0;
        self.init_chip(chip);
    }

    /// Whether the capture's opening state turns on OPL3 mode (bit 0 of register 105h).
    fn snapshot_enables_opl3(&self) -> bool {
        let mut cursor = self.cursor;
        loop {
            match cursor.next(&self.data) {
                Event::End | Event::Delay(_) => return false,
                Event::Write {
                    bank,
                    register: 0x05,
                    value,
                } if bank != 0 && value & 1 != 0 => return true,
                _ => {}
            }
        }
    }

    pub(super) fn step(&mut self, chip: &mut Opal) -> Step {
        match self.cursor.next(&self.data) {
            Event::End => Step::END,
            Event::Delay(ms) => {
                let frames = u64::from(ms) * u64::from(self.sample_rate) + u64::from(self.frac);
                self.frac = (frames % 1000) as u32;
                Step::after(frames / 1000)
            }
            Event::Write {
                bank,
                register,
                mut value,
            } => {
                if !(self.dual_opl2 && bank != 0 && register < 0x20) {
                    if self.stereo_c0 && (0xC0..=0xC8).contains(&register) {
                        value |= 0x30;
                    }
                    chip.write_buffered(bank + u16::from(register), value);
                }
                Step::after(0)
            }
            Event::None => Step::after(0),
        }
    }
}
