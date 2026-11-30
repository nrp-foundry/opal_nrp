//! Synthesizes a Reality AdLib Tracker v2.1 (`Format::Rad`) OPL3 module (either a built-in
//! four-operator + stereo two-operator demo tune or a `.rad` path supplied on the command
//! line) and inspects live [`Opal`] channel and operator state as it plays.
//!
//! ```sh
//! cargo run --example rad_synth -- [<song.rad>]
//! ```

use std::process::ExitCode;

use opal_nrp::Opal;
use opal_nrp::music::{Format, Player};

const SAMPLE_RATE: u32 = 48_000;

/// Crafts a self-contained RAD v2.1 (`0x21`) OPL3 module with:
/// - Instrument 1: 2-operator stereo FM lead on RAD channel 0 (OPL3 bank 0 channel `0`).
/// - Instrument 2: 4-operator FM-FM pad on RAD channel 3 (OPL3 bank 1 pair `(9, 12)`).
/// - Two patterns using tone portamento (`0x3`), volume slide (`0xA`), pattern break (`0xD`),
///   and an `0x80` order loop marker.
fn demo_rad_v2_module() -> Vec<u8> {
    let mut rad = Vec::new();
    rad.extend_from_slice(b"RAD by REALiTY!!");
    rad.push(0x21); // RAD v2.1
    rad.push(0x20 | 0x04); // custom BPM present + initial speed 4
    rad.extend_from_slice(&150u16.to_le_bytes()); // 150 BPM (60 Hz tick rate)
    rad.extend_from_slice(b"opal_nrp RAD v2.1 OPL3 showcase\0");

    // Instrument 1: 2-op FM lead (algorithm 0, both speakers).
    rad.push(1);
    rad.push(7);
    rad.extend_from_slice(b"FM Lead");
    let mut inst1 = [0u8; 24];
    inst1[0] = 0x00; // alg 0 (2-op FM), stereo center
    inst1[1] = 0x05; // feedback 5
    inst1[3] = 0x3F; // max volume (63)
    inst1[4..9].copy_from_slice(&[0x21, 0x12, 0xF2, 0x64, 0x01]); // mod1
    inst1[9..14].copy_from_slice(&[0x21, 0x00, 0xF3, 0x54, 0x00]); // car1
    rad.extend_from_slice(&inst1);

    // Instrument 2: 4-op FM-FM warm pad (algorithm 2, both speakers).
    rad.push(2);
    rad.push(8);
    rad.extend_from_slice(b"4-Op Pad");
    let mut inst2 = [0u8; 24];
    inst2[0] = 0x02; // alg 2 (4-op FM-FM)
    inst2[1] = 0x24; // fb1 = 4, fb2 = 2
    inst2[3] = 58; // volume = 58
    inst2[4..9].copy_from_slice(&[0x21, 0x16, 0xD2, 0x74, 0x00]); // mod1
    inst2[9..14].copy_from_slice(&[0x21, 0x0E, 0xD2, 0x74, 0x01]); // car1
    inst2[14..19].copy_from_slice(&[0x22, 0x12, 0xE2, 0x64, 0x02]); // mod2
    inst2[19..24].copy_from_slice(&[0x21, 0x00, 0xC3, 0x55, 0x00]); // car2
    rad.extend_from_slice(&inst2);

    rad.push(0); // end of instruments

    // Order list: pattern 0 -> loop back to order 0 (`0x80`).
    rad.push(2);
    rad.extend_from_slice(&[0x00, 0x80]);

    // Pattern 0: 4 rows exercising 2-op + 4-op notes, tone portamento, volume slide, and key-off.
    let mut pat0 = Vec::new();
    pat0.push(0); // row 0: ch 0 plays E-4 (inst 1), ch 3 plays A-3 (4-op inst 2)
    pat0.extend_from_slice(&[0x40 | 0x20, 0x44, 1]);
    pat0.extend_from_slice(&[0x80 | 0x40 | 0x20 | 0x03, 0x39, 2]);

    pat0.push(1); // row 1: ch 0 tone-portamento toward A-4, ch 3 gentle volume fade
    pat0.extend_from_slice(&[0x40 | 0x10, 0x49, 0x03, 24]);
    pat0.extend_from_slice(&[0x80 | 0x10 | 0x03, 0x0A, 3]);

    pat0.push(2); // row 2: ch 0 continues tone portamento
    pat0.extend_from_slice(&[0x80 | 0x10, 0x03, 0]);

    pat0.push(0x80 | 0x03); // row 3 (last): key-off ch 0 and pattern break to row 0
    pat0.extend_from_slice(&[0x80 | 0x40 | 0x10, 0x0F, 0x0D, 0]);

    rad.push(0);
    rad.extend_from_slice(&(pat0.len() as u16).to_le_bytes());
    rad.extend_from_slice(&pat0);
    rad.push(0xFF); // end of patterns
    rad.push(0xFF); // end of riffs
    rad
}

