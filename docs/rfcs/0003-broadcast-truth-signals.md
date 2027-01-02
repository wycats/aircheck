---
stage: accepted
---

# RFC: Broadcast Truth Signals & Accurate Recording

## Summary

This RFC turns `aircheck`'s empirically validated broadcast canon into a real-time and retrospective broadcast-state classifier. It introduces one pure sans-I/O library crate, `crates/aircheck-truth`, exposing a unified streaming state machine (`BroadcastTruthEngine`) driven by the same `CorpusRecord` stream used offline in `aircheck-corpus` and live in `aircheck capture`. Keeping fallible schedule priors (`SchedulePriors`), station capability profiles (`StationProfileSet`), and observed in-band wire evidence strictly separated, `BroadcastTruthEngine` produces two complementary views over the same signal trackers: a zero-latency append-only `TruthEvent` stream for live DVR control (sports overruns and schedule preemptions) and a retrospective finalized `TruthTimeline` (`ProgramSegment`, `BreakSpan`, optional `TargetAiringWindow`, and per-break `UnverifiedWindow` blind-spot bounds) for pixel-free commercial-cut export and target-show trimming.

To keep `aircheck` strictly DVR-agnostic while laying the foundation for a future native DVR to embed `aircheck-wire`, `aircheck-tuner`, and `aircheck-truth` in-process, this RFC pairs the core library with two thin CLI consumers in `aircheck-cli`: an offline commercial-cut and target-trim exporter (`aircheck truth`) speaking standard `.edl` and JSON gated by an explicit `CoverageClass` (`exit 5` below threshold), and a single-process live watcher (`aircheck watch`) that emits NDJSON events, fires LAN `http://` webhooks or `--exec` hooks on `Confidence::High` schedule shifts, and can tee live captures simultaneously to disk (`--out`).

```sh
# 1. Export pixel-free commercial cuts from a completed capture (with honest coverage gating)
aircheck truth ./corpus/2027-01-01/affiliate-a-quiz \
  --profiles ./market-profiles.json \
  --format edl \
  --min-coverage full
```

```text
290.98	441.20	0
716.88	937.76	0
1388.06	1638.88	0
```
*(Coverage metadata such as `coverage: full (xds_ad_bus=injects_none, clw_profile=multi_service_splice_flush)` is written to `stderr` so `stdout` stays valid MPlayer/Kodi/Plex/Channels `.edl` unconditionally.)*

```sh
# 2. Watch a live RF multiplex for sports overruns and preemptions
aircheck watch --tuner http://tuner.local --rf 30 \
  --profiles ./market-profiles.json \
  --context ./evening-guide.json \
  --webhook http://dvr-helper.local/hooks/aircheck
```

```json
{"seq":14,"program":3,"virtual_channel":"10.1","kind":"regime_entered","regime":"live_overrun","confidence":"high","pts_90khz":639901200,"rel_secs":90.0,"evidence":[{"kind":"sustained_roll_up","rows":3,"duration_secs":90},{"kind":"xds_rating_state","rating":"None"}]}
{"seq":15,"program":3,"virtual_channel":"10.1","kind":"regime_entered","regime":"program_active","confidence":"high","pts_90khz":729388200,"rel_secs":1084.3,"evidence":[{"kind":"xds_rating_transition","from":"None","to":"TV-G"},{"kind":"roll_up_transition","from_rows":3,"to_mode":"pop_on"}]}
```

On high-coverage affiliates, this eliminates full-video MPEG-2 decoding for commercial detection while giving North American ATSC 1.0 DVRs an Accurate Recording signal that static cloud guides cannot provide. On lower-coverage feeds where legal caption exemptions leave structural blind spots, `aircheck-truth` reports its coverage boundary honestly so downstream DVRs keep their existing fallback instead of shipping clipped breaks.

## Motivation

North American ATSC 1.0 terrestrial television lacks an equivalent to Europe's DVB-EIT Running Status ("Accurate Recording") flag. Consumer DVRs therefore depend on two mechanisms that both fail in predictable ways during ordinary evening viewing.

