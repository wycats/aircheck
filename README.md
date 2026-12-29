# aircheck

Typed Rust tooling for **North American ATSC 1.0 over-the-air broadcast observation, metadata corpus capture, and broadcast-truth analysis**.

## Why `aircheck`?

Consumer DVRs in North America have largely accepted two decades of folklore: that ATSC 1.0 broadcasts carry no reliable structural metadata, forcing heavy video-decode commercial detection and blind manual padding whenever live sports run over or local stations swap in breaking news.

In reality, regulatory mandates (FCC V-Chip) and broadcast syndication mechanics leak rich, non-visual ground truth directly onto the unencrypted ATSC 1.0 wire:

- **Over-the-air PSIP (`PID 0x1FFB`, `EIT`/`ETT`)** on the raw RF multiplex carries accurate GPS time (`STT`), channel maps (`TVCT`), and minute-accurate local schedules.
- **Station-level `PMT 0x87` vs. upstream-feed `XDS 0x01:0x05`** separates wall-clock station automation from the syndicated program's own embedded V-Chip feed (which drops cleanly during live sports overruns, local news swaps, and local ad splices).
- **ATSC A/53 `GA94` closed captions (EIA-608 + CEA-708)** carry captioning mode (`pop-on` vs. `roll-up`), deliberate screen positioning (`PAC` rows/indents and CEA-708 `DefineWindow` anchor grids), and program semantics.

`aircheck` starts small: capturing real, pixel-free metadata corpora from live RF multiplexes and recorded MPEG-TS streams so every downstream protocol model, verification rule, and DVR integration is grounded in observed broadcast data rather than guesswork.

## Workspace Crates

- [`crates/aircheck-wire`](crates/aircheck-wire/) — Pure sans-I/O ATSC 1.0 MPEG-TS demuxer, PSI/PSIP (`PAT`, `PMT 0x87`, `STT`, `TVCT`, `MGT`, `EIT`, `ETT`, `SCTE-35`), MPEG-2 Open/Closed GOP reorderer, EIA-608/XDS, CEA-708 `DefineWindow`, `DTG1` AFD, and AC-3 header parser.
- [`crates/aircheck-corpus`](crates/aircheck-corpus/) — Uniform `CorpusRecord` envelope, session manifests, and the reversible `CorpusSink` storage seam (initially `session.json` + `events.jsonl.zst`).
- [`crates/aircheck-tuner`](crates/aircheck-tuner/) — SiliconDust HDHomeRun native TCP port `65001` unlocked UDP client with hardware PID filtering and safe preemption cleanup, plus HTTP `:5004` streaming and status discovery.
- [`crates/aircheck-cli`](crates/aircheck-cli/) — `aircheck` binary (`ingest`, `capture`, `summary`, `timeline`, `inspect`, `replay`).

## Quick Start

```sh
# Ingest a recorded MPEG-TS file or HTTP recording stream into a compact corpus
cargo run --release -p aircheck-cli -- ingest ./recording.ts --out ./corpus/sample

# Passively capture a live raw RF multiplex (unlocked port 65001 UDP or explicit HTTP :5004)
cargo run --release -p aircheck-cli -- capture --tuner http://tuner.local --rf 24 --duration 60 --out ./corpus/rf24

# Run continuously with hourly session rotation and polite primary-DVR preemption backoff
cargo run --release -p aircheck-cli -- capture --tuner http://tuner.local --rf 24 --duration 0 --rotate-secs 3600 --out ./corpus/rf24

# Summarize, render a readable timeline, inspect, or offline-replay captured wire events
cargo run --release -p aircheck-cli -- summary ./corpus/sample
cargo run --release -p aircheck-cli -- timeline ./corpus/sample --from-sec 280 --to-sec 460
cargo run --release -p aircheck-cli -- inspect ./corpus/sample --kind xds_packet --limit 20
cargo run --release -p aircheck-cli -- replay ./corpus/sample --out ./corpus/sample-replayed
```

A multi-stage [`Containerfile`](Containerfile) is included for running unattended captures under Podman or Docker (use `--network=host` for unlocked port `65001` UDP reception).

## Project Layout

- `docs/canon/` — Present-tense reference and observed ATSC 1.0 wire baseline.
- `docs/rfcs/` — Staged RFC corpus ([`README.md`](docs/rfcs/README.md), [`INDEX.md`](docs/rfcs/INDEX.md), [`ideas/`](docs/rfcs/ideas/)).
- `docs/per/` — Tactical investigation notes, spikes, and PER cycle records.
- `crates/` — Rust 2024 workspace crates implementing accepted RFCs.

## Privacy & Separation

`aircheck` is a public, generic Rust project. Household-specific IPs, tuner endpoints, credentials, and raw captured corpora belong outside this repository (and local `captures/` / `corpus/` paths are gitignored).
