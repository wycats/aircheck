# aircheck

Typed Rust tooling for **North American ATSC 1.0 over-the-air broadcast observation, metadata corpus capture, and broadcast-truth analysis**.

## Why `aircheck`?

Consumer DVRs in North America have largely accepted two decades of folklore: that ATSC 1.0 broadcasts carry no reliable structural metadata, forcing heavy video-decode commercial detection and blind manual padding whenever live sports run over or local stations swap in breaking news.

In reality, regulatory mandates (FCC V-Chip) and broadcast syndication mechanics leak rich, non-visual ground truth directly onto the unencrypted ATSC 1.0 wire:

- **Over-the-air PSIP (`PID 0x1FFB`, `EIT`/`ETT`)** on the raw RF multiplex carries accurate GPS time (`STT`), channel maps (`TVCT`), and minute-accurate local schedules.
- **Station-level `PMT 0x87` vs. upstream-feed `XDS 0x01:0x05`** separates wall-clock station automation from the syndicated program's own embedded V-Chip feed (which drops cleanly during live sports overruns, local news swaps, and local ad splices).
- **ATSC A/53 `GA94` closed captions (EIA-608 + CEA-708)** carry captioning mode (`pop-on` vs. `roll-up`), deliberate screen positioning (`PAC` rows/indents and CEA-708 `DefineWindow` anchor grids), and program semantics.

`aircheck` starts small: capturing real, pixel-free metadata corpora from live RF multiplexes and recorded MPEG-TS streams so every downstream protocol model, verification rule, and DVR integration is grounded in observed broadcast data rather than guesswork.

## Project Layout

- `docs/canon/` — Present-tense reference and observed ATSC 1.0 wire baseline.
- `docs/rfcs/` — Staged RFC corpus ([`README.md`](docs/rfcs/README.md), [`INDEX.md`](docs/rfcs/INDEX.md), [`ideas/`](docs/rfcs/ideas/)).
- `docs/per/` — Tactical investigation notes, spikes, and PER cycle records.
- `crates/` — Rust workspace crates (added as accepted RFCs enter Stage 2).

## Privacy & Separation

`aircheck` is a public, generic Rust project. Household-specific IPs, tuner endpoints, credentials, and raw captured corpora belong outside this repository (and local `captures/` / `corpus/` paths are gitignored).