The first failure hits recording schedules. Static cloud EPG feeds (such as Gracenote or XMLTV) are published hours or days in advance, and local station `PMT` descriptor `0x87` (the MPEG Program Map Table's local V-Chip advisory) is driven by the same planned traffic grid (`INV-102`). When an afternoon basketball or football game runs eighteen minutes long, `PMT 0x87` flips to `TV-G` right on the top of the hour while the live game is still on the air. When a holiday parade or breaking news bulletin preempts weekday programming, cloud EPG often stays frozen on the regular weekday title even after the local PSIP (Program and System Information Protocol) generator updates `EIT` (`PER 0005`). A DVR trusting static guide times either records the wrong show or chops off the final eighteen minutes of the delayed episode.

The second failure hits commercial detection. To let viewers skip ad breaks, consumer DVRs run Comskip or similar video-and-audio heuristics that decode gigabytes of MPEG-2 frames per hour, burning sustained CPU and disk I/O to infer cuts from black frames, aspect shifts, and network logo bugs. Yet across more than `375M` packets spanning six physical RF multiplexes and a channel-sharing partner ([`PER 0002`](../per/0002-empirical-wire-findings.md) through [`PER 0005`](../per/0005-nye-vanc-splice-and-pbs-audit.md)), `aircheck` has already shown that the unencrypted transport stream carries sub-second structural boundary signals right inside its lightweight metadata headers: upstream `XDS 0x01:0x05` (Extended Data Services) V-Chip transitions and `XdsSilence`/`XdsResumed` liveness (`INV-204`, `INV-302`, `INV-303`, `INV-309`), single-cue `EIA-608 PaintOn -> PopOn` commercial openers (unbuffered caption openers reverting to buffered pop-on mode when speech starts with less than one second of pre-roll, `INV-202`), station-specific `s1..s6 CEA-708 CLW(0xFF)` (ClearWindows across all six caption services) local splice-flushes and syndicated barter-pod entries (`INV-305`), `DTG1` AFD (Active Format Description) `8 <-> 0` local playout inserts (`INV-308`), live `RollUp -> PopOn|PaintOn` transitions (`INV-304`), and Spanish `CEA-708 Service 2/3` break silence (`INV-309`).

The reason nobody can simply wire those signals together with a handful of `if` statements is that our field studies also uncovered every way naive broadcast rules misfire:

- Broadcasters do not share one uniform signal matrix (`INV-201`), and even a single transmitter does not have one static `XDS` policy (`FALSIFIED-008`). Under the two-layer SDI VANC (Vertical Ancillary data) splice model (`INV-204`), on-air `XDS` is the superposition of the upstream feed and the local ad-insertion bus (`InjectsNone`, `SilentVanc`, or `UpstreamAbsent`).
- `PaintOn -> PopOn` marks zero pre-roll rather than commercial-ness (`INV-101`). Scripted drama Act returns and show-return bumpers emit the identical pulse on exact 30-second spacing (`INV-202`), while `47 CFR § 79.1` leaves local commercial reels largely uncaptioned (`INV-103`).
- Real playout automation introduces subtle edge effects: the tested FOX affiliate's episode-handoff production card restores `XDS -> TV-14` `+4.86s` after Episode 2 captions have already started (`INV-303`), syndicated return bumpers flip `XDS -> TV-G` `-18.8s` ahead of the first spoken line (`FALSIFIED-001`), live holiday countdowns hold `XDS = None` for `673s` (`INV-303`), national `RollUp(2)` commercials interrupt `PopOn` and `RollUp` pods across all four major networks (`INV-304`), and live musical specials fire `3.6 Hz` `CLW(0xFF)` screen-wipe trains (`INV-305`).

With [RFC 0001](0001-metadata-corpus-collector.md) capturing clean multi-tower corpora in production and [RFC 0002](0002-executable-canon.md) codifying these laws into executable invariants, `SchedulePriors`, and `StationProfileSet`, the empirical foundation is now strong enough to build a trustworthy broadcast-truth engine on top of it.

## Guide-Level Explanation

The design rests on three clean boundaries that keep broadcast reasoning honest, testable, and reusable across both offline recordings and live multiplexes.

### Three decoupled layers, one streaming engine, two views

First, following the **Signal Preservation Axiom** ([`docs/canon/broadcast-signal-invariants.md`](../canon/broadcast-signal-invariants.md)), the engine never collapses **fallible schedule priors** (`SchedulePriors`: optional external EPG paired with always-synthesized on-wire `PSIP EIT/ETT`), **station physical capability profiles** (`StationProfileSet` / `ProgramProfile`), and **observed in-band wire evidence** into a single overwritten state. Disagreement between independent sources is preserved as a first-class event: external EPG disagreeing with on-wire `PSIP EIT` signals a schedule preemption, while `PMT 0x87` flipping on schedule against sustained `RollUp` + `XDS = None` signals a live overrun.

Second, a single pure sans-I/O crate, `crates/aircheck-truth`, exposes `BroadcastTruthEngine` over the same `CorpusRecord` stream produced by `aircheck ingest` offline and `aircheck capture` live. Driving one state machine produces **two complementary views**:

1. **A real-time incremental `TruthEvent` stream** emitted as records arrive. It answers "what is airing right now?" with low latency so a live watcher can extend a recording during a sports overrun or detect a breaking preemption before the scheduled slot expires.
2. **A retrospective finalized `TruthTimeline`** emitted when a session finishes (or on bounded lookahead windows). It uses backward-looking anchors that are inherently unavailable at the exact millisecond an event begins, such as back-dating a `SilentVanc` break start by `30s` using `XdsSilence.last_vchip_pts_90khz`, confirming a `CLW(0xFF)` syndicated barter-pod entry against an `XDS -> None` avail `60s` later, pairing a `< 1s` `XDS` micro-blink with its surrounding splice, or clamping a production-card `XDS` restoration lag back to early caption onset.

Third, `aircheck` remains strictly DVR-agnostic. Two thin consumers sit in `aircheck-cli` outside the core library: an offline exporter (`aircheck truth`) speaking pure `.edl` and structured JSON (so temporary third-party DVR push glue stays in companion scripts while a future native DVR can embed `aircheck-truth` directly), and a single-process live watcher (`aircheck watch`) that emits NDJSON, triggers LAN `http://` webhook or `--exec` hooks on `Confidence::High` schedule shifts, and optionally tees the live multiplex to corpus storage (`--out`) without taking a second tuner lock.

```text
  Offline .ts / events.jsonl.zst       Live port 65001 / HTTP capture
               │                                    │
               │                        ┌───────────┴──────────┐
               │                        ▼                      ▼ (optional --out tee)
               │              CorpusRecord stream        JsonlZstdSink
               └──────────────┐         │               (corpus archive)
                              ▼         ▼
                    CorpusRecord stream (signed 33-bit PTS)
                                  │
   SchedulePriors ────────────────┼───▶ ┌─────────────────────────────┐
   (ExternalEpg + live PSIP EIT)  │     │   crates/aircheck-truth     │
                                  │     │   BroadcastTruthEngine      │
   StationProfileSet ─────────────┘     │   (pure sans-I/O,           │
   (XdsAdBusMode, ClwProfile, AFD)      │    embeddable in native DVR)│
                                        └──────┬───────────────┬──────┘
                                               │               │
                        Real-time stream       │               │ Retrospective finalize()
                                               ▼               ▼
                                      Vec<TruthEvent>     TruthTimeline
                                  (LiveOverrun, Break,   (BreakSpan, UnverifiedWindow,
                                   Preempted, Active)     TargetAiringWindow, Coverage)
                                               │               │
                                               ▼               ▼
                                     Consumer 2: Live    Consumer 1: Cut Exporter
                                     Watcher (NDJSON     (pure .edl + --include-non-target,
                                     + LAN webhook/exec)  JSON, exit 5 fallback gate)
```

### Walking through one evening of broadcast truth

To see how both views work together without leaking heuristics across unrelated stations, follow one realistic evening across four scenes on different station profiles.

#### Scene 1: Ordinary syndicated quiz show on an `InjectsNone` + `MultiServiceSpliceFlush` affiliate

At `19:00`, an operator records a half-hour `TV-G` syndicated quiz show on `affiliate-a-hd` (`xds_ad_bus: injects_none`, `clw_profile: multi_service_splice_flush`). The show opens in `PopOn` with `XDS 0x01:0x05 = TV-G`, placing `BroadcastTruthEngine` in `ProgramActive` (`High` confidence).

At `t = 290.98s`, an isolated `s1..s6 CLW(0xFF)` burst fires while `XDS` stays `TV-G`, followed `0.6s` later by a `PaintOn -> PopOn` national commercial opening a 60-second syndicator barter pod (national ads bundled into the syndicated tape, `INV-305`). Real time sees the isolated `CLW` + `PaintOn` pair and enters `CommercialBreak` promptly. Sixty seconds later, a second `s1..s6 CLW(0xFF)` fires alongside `XDS -> None` as master control cuts to the affiliate-inserted local avail lasting `90s`, confirming the second half of the break (`INV-302`, `INV-303`). When `XDS` returns to `TV-G` and `PopOn` dialogue resumes `+0.2s` later, the engine returns to `ProgramActive`.

When the recording finishes, `finalize()` produces a `TruthTimeline` with three exact `BreakSpan` cuts, each anchored to signed 33-bit `pts_90khz` boundaries, and tags the session `CoverageClass::Full` because both national barter pods (`CLW` + `PaintOn`) and uncaptioned local avails (`XDS -> None` + `CLW`) are covered cleanly. The offline exporter writes a pure `.edl` file (which companion scripts or a native DVR consume directly) in less than a second without decoding a single MPEG-2 video frame.

#### Scene 2: Live sports overruns, padded-recording trimming, and schedule preemptions

The next evening, a live basketball broadcast runs eighteen minutes past `19:00` on `affiliate-a-hd`. Both `context.json` (`external_epg`) and local playout `PMT 0x87` dutifully flip to the `TV-G` syndicated quiz show at `19:00:00`.

`BroadcastTruthEngine` is watching the live RF multiplex. Instead of seeing `PopOn` and `XDS = TV-G`, it observes sustained `EIA-608 RollUp(3)` captions, `0` `PopOn` frames, and `XDS 0x01:0x05 = None`. Because `PMT 0x87` is classified as local schedule automation (`INV-102`) rather than upstream program truth, the engine ignores the `19:00:00` `PMT` flip and emits `TruthEvent { regime: LiveOverrun, confidence: High }` once the live contradiction persists past the overrun debounce floor (for example, `90s` past scheduled start, or earlier if `RollUp` was already active continuously across the hour boundary).

Consumer 2 (the live watcher) forwards that `LiveOverrun` event to the operator's webhook, which adds padding to the active DVR recording so the delayed quiz show will not be clipped. At `19:18:04`, master control cuts cleanly from the sports truck to the syndicated feed: `XDS` flips `None -> TV-G` and captions switch from `RollUp(3)` to `PopOn`. Within `+0.3s` (`INV-302`), the engine emits `ProgramActive` (`High` confidence), marking the true start of the quiz show in both the live stream and the finalized `ProgramSegment` timeline. Afterwards, when Consumer 1 analyzes that `78m` padded recording with `--target-title "Syndicated Quiz Show"` and `--include-non-target`, `TruthTimeline.target_window` pins the actual airing to `[18:04, 48:04]`, emitting `.edl` cuts for the `0:00–18:04` basketball lead-in, all three commercial breaks, and the `48:04–78:00` trailing show so playback starts cleanly on the show's opening cue with zero manual scrubbing or spoilers.

Schedule preemptions follow the same signal-preservation discipline. On a holiday morning when `external_epg` still schedules `"Weekday Morning Show"` while the station's on-wire `PSIP EIT` broadcasts `"138th Holiday Parade"`, `BroadcastTruthEngine` does not silently overwrite one guide with the other. It immediately emits `PriorDisagreementDetected` with `BroadcastRegime::SchedulePreempted`, preserving both titles (plus any observed upstream `XDS` program title) so a DVR automation knows the expected show was bumped without guessing whether the replacement matches the viewer's recording rule.

#### Scene 3: `SilentVanc` primetime drama with Spanish `Service 2/3` and Act-return wake pulses

At `21:00`, a rated `TV-14` scripted drama airs on `affiliate-b-hd` (`xds_ad_bus: silent_vanc`, `afd_mode: local_insert_toggles { nominal: 8, insert: 0 }`, `cea708_profile.active_services: [1, 2, 3]`). On a `SilentVanc` bus, the local plant never injects `XDS = None`; it simply stops transmitting Field-2 `XDS` when switching away from the show (`INV-204`).

At `t = 180.71s`, Commercial #1 opens with a clean `PaintOn -> PopOn` pulse (`0.80s` reversion). Live, `BroadcastTruthEngine` opens a `Medium`-confidence `CommercialBreak` immediately on `PaintOn`. Thirty seconds later (`211.81s`), `VchipSilenceTracker` emits `CorpusEvent::XdsSilence { last_vchip_pts_90khz: ~181.8s }`. Real time upgrades the active break to `High` confidence, while the retrospective timeline back-dates the break anchor cleanly against `PaintOn` (`180.71s`) and `last_vchip_pts_90khz` (`181.8s`). Mid-break, two `15.1s` `DTG1` AFD `8 -> 0 -> 8` pulses corroborate uncaptioned local inserts (`INV-308`), and Spanish `CEA-708 Service 2/3` stays completely silent across the entire `290s` pod (`INV-309`).

At `t = 467.434s`, Act 2 returns. On this drama pipeline, the first event is a 5-frame (`133.5 ms`) `PaintOn -> PAC -> "." -> EDM` (Preamble Address Code cursor positioning, single dot, Erase Displayed Memory) wake pulse mirrored on `Service 2` at the exact same `pts_90khz`, followed `1.6s` later by Act 2 Cue #1 `PaintOn -> PopOn`, alongside `CorpusEvent::XdsResumed` (`INV-202`, `INV-309`). Because `BroadcastTruthEngine` classifies the 5-frame `"." -> EDM` pulse as an Act-return wake marker rather than a 30-second commercial opener (and sees `XdsResumed` + `Service 2/3` resume simultaneously), it snaps `ProgramActive` at `467.43s` and suppresses the following Act-head `PaintOn` Cue #1 instead of mistakenly extending the commercial cut 30 seconds into Act 2. Likewise, if an episode-handoff production card on an `InjectsNone` affiliate leaves `XDS = None` for `+4.86s` after the next episode's `PopOn` dialogue has already begun (`INV-303`), retrospective clamping snaps the break exit back to caption onset so those opening lines are never clipped.

#### Scene 4: Honest coverage degradation on an `UpstreamAbsent` feed

At `22:00`, the operator records a scripted drama on `affiliate-c-hd` (`xds_ad_bus: upstream_absent`, `clw_profile: single_service_idle_clear`, `afd_mode: locked { code: 8 }`). On this network feed, upstream V-Chip `0x01:0x05` is absent (`INV-204`), `DTG1` AFD never toggles, and `CLW(0xFF)` is only a periodic single-service idle keepalive (`INV-305`).

During the hour, `BroadcastTruthEngine` still catches every captioned national commercial via `PaintOn -> PopOn` (`INV-202`) and tracks `RollUp(2)` mid-pod ads (`INV-304`), so it can produce useful partial break hints. However, because `47 CFR § 79.1` leaves local affiliate commercial reels uncaptioned (`INV-103`) and this feed offers no non-caption local-avail boundary (`XDS`, `CLW`, or `AFD`), the engine knows structurally that uncaptioned local tails and uncaptioned local breaks may be invisible.

Instead of pretending the resulting cut list is complete, `TruthTimeline.coverage` reports `CoverageClass::Partial` with explicit `blind_spots: [BlindSpot::NoLocalAvailBoundary]` **and** records the exact per-break `UnverifiedWindow` intervals (`[last_captioned_commercial_end .. next_dialogue_start]`) where uncaptioned local reels or network promo tails may sit. When Consumer 1 runs with `--min-coverage full` (the default for replacing full-file video Comskip), it writes zero `.edl` cuts and exits cleanly with code `5` so simple external workflows leave full-file fallback intact, while a native DVR reading `TruthTimeline` JSON can run lightweight audio/video detection strictly on those ~5% unverified slices (or skip only the verified captioned portions safely without risking clipped Act dialogue). Note the nuance of the two-layer VANC model (`INV-204`): if a syndicated tape airing later that night on the *same* `affiliate-c-hd` transmitter carries upstream `XDS` and produces clean `SilentVanc` `XdsSilence -> XdsResumed` breaks (as observed on the tested CBS overnight feed in `PER 0005`), the engine observes those live signals directly and upgrades that specific recording's coverage assessment to `CoverageClass::Full` rather than blindly assuming the transmitter can never carry `XDS`.

## Reference-Level Explanation

### Workspace integration and crate boundaries

This RFC adds one pure sans-I/O library crate, `crates/aircheck-truth`, to the existing Rust 2024 workspace (`resolver = "3"`) and adds two thin CLI subcommands (`truth` and `watch`) to `crates/aircheck-cli`.

| Crate | Responsibility | I/O Boundary |
|---|---|---|
| `aircheck-wire` | Sans-I/O MPEG-TS demuxer, PSI/PSIP, MPEG-2 anchor-interval reorderer, EIA-608/XDS/CEA-708, `DTG1` AFD, and AC-3 header parsers | Pure sans-I/O (`&[u8]` in, `WireRecord` out); zero network, disk, or async dependencies |
| `aircheck-corpus` | `SessionManifest`, `CorpusRecord` / `CorpusEvent` envelope, `VchipSilenceTracker`, reversible `CorpusSink` (`JsonlZstdSink`), streaming reader (`iter_records_tolerant`), and offline `replay_session` | Local filesystem / zstd serialization |
| `aircheck-invariants` | `SchedulePriors` / `SessionContext`, `StationProfileSet`, streaming `SessionFactsAccumulator`, executable canon `Invariant` registry, drift comparator, and Active Queue accumulators | Pure offline computation over `CorpusRecord` streams and deserialized JSON (with thin file loaders); zero network, tuner, or async dependencies |
| `aircheck-truth` | Unified streaming `BroadcastTruthEngine`, incremental `TruthEvent` stream, retrospective `TruthTimeline` (`ProgramSegment`, `BreakSpan`, `UnverifiedWindow`, `TargetAiringWindow`, `CoverageAssessment`), EDL / JSON formatters, and `proptest` synthetic broadcast-regime generators | Pure sans-I/O (`&CorpusRecord` in, `Vec<TruthEvent>` / `TruthTimeline` out); zero network, HTTP, disk, or async dependencies |
| `aircheck-tuner` | HDHomeRun HTTP discovery/status, unlocked port `65001` UDP/RTP capture with hardware PID filtering, and polite contention yield | Network I/O |
| `aircheck-cli` | `aircheck` binary exposing `ingest`, `capture`, `survey`, `summary`, `replay`, `inspect`, `timeline`, `audit`, and now `truth` and `watch` | CLI process boundary, file I/O, and optional LAN `http://` webhook / `--exec` dispatch |

#### Refactoring seam with `aircheck-invariants`

`aircheck-truth` depends on `aircheck-wire`, `aircheck-corpus`, and `aircheck-invariants`, reusing `SchedulePriors`, `SessionContext`, `PriorDisagreement`, `StationProfileSet`, `ProgramProfile`, `ResolvedProfiles`, `XdsAdBusMode`, `AfdMode`, `ClwProfile`, and `Cea708Profile` directly.

Grounding against `crates/aircheck-invariants/src/facts.rs`, `context.rs`, and `profile.rs` shows one concrete factoring boundary that Stage 2 must address rather than work around by copy-pasting parser state. Today, `SessionFactsAccumulator::push_record(&mut self, rec: &CorpusRecord)` keeps `ProgramAccState` private, and several truth-critical operations are deferred until `finish(self, truncated_input)` or next-block arrival:

- Local video-PID `TransportError (TE)` and `ContinuityGap (CG)` window correlation (`[-1.5s, +6.0s]` on `PaintOnPulse` and `[-3.0s, +3.0s]` on `XdsRatingEvent`).
- Partitioning `multi_service_clw_bursts` from `< 2.0s` (`>= 3` burst) `clw_wipe_trains`.
- Constructing `afd_toggle_spans` (`8 -> 0 -> 8` with `had_captions_inside`).
- Computing `ServiceSilenceStats.block_gaps_ge_60s` only upon arrival of the next block (rather than exposing live silence elapsed against current `pts_90khz`).
- Synthesizing `PsipOnly` `SchedulePriors` via `synthesize_psip_context(&facts)` and running `SchedulePriors::prior_disagreements(&facts)` (using private `titles_compatible`) only after `SessionFacts` finishes.
- Binding `explicit_profile_id` inside `resolve_profiles`, which currently requires `facts.programs.len() == 1` and therefore cannot bind a specific program on a multi-program capture or an incrementally discovered live multiplex without scoping the override to a target program number.

Rather than duplicating `EIA-608` sync-dot wake detection, `CLW(0xFF)` 280 ms burst grouping, `RollUp` span tracking, `PSIP EIT` title matching, or profile resolution inside `aircheck-truth`, `aircheck-invariants` should expose a small incremental signal-observation layer (for example, `SessionFactsAccumulator::push_record_with_deltas` or a shared per-program `WireSignalTracker` producing typed `SignalDelta` items on each record, including immediate `SyncDotWakeObserved` on `EDM` within `<= 250 ms`, `ClwBurstCompleted`, `PaintOnOpened` / `PaintOnClosed`, `AfdTransitionObserved`, `PsipEitUpdated`, incremental `titles_compatible` / per-window disagreement checks, program-scoped `explicit_profile_id` resolution, and a live `active_service_silence_secs(svc, now_pts)` query). `SessionFactsAccumulator` and `BroadcastTruthEngine` then share the exact same single-source-of-truth signal extractors, while batch-only post-passes (full lookahead `TE`/`CG` correlation and `clw_wipe_trains` grouping) run cleanly in `finish()` / `finalize()`.

### Core data model (`crates/aircheck-truth`)

All media-relative durations and span boundaries in `aircheck-truth` use signed 33-bit `pts_90khz` arithmetic (`aircheck_wire::pts_delta_90khz` and `pts_delta_secs`). Host wall-clock `observed_at_utc_ms` and broadcast `stt_utc_ms` are carried as separate provenance fields when present and are never mixed into sub-second media deltas (`INV-104`).

```rust
/// High-level broadcast state classified for one MPEG program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BroadcastRegime {
    /// Target or scheduled program content is actively airing.
    ProgramActive,
    /// Commercial break (national pod, syndicator barter pod, or local affiliate avail).
    CommercialBreak,
    /// Live programming (typically sports or live event) continues past a scheduled
    /// non-live program boundary while static guides / PMT 0x87 claim the next show began.
    LiveOverrun,
    /// Independent schedule or upstream metadata indicates the scheduled airing was
    /// replaced by breaking news, a holiday special, or an alternate program.
    SchedulePreempted,
    /// Insufficient clean wire evidence (RF corruption, parser overflow, tuner lock loss,
    /// or ambiguous unprofiled feed) to assert a concrete regime.
    Uncertain,
}

/// Discrete confidence tier grounded in signal corroboration and RF cleanliness
/// (preferred over opaque floating-point scores). Ordered lowest to highest so
/// `observed >= required` holds directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    /// Degraded by partial station capability, local RF noise, or unprofiled fallback.
    Low,
    /// Single-signal onset awaiting confirmation (e.g., initial PaintOn before XdsSilence,
    /// or isolated CLW barter-pod entry awaiting PaintOn / XDS -> None).
    Medium,
    /// Corroborated by >= 2 independent signals (or a single Tier-2/profiled high-precision
    /// boundary such as InjectsNone XDS + CLW, SilentVanc XdsSilence/XdsResumed, or
    /// clean RollUp + XDS=None live-overrun contradiction) under clean local RF.
    High,
}

/// Exact provenance tag identifying which wire or schedule mechanism contributed to a decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EvidenceRef {
    XdsRatingTransition { from: Option<String>, to: String },
    XdsRatingState { rating: Option<String> },
    XdsSubratingShift { rating: String, flags: String },
    XdsProgramName { name: String },
    XdsMicroBlink { duration_ms: u32 },
    XdsSilence { silent_seconds: u64, last_vchip_pts_90khz: Option<u64> },
    XdsResumed { silent_seconds: u64 },
    PaintOnPulse { reversion_ms: Option<u32>, is_sync_dot_wake: bool },
    RollUpTransition { from_rows: u8, to_mode: aircheck_wire::Cea608Mode },
    SustainedRollUp { rows: u8, duration_secs: u32 },
    MultiServiceClwBurst { role: ClwBurstRole },
    AfdToggle { from: u8, to: u8, duration_ms: Option<u32> },
    Cea708ServiceSilence { service: u8, gap_secs: u32 },
    Cea708ServiceResumed { service: u8 },
    PriorDisagreement { external_titles: Vec<String>, psip_titles: Vec<String> },
    SyndicatedHandoffCue { cue: String },
    RfDegradation { detail: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClwBurstRole {
    LocalAvailEdge,
    BarterPodEntry,
    LiveRollUpClear,
}
```

#### View 1: Real-time incremental `TruthEvent` stream

Each call to `BroadcastTruthEngine::push_record(&mut self, rec: &CorpusRecord) -> Vec<TruthEvent>` advances the per-program state machine and emits zero or more incremental events whenever a program transitions regime, upgrades confidence on an active span, detects a schedule disagreement, or back-dates an in-flight anchor.

```rust
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TruthEvent {
    pub seq: u64,
    pub program: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_channel: Option<String>,
    pub kind: TruthEventKind,
    pub regime: BroadcastRegime,
    pub confidence: Confidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pts_90khz: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_utc_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stt_utc_ms: Option<i64>,
    /// Optional earlier anchor when a delayed confirmation (such as 30s XdsSilence)
    /// pinpoints the true boundary ahead of detection time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchored_pts_90khz: Option<u64>,
    #[serde(default)]
    pub evidence: Vec<EvidenceRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TruthEventKind {
    RegimeEntered,
    ConfidenceUpgraded,
    AnchorRefined,
    PriorDisagreementDetected,
}
```

Keeping `TruthEvent` zero-latency and append-only with explicit `ConfidenceUpgraded` and `AnchorRefined` records preserves minimum latency for live watchers without lying about precision. When `PaintOn` opens a `SilentVanc` break at `180.71s`, a live consumer receives `RegimeEntered(CommercialBreak, Medium)` immediately; at `211.81s`, `XdsSilence` emits `ConfidenceUpgraded(CommercialBreak, High, anchored_pts_90khz: 181.8s)`. Primary schedule triggers (`LiveOverrun` after its debounce floor and `SchedulePreempted` immediately on `PSIP EIT` conflict) already emit at `Confidence::High` on first arrival, and `aircheck watch --webhook` filters to `Confidence::High` schedule shifts without introducing an internal lookahead ring buffer inside `BroadcastTruthEngine`.

#### View 2: Retrospective finalized `TruthTimeline`

Calling `BroadcastTruthEngine::finalize(self, truncated_input: bool) -> TruthTimeline` flushes open spans, executes bounded retrospective lookahead and clamping passes, and returns a clean per-program timeline suitable for commercial-cut export and post-recording verification.

In `ProgramTruthTimeline`, `segments` is the complete contiguous regime partition across the session (including `BroadcastRegime::CommercialBreak` intervals), while `breaks` is the cut-enriched view of those commercial breaks carrying clamping, bumper, and evidence metadata for exporters. Every `start_secs` / `end_secs` / `rel_secs` offset is anchored to the program's **container media origin** (`t = 0`: the first video/PCR PTS observed for that program in raw `.ts` ingest, or the session's initial PTS recorded in `SessionManifest` / first PTS-bearing `CorpusRecord` when replaying an archived `SESSION_DIR`), ensuring `.edl` cuts align directly with DVR media players.

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TruthTimeline {
    pub session_id: String,
    pub source_label: String,
    pub programs: BTreeMap<u16, ProgramTruthTimeline>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgramTruthTimeline {
    pub program: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_profile_id: Option<String>,
    /// Container/session time-zero PTS anchor used to compute all `*_secs` fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_pts_90khz: Option<u64>,
    pub coverage: CoverageAssessment,
    /// Complete contiguous regime partition across the session (including CommercialBreak).
    pub segments: Vec<ProgramSegment>,
    /// Cut-enriched commercial break list corresponding to CommercialBreak intervals.
    pub breaks: Vec<BreakSpan>,
    /// Unverified inter-caption / blind-spot windows (e.g. CBS uncaptioned local avails
    /// or FOX 63–79s uncaptioned network promo tails) available for slice-only fallback.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unverified_windows: Vec<UnverifiedWindow>,
    /// Optional resolved bounds of the viewer's target show on padded recordings
    /// (matched from `TruthConfig.target_title` or a sole scheduled prior in `SessionContext`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_window: Option<TargetAiringWindow>,
    pub overruns: Vec<OverrunWindow>,
    pub preemptions: Vec<PreemptionNotice>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BreakSpan {
    pub start_pts_90khz: u64,
    pub end_pts_90khz: u64,
    pub start_secs: f64,
    pub end_secs: f64,
    pub duration_secs: f64,
    pub confidence: Confidence,
    pub entry_evidence: Vec<EvidenceRef>,
    pub exit_evidence: Vec<EvidenceRef>,
    /// True if `end_pts_90khz` was clamped ahead of raw XDS restoration due to early
    /// program captions (e.g. FOX +4.86s production-card lag).
    pub exit_clamped: bool,
    /// Unclamped wire splice exit (e.g. raw XDS restoration PTS) when `exit_clamped`
    /// or when a silent return bumper precedes spoken captions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_exit_pts_90khz: Option<u64>,
    /// First post-break program caption EOC frame, allowing consumers to preserve or
    /// trim uncaptioned return bumpers (~19s syndicated bumper, FALSIFIED-001) deterministically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_post_break_caption_pts_90khz: Option<u64>,
    /// Optional unverified trailing window immediately following the verified captioned
    /// half of this break (e.g. uncaptioned local avail or FOX network-only promo tail).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unverified_tail: Option<UnverifiedWindow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnverifiedWindow {
    pub start_pts_90khz: u64,
    pub end_pts_90khz: u64,
    pub start_secs: f64,
    pub end_secs: f64,
    pub reason: BlindSpot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetAiringWindow {
    pub title: String,
    pub start_pts_90khz: u64,
    pub end_pts_90khz: u64,
    pub start_secs: f64,
    pub end_secs: f64,
    pub confidence: Confidence,
    pub complete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgramSegment {
    pub start_pts_90khz: u64,
    pub end_pts_90khz: u64,
    pub start_secs: f64,
    pub end_secs: f64,
    pub regime: BroadcastRegime,
    pub confidence: Confidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_xds_rating: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_xds_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OverrunWindow {
    pub scheduled_title: String,
    pub scheduled_start_utc_s: i64,
    pub detected_pts_90khz: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_pts_90khz: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrun_secs: Option<f64>,
    pub evidence: Vec<EvidenceRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreemptionNotice {
    pub observed_at_pts_90khz: Option<u64>,
    pub disagreement: PriorDisagreement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_xds_title: Option<String>,
}
```

#### Engine construction and sans-I/O interface

Every program starts in `BroadcastRegime::Uncertain` until positive wire or schedule-disagreement evidence arrives (so attaching `aircheck watch` mid-broadcast never asserts `ProgramActive` or `CommercialBreak` before observing live cues). Callers driving `BroadcastTruthEngine` directly from `WireDemuxer` must also feed `CorpusEvent::XdsSilence` and `CorpusEvent::XdsResumed` from `aircheck_corpus::VchipSilenceTracker` into the `CorpusRecord` stream, matching both `aircheck ingest` and `aircheck capture`.

```rust
pub struct TruthConfig {
    /// Optional external schedule prior (`context.json`); on-wire PSIP EIT is always
    /// folded in dynamically as records arrive.
    pub external_context: Option<SessionContext>,
    /// Optional local station capability catalog (`profiles.json`).
    pub profiles: Option<StationProfileSet>,
    /// Optional explicit ProgramProfile ID binding (`(target_program, profile_id)`),
    /// where `None` targets a sole observed program for offline single-program files.
    pub explicit_profile_override: Option<(Option<u16>, String)>,
    /// Optional target program title used in `finalize()` to resolve `TargetAiringWindow`
    /// on padded recordings without making the streaming state machine show-aware.
    pub target_title: Option<String>,
    /// Minimum sustained contradiction duration before emitting `LiveOverrun` (default: 90s).
    pub overrun_confirm_secs: f64,
    /// Maximum plausible commercial-break duration before treating an unrated span as a
    /// live segment rather than an ad pod (`INV-303`, default: 300s).
    pub max_local_avail_secs: f64,
}

impl BroadcastTruthEngine {
    pub fn new(manifest: SessionManifest, config: TruthConfig) -> Self;
    pub fn push_record(&mut self, rec: &CorpusRecord) -> Vec<TruthEvent>;
    /// Optionally refresh external EPG context mid-stream during multi-hour live watches.
    pub fn update_external_context(&mut self, ctx: SessionContext) -> Vec<TruthEvent>;
    /// Read current per-program state without consuming the engine.
    pub fn current_regime(&self, program: u16) -> BroadcastRegime;
    /// Run retrospective lookahead/back-dating passes and emit finalized spans.
    /// Matches `SessionFactsAccumulator::finish(self, truncated_input)` so truncated
    /// archives downgrade cleanly to `CoverageClass::Unsupported`.
    pub fn finalize(self, truncated_input: bool) -> TruthTimeline;
}
```

### Signal fusion rules by broadcast regime and plant profile

Rather than training opaque weights that break silently across markets, `BroadcastTruthEngine` encodes the exact physical mechanisms proven in `docs/canon/broadcast-signal-invariants.md`, parameterized by the station's observed and profiled capabilities.

| Signal | Physical Origin | Role in `BroadcastTruthEngine` | Guard / Boundary Condition |
|---|---|---|---|
| `XDS 0x01:0x05` `Rated <-> None` | Upstream feed × `InjectsNone` local ad bus (`INV-204`) | High-precision local-avail open/close (`+0.1–0.3s` / `+0.8–1.4s`, `INV-302`); pairs with preceding `<= 180s` national `PaintOn` pod (`INV-303`) | Bound local avails to `15s..=300s` (`> 300s` is unrated live segment); clamp exit on early `PopOn` dialogue (`+4.86s` production-card lag); reject uncaptioned `~19s` mid-break rated islands; preserve `< 1s` micro-blinks only when corroborated by `CLW` / `PaintOn` / avail |
| `XdsSilence` / `XdsResumed` | Any XDS-bearing feed × `SilentVanc` ad bus (`INV-204`, `INV-309`) | Confirms full break (including national pods) at `+30s` and back-dates entry via `last_vchip_pts_90khz`; snaps Act return on `XdsResumed` | Works for both rated shows and continuous `XDS = None` syndicated tapes; ignore implausible `> 2h` splice jumps |
| `EIA-608 PaintOn -> PopOn` | Zero pre-roll QC rule (`INV-101`, `INV-202`) | Low-latency commercial-spot opener (`0.17s–4.50s` clean ceiling, `<= 5.50s` pairing window); links national pods ahead of `InjectsNone` local avails | Exclude continuous-`PaintOn` classic-TV streams (`FALSIFIED-002`); exclude Act-end non-reverting cues (`> 5.50s`); never close a break via `last_PaintOn + 30s`; tag 5-frame `PaintOn(".") -> EDM` (`<= 250 ms`) as Act-return wake pulse rather than commercial spot |
| `CEA-708 s1..s6 CLW(0xFF)` | Local master-control splice flush (`INV-305`) | Marks `100%` of local avail splices (including uncaptioned reels) and syndicated barter-pod entries (`t = 0.00s` ahead of `PaintOn` or at `30s` multiples before `XDS -> None`) | Profile-gated (`MultiServiceSpliceFlush` only); ignore `in_rollup_mode` live clears and rapid `< 2.0s` (`>= 3` burst) wipe trains |
| `DTG1` AFD `8 -> 0 -> 8` | Local playout-server insert (`INV-308`) | Corroborates uncaptioned local inserts (`13.0–62.5s`) inside breaks with `0` mid-show FPs | Profile-gated (`LocalInsertToggles` only); partial-pod recall (`25–70%`), supplements rather than replaces other signals |
| `EIA-608 RollUp -> PopOn\|PaintOn` | Live captioning vs. pre-captioned spots (`INV-304`) | Opens captioned breaks in live news/sports; signals overrun handoff when transitioning permanently into rated `PopOn` | Merge mid-pod `RollUp(2)` commercials (`<= 35s` gap); treat `> 300s` sustained `PopOn` as genre/program handoff rather than commercial break |
| `CEA-708 Service 2/3` block silence | Spanish show captions absent in ads (`INV-309`) | Confirms full breaks (`>= 60s` block silence) and snaps Act return on first returning `DefineWindow` (`+0.000s`) | Measure across *all* service blocks (never `DLW(0xFF)` DeleteWindows gaps alone); active only when `Service 2/3` was active in the preceding act |
| `SchedulePriors` (`ExternalEpg` vs. `PSIP EIT`) | Cloud EPG vs. local PSIP generator (`PER 0005`) | Emits `SchedulePreempted` on material title disagreement; supplies expected rating/live/genre priors without overriding wire reality | Never treat `PMT 0x87` wall-clock flips as proof a delayed show has started (`INV-102`) |

#### Break entry and two-half pod assembly

On `InjectsNone` stations (`INV-303`), a single commercial break frequently consists of two halves: a national network or syndicator barter pod where upstream `XDS` stays rated, followed immediately by a local affiliate avail where the local ad bus injects `XDS = None`. `BroadcastTruthEngine` models that two-half structure explicitly rather than emitting two disjoint breaks or clipping the national half.

During a rated scripted or syndicated show, the first non-wake `PaintOn -> PopOn` spot (or, on `MultiServiceSpliceFlush` profiles, an isolated non-`RollUp` `s1..s6 CLW(0xFF)` burst followed by `PaintOn` within `<= 20s`) opens an active `CommercialBreak` candidate. If `XDS -> None` arrives within `180s`, the engine fuses the preceding national/barter pod and the local avail into one contiguous `BreakSpan`. In retrospective `finalize()`, an isolated `s1..s6 CLW(0xFF)` burst sitting at an exact `30s` commercial-pod multiple (`27.5s..=182.5s`, within `±2.5s` of a `30s` multiple) ahead of `XDS -> None` pulls the break start backward to the `CLW` splice even when the opening national spot was uncaptioned (`INV-305`). Likewise, a `< 1s` `XDS -> None -> Rated` micro-blink is rejected as a standalone break opener, but if it is corroborated by an adjacent `CLW(0xFF)` within `±1.0s` and followed by a `PaintOn` pod or local avail, `finalize()` retains it as the exact splice anchor (`INV-302`).

If an `InjectsNone` program experiences a `None` span exceeding `max_local_avail_secs` (`300s`), such as the `673s` live New Year's Eve countdown observed in `PER 0005`, `finalize()` reclassifies that span out of `BreakSpan` into an unrated live `ProgramSegment` rather than marking eleven minutes of live television as a commercial.

On `SilentVanc` stations (`INV-204`, `INV-309`), `PaintOn` opens the break live at `t = 0s` (`Medium` confidence), and `CorpusEvent::XdsSilence` upgrades it to `High` confidence at `+30s` while providing `last_vchip_pts_90khz` so retrospective `finalize()` aligns the break start even when the opening commercial was `PopOn`-only or uncaptioned. On stations where `XdsSilence` arrives with zero preceding `PaintOn` (for example, an uncaptioned local reel opening a `SilentVanc` break), `finalize()` opens the `BreakSpan` directly at `last_vchip_pts_90khz`.

#### Break exit, Act-return disambiguation, and edge clamping

Closing a commercial break accurately is harder than opening it because scripted dramas returning from break share the same zero-preroll physics as commercials (`INV-101`, `INV-202`). `BroadcastTruthEngine` therefore separates true Act returns from continuing ad spots using four explicit rules.

When `EIA-608 CC1` emits a 5-frame (`<= 250 ms`) `PaintOn -> "." -> EDM` sequence, the engine tags it immediately on `EDM` as an Act-return wake anchor rather than a commercial spot. If `XdsResumed` or `CEA-708 Service 2/3` `DefineWindow` arrives within `±2.0s` of that pulse (or if sustained `PopOn` dialogue follows without renewed `XdsSilence`), the break closes at the wake pulse and suppresses any Act-head Cue #1 `PaintOn` within the next `20s` from re-opening a break.

When closing a local `XDS = None` avail or short `< 15s` episode-handoff production card, sustained `PopOn` dialogue captions can begin before `XDS` restores its rating (`INV-303`). If returning `PopOn` caption text starts within a `10s` lookback window ahead of `XDS -> Rated`, retrospective `finalize()` clamps `BreakSpan.end_pts_90khz` back to the first returning `PopOn` caption `EOC` (End of Caption flip) frame, preserves the unclamped wire splice in `raw_exit_pts_90khz`, and sets `exit_clamped = true`, preventing the `+4.86s` production-card clipping bug observed on the tested FOX affiliate.

A temporary return to rated `XDS` inside an active break that carries zero `EIA-608` caption text frames for `<= 25s` before dropping back to `XDS = None` or `PaintOn` is merged inside the surrounding `BreakSpan` rather than splitting the break around a silent promotional island (`INV-302`). Similarly, when `XDS` restores cleanly at the start of an uncaptioned syndicated return bumper (`~19s` ahead of first spoken dialogue, `FALSIFIED-001`), `BreakSpan` records both the raw `XDS` splice point (`raw_exit_pts_90khz`) and the first post-break caption frame (`first_post_break_caption_pts_90khz`) so exporters can preserve or trim silent bumpers deterministically.

Finally, during live news or scripted programming, brief `<= 35s` returns to `EIA-608 RollUp(2)` inside an active break are absorbed into the ongoing `CommercialBreak` rather than triggering spurious break exits and re-entries (`INV-304`).

#### Live overrun and schedule preemption classification

`BroadcastTruthEngine` keeps `ExternalEpg` and dynamically arriving on-wire `PSIP EIT` separated inside `SchedulePriors`, matching `aircheck-invariants`.

Whenever an incremental title-disagreement check (factored out of `SchedulePriors::prior_disagreements` / `titles_compatible` in `aircheck-invariants`) detects a material title conflict between time-overlapping `ExternalEpg` and on-wire `PSIP EIT` airings (excluding `ManualCurated` priors), the engine immediately emits `TruthEventKind::PriorDisagreementDetected` with `BroadcastRegime::SchedulePreempted` and preserves both title strings in `EvidenceRef::PriorDisagreement`. Upstream `XDS 0x01:0x03 ProgramName` is attached as auxiliary evidence when present, but never overrides `PSIP EIT` blindly because network encoders can carry stale holiday presets (`"137TH ROSE PARADE"` during the 138th parade in `PER 0005`).

Live overruns are detected from positive wire contradiction rather than schedule timestamps alone. To compare stream position against `scheduled_start_utc_s` without mixing clock domains (`INV-104`), `BroadcastTruthEngine` establishes broadcast UTC time using an explicit precedence: live captures use host wall-clock `observed_at_utc_ms` (falling back to profile-skew-adjusted `stt_utc_ms` if host clock is absent), while offline single-program `.ts` files lacking `PID 0x1FFB` use `SessionContext.broadcast_start_utc_s + rel_secs` (matching `session_broadcast_window_utc_s` in `aircheck-invariants`). When the active pre-scheduled prior expects a non-live rated program (`is_rated_entertainment() && !is_live`, and neither `ExternalEpg` nor `PSIP EIT` schedules a live news or sports block covering that window), yet the wire continues carrying sustained `RollUp` captions paired with `XDS = None` or absent V-Chip past `scheduled_start_utc_s + overrun_confirm_secs` (default `90s`, or `30s` when `RollUp` was already continuous across the hour boundary), the engine enters `LiveOverrun` regardless of whether `PMT 0x87` flipped on schedule (`INV-102`).

Ending `LiveOverrun` respects the feed's `XDS` capability so a mid-overrun commercial break never terminates overrun tracking prematurely. On `InjectsNone` and `SilentVanc` feeds, the moment the video bus executes a synchronized handoff into `PopOn` + rated `XDS`, the engine transitions to `ProgramActive` (`High` confidence) and records the exact `OverrunWindow` offset within `+0.3s`. On `UpstreamAbsent` feeds where rated `XDS` is unavailable, a normal 120-second ad break during a live game also produces `PopOn` spots; therefore, matching `INV-304`, `BroadcastTruthEngine` requires sustained `PopOn` exceeding `max_local_avail_secs` (`> 300s`) without returning to `RollUp` (and without repeated commercial `PaintOn` burst cadence) before finalizing `ProgramActive` (`High` confidence), back-dating `OverrunWindow.handoff_pts_90khz` to the start of that `PopOn` transition.

When two adjacent `TV-G` `PopOn` syndicated airings share the same rating (`INV-306`), `BroadcastTruthEngine` records a `ProgramSegment` boundary when a closing caption credit (`"Captioned by ..."`), a short `2–10s` `XDS` handoff drop, or an abrupt caption-row jump (`rows 12–15 -> rows 1–3`) occurs within `±120s` of the scheduled boundary.

#### RF cleanliness and parser-integrity gating

Bad reception or parser regressions degrade gracefully into `Uncertain` rather than producing false commercial cuts or phantom overrun alarms. When a `PaintOn` pulse or `XDS` rating transition coincides with local video-PID `TransportError` or `ContinuityGap` bursts (using the exact `[-1.5s, +6.0s]` and `[-3.0s, +3.0s]` correlation windows from `aircheck-invariants`), its confidence is capped at `Low`, and isolated RF-corrupted `PaintOn` delays exceeding `4.50s` never open or close breaks on their own. When `DiscontinuityKind::GopBufferOverflow > 0` occurs on an anchor-interval build, or `CorpusEvent::TunerTelemetry` reports sustained lock loss (`symbol_quality == Some(0)`) or a sustained `TunerStepDrop` in `signal_strength` / `signal_quality`, `BroadcastTruthEngine` emits `BroadcastRegime::Uncertain` with `EvidenceRef::RfDegradation` and prevents `CoverageAssessment` from claiming `Full` coverage.

### Coverage classification contract (`CoverageClass`)

Honest coverage reporting is what makes replacing video Comskip safe. Every `ProgramTruthTimeline` carries a `CoverageAssessment` derived from both the matched `ProgramProfile` (when available) and the signals actually observed on the wire during that session, using a strictly mutually exclusive 3-tier total order representing actionability for commercial-cut replacement:

```rust
/// Ordered from lowest to highest cut-replacement actionability so `observed >= required` holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageClass {
    /// Continuous-PaintOn stream (FALSIFIED-002), zero usable structural signals, severe RF
    /// loss, GopBufferOverflow > 0, or truncated/incomplete capture. Do not push commercial cuts.
    Unsupported,
    /// Clean RF where captioned national/network pods are detectable (PaintOn -> PopOn or
    /// RollUp -> PopOn) or only a subset of breaks has non-caption boundaries (e.g., UpstreamAbsent
    /// network feeds, partial-recall AFD-only feeds, or InjectsNone shows with uncaptioned
    /// network-only promo tails). Safe for break hints or future targeted hybrid Comskip;
    /// full-recording Comskip replacement should defer (`recommend_comskip_fallback = true`).
    Partial,
    /// Clean RF with verified non-caption boundary coverage across breaks (InjectsNone + CLW/PaintOn,
    /// clean SilentVanc XdsSilence/XdsResumed, or spotless non-commercial continuous-XDS programming
    /// with 0 breaks). Safe to replace video Comskip (`recommend_comskip_fallback = false`).
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlindSpot {
    NoLocalAvailBoundary,
    UncaptionedNetworkPromoTail,
    DegradedRf,
    TruncatedCapture,
    ContinuousPaintOnStream,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoverageAssessment {
    pub class: CoverageClass,
    pub observed_xds_ad_bus: Option<XdsAdBusMode>,
    pub observed_signals: Vec<String>,
    pub blind_spots: Vec<BlindSpot>,
    pub recommend_comskip_fallback: bool,
}
```

Evaluating coverage from *observed* signals in addition to the station profile handles both the two-layer VANC splice model (`INV-204`) and non-commercial public television cleanly:

- A CBS network drama on an `UpstreamAbsent` affiliate lands in `CoverageClass::Partial` (`blind_spots: [BlindSpot::NoLocalAvailBoundary]`, `recommend_comskip_fallback: true`) and records exact per-break `UnverifiedWindow` bounds between each break's last captioned commercial and the returning `PopOn` dialogue so a native DVR can run slice-only fallback (or skip verified captioned halves safely). Conversely, an overnight syndicated tape on the exact same transmitter that carries active `XDS` and produces clean `SilentVanc` `XdsSilence -> XdsResumed` breaks upgrades automatically to `CoverageClass::Full` (`recommend_comskip_fallback: false`).
- A non-commercial public-broadcast documentary carrying clean continuous `XDS` (`0` breaks, `0` RF errors) scores `CoverageClass::Full` (recording `"non_commercial_continuous"` in `observed_signals`) rather than falsely failing into Comskip fallback.
- An `InjectsNone` primetime show on the tested FOX affiliate where `3 / 5` breaks carried local avails while `2 / 5` were network-only breaks with `63–79s` uncaptioned network promo tails (`INV-303`) downgrades cleanly to `CoverageClass::Partial` with `BlindSpot::UncaptionedNetworkPromoTail` and attaches `unverified_tail` windows to those two specific breaks, letting simple workflows defer (`--min-coverage full`) while a native DVR can run targeted fallback strictly across those two ~75-second slices (~5% of the recording).

### Downstream consumers and `aircheck-cli` surface

Two thin, strictly DVR-agnostic subcommands in `crates/aircheck-cli` expose `aircheck-truth` over standard files, `.edl`, NDJSON, and generic LAN webhooks. Third-party DVR push logic (such as temporary Channels DVR hooks) lives in external companion scripts, while a future native Rust DVR links `aircheck-wire`, `aircheck-tuner`, and `aircheck-truth` directly in-process.

#### Consumer 1: Commercial-cut and target-trim exporter (`aircheck truth`)

```text
aircheck truth <SESSION_DIR | RECORDING.ts>
    [--profiles <FILE>]               Optional local StationProfileSet JSON baseline
    [--profile <ID>]                  Explicit ProgramProfile ID (paired with --program on multi-program inputs)
    [--context <FILE>]                Optional SessionContext JSON override (auto-loads <SESSION_DIR>/context.json if present)
    [--program <NUM>]                 Target MPEG program number (required for --format edl on multi-program inputs)
    [--target-title <TITLE>]          Optional target program title for resolving TargetAiringWindow on padded recordings
    [--include-non-target]            In --format edl, also emit cut intervals for pre-show overrun lead-in and post-show tail outside TargetAiringWindow
    [--format <json|edl>]             Output format (default: json)
    [--min-coverage <full|partial>]   Refuse EDL export when coverage < threshold (default: full)
```

When passed a raw `.ts` or `.mpg` file directly, `aircheck truth` streams packets through `WireDemuxer`, `VchipSilenceTracker`, and `BroadcastTruthEngine` in memory with zero intermediate disk writes, anchoring `origin_pts_90khz` to the target program's initial video/PCR PTS so `.edl` timestamps match media-player `t = 0`. When passed a `SESSION_DIR`, it automatically loads a sibling `<SESSION_DIR>/context.json` if present (matching `aircheck audit`), with `--context` overriding it.

On multi-program captures (including channel-share multiplexes carrying two `.1` HD programs), `--format json` exports every observed program in `TruthTimeline.programs` unless filtered by `--program`, whereas `--format edl` requires an explicit `--program <NUM>` (exiting `1` with a listing of observed programs and virtual channels if omitted) so cuts can never target the wrong sibling channel.

`--format edl` always writes pure 3-column tab-separated MPlayer/Kodi/Plex/Channels rows (`<start_secs>\t<end_secs>\t0`) to `stdout` and prints the human-readable coverage summary to `stderr`, avoiding TTY-dependent formatting surprises. By default, `.edl` closes each break at the wire splice (`XDS -> Rated` / `XdsResumed`, preserving uncaptioned return bumpers like the `~19s` syndicated intro bumper in `FALSIFIED-001` so applause or early dialogue is never clipped) while `TruthTimeline` JSON exposes `first_post_break_caption_pts_90khz` for consumers that want tighter caption-start jumps. When `--include-non-target` is passed and `target_window` resolved cleanly, `--format edl` merges pre-show overrun lead-in (`0.00 .. target_window.start_secs`) and trailing post-show padding (`target_window.end_secs .. session_end_secs`) into the emitted cut list alongside commercial breaks.

`--format json` always prints the full `TruthTimeline` (including `coverage`, `target_window`, and `unverified_windows`) regardless of `--min-coverage`. For `--format edl`, if `timeline.coverage.class < min_coverage`, `aircheck truth` writes zero EDL rows, explains the shortfall on `stderr`, and exits with code `5` (coverage below threshold) so a post-recording hook knows to invoke or preserve fallback commercial detection.

#### Consumer 2: Single-process live overrun & preemption watcher (`aircheck watch`)

```text
aircheck watch --tuner <URL> --rf <CH>
    [--tuner-index <N>]               HDHomeRun unlocked port 65001 tuner index (default: 1)
    [--filter <SPEC>]                 Hardware PID filter (default: auto:all, or auto when targeting a sole primary program)
    [--udp-port <PORT>]               Local UDP bind port for port 65001 capture (default: 0 = ephemeral)
    [--profiles <FILE>]               Optional local StationProfileSet JSON baseline
    [--context <FILE>]                Optional external EPG SessionContext JSON
    [--program <NUM>...]              Optional program filter (default: all active programs on mux)
    [--webhook <URL>]                 POST JSON TruthEvent payloads over LAN http:// on Confidence::High schedule shifts
    [--exec <CMD>]                    Invoke a local hook script with JSON event on stdin
    [--out <CORPUS_ROOT>]             Optional simultaneous corpus archival (rotated hourly subdirectories, matching `aircheck capture --out`)
    [--rotate-secs <N>]               Session rotation interval when --out is set (default: 3600)
    [--auto-resume]                   Wait with backoff and resume on preemption or transient tuner error
```

Note that `aircheck capture` defaults `--filter` to `auto` (`AutoFilterMode::Primary`, hardware-filtering to the primary HD program only); because `aircheck watch` monitors all active programs on a multiplex unless filtered with `--program`, it defaults `--filter` to `auto:all` so sibling channel-share feeds are not dropped by tuner hardware filtering. Passing `--out <CORPUS_ROOT>` runs `BroadcastTruthEngine` and `JsonlZstdSink` as a single-process tee over one unlocked port `65001` UDP socket, avoiding a second tuner lock and avoiding IPC framing overhead in `aircheck-cli`.

`aircheck watch` writes one JSON `TruthEvent` per line (NDJSON) to `stdout` so Unix pipelines, `jq`, or home-automation daemons can consume the full zero-latency append-only stream directly. When `--webhook` or `--exec` is set, it fires debounced notifications strictly on `Confidence::High` actionable schedule shifts (`LiveOverrun`, `SchedulePreempted`, and the subsequent `ProgramActive` handoff), using plain LAN `http://` via `aircheck-cli`'s existing `ureq` (`default-features = false`) with bounded retry and non-blocking delivery so a slow webhook receiver never stalls UDP `65001` packet ingestion.

### Dual verification strategy (`proptest` + archived corpus golden suite)

Following the pattern established in [RFC 0002](0002-executable-canon.md), `crates/aircheck-truth` verifies `BroadcastTruthEngine` through two complementary test suites running against the exact same code path.

In `cargo test`, composable `proptest` generators synthesize `Vec<CorpusRecord>` broadcasts covering 33-bit `pts_90khz` wraparound mid-break, `InjectsNone` two-half breaks with `CLW(0xFF)` barter-pod entries and `< 1s` corroborated micro-blinks, `SilentVanc` breaks with `30s` `XdsSilence` + `XdsResumed` + 5-frame `PaintOn(".") -> EDM` wake pulses, `+4.86s` production-card restoration lags, `673s` live unrated countdowns (`> 300s`), `RollUp(2)` mid-pod commercials, `ExternalEpg` vs. `PSIP EIT` preemptions, `LiveOverrun` with wall-clock `PMT 0x87` flips, and injected video-PID `TE`/`CG` bursts verifying `Uncertain` and `Low` degradation.

Alongside synthetic property tests, a private local corpus regression harness replays archived recordings from [`PER 0002`](../per/0002-empirical-wire-findings.md) through [`PER 0005`](../per/0005-nye-vanc-splice-and-pbs-audit.md) against known visual and Comskip cut tables. That harness asserts precision, recall, cut-boundary delta (`<= 2.0s` on `Full` coverage boundaries), `0` mid-act false cuts on verified primetime dramas, and exact `CoverageClass` assignment across all six tested broadcast profiles.

## Drawbacks

Building a structural metadata truth engine trades universal pixel coverage for speed, accuracy on supported signals, and live-regime awareness. That tradeoff carries four concrete costs the project accepts upfront.

First, broadcast-truth quality depends on maintaining accurate local `StationProfileSet` files (`profiles.json`). Although `BroadcastTruthEngine` degrades safely when unprofiled (and `aircheck audit --emit-profiles` automates initial profiling), station-specific superpowers such as `MultiServiceSpliceFlush` (`INV-305`) and `LocalInsertToggles` (`INV-308`) only unlock once a carrier is profiled and kept current via nightly `aircheck audit` drift checks.

Second, structural wire signals carry unavoidable physical latency and coverage limits. On `SilentVanc` stations, `XdsSilence` cannot confirm an uncaptioned break entry until its `30s` timeout elapses (meaning real-time break detection lags `30s` even though retrospective cut lists back-date cleanly to `last_vchip_pts_90khz`). On `UpstreamAbsent` network feeds and on network-only primetime breaks with uncaptioned network promo tails (`INV-303`), FCC commercial caption exemptions (`INV-103`) create genuine blind spots that metadata alone cannot see.

Third, several supporting signals in the canon are still accumulating multi-network evidence in the Active Falsification Queue of `broadcast-signal-invariants.md`: FOX second-genre `INV-303` replication, CBS/FOX `INV-304` live-news replication, cross-drama replication of NBCUniversal's 5-frame `PaintOn(".") -> EDM` wake pulse, and Spanish `CEA-708 Service 2/3` silence outside the tested NBC drama. Guarding those signals cleanly behind conservative corroboration rules avoids over-fitting today, but means some break-exit refinements will evolve during Stage 2 and Stage 3 dogfooding.

Fourth, attaching `aircheck watch` mid-broadcast incurs a cold-start window (`BroadcastRegime::Uncertain`) where pre-boundary `RollUp` continuity or a preceding `PaintOn` cue cannot be seen, and running `aircheck watch --out` as a single-process tee means restarting the watcher during iteration briefly interrupts simultaneous corpus archival on that multiplex (a temporary CLI tradeoff accepted because the upcoming native DVR will embed the crates in-process).

## Rationale and Alternatives

### Alternative 1: Tune Comskip or run a lightweight vision/audio CNN over decoded video frames

The strongest competing approach is to skip wire-level commercial classification altogether and invest in tuning Comskip INI profiles per channel, or running a small modern neural network over decoded keyframes and audio envelopes. That approach has a major genuine advantage: **uniform visual coverage across every station and program**. A pixel-and-audio model does not care whether a broadcaster runs `InjectsNone`, `SilentVanc`, or `UpstreamAbsent`, and it sees uncaptioned local car-dealer reels just as easily as captioned national commercials.

Three concrete forces tip the balance toward `aircheck-truth` as the primary layer while composing cleanly with Comskip as a fallback. First, pixel-based detectors cannot solve **live sports overruns or schedule preemptions** in real time before a recording is clipped: knowing whether the live game has ended requires fusing `SchedulePriors`, `RollUp`/`PopOn` caption regimes, and upstream `XDS` while the broadcast is still on the air. Second, wire metadata runs at `O(1)` CPU per packet (less than `1%` of one core for an entire 19.39 Mbps multiplex, versus full MPEG-2 video decoding across every recorded hour) and lands directly on broadcast master-control splice boundaries (`+0.1s` to `+1.4s` on `INV-302`, `+0.000s` on `INV-309` Act returns) without logo-bug false positives or dark-scene misclassifications. Third, because `CoverageClass` makes structural blind spots explicit, `aircheck-truth` does not have to beat Comskip on `UpstreamAbsent` channels: it replaces Comskip where wire truth is `Full` and hands `Partial` recordings cleanly back to Comskip.

### Alternative 2: Build two separate ad-hoc tools (an offline EDL script and a standalone live overrun daemon)

A faster way to ship immediate value would be writing two small, independent tools: a batch script that reads `events.jsonl.zst` to spit out `.edl` files, and a tiny home-automation watcher that tails `RollUp` + `XDS` during weekend sports to poke a DVR API. That avoids designing a dual-view streaming state machine (`TruthEvent` + `TruthTimeline`) and gets a quick prototype running in an afternoon.

The problem is that both consumers depend on the exact same subtle broadcast machinery. A live overrun watcher still has to distinguish `ExternalEpg` from on-wire `PSIP EIT`, ignore wall-clock `PMT 0x87` flips, absorb mid-pod `RollUp(2)` commercials, avoid misreading a `5-frame` `PaintOn(".") -> EDM` wake pulse, respect the two-layer `XdsAdBusMode` model, and degrade cleanly under local RF `TE`/`CG` bursts. Splitting those rules across two codebases guarantees behavioral drift and doubles the testing burden. Unifying them inside one pure sans-I/O `BroadcastTruthEngine` lets one `proptest` and archived-corpus regression suite harden both live watching and offline EDL generation together.

### Alternative 3: Build a full replacement DVR or transparent HDHomeRun tuner proxy inside this RFC

A third option is to jump straight to controlling recordings end-to-end inside this RFC, either by building a full DVR scheduler, recorder, and player here or by inserting a transparent HDHomeRun HTTP/UDP tuner proxy so `aircheck` sits inline on every live tuner stream automatically (as sketched in [`ideas/dvr-drop-in-adapters.md`](ideas/dvr-drop-in-adapters.md)). Controlling the entire recording loop would eliminate webhook glue and let `aircheck` inspect streams without needing a second tuner lock.

Even when the longer-term roadmap explicitly aims to supersede third-party DVRs with a dedicated native recorder/player, bundling recording management, storage indexing, and playback UI into the same RFC as the broadcast-truth state machine would entangle two separable problems. Keeping `aircheck-truth` as a pure sans-I/O library crate—and keeping `aircheck-cli` strictly DVR-agnostic—delivers immediate value through thin companion glue on existing DVRs today while giving a future native Rust DVR a clean, battle-tested broadcast-truth engine (`aircheck-wire` + `aircheck-tuner` + `aircheck-truth`) to embed directly in-process without rewriting a single broadcast rule or maintaining throwaway IPC layers.

### Design Steering Decisions (Stage 1 → Stage 2)

During Stage 1 Design Steering, four load-bearing boundary choices and three defaults were settled explicitly:

- **DVR-agnostic `aircheck-cli`:** Third-party DVR HTTP pushers (`--push-channels`, `--dry-run`, `--format channels-json`) stay out of `aircheck-cli`, keeping the CLI aligned with `RFC 0001`/`0002` while companion glue handles short-term third-party DVR integration ahead of a native DVR embedding `aircheck-truth`.
- **Show-agnostic engine + optional target-airing resolution:** `BroadcastTruthEngine` stays show-agnostic for multi-hour multiplexes, while `TruthTimeline.target_window` and `--include-non-target` on `.edl` let padded sports recordings skip pre-show overrun lead-in and post-show tails cleanly.
- **Single-process `watch --out` tee without IPC:** `aircheck watch --out` avoids designing and maintaining a cross-process NDJSON/socket framing seam in `aircheck-cli` because the planned native DVR will link the Rust crates in-process.
- **Per-break `UnverifiedWindow` metadata alongside `CoverageClass`:** Exposing exact `[last_captioned_commercial_end .. next_dialogue_start]` blind-spot windows lets a native DVR run slice-only audio/video fallback (~5% of the recording) on `Partial` CBS/FOX feeds rather than decoding full hours.
- **Defaults:** Zero-latency append-only `TruthEvent` emission (filtering webhooks to `Confidence::High` schedule shifts rather than buffering in a 35s ring), `.edl` exits at the wire splice preserving uncaptioned return bumpers (`first_post_break_caption_pts_90khz` preserved in JSON), and plain LAN `http://` webhooks via `ureq` (`default-features = false`).

### Impact of doing nothing

Without `aircheck-truth`, `aircheck` remains a diagnostic research collector and canon auditor (`RFC 0001` + `RFC 0002`) whose hard-won empirical insights never reach actual household viewing. DVRs continue burning CPU on heuristic Comskip across high-coverage stations, and evening recordings continue losing their final twenty minutes whenever live sports run long or holiday specials preempt static cloud guides.

## Prior Art

European terrestrial and satellite broadcasts solve Accurate Recording directly in the transport stream through **DVB-EIT Present/Following `running_status`** (`ETSI EN 300 468`, used by Freeview+ in the UK and German ARD/ZDF broadcasts): when a live football match runs over, the broadcaster holds `running_status = 4` (running) on the game and delays flipping the following show from `running_status = 1` (not running) to `4` until the actual video cut occurs. ATSC A/65 `PSIP EIT` in North America never mandated an equivalent real-time running-status trigger, and our field observations confirm that both cloud EPGs and local `PMT 0x87` remain tied to static planned schedules (`INV-102`). `aircheck-truth` synthesizes an equivalent Accurate Recording trigger by fusing upstream VANC signals (`XDS`, caption regimes) against fallible schedule priors.

In cable, satellite, and OTT streaming, commercial boundaries are signaled explicitly via **SCTE-35 (`ANSI/SCTE 35`)** splice-insert and time-signal descriptors (`stream_type 0x86`). Although `aircheck-wire` already parses `SCTE-35` sections whenever present (`INV-103`), tested North American ATSC 1.0 OTA affiliates strip `SCTE-35` prior to 8VSB emission (`0` events observed across `>375M` packets), forcing OTA classifiers to recover splice structure from surviving VANC signals (`XDS`, `EIA-608`, `CEA-708`, and `DTG1` AFD).

On the consumer DVR side, **Comskip** and **MythTV `mythcommflag`** established the `.edl` interchange format and practical post-recording commercial skipping, demonstrating that even imperfect heuristics add huge viewer value when integrated cleanly into DVR players. Channels DVR extends that ecosystem with an editable commercial-marker API that lets external tools supply or refine break intervals without modifying the underlying `.ts` recording.

Finally, the dual-view design (`TruthEvent` real-time incremental stream + `TruthTimeline` retrospective finalized spans) mirrors streaming speech-recognition engines (which emit low-latency partial hypotheses live alongside finalized punctuated segments after bounded lookahead) and event-sourced projections, where immutable raw observations (`CorpusRecord`) remain the source of truth while downstream views choose the latency/accuracy point they actually need.

## Unresolved Questions

*(All Stage 1 Design Steering questions were resolved prior to Stage 2 acceptance; see `Design Steering Decisions (Stage 1 → Stage 2)` above.)*

### During Stage 2 (Implementation)

#### Incremental signal hooks in `aircheck-invariants`

Implementation will factor shared incremental wire-signal tracking (especially immediate `PaintOn(".") -> EDM` sync-dot detection, `280 ms` `CLW(0xFF)` burst completion, `RollUp` span transitions, live `PSIP EIT` ingestion, incremental `titles_compatible` disagreement checks, program-scoped `explicit_profile_override`, and `CEA-708 Service 2/3` live silence checks) cleanly out of `SessionFactsAccumulator` in `crates/aircheck-invariants/src/facts.rs` so `aircheck-invariants` and `aircheck-truth` never diverge on low-level `EIA-608`/`CEA-708`/`XDS` edge cases.

#### Target-airing boundary heuristics for `--include-non-target`

Stage 2 implementation will lock down the exact matching and clamping rules for resolving `TargetAiringWindow` on padded recordings when two adjacent shows share the same rating (e.g., two back-to-back `TV-G` `PopOn` syndicated shows separated only by `INV-306` handoff cues, or a `LiveOverrun` that ends cleanly into the target show followed by local news).

### In Stage 3 (Real-Use Observation)

#### Longitudinal cut precision, overrun hysteresis, and unexamined markets

Real multi-week operation across diverse schedules will determine whether the default `overrun_confirm_secs` (`90s`), `XDS` micro-blink corroboration window, and `PaintOn` Act-return suppression rules hold up across sports broadcasts, award shows, breaking news cut-ins, and additional markets without causing false recording extensions or clipped act openings.

## Future Possibilities

Several high-value extensions build directly on `aircheck-truth` while staying cleanly outside this RFC:

- **Drop-in DVR adapters ([`ideas/dvr-drop-in-adapters.md`](ideas/dvr-drop-in-adapters.md)):** An enriched XMLTV endpoint fusing OTA `PSIP EIT/ETT` with upstream metadata, and a transparent HDHomeRun / M3U tuner proxy allowing any existing DVR and `aircheck watch` to share a single physical tuner lock with zero extra hardware.
- **Hybrid targeted Comskip refinement:** On `CoverageClass::Partial` recordings (such as `UpstreamAbsent` feeds or `InjectsNone` network-only promo tails), running pixel/audio cut detection strictly across the unverified `60–180s` windows flagged by `aircheck-truth` instead of decoding the entire broadcast.
- **Positioned caption preservation ([`ideas/positioned-caption-pipeline.md`](ideas/positioned-caption-pipeline.md)):** Combining lossless `CEA-708`/`EIA-608` geometry export with `BreakSpan` cuts so commercial-stripped exports retain accurately timed positioned subtitles.
- **Extended wire codecs:** If `aircheck-wire` later adds H.264/AVC (`stream_type 0x1B`) `GA94` SEI caption extraction or unencrypted ATSC 3.0 transport support, `BroadcastTruthEngine` will inherit those streams automatically through the uniform `CorpusRecord` envelope.
