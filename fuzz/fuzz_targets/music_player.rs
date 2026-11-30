#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use opal_nrp::music::Player;

fuzz_target!(|data: &[u8]| {
    if data.len() > 65_536 {
        return;
    }

    if let Ok(mut player) = Player::from_slice(data, 11_025) {
        player.set_max_loops(Some(1));
        let mut buf = [0i16; 2 * 128];
        for _ in 0..8 {
            if player.is_finished() {
                break;
            }
            player.fill(&mut buf);
        }
        player.seek_frames(64);
        player.rewind();
        player.fill(&mut buf[..64]);
    }

    let names = ["fuzz.rad", "fuzz.dro", "fuzz.cmf", "fuzz.vgm", "fuzz.hsc", "fuzz.imf"];
    let name = names[data.first().copied().unwrap_or(0) as usize % names.len()];
    if let Ok(mut player) = Player::new(name, data.to_vec(), 8_000) {
        player.set_max_loops(Some(0));
        let mut buf = [0f32; 2 * 64];
        player.fill_f32(&mut buf);
    }
});
