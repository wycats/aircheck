# aircheck RFCs

Staged design proposals and architecture map for `aircheck`. Everyday present-tense contracts and verified ATSC 1.0 protocol facts live in [`docs/canon/`](../canon/README.md); tactical spikes and PER records live in [`docs/per/`](../per/README.md). See [`INDEX.md`](INDEX.md) for the stage-grouped listing.

## Current Epic: Executable Broadcast Canon

- **RFC 0002 (`accepted`):** [0002-executable-canon.md](0002-executable-canon.md) — unify `aircheck`'s living canon into executable, parameterized invariant predicates (`SessionContext` prior sidecars, station capability profiles, shared `proptest` synthetic + real corpus evaluation, and `aircheck audit`) so daily multi-tower captures continuously stress-test and lock in broadcast assumptions.

## Recently Available

- **RFC 0001 (`available`):** [0001-metadata-corpus-collector.md](0001-metadata-corpus-collector.md) — four-crate Rust workspace (`aircheck-wire`, `aircheck-corpus`, `aircheck-tuner`, `aircheck-cli`) running Wave-2 pixel-free ATSC 1.0 capture in production, validated across `176.3M` packets in [`docs/per/0003`](../per/0003-five-tower-multi-network-audit.md) and [`docs/per/0004`](../per/0004-primetime-xds-and-afd-audit.md).

## Next Epic

Once `0002-executable-canon` is running daily drift and Active Queue validation across multi-tower corpora, promote [ideas/broadcast-truth-signals.md](ideas/broadcast-truth-signals.md) to Stage 1 (`0003`) on top of the battle-tested `SessionContext`, station profiles, and signal extractors.

## Architecture Map

### Acquisition & Corpus

- [0001-metadata-corpus-collector.md](0001-metadata-corpus-collector.md) — Pixel-free ATSC 1.0 metadata capture from live RF multiplexes and recorded MPEG-TS files.

### Executable Canon & Verification

- [0002-executable-canon.md](0002-executable-canon.md) — Unified parameterized broadcast invariants, `SessionContext` prior sidecars, station capability profiles, and `aircheck audit`.

### Broadcast Truth & Analysis

- [ideas/broadcast-truth-signals.md](ideas/broadcast-truth-signals.md) — Fusing EPG/PSIP priors with upstream XDS, caption mode/geometry, and audio metadata for Accurate Recording.
- [ideas/positioned-caption-pipeline.md](ideas/positioned-caption-pipeline.md) — Lossless CEA-708 / EIA-608 caption geometry extraction and positioned subtitle export.

### DVR Integration

- [ideas/dvr-drop-in-adapters.md](ideas/dvr-drop-in-adapters.md) — Incremental drop-in adapters (commercial markers, enriched XMLTV, transparent HDHomeRun proxy).
