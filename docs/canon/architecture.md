# Aircheck Workspace & Executable Canon Architecture

Present-tense architectural reference for `aircheck`'s settled corpus-acquisition layer ([RFC 0001](../rfcs/0001-metadata-corpus-collector.md), `recommended`) and executable broadcast-canon layer ([RFC 0002](../rfcs/0002-executable-canon.md), `available`). Protocol and broadcast-signal laws live in [`atsc-wire-baseline.md`](atsc-wire-baseline.md) and [`broadcast-signal-invariants.md`](broadcast-signal-invariants.md).

## Workspace Crates

`aircheck` is a Rust 2024 workspace (`resolver = "3"`) organized around a strict separation between pure sans-I/O protocol decoding, durable corpus storage, executable invariant auditing, network tuner acquisition, and the CLI boundary:

| Crate | Responsibility | I/O Boundary |
|---|---|---|
| `aircheck-wire` | MPEG-TS demuxing, PSI/PSIP (`PAT`/`PMT`/`PMT 0x87`/`STT`/`TVCT`/`MGT`/`EIT`/`ETT`), MPEG-2 anchor-interval picture reordering, `EIA-608` / `XDS` / `CEA-708`, `DTG1` AFD, `AC-3` headers, and `SCTE-35` parsing | Pure sans-I/O (`&[u8]` -> `WireRecord`); zero network, disk, or async dependencies |
| `aircheck-corpus` | `SessionManifest` (`session.json`), `CorpusRecord` / `CorpusEvent` envelope, `VchipSilenceTracker` (`XdsSilence`/`XdsResumed`), zstd-compressed JSONL sinks (`events.jsonl.zst`), tolerant streaming reader, and offline `replay_session` | Local filesystem / zstd serialization |
| `aircheck-tuner` | HDHomeRun HTTP discovery/status, unlocked port `65001` UDP/RTP capture with hardware PID filtering (`auto`, `auto:all`, `full`, or explicit ranges), and polite contention yield | Network I/O |
| `aircheck-invariants` | `SchedulePriors` / `SessionContext` (`context.json`), `StationProfileSet` (`profiles.json`), `SessionFactsAccumulator`, executable `Invariant` registry, profile drift comparator, and Active Falsification Queue accumulators | Pure offline computation over `CorpusRecord` streams + thin JSON file loaders; zero network or tuner dependencies |
| `aircheck-cli` | `aircheck` binary exposing `ingest`, `capture`, `survey`, `summary`, `replay`, `inspect`, `timeline`, and `audit` | CLI process boundary and local file/tuner I/O |

## Acquisition & Corpus Contract

- **Reversible wire capture:** Every archived session directory contains `session.json` (`SessionManifest`, including `capture_scope`, `aircheck_version`, `git_sha`, `parser_version`, and packet/byte counters) alongside `events.jsonl.zst` (periodic concatenated zstd frames readable incrementally via `iter_records_tolerant`).
- **Dual representation:** Structural events store both typed decoded fields and compact raw wire payload bytes so `aircheck replay` can re-decode historical corpora under newer parsers without re-tuning an antenna.
- **Explicit clock domains (`INV-104`):** Media-relative deltas use signed 33-bit `pts_90khz` (`aircheck_wire::pts_delta_90khz` / `pts_delta_secs`). Host wall-clock `observed_at_utc_ms` and broadcast `stt_utc_ms` are stored independently and never mixed into sub-second media deltas.
- **Unlocked passive capture:** `aircheck capture` and `aircheck survey` stream raw 8VSB multiplexes via HDHomeRun's unlocked UDP port `65001` without acquiring a tuner lock, yielding politely if a household DVR claims the tuner.

## Executable Canon & Audit Contract

- **Signal Preservation Axiom:** `aircheck-invariants` keeps **fallible schedule priors** (`SchedulePriors`: optional external EPG sidecar paired with always-synthesized on-wire `PSIP EIT/ETT`), **station physical capability baselines** (`StationProfileSet` / `ProgramProfile`), and **observed wire evidence** (`SessionFacts`) strictly separated. Material conflicts between external EPG and on-wire `PSIP EIT` surface explicitly as `PriorDisagreement` rather than silently overwriting either source.
- **Single predicate path:** Every invariant in `aircheck_invariants::default_registry()` evaluates the exact same typed `SessionFacts` over both synthetic `proptest` timelines (`crates/aircheck-invariants/tests/canon_proptests.rs`) and real archived corpus sessions (`aircheck audit`).
- **Profile & RF drift detection:** `aircheck audit` compares observed multiplex and program traits (`stt_skew_ms`, `xds_ad_bus`, `afd_mode`, `clw_profile`, `cea708_profile`, `audio_tracks`, and sustained `TunerTelemetry` `rf_telemetry_step_drop` events) against `profiles.json`, emits candidate profile stubs for clean unprofiled sessions via `--emit-profiles`, and tracks Active Falsification Queue progress across sessions.
- **CLI exit codes (`aircheck audit`):**
  - `0` — Clean (all applicable invariants passed, zero drift).
  - `1` — Runtime, I/O, CLI usage, or JSON schema error.
  - `2` — One or more Tier-1 `FAIL` verdicts.
  - `3` — Zero Tier-1 `FAIL`, one or more Tier-2/Tier-3 `ANOMALY` verdicts.
  - `4` — Zero `FAIL` and zero `ANOMALY`, one or more profile/RF `DRIFT` findings (or `CONTEXT_SUSPECT` / `UNVERIFIED_RF` under `--strict`).
