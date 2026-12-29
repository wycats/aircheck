# aircheck RFCs

Staged design proposals and architecture map for `aircheck`. Everyday present-tense contracts and verified ATSC 1.0 protocol facts live in [`docs/canon/`](../canon/README.md); tactical spikes and PER records live in [`docs/per/`](../per/README.md). See [`INDEX.md`](INDEX.md) for the stage-grouped listing.

## Current Epic: Ground-Truth Metadata Corpus

- **RFC 0001 (`proposal → accepted`):** [0001-metadata-corpus-collector.md](0001-metadata-corpus-collector.md) — settle the capture sources, pixel-free event schema, storage layout, and tuner-politeness contract so we can record weeks of real ATSC 1.0 broadcast metadata before designing downstream truth rules or DVR drop-ins.

## Next Epic

Once RFC 0001 is collecting real multi-station data, use empirical findings from the corpus to select the next Stage 0 → Stage 1 promotion (likely [ideas/broadcast-truth-signals.md](ideas/broadcast-truth-signals.md)).

## Architecture Map

### Acquisition & Corpus

- [0001-metadata-corpus-collector.md](0001-metadata-corpus-collector.md) — Pixel-free ATSC 1.0 metadata capture from live RF multiplexes and recorded MPEG-TS files.

### Broadcast Truth & Analysis

- [ideas/broadcast-truth-signals.md](ideas/broadcast-truth-signals.md) — Fusing EPG/PSIP priors with upstream XDS, caption mode/geometry, and audio metadata for Accurate Recording.
- [ideas/positioned-caption-pipeline.md](ideas/positioned-caption-pipeline.md) — Lossless CEA-708 / EIA-608 caption geometry extraction and positioned subtitle export.

### DVR Integration

- [ideas/dvr-drop-in-adapters.md](ideas/dvr-drop-in-adapters.md) — Incremental drop-in adapters (commercial markers, enriched XMLTV, transparent HDHomeRun proxy).
