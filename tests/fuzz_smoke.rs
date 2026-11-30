//! Deterministic fuzz-smoke suite exercising `Opal::from_bytes` / `to_bytes` roundtrips and
//! `music::Player` decoding across 600+ adversarial, truncated, bit-flipped, and pseudo-random
//! inputs on stable Rust.

use opal_nrp::Opal;
use opal_nrp::music::Player;

struct Rng(u64);

impl Rng {
    const fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    const fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    const fn byte(&mut self) -> u8 {
        self.next_u64() as u8
    }

    const fn below(&mut self, limit: usize) -> usize {
        if limit == 0 {
            0
        } else {
            (self.next_u64() as usize) % limit
        }
    }
}

fn exercise_player_bytes(name: &str, bytes: &[u8]) {
    if let Ok(mut player) = Player::from_slice(bytes, 8_000) {
        player.set_max_loops(Some(1));
        let mut buf = [0i16; 2 * 64];
        for _ in 0..6 {
            if player.is_finished() {
                break;
            }
            player.fill(&mut buf);
        }
        player.seek_frames(32);
        player.rewind();
        player.fill(&mut buf[..32]);
    }

    if let Ok(mut player) = Player::new(name, bytes.to_vec(), 8_000) {
        player.set_max_loops(Some(0));
        let mut buf = [0f32; 2 * 32];
        player.fill_f32(&mut buf);
    }
}

fn seed_rad_v1() -> Vec<u8> {
    let mut rad = b"RAD by REALiTY!!\x10\x83Desc\0".to_vec();
    rad.push(1);
    rad.extend_from_slice(&[0x01, 0x01, 0x00, 0x10, 0xF2, 0xF2, 0x74, 0x74, 0x06, 0, 0]);
    rad.push(0);
    rad.push(2);
    rad.extend_from_slice(&[0x00, 0x80]);
    let table_at = rad.len();
    rad.resize(table_at + 64, 0);
    let pat0_at = rad.len() as u16;
    rad.extend_from_slice(&[0x00, 0x80, 0x49, 0x1C, 48, 0x81, 0x80, 0x0F, 0x0D, 0]);
    rad[table_at..table_at + 2].copy_from_slice(&pat0_at.to_le_bytes());
    rad
}

fn seed_rad_v2() -> Vec<u8> {
    let mut rad = b"RAD by REALiTY!!\x21\x23".to_vec();
    rad.extend_from_slice(&140u16.to_le_bytes());
    rad.extend_from_slice(b"FuzzSeed\0");
    rad.push(1);
    rad.push(3);
    rad.extend_from_slice(b"Syn");
    let mut body = [0u8; 24];
    body[0] = 0x02;
    body[1] = 0x24;
    body[3] = 0x3F;
    body[4..9].copy_from_slice(&[0x01, 0x12, 0xF2, 0x64, 0x01]);
    body[9..14].copy_from_slice(&[0x01, 0x08, 0xF2, 0x64, 0x00]);
    body[19..24].copy_from_slice(&[0x01, 0x00, 0xF4, 0x55, 0x02]);
    rad.extend_from_slice(&body);
    rad.push(0);
    rad.push(2);
    rad.extend_from_slice(&[0x00, 0x80]);
    let pat = [
        0x00u8, 0x63, 0x49, 1, 0x10, 0x03, 12, 0x81, 0xD3, 0x0F, 0x0D, 0,
    ];
    rad.push(0);
    rad.extend_from_slice(&(pat.len() as u16).to_le_bytes());
    rad.extend_from_slice(&pat);
    rad.push(0xFF);
    rad
}

fn seed_cmf() -> Vec<u8> {
    let mut cmf = vec![0u8; 40];
    cmf[..4].copy_from_slice(b"CTMF");
    cmf[4] = 1;
    cmf[5] = 1;
    cmf[6..8].copy_from_slice(&40u16.to_le_bytes());
    cmf[8..10].copy_from_slice(&56u16.to_le_bytes());
    cmf[12..14].copy_from_slice(&96u16.to_le_bytes());
    cmf[36..38].copy_from_slice(&1u16.to_le_bytes());
    cmf.extend_from_slice(&[
        1, 1, 0x10, 0, 0xF2, 0xF2, 0x74, 0x75, 0, 0, 6, 0, 0, 0, 0, 0,
    ]);
    cmf.extend_from_slice(&[0, 0x90, 69, 100, 8, 0x80, 69, 0, 0, 0xFF, 0x2F, 0]);
    cmf
}

fn seed_vgm() -> Vec<u8> {
    let mut vgm = vec![0u8; 0x40];
    vgm[..4].copy_from_slice(b"Vgm ");
    vgm[0x08..0x0C].copy_from_slice(&0x0000_0150u32.to_le_bytes());
    vgm[0x34..0x38].copy_from_slice(&0x0Cu32.to_le_bytes());
    vgm.extend_from_slice(&[0x5E, 0x20, 0x01, 0x5E, 0xB0, 0x31, 0x62, 0x66]);
    vgm
}

fn seed_dro_v2() -> Vec<u8> {
    let mut dro = b"DBRAWOPL".to_vec();
    dro.extend_from_slice(&2u16.to_le_bytes());
    dro.extend_from_slice(&0u16.to_le_bytes());
    dro.extend_from_slice(&3u32.to_le_bytes());
    dro.extend_from_slice(&10u32.to_le_bytes());
    dro.extend_from_slice(&[2, 0, 0, 0xFE, 0xFF, 2, 0x20, 0xB0]);
    dro.extend_from_slice(&[0x00, 0x01, 0x01, 0x31, 0xFE, 9]);
    dro
}

