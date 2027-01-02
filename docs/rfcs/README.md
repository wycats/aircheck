# aircheck RFCs

Staged design proposals and architecture map for `aircheck`. Everyday present-tense contracts and verified ATSC 1.0 protocol facts live in [`docs/canon/`](../canon/README.md); tactical spikes and PER records live in [`docs/per/`](../per/README.md). See [`INDEX.md`](INDEX.md) for the stage-grouped listing.

## Current Epic: Executable Canon Readiness & Broadcast Truth Design

- **RFC 0002 (`accepted → available`):** [0002-executable-canon.md](0002-executable-canon.md) — executable invariant suite, `SchedulePriors`, station capability profiles, and daily `aircheck audit` + webhook alerting running live in production; ready for Stage 3 Readiness Steering (alongside sibling Stage 3 [0001-metadata-corpus-collector.md](0001-metadata-corpus-collector.md) `available → recommended` freeze).
- **RFC 0003 (`proposal → accepted`):** [0003-broadcast-truth-signals.md](0003-broadcast-truth-signals.md) — pure sans-I/O `aircheck-truth` streaming broadcast-state engine (`TruthEvent` + `TruthTimeline` + honest `CoverageClass`) with thin `.edl` commercial-cut export (`aircheck truth`) and live sports-overrun / preemption watching (`aircheck watch`).

## Recently Available

- **RFC 0001 (`available`):** [0001-metadata-corpus-collector.md](0001-metadata-corpus-collector.md) — four-crate Rust workspace (`aircheck-wire`, `aircheck-corpus`, `aircheck-tuner`, `aircheck-cli`) running Wave-2 pixel-free ATSC 1.0 capture in production, validated across `>375M` packets in [`docs/per/0003`](../per/0003-five-tower-multi-network-audit.md) through [`docs/per/0005`](../per/0005-nye-vanc-splice-and-pbs-audit.md).

## Next Epic

Once `0003-broadcast-truth-signals` proves out pixel-free commercial cuts and live overrun/preemption detection in daily use, evaluate promoting [ideas/dvr-drop-in-adapters.md](ideas/dvr-drop-in-adapters.md) (enriched XMLTV / transparent tuner proxy) or [ideas/positioned-caption-pipeline.md](ideas/positioned-caption-pipeline.md).

## Architecture Map

### Acquisition & Corpus

- [0001-metadata-corpus-collector.md](0001-metadata-corpus-collector.md) — Pixel-free ATSC 1.0 metadata capture from live RF multiplexes and recorded MPEG-TS files.

### Executable Canon & Verification

- [0002-executable-canon.md](0002-executable-canon.md) — Unified parameterized broadcast invariants, `SessionContext` prior sidecars, station capability profiles, and `aircheck audit`.

### Broadcast Truth & Analysis

- [0003-broadcast-truth-signals.md](0003-broadcast-truth-signals.md) — Pure sans-I/O broadcast-state engine (`TruthEvent` + `TruthTimeline`), pixel-free commercial-cut export, and live overrun/preemption watching.
- [ideas/positioned-caption-pipeline.md](ideas/positioned-caption-pipeline.md) — Lossless CEA-708 / EIA-608 caption geometry extraction and positioned subtitle export.

### DVR Integration

- [ideas/dvr-drop-in-adapters.md](ideas/dvr-drop-in-adapters.md) — Incremental drop-in adapters (commercial markers, enriched XMLTV, transparent HDHomeRun proxy).