fn print_chip_inspection(chip: &Opal, label: &str) {
    println!(
        "[{label}] OPL3={} | 4-op mask=0b{:06b}",
        chip.is_opl3_mode(),
        chip.four_op_mask()
    );
    for ch in 0..18 {
        if let Some(state) = chip.channel_state(ch)
            && state.key_on
        {
            println!(
                "  ch {ch:02}: block={} f_num={:3} 4op={} fb={} L/R={}/{}",
                state.block,
                state.f_number,
                state.is_four_op,
                state.feedback,
                u8::from(state.left_enabled),
                u8::from(state.right_enabled),
            );
        }
    }
    if let Some(op) = chip.operator_state(3) {
        println!(
            "  op 03 (ch 0 carrier): stage={:?} env={} tl={} out={}",
            op.stage, op.envelope, op.total_level, op.out
        );
    }
}

fn main() -> ExitCode {
    let (source_label, bytes) = if let Some(path) = std::env::args().nth(1) {
        match std::fs::read(&path) {
            Ok(data) => (path, data),
            Err(err) => {
                eprintln!("rad_synth: cannot read input file: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        ("built-in RAD v2.1 demo".to_string(), demo_rad_v2_module())
    };

    let mut player = match Player::from_slice(&bytes, SAMPLE_RATE) {
        Ok(player) if player.format() == Format::Rad => player,
        Ok(other) => {
            eprintln!(
                "rad_synth: expected RAD module, got {}",
                other.format().name()
            );
            return ExitCode::FAILURE;
        }
        Err(err) => {
            eprintln!("rad_synth: '{source_label}' is {err}");
            return ExitCode::FAILURE;
        }
    };

    player.set_max_loops(Some(1));
    println!(
        "Loaded {source_label} ({}, {} Hz, loops={})",
        player.format().name(),
        player.sample_rate(),
        player.loops()
    );

    let mut chunk = [0i16; 2 * 2_400]; // 50 ms stereo chunks at 48 kHz
    let mut peak = 0i32;

    player.fill(&mut chunk);
    for &s in &chunk {
        peak = peak.max(i32::from(s).abs());
    }
    print_chip_inspection(player.chip(), "after 50 ms");

    // Verify compact save-state roundtrip mid-playback.
    let state_bytes = player.chip().to_bytes();
    let restored = Opal::from_bytes(&state_bytes).expect("chip snapshot roundtrips");
    assert_eq!(&restored, player.chip());

    while !player.is_finished() && player.position_frames() < u64::from(SAMPLE_RATE) * 10 {
        player.fill(&mut chunk);
        for &s in &chunk {
            peak = peak.max(i32::from(s).abs());
        }
    }

    println!(
        "Rendered {:.2} s ({} frames, loops completed={}, peak sample={peak})",
        player.position_frames() as f64 / f64::from(SAMPLE_RATE),
        player.position_frames(),
        player.loop_count()
    );
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_rad_v2_demo_plays_and_activates_four_op_voice() {
        let data = demo_rad_v2_module();
        let mut player = Player::from_slice(&data, SAMPLE_RATE).unwrap();
        assert_eq!(player.format(), Format::Rad);
        player.set_max_loops(Some(1));

        let mut buf = [0i16; 2 * 2_400];
        player.fill(&mut buf);
        assert!(player.chip().is_opl3_mode());
        assert_eq!(player.chip().four_op_mask(), 1 << 3);
        assert!(player.chip().channel_state(0).unwrap().key_on);
        assert!(player.chip().channel_state(9).unwrap().is_four_op);
        assert!(buf.iter().any(|&s| s.abs() > 200));

        while !player.is_finished() {
            player.fill(&mut buf);
        }
        assert_eq!(player.loop_count(), 1);
    }
}
