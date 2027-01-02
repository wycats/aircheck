# aircheck RFCs

Staged design proposals and architecture map for `aircheck`. Everyday present-tense contracts and verified ATSC 1.0 protocol facts live in [`docs/canon/`](../canon/README.md); tactical spikes and PER records live in [`docs/per/`](../per/README.md). See [`INDEX.md`](INDEX.md) for the stage-grouped listing.

## Current Epic: Broadcast Truth Signals & Accurate Recording

- **RFC 0003 (`accepted → available`):** [0003-broadcast-truth-signals.md](0003-broadcast-truth-signals.md) — pure sans-I/O `aircheck-truth` streaming broadcast-state engine (`TruthEvent`, `TruthTimeline` with `TargetAiringWindow` & per-break `UnverifiedWindow`, honest `CoverageClass`) plus DVR-agnostic `aircheck truth` (`.edl`/JSON) and single-process `aircheck watch --out` CLI consumers.
- **RFC 0002 (`available → recommended`):** [0002-executable-canon.md](0002-executable-canon.md) — executable invariant suite, `SchedulePriors`, station capability profiles, and daily `aircheck audit` + webhook alerting running in production; observe multi-week drift and Active Queue behavior before freezing at Stage 4.

## Settled Practice (Stage 4)

- **RFC 0001 (`recommended`):** [0001-metadata-corpus-collector.md](0001-metadata-corpus-collector.md) — frozen historical rationale for `aircheck`'s pixel-free ATSC 1.0 corpus pipeline (validated across `>375M` packets in [`docs/per/0003`](../per/0003-five-tower-multi-network-audit.md)–[`docs/per/0005`](../per/0005-nye-vanc-splice-and-pbs-audit.md)); everyday contracts live in [`docs/canon/architecture.md`](../canon/architecture.md) and [`docs/canon/atsc-wire-baseline.md`](../canon/atsc-wire-baseline.md).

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