#[test]
fn fuzz_smoke_music_decoders_over_600_adversarial_inputs() {
    let mut rng = Rng::new(0x0FA1_2026_5241_4421);
    let mut cases_run = 0usize;

    let seeds: [(&str, Vec<u8>); 5] = [
        ("seed1.rad", seed_rad_v1()),
        ("seed2.rad", seed_rad_v2()),
        ("seed.cmf", seed_cmf()),
        ("seed.vgm", seed_vgm()),
        ("seed.dro", seed_dro_v2()),
    ];

    // 1. Prefix truncations across all structured seeds.
    for (name, seed) in &seeds {
        for cut in (0..=seed.len()).step_by(2) {
            exercise_player_bytes(name, &seed[..cut]);
            cases_run += 1;
        }
    }

    // 2. Single-bit and multi-byte mutations across all structured seeds (300 cases).
    for _ in 0..300 {
        let (name, seed) = &seeds[rng.below(seeds.len())];
        let mut mutated = seed.clone();
        let edits = 1 + rng.below(6);
        for _ in 0..edits {
            if !mutated.is_empty() {
                let idx = rng.below(mutated.len());
                if rng.below(2) == 0 {
                    mutated[idx] ^= 1 << rng.below(8);
                } else {
                    mutated[idx] = rng.byte();
                }
            }
        }
        if rng.below(4) == 0 {
            let new_len = rng.below(mutated.len() + 16);
            mutated.resize(new_len, rng.byte());
        }
        exercise_player_bytes(name, &mutated);
        cases_run += 1;
    }

    // 3. Adversarial boundary & random inputs with varied extensions and magic headers (250 cases).
    let extensions = [
        "adv.rad", "adv.RAD", "adv.dro", "adv.cmf", "adv.vgm", "adv.vgz", "adv.hsc", "adv.imf",
        "adv.wlf", "adv.bin",
    ];
    let prefixes: [&[u8]; 7] = [
        b"",
        b"RAD by REALiTY!!\x10",
        b"RAD by REALiTY!!\x21",
        b"DBRAWOPL",
        b"CTMF",
        b"Vgm ",
        &[0x1F, 0x8B, 0x08],
    ];
    for i in 0..250 {
        let ext = extensions[i % extensions.len()];
        let prefix = prefixes[i % prefixes.len()];
        let fill_len = rng.below(512);
        let mut buf = prefix.to_vec();
        match i % 5 {
            0 => buf.resize(prefix.len() + fill_len, 0x00),
            1 => buf.resize(prefix.len() + fill_len, 0xFF),
            _ => buf.extend((0..fill_len).map(|_| rng.byte())),
        }
        exercise_player_bytes(ext, &buf);
        cases_run += 1;
    }

    assert!(
        cases_run >= 600,
        "expected >= 600 fuzz cases, ran {cases_run}"
    );
}

#[test]
fn fuzz_smoke_chip_state_snapshots_and_roundtrips() {
    let mut rng = Rng::new(0x0DA1_57A7_E000_0001);
    let mut base_chip = Opal::new(48_000);
    base_chip.write(0x105, 0x01);
    base_chip.write(0x104, 0x15);
    base_chip.write_buffered(0x20, 0x21);
    base_chip.write_buffered(0x63, 0xF2);
    base_chip.write_buffered(0xB0, 0x32);
    let valid_snapshot = base_chip.to_bytes();

    // 1. Corrupt every region of a valid snapshot (200 cases).
    for i in 0..200 {
        let mut corrupted = valid_snapshot.clone();
        if i < 40 {
            corrupted.truncate(rng.below(corrupted.len()));
        } else {
            let flips = 1 + rng.below(4);
            for _ in 0..flips {
                let pos = rng.below(corrupted.len());
                corrupted[pos] ^= 1 << rng.below(8);
            }
        }
        if let Some(mut decoded) = Opal::from_bytes(&corrupted) {
            let reencoded = decoded.to_bytes();
            let again = Opal::from_bytes(&reencoded).unwrap();
            assert_eq!(decoded, again);
            let _ = decoded.sample();
        }
    }

    // 2. Random register programs -> snapshot roundtrip -> identical audio output (60 programs).
    for _ in 0..60 {
        let rate = [0, 8_000, 22_050, 44_100, 48_000, 49_716, 96_000][rng.below(7)];
        let mut chip = Opal::new(rate);
        for _ in 0..40 {
            let reg = (rng.next_u64() as u16) & 0x1FF;
            let val = rng.byte();
            if rng.below(3) == 0 {
                chip.write_buffered(reg, val);
            } else {
                chip.write(reg, val);
            }
        }
        chip.pan(rng.below(20) as u16, rng.byte());
        chip.set_channel_muted(rng.below(18), rng.below(2) == 0);
        let mut warm = [0i16; 2 * 12];
        chip.fill(&mut warm);

        let snap = chip.to_bytes();
        let mut restored = Opal::from_bytes(&snap).unwrap();
        assert_eq!(chip, restored);

        let (mut a, mut b) = ([0i16; 2 * 24], [0i16; 2 * 24]);
        chip.fill(&mut a);
        restored.fill(&mut b);
        assert_eq!(a, b);
    }
}
