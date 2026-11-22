//! Video Game Music (`.vgm`, signature `"Vgm "`, and gzip-compressed `.vgz` when the `vgz`
//! Cargo feature is enabled).
//!
//! Supports YM3812 (OPL2, command `0x5A`) and YMF262 (OPL3 bank 0 `0x5E` and bank 1 `0x5F`)
//! register writes, 44.1 kHz wait commands (`0x61`, `0x62`, `0x63`, `0x70..=0x7F`,
//! `0x80..=0x8F`), data blocks (`0x67`), and header loop offsets (`0x1C`).

use alloc::vec::Vec;

use super::{Step, read_u16_le, read_u32_le};
use crate::Opal;

const MIN_HEADER_LEN: usize = 0x40;
const VGM_SAMPLE_RATE: u64 = 44_100;
const WAIT_60HZ: u32 = 735;
const WAIT_50HZ: u32 = 882;
/// Maximum uncompressed size accepted for `.vgz` archives (64 MiB) to guard against zip bombs.
#[cfg(feature = "vgz")]
const MAX_VGZ_LEN: usize = 64 * 1024 * 1024;

/// Computes the byte offset where VGM commands begin for a valid `"Vgm "` header.
fn data_offset(data: &[u8]) -> usize {
    let version = read_u32_le(data, 0x08);
    if version >= 0x0000_0150 {
        let rel = read_u32_le(data, 0x34) as usize;
        if rel == 0 {
            MIN_HEADER_LEN
        } else {
            0x34usize.saturating_add(rel)
        }
    } else {
        MIN_HEADER_LEN
    }
}

/// A VGM song.
#[derive(Clone)]
pub(super) struct Vgm {
    data: Vec<u8>,
    data_offset: usize,
    loop_offset: Option<usize>,
    at: usize,
    sample_rate: u32,
    /// Remainder of frames counted so far, in 44,100ths.
    frac: u32,
}

impl Vgm {
    pub(super) fn matches(data: &[u8]) -> bool {
        data.len() >= MIN_HEADER_LEN && data.starts_with(b"Vgm ") && data_offset(data) <= data.len()
    }

    #[cfg(feature = "vgz")]
    pub(super) fn try_decompress_vgz(data: &[u8]) -> Option<Vec<u8>> {
        if data.len() < 18 || data[0] != 0x1F || data[1] != 0x8B || data[2] != 0x08 {
            return None;
        }
        let decompressed =
            miniz_nrp::decompress_with(data, miniz_nrp::Format::Gzip, MAX_VGZ_LEN).ok()?;
        Vgm::matches(&decompressed.data).then_some(decompressed.data)
    }

    pub(super) fn new(data: Vec<u8>, sample_rate: u32) -> Vgm {
        let start = data_offset(&data);
        let loop_rel = read_u32_le(&data, 0x1C) as usize;
        let loop_offset = if loop_rel != 0 {
            let target = 0x1Cusize.saturating_add(loop_rel);
            (target >= start && target < data.len()).then_some(target)
        } else {
            None
        };
        Vgm {
            data,
            data_offset: start,
            loop_offset,
            at: start,
            sample_rate,
            frac: 0,
        }
    }

    pub(super) const fn loops(&self) -> bool {
        self.loop_offset.is_some()
    }

    pub(super) fn set_sample_rate(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate;
    }

    pub(super) fn rewind(&mut self) {
        self.at = self.data_offset;
        self.frac = 0;
    }

    fn wait_step(&mut self, vgm_samples: u32) -> Step {
        if vgm_samples == 0 {
            return Step::after(0);
        }
        let total = u64::from(vgm_samples) * u64::from(self.sample_rate) + u64::from(self.frac);
        self.frac = (total % VGM_SAMPLE_RATE) as u32;
        Step::after(total / VGM_SAMPLE_RATE)
    }

