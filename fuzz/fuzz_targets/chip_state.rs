#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use opal_nrp::Opal;

fuzz_target!(|data: &[u8]| {
    // 1. Untrusted snapshot decoding + roundtrip invariant.
    if let Some(mut restored) = Opal::from_bytes(data) {
        let reencoded = restored.to_bytes();
        let again = Opal::from_bytes(&reencoded).expect("valid snapshot must roundtrip");
        assert_eq!(restored, again);
        let mut buf = [0i16; 2 * 16];
        restored.fill(&mut buf);
    }

    // 2. Arbitrary register program + snapshot roundtrip invariant.
    let mut chip = Opal::new(22_050);
    for chunk in data.chunks(3).take(128) {
        match chunk {
            [hi, lo, val] => {
                let reg = u16::from_le_bytes([*lo, *hi]);
                if hi & 0x80 != 0 {
                    chip.write_buffered(reg, *val);
                } else {
                    chip.write(reg, *val);
                }
            }
            [ch, pan] => chip.pan(u16::from(*ch), *pan),
            [mute] => chip.set_channel_muted(usize::from(*mute & 0x1F), *mute & 0x80 != 0),
            _ => {}
        }
    }
    let mut pre = [0i16; 2 * 16];
    chip.fill(&mut pre);

    let snapshot = chip.to_bytes();
    let mut copy = Opal::from_bytes(&snapshot).expect("live chip state must serialize cleanly");
    assert_eq!(chip, copy);

    let (mut a, mut b) = ([0i16; 2 * 16], [0i16; 2 * 16]);
    chip.fill(&mut a);
    copy.fill(&mut b);
    assert_eq!(a, b);
});
