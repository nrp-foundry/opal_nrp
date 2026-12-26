# Architecture Overview — opal_nrp

> Keep this document concise and high-signal so any engineer or coding agent can understand the system in one read. Update it when boundaries or data flows change.

## System Summary

`#![no_std]` + `alloc` hardware FM synth emulator: `src/lib.rs` and `src/tables.rs` implement the cycle/sample-accurate YMF262 OPL3 core, while `src/music/` parses and schedules DRO, IMF/WLF, HSC, CMF, RAD, and VGM/VGZ soundtracks.

## Components & Boundaries

| Component | Location | Responsibility |
| :--- | :--- | :--- |
| _TBD_ | _TBD_ | _Populate as core modules are created._ |

## Key Invariants & Contracts

Zero default dependencies, `#![forbid(unsafe_code)]`, `#![no_std]` + `alloc` compatibility across all features, bounded music-file parsing/looping, and sample-for-sample parity with `opal` 3.0.0.

## External Integrations & Data Stores

- _List external APIs, databases, queues, or third-party services as they are added._

## Decision History

Significant architectural choices are recorded in [`docs/decisions/`](./decisions/0000-template.md).