    fn finish_or_loop(&mut self) -> Step {
        if let Some(loop_at) = self.loop_offset {
            self.at = loop_at;
        } else {
            self.at = self.data.len();
        }
        Step::END
    }

    pub(super) fn step(&mut self, chip: &mut Opal) -> Step {
        if self.at >= self.data.len() {
            return self.finish_or_loop();
        }
        let cmd = self.data[self.at];
        self.at += 1;

        match cmd {
            // YM3812 (OPL2) and YMF262 (OPL3 port 0) register write.
            0x5A | 0x5E => {
                if self.at + 1 >= self.data.len() {
                    return self.finish_or_loop();
                }
                let reg = u16::from(self.data[self.at]);
                let val = self.data[self.at + 1];
                self.at += 2;
                chip.write_buffered(reg, val);
                Step::after(0)
            }
            // YMF262 (OPL3 port 1 / bank 1) register write.
            0x5F => {
                if self.at + 1 >= self.data.len() {
                    return self.finish_or_loop();
                }
                let reg = 0x100 + u16::from(self.data[self.at]);
                let val = self.data[self.at + 1];
                self.at += 2;
                chip.write_buffered(reg, val);
                Step::after(0)
            }
            // Wait N samples (16-bit LE at 44,100 Hz).
            0x61 => {
                if self.at + 1 >= self.data.len() {
                    return self.finish_or_loop();
                }
                let samples = u32::from(read_u16_le(&self.data, self.at));
                self.at += 2;
                self.wait_step(samples)
            }
            // Wait 735 samples (1/60 s).
            0x62 => self.wait_step(WAIT_60HZ),
            // Wait 882 samples (1/50 s).
            0x63 => self.wait_step(WAIT_50HZ),
            // End of sound data.
            0x66 => self.finish_or_loop(),
            // Data block: 0x67 0x66 tt ss ss ss ss <data>.
            0x67 => {
                if self.at + 6 > self.data.len() {
                    return self.finish_or_loop();
                }
                let block_len = read_u32_le(&self.data, self.at + 2) as usize;
                self.at = self
                    .at
                    .saturating_add(6)
                    .saturating_add(block_len)
                    .min(self.data.len());
                Step::after(0)
            }
            // PCM RAM write: 0x68 0x66 cc oo oo oo dd dd dd ss ss ss (11 operand bytes).
            0x68 => {
                self.at = self.at.saturating_add(11).min(self.data.len());
                Step::after(0)
            }
            // Short wait: (n + 1) samples at 44,100 Hz.
            0x70..=0x7F => self.wait_step(u32::from(cmd & 0x0F) + 1),
            // YM2612 DAC write + wait n samples (0..=15).
            0x80..=0x8F => self.wait_step(u32::from(cmd & 0x0F)),
            // Four-operand DAC stream control and chip commands.
            0x90 | 0x91 | 0x95 | 0xE0..=0xFF => {
                self.at = self.at.saturating_add(4).min(self.data.len());
                Step::after(0)
            }
            0x92 => {
                self.at = self.at.saturating_add(5).min(self.data.len());
                Step::after(0)
            }
            0x93 => {
                self.at = self.at.saturating_add(10).min(self.data.len());
                Step::after(0)
            }
            // Other single-operand chip commands.
            0x30..=0x3F | 0x4F | 0x50 | 0x94 => {
                self.at = self.at.saturating_add(1).min(self.data.len());
                Step::after(0)
            }
            // Other two-operand chip commands.
            0x40..=0x4E | 0x51..=0x59 | 0x5B..=0x5D | 0xA0..=0xBF => {
                self.at = self.at.saturating_add(2).min(self.data.len());
                Step::after(0)
            }
            // Three-operand chip commands.
            0xC0..=0xDF => {
                self.at = self.at.saturating_add(3).min(self.data.len());
                Step::after(0)
            }
            // Undefined single-byte opcodes.
            _ => Step::after(0),
        }
    }
}
