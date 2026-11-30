# Changelog

## 0.3.0

- **Reality AdLib Tracker modules.** Added playback of RAD v1.0 and v2.1 modules, with the
  `rad_synth` example.

- **`#![no_std]` targets checked in CI, and fuzzing.** CI now builds with default features
  off for `thumbv7em-none-eabihf` and `wasm32-unknown-unknown`. Added `cargo fuzz` targets
  (`fuzz/`) and a `fuzz_smoke` test, and docs.rs now builds with every feature.

- The repository moved to <https://github.com/nrp-foundry/opal_nrp>.

## 0.2.0

- **New music formats, seeking and chip inspection.** `music::Player` now plays DOSBox DRO
  v2.0 captures, Creative Music Format (`Format::Cmf`) files, and VGM logs (`Format::Vgm`,
  plus `.vgz` with the optional `vgz` feature via `miniz_nrp`), and gains `from_slice`,
  `rewind`, `seek_frames`, `loop_count` and `set_max_loops`. `Opal` adds register and
  channel/operator state inspection (`register`, `registers`, `channel_state`,
  `operator_state`), per-channel muting, `reset`, `fill_planar_f32`, and save-state
  `to_bytes` / `from_bytes`.

- **`#![no_std]` out of the box.** The crate now builds with `#![no_std]` and `alloc` with
  zero default dependencies.

- **Faster synthesis and player fixes.** Silent operators skip sine and exponent ROM lookups,
  native-rate rendering uses a direct fast path, `Player` bulk-fills wait and tail spans, and
  `Player::fill` / `fill_f32` now reset the zero-delay stall counter whenever a wait occurs so
  long songs with >1,024 cumulative zero-delay register writes play to completion.

- Output is unchanged, checked against opal 3.0.0 across synthetic register programs and
  bundled music tracks.

## 0.1.0

- First release: a native port of [opal](https://github.com/RealBitdancer/opal) 3.0.0, the
  YMF262 (OPL3) emulator by Bitdancer, with `Opal::new`, `write`, `write_buffered`, `flush`,
  `pan`, `sample` and `status` for opal's eight functions, and `fill` and `fill_f32` to fill
  an audio buffer.

- **Music files.** `music::Player` plays DOSBox's DRO captures, id Software's IMF and WLF
  music, and HSC-Tracker modules, ported from opal's example player;
  `examples/player.rs` plays one into a `.wav` file.

- **Checked against opal.** Every sample and status read matches opal's on synthetic
  register programs, and every sample of the player's on made-up and damaged music files and
  opal's bundled HSC tracks (see [Verification](docs/verification.md)).

- **Faster than opal.** The routing is worked out when registers are written rather than at
  every sample (see [Performance](docs/performance.md)).

- **No visualiser state.** opal's public channel and operator fields are not ported (see the
  [Guide](docs/guide.md#differences-from-opal)).
