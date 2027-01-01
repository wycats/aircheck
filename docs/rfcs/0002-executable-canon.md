---
stage: accepted
---

# RFC: Executable Broadcast Canon & Invariant Audit

## Summary

This RFC turns `aircheck`'s empirically validated broadcast canon ([`docs/canon/broadcast-signal-invariants.md`](../canon/broadcast-signal-invariants.md) and [`docs/canon/atsc-wire-baseline.md`](../canon/atsc-wire-baseline.md)) into executable Rust code. It introduces a new offline workspace crate, `aircheck-invariants`, and an `aircheck audit` CLI subcommand that evaluate one shared set of typed invariant predicates over both synthetic `proptest` streams in `cargo test` and real archived `aircheck-corpus` sessions, mediated by two decoupled inputs: a fallible schedule prior (`SessionContext` in `context.json`) and an optional per-station capability baseline (`StationProfile` in `profiles.json`).

```sh
# Audit a day's rotating multi-tower captures against local station profiles
aircheck audit ./corpus/daily/2026-12-31 \
  --profiles ./market-profiles.json \
  --emit-profiles ./candidate-profiles.json \
  --only-exceptions \
  --format md
```

```markdown
## Audit Summary (2026-12-31): 6 sessions | 0 FAIL | 1 ANOMALY | 2 DRIFT | 1 CONTEXT_SUSPECT

- **ANOMALY** `INV-203` (`public-tv-mux` prog 3): first native 42-col `CEA-708` sighted (`col_count=42`, `relative_positioning=true`, `anchor_vertical=99`, 412/412 windows).
- **DRIFT** `unprofiled_multiplex` (`public-tv-mux` prog 3): no matching entry in `market-profiles.json`; candidate profile exported to `./candidate-profiles.json`.
- **DRIFT** `profile:abc-affiliate` (`stt_skew_ms`): observed `+480 ms`, outside expected baseline `[+24000, +29000] ms` (station `PSIP STT` clock appears corrected).
- **CONTEXT_SUSPECT** `INV-302` (`abc-affiliate` 19:00): `external_epg` prior expected rated `TV-G` syndicated quiz show, but wire carried continuous `RollUp(3)` + `XDS=None` for `1,084s` (likely live overrun).
- **QUEUE_PROGRESS** `INV-303`: `InjectsNone` second-genre clean local avails reached `5 / 5` on `fox-affiliate` (ready for colleague-validated Tier-2 review).
```

Quiet sessions disappear under `--only-exceptions` while continuing to verify Tier-1 and Tier-2 invariants and accumulate Active Falsification Queue counters in the background. When a broadcaster swaps an encoder, corrects a drifting `PSIP STT` clock, reaches an Active Queue replication gate, or breaks a long-standing captioning assumption, `aircheck audit` surfaces the exact finding with signed 33-bit `pts_90khz` evidence instead of letting `docs/canon/` drift quietly out of date.

## Motivation

With [RFC 0001](0001-metadata-corpus-collector.md) running in production, `aircheck` can already record full ATSC 1.0 multiplex metadata at a few megabytes per day. Across `176.3M` packets in [`PER 0003`](../per/0003-five-tower-multi-network-audit.md) and [`PER 0004`](../per/0004-primetime-xds-and-afd-audit.md), that corpus has produced a substantial canon of North American broadcast invariants spanning Tier 1 (`INV-101` through `INV-104`), Tier 2 (`INV-201` through `INV-204`), Tier 3 (`INV-302` through `INV-309`), and seven permanently archived falsifications (`FALSIFIED-001` through `FALSIFIED-007`).

Checking whether new captures still obey that canon, however, currently relies on one-off Python scripts run manually over `.jsonl.zst` archives. That workflow creates three compounding failure modes that get worse as the corpus grows from five one-hour snapshots into continuous daily multi-tower collection.

First, broadcast plants change quietly underneath static prose. Affiliates upgrade caption inserters, repair a `+26.5s` `PSIP STT` clock skew, flip a secondary audio track's `AC-3 bsmod` between `CM` (`0`), `VI` (`2`), and `D` (`4`), turn on native 42-column `CEA-708`, or alter how local master control clears `XDS` on commercial avails. None of those changes come with release notes. Without continuous automated checking against rotating captures, `docs/canon/` silently rots into outdated folklore, and future classifiers built on it inherit broken premises.

Second, ad-hoc audit scripts repeatedly introduce subtle measurement bugs that look plausible in a summary table and only surface during expensive manual colleague reviews. Every major field study so far has caught at least one:

- In `PER 0004`, measuring inter-`DLW(0xFF)` gaps on `CEA-708 Service 2` initially reported an `84.42s` mid-show silence during a primetime drama, until raw block inspection showed `689` active Spanish caption blocks firing continuously via `ToggleWindows` without full-screen clears (true longest mid-show block silence was `31.60s`).
- In the same study, counting invalid `XDS` packets straight out of `events.jsonl.zst` on the tested CBS affiliate made `45` of `47` records look corrupt, because `WireDemuxer` had already deduplicated valid `"CBS"` network-name repeats down to `2` records while passing every RF-corrupted fragment through.
- Earlier, grouping caption commands by host `observed_at_utc_ms` created an illusory commercial preamble (`FALSIFIED-003`) that dissolved the moment we switched to exact signed 33-bit `pts_90khz` deltas.

Rewriting those queries from scratch in throwaway scripts invites the same traps back every time someone audits a new week of captures.

Third, synthetic testing and real broadcast verification are currently split into two disconnected worlds. Unit tests in `cargo test` exercise isolated parsers inside `aircheck-wire`, while empirical invariants live in Markdown prose and ad-hoc scripts. When a field study tightens an invariant, such as raising the clean five-network `PaintOn -> PopOn` ceiling from `2.17s` to `3.27s` or distinguishing a 5-frame `PaintOn(".") -> EDM` wake pulse from a commercial spot, nothing automatically exercises that exact rule against both synthetic edge cases (a 33-bit `pts_90khz` wraparound mid-pulse, or an RF `TransportError` burst dropping the reverting `PopOn`) and archived real-world broadcasts.

Before `aircheck` builds a live broadcast-truth classifier ([`ideas/broadcast-truth-signals.md`](ideas/broadcast-truth-signals.md)), the canon itself needs to become an executable, continuously tested instrument.

## Guide-Level Explanation

The central idea behind this RFC is to unify `aircheck`'s broadcast canon into **one parameterized invariant engine (`aircheck-invariants`)** that evaluates the exact same typed Rust predicates over both synthetic `proptest` timelines and real archived `aircheck-corpus` sessions, fed by two explicit, decoupled inputs: a **fallible schedule prior** (`SessionContext`) and an **optional station capability baseline** (`StationProfile`).

```text
                       ┌──────────────────────┐
  Real corpus session  │  events.jsonl.zst +  │
  or proptest stream ──▶  SessionFacts pass   │──┐
                       │ (signed 33-bit PTS)  │  │
                       └──────────────────────┘  │   ┌─────────────────────────┐
                                                 ├──▶│  aircheck-invariants    │
  PSIP TVCT/EIT/ETT    ┌──────────────────────┐  │   │  (unified predicates)   │
  or external guide  ──▶ SessionContext prior │──┤   └───────────┬─────────────┘
  (context.json)       │ (fallible, tagged)   │  │               │
                       └──────────────────────┘  │               ▼
                                                 │   Pass | Violated | ContextSuspect
  Private market       ┌──────────────────────┐  │   UnverifiedRf | Inapplicable
  baseline file      ──▶ StationProfile       │──┘   + Drift findings & Queue progress
  (profiles.json)      │ (optional, local)    │
                       └──────────────────────┘
```

Two boundaries make this model hold up against messy real-world broadcasts.

### Why schedule priors are explicit, dual-provenance, and fallible (`SchedulePriors` / `SessionContext`)

Most interesting Tier-2 and Tier-3 invariants depend on *what kind of program aired*. `INV-304` (`RollUp -> PopOn|PaintOn`) applies to live news, not scripted comedies; `INV-204` and `INV-303` apply to rated primetime or syndicated entertainment, not unrated local news or non-commercial pledge drives; `INV-202`'s Act-return false-positive boundary matters specifically during scripted dramas.

Trying to infer program genre purely from the transport stream creates circularity: if a check assumes "any stream with `RollUp` captions is live news," it cannot detect a station broadcasting a `RollUp` commercial inside primetime or verify whether a syndicated show accidentally aired without `PopOn`. On the other hand, treating external EPG schedules (Gracenote, XMLTV, or DVR guide snapshots) as ground truth breaks the first Sunday a football game runs twenty minutes late or a holiday parade preempts a weekday morning show (`PER 0005`).

In accordance with the **Signal Preservation Axiom** ([`docs/canon/broadcast-signal-invariants.md`](../canon/broadcast-signal-invariants.md)), `aircheck` models schedule metadata as a tool-agnostic **`SessionContext` prior** (`context.json`) tagged with its provenance (`psip_only`, `external_epg`, or `manual_curated`), and loads it into a dual-provenance **`SchedulePriors { external: Option<SessionContext>, psip: SessionContext }`** container. `aircheck` *always* synthesizes the on-wire `psip` context from `PsipTvctChanged`, `PsipEitChanged`, `PsipEttChanged`, and `PsipStt` records even when `context.json` is present, so neither source shadows the other. When `external_epg` and on-wire `PSIP EIT` disagree on the overlapping program title (such as a holiday preemption missed by cloud EPG), `aircheck audit` surfaces a first-class **`PRIOR_DISAGREEMENT`** diagnostic and suppresses false `pmt_advisory`/`xds_ad_bus` drift. When an invariant fails under a pre-scheduled prior and coarse wire cues contradict the expected broadcast regime, the engine emits **`ContextSuspect`** instead of a false `Violated` falsification.

### Why station baselines stay separate from universal canon (`StationProfile`)

As `INV-201` and `INV-204` established across six tested broadcasters and a channel-share partner, ATSC 1.0 plants satisfy the same federal mandates through distinct two-layer SDI VANC and playout configurations: local ad-insertion buses either assert explicit `XDS = None` (`InjectsNone`), omit Field-2 XDS during commercials (`SilentVanc`), or sit behind primary upstream network feeds that normally omit V-Chip (`UpstreamAbsent`, while still permitting syndicated tapes on the same transmitter to trigger `SilentVanc`). Guide PID ranges, `STT` clock skew, `DTG1` AFD behavior, secondary `AC-3 bsmod`, and `CEA-708 CLW(0xFF)` patterns all vary by station.

`aircheck-invariants` therefore separates **universal and multi-network canon invariants** (`Tier 1` and `Tier 2`, evaluated on every session anywhere in North America) from **station-scoped capability profiles** (`Tier 3` and drift baselines). Profiles live in operator-owned local files (`profiles.json`) kept strictly outside this public repository, and `aircheck audit --emit-profiles` can synthesize starter profiles directly from clean captures so onboarding a new market or RF tower takes one command.

### Walking through a nightly multi-tower audit

To see how these pieces behave together, follow an operator running a scheduled nightly audit over a day's rotating captures:

```sh
aircheck audit ./corpus/daily/2026-12-31 \
  --profiles ./market-profiles.json \
  --emit-profiles ./candidate-profiles.json \
  --only-exceptions \
  --format md
```

The directory holds captures across several physical RF towers, each containing `session.json`, `events.jsonl.zst`, and (when the operator's local capture wrapper queried their EPG) an optional `context.json`. Four sessions from that day (plus a local `cargo test` edit the next morning) illustrate the full range of outcomes.

#### Scene 1: Ordinary green primetime capture

The first session is a clean 1-hour primetime capture on an established `InjectsNone` affiliate (`0.04%` transport errors, `0` `GopBufferOverflow` events). Its `context.json` (`guide_source: "external_epg"`) reports a rated `TV-14` scripted comedy airing across the hour.

`aircheck-invariants` makes one streaming pass over `events.jsonl.zst` to extract `SessionFacts` using signed 33-bit `pts_90khz` deltas. Every universal check passes: all `19` clean `PaintOn -> PopOn` pulses revert within `0.30s–2.10s` (`INV-202`), all `2,410` `DefineWindow` commands use `col_count == 32` with `0` `Reset` opcodes and `0` post-lock `AC-3` shifts (`INV-203`), and `XDS 0x01:0x05` matches the station's `InjectsNone` ad-bus profile across `4` local avails (`INV-204`, `INV-303`). `STT` skew (`+590 ms`) sits inside the profile's `[0, +1500] ms` envelope, and `DTG1` AFD remains absent as expected.

Under `--only-exceptions`, this session produces **zero noise**. Behind the scenes, because the session passed the clean-RF gate (`<= 0.15% TE`, `0` `GopBufferOverflow`) on a second primetime genre for that affiliate, the batch accumulator quietly increments the Active Falsification Queue counter for `INV-303` toward its `>= 5` local-avail Tier-2 replication gate.

#### Scene 2: Tricky edge case — a live sports overrun makes the guide lie

The second session is an evening hour on another established affiliate. Its `context.json` (`guide_source: "external_epg"`) says a `TV-G` syndicated quiz show started at `19:00:00` (`genres: ["Game Show"]`, `content_rating: "TV-G"`, `is_live: false`). In reality, an afternoon basketball game ran eighteen minutes long.

On the wire, minutes `0` through `18` carry continuous `EIA-608 RollUp(3)` captions, `0` `PopOn` cues, and `XDS 0x01:0x05 = None`, while `PMT 0x87` dutifully flips to `TV-G` at `19:00:00` on wall-clock schedule (`INV-102`). At `19:18:04`, the video bus cuts cleanly to the syndicated feed: `XDS` jumps to `TV-G` and captions switch to `PopOn`.

A naive script evaluating `INV-302` or `INV-204` against `context.json` would scream `Violated`: eighteen minutes of a `TV-G` quiz show aired with `XDS = None`! Instead, `aircheck-invariants` checks the predicate's precondition provenance. The rating and genre came from an unverified `external_epg` prior, and the wire exhibits a clear live-program contradiction (sustained `RollUp` with `0` `PopOn` and `XDS = None`, followed by a synchronized switch to `PopOn` + `TV-G`). The invariant therefore returns **`ContextSuspect`** with the exact `1,084s` offset rather than `Violated`. The operator sees a concise note explaining why the prior was distrusted, without polluting the canon failure count or falsely flagging a station bug.

#### Scene 3: Real anomaly and station drift discovery

Two genuinely interesting changes show up in the rest of the batch.

First, the operator added a sixth physical RF carrier to their nightly sweep: a non-commercial public-television multiplex that has no entry in `market-profiles.json` yet. During a children's program, the stream carries `PMT 0x87 = ABSENT` alongside upstream `XDS 0x01:0x05 = TV-Y`, a secondary `AC-3` stream at `bsmod = 4 (D)` (Dialogue) mono `-27 dB`, and native **`CEA-708` windows with `relative_positioning = true`, `anchor_vertical = 99`, and `col_count = 42`**.

Because `INV-203` is a universal Tier-2 invariant with an explicit boundary condition ("not guaranteed universal across every North American broadcaster"), the engine evaluates it even without a station profile and emits a crisp **`ANOMALY`**: `412 / 412` `DefineWindow` commands carried `col_count == 42`, the corpus's first confirmed sighting of native 42-column `CEA-708`. At the same time, because `--profiles` was supplied and no `MultiplexProfile` matched this carrier, the drift comparator emits a **`DRIFT`** (`unprofiled_multiplex`) notice and `--emit-profiles` exports a candidate profile record capturing its `STT` skew, `MGT` guide PIDs, `PMT 0x87 = absent`, `AC-3 bsmod = 4 (D)` mono track, and `native_42col` caption capability. Once the operator inspects and merges that profile (and updates `docs/canon/` if warranted), subsequent nights on that multiplex run quietly against its known native-42-column baseline.

Second, on an existing affiliate whose `StationProfile` expects `stt_skew_ms` in `[+24000, +29000]` (matching the `+26.5s` clock lag observed in `PER 0003`), tonight's capture reports `+480 ms`. No universal broadcast law broke — in fact, the station's engineers finally fixed their PSIP clock. The engine emits a **`DRIFT`** finding rather than `FAIL` or `ANOMALY`, prompting the operator to verify and update their local `market-profiles.json`.

#### Scene 4: The exact same predicates running in `cargo test`

The following morning, an engineer edits the `INV-202` predicate to handle a newly observed edge case. Running `cargo test` executes `proptest` suites inside `aircheck-invariants` that construct synthetic `Vec<CorpusRecord>` timelines and pass them through the exact same `SessionFacts::from_records` and `Invariant::evaluate` code paths used by `aircheck audit`:

- A synthetic `PaintOn -> PopOn` pulse straddling the 33-bit `pts_90khz` wraparound boundary (`(1 << 33) - 45_000` to `45_000`, `1.00s` elapsed) must still return `Pass` — catching any accidental raw `u64` subtraction immediately.
- Injecting `120` video-PID `TransportError` discontinuities at `+0.9s` inside a `4.8s` `PaintOn -> PopOn` reversion window must transition that event from `Violated` (exceeding the `4.50s` clean ceiling) to `UnverifiedRf` (RF-contaminated window, matching the real ABC and CBS outliers in `PER 0003` and `PER 0004`).
- Generating a 5-frame (`133.5 ms`) `PaintOn -> PAC -> "." -> EDM` wake pulse followed `17.18s` later by `PopOn` must be tagged as a wake pulse rather than failing the commercial reversion bound.

If a bug creeps into `SessionFacts` extraction or predicate logic, `proptest` shrinks it to a five-record failing timeline before it ever runs over a single real broadcast archive.

## Reference-Level Explanation

### Workspace integration and crate boundaries

This RFC adds one new library crate, `crates/aircheck-invariants`, to the existing Rust 2024 workspace (`resolver = "3"`), and wires a new `audit` subcommand into `crates/aircheck-cli`.

| Crate | Responsibility | I/O Boundary |
|---|---|---|
| `aircheck-wire` | Sans-I/O MPEG-TS demuxer, PSI/PSIP, MPEG-2 anchor-interval reorderer, EIA-608/XDS/CEA-708, `DTG1` AFD, and AC-3 header parsers | Pure sans-I/O (`&[u8]` in, `WireRecord` out); zero network, disk, or async dependencies |
| `aircheck-corpus` | `SessionManifest`, `CorpusRecord` / `CorpusEvent` envelope, `VchipSilenceTracker`, reversible `CorpusSink` (`JsonlZstdSink`), streaming reader (`iter_records_tolerant`), and offline `replay_session` | Local filesystem / zstd serialization |
| `aircheck-invariants` | `SessionContext` and `StationProfile` schemas, streaming `SessionFacts` extractor, executable canon `Invariant` registry, drift comparator, Active Queue accumulators, and `proptest` synthetic timeline generators | Pure offline computation over `CorpusRecord` iterators/slices and deserialized JSON; zero network, tuner, or async dependencies |
| `aircheck-tuner` | HDHomeRun HTTP discovery/status, unlocked port `65001` UDP/RTP capture with hardware PID filtering, and polite contention yield | Async / synchronous network I/O |
| `aircheck-cli` | `aircheck` binary exposing `ingest`, `capture`, `survey`, `summary`, `replay`, `inspect`, `timeline`, and now `audit` | CLI process boundary |

Keeping `aircheck-invariants` free of tuner I/O and filesystem coupling (with thin file-loading helpers confined to a `loader` module or `aircheck-cli`) ensures that every predicate can run identically inside `cargo test`, inside `aircheck audit`, and inside future tools such as a CI corpus regression harness.

### Verdict taxonomy and triage severity banding

Every invariant evaluation over one `(SessionFacts, ProgramFacts)` target returns a structured `InvariantOutcome`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EpistemicTier {
    Tier1,
    Tier2,
    Tier2Candidate,
    Tier3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Preconditions verified, RF gate passed, invariant holds.
    Pass,
    /// Preconditions verified, RF gate passed, invariant broken.
    Violated,
    /// Assertion failed under a pre-scheduled prior (`external_epg` or `psip_only`)
    /// that conflicts with a positive live-regime wire contradiction (likely overrun,
    /// preemption, or stale guide). Never emitted under `manual_curated` or when
    /// `PopOn` captions confirm the expected scripted/syndicated regime.
    ContextSuspect,
    /// Session or local event window failed the invariant's RF/parser cleanliness
    /// gate (TE% threshold, local video-PID TE/CG burst, GopBufferOverflow > 0,
    /// or truncated events.jsonl.zst tail).
    UnverifiedRf,
    /// Session genre, capture scope, or station archetype lies outside the
    /// invariant's documented scope.
    Inapplicable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvariantOutcome {
    pub invariant_id: String,
    pub tier: EpistemicTier,
    pub program: Option<u16>,
    pub verdict: Verdict,
    pub summary: String,
    /// Structured numerator/denominator counts and exact pts_90khz witnesses.
    pub evidence: serde_json::Value,
}
```

Separating `UnverifiedRf` and `ContextSuspect` from `Violated` is load-bearing. `UnverifiedRf` enforces the "no contaminated-capture promotion" rule from [`invariant-authoring-guide.md`](../canon/invariant-authoring-guide.md) directly in code: a capture with `GopBufferOverflow > 0`, an incomplete or truncated archive, or elevated `TE%` cannot silently falsify a Tier-2 law or count toward an Active Falsification Queue promotion gate. On current anchor-interval parser builds (which hold only one reference anchor rather than a fixed 64-picture GOP cap; see [`atsc-wire-baseline.md`](../canon/atsc-wire-baseline.md) Section 4 Item 1), `GopBufferOverflow > 0` simultaneously fails `INV-104` (`FAIL`) and gates downstream Tier-2/Tier-3 invariants to `UnverifiedRf` so a single parser regression never cascades into spurious Tier-2 anomalies. Likewise, `ContextSuspect` prevents schedule lies from triggering false canon failures while still leaving an auditable trace for human review.

Ownership between behavioral invariants and station-profile drift is kept strictly separated so no single signal change double-reports ambiguously:

- **`Invariant::evaluate`** evaluates canon behavioral laws and returns `Vec<InvariantOutcome>`. It uses matched profiles only to scope Tier-3 station-specific checks (`INV-305`, `INV-308`, `INV-309`) or recognize explicitly baselined exceptions (such as a known `native_42col` broadcaster under `INV-203`).
- **`compare_profile_drift`** runs as a separate pass *only when `--profiles` is supplied*, diffing steady-state station capabilities (`stt_skew_ms`, `mgt_guide_pids`, `pmt_advisory`, `xds_ad_bus`, `afd_mode`, `ac3_tracks`, `cea708_profile`, `clw_profile`) on clean complete sessions plus sustained physical RF telemetry drops (`rf_telemetry_step_drop`, evaluated prior to the `is_clean_rf` gate so severe antenna drops causing `TE > 0.15%` still surface) against the matched `MultiplexProfile` and `ProgramProfile` baselines and emitting `DriftFinding` records (including `unprofiled_multiplex` when an RF-clean capture matches no entry in `profiles.json`). When `--profiles` is omitted, zero `DriftFinding` records are emitted (while `SessionAuditReport.tuner_rf` and `INV-104` evidence still preserve observed step drops).

To keep daily unattended reports actionable and quiet on green days, the audit renderer organizes findings into **three actionable exception bands** (`FAIL`, `ANOMALY`, `DRIFT`), **three non-blocking diagnostic callouts** (`PRIOR_DISAGREEMENT`, `CONTEXT_SUSPECT`, `UNVERIFIED_RF`), and **one batch rollup** (`QUEUE_PROGRESS`):

| Output Category | Band / Callout | Trigger Condition | Meaning to Operator |
|---|---|---|---|
| **Actionable exception** | **`FAIL`** | Any `Tier1` invariant returns `Violated` (for example, `GopBufferOverflow > 0` on anchor-interval builds or non-monotonic stream invariants). | Hard parser regression or physical/wire invariant broken; inspect immediately (exit `2`). |
| **Actionable exception** | **`ANOMALY`** | Any `Tier2`, `Tier2Candidate`, or profile-scoped `Tier3` invariant returns `Violated` on an RF-clean, context-verified capture (for example, first program-level native 42-col `CEA-708` sighting under `INV-203`, a clean `0-TE` commercial `PaintOn -> PopOn` exceeding `4.50s` under `INV-202`, or a mid-show `DTG1` AFD false positive under `INV-308`). | Genuine broadcast counterexample or newly observed plant behavior; candidate for colleague review and canon refinement (exit `3`). |
| **Actionable exception** | **`DRIFT`** | `compare_profile_drift` detects steady-state divergence from a matched `StationProfile` baseline (`stt_skew_ms`, `mgt_guide_pids`, `pmt_advisory`, `xds_ad_bus`, `afd_mode`, `ac3_tracks`, `cea708_profile`, `clw_profile`), a sustained physical RF telemetry drop (`rf_telemetry_step_drop`), or an unseen multiplex when `--profiles` is supplied. | Station configuration or RF reception changed, or a new tower was added; verify and update local `profiles.json` or antenna alignment (exit `4`). |
| **Diagnostic callout** | **`PRIOR_DISAGREEMENT`** | `SchedulePriors` observes conflicting overlapping program titles between `external_epg` (`context.json`) and on-wire `PSIP EIT` (e.g., holiday special preemption missed by cloud EPG). | Surfaces independent schedule provenance divergence and suppresses false `pmt_advisory`/`xds_ad_bus` drift; informational (exit `0`). |
| **Diagnostic callout** | **`CONTEXT_SUSPECT`** | Any Tier-2/3 invariant returns `Verdict::ContextSuspect`. | Pre-scheduled guide prior (`external_epg` or `psip_only`) contradicted live wire cues (likely overrun/preemption); non-blocking unless `--strict` (exit `4`). |
| **Diagnostic callout** | **`UNVERIFIED_RF`** | Session or local event window returned `Verdict::UnverifiedRf`. | RF noise, truncation, or parser overflow disqualified the capture from canon evaluation; non-blocking unless `--strict` (exit `4`). |
| **Batch rollup** | **`QUEUE_PROGRESS`** | RF-clean sessions contribute verified observations toward open items in Section 5 (Active Falsification Queue) of `broadcast-signal-invariants.md`. | Informational replication progress across the audited batch (shown under `--only-exceptions` only once a gate reaches its target threshold); never triggers non-zero exit codes. |

### `SessionContext` sidecar contract (`context.json`)

`SessionContext` is an optional, tool-agnostic JSON document (`schema_version = 1`) stored alongside `session.json` and `events.jsonl.zst` inside a corpus session directory as `context.json`. Neither `aircheck-wire` nor `aircheck-corpus` fetches external EPG feeds; any local capture wrapper or guide-adapter script can write `context.json` at capture time (or retroactively for archived sessions).

```json
{
  "schema_version": 1,
  "captured_at_utc_ms": 1798761600000,
  "guide_source": "external_epg",
  "provider": "xmltv-local",
  "rf_channel": 24,
  "channels": [
    {
      "virtual_channel": "2.1",
      "program_number": 3,
      "airings": [
        {
          "title": "Evening Quiz Hour",
          "episode_title": "Championship Round",
          "start_utc_s": 1798761600,
          "duration_s": 1800,
          "categories": ["Series"],
          "genres": ["Game Show"],
          "tags": ["CC", "Stereo"],
          "content_rating": "TV-G",
          "series_id": "SH00001234",
          "is_live": false,
          "is_new": true
        }
      ]
    }
  ]
}
```

The corresponding Rust contract in `aircheck-invariants` specifies exact field types and defaults:

```rust
pub const CONTEXT_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuideSource {
    /// Synthesized solely from on-wire PSIP TVCT/EIT/ETT/STT tables; like cloud
    /// EPG feeds, North American PSIP EIT is statically pre-scheduled and
    /// therefore shares the `ContextSuspect` overrun guard.
    PsipOnly,
    /// Populated by an external schedule feed (XMLTV, Gracenote, DVR API);
    /// treated as a fallible prior subject to `ContextSuspect` downgrades.
    ExternalEpg,
    /// Human-verified ground truth (e.g., visually spot-checked calibration clip);
    /// never downgraded to `ContextSuspect`.
    ManualCurated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionContext {
    pub schema_version: u32,
    pub captured_at_utc_ms: i64,
    pub guide_source: GuideSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Optional broadcast-start UTC anchor for offline single-program recordings
    /// whose SessionManifest.started_at_utc_ms records ingest time and which lack
    /// PID 0x1FFB PsipStt timestamps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broadcast_start_utc_s: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rf_channel: Option<u16>,
    #[serde(default)]
    pub channels: Vec<ChannelContext>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelContext {
    pub virtual_channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_number: Option<u16>,
    #[serde(default)]
    pub airings: Vec<AiringPrior>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiringPrior {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub start_utc_s: i64,
    pub duration_s: u32,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_rating: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_id: Option<String>,
    #[serde(default)]
    pub is_live: bool,
    #[serde(default)]
    pub is_new: bool,
}
```

#### Dual-provenance `SchedulePriors` and always-on `psip_only` synthesis

`aircheck-invariants` **always** synthesizes a deterministic `GuideSource::PsipOnly` `SessionContext` directly from the session's `SessionFacts` and pairs it alongside any sibling `<session-dir>/context.json` inside `SchedulePriors { external: Option<SessionContext>, psip: SessionContext }`:

1. Map each `TvctChannel` (`major_channel.minor_channel`, `program_number`, `source_id`) from `WireEvent::PsipTvctChanged` into a `ChannelContext`.
2. Join `EitEvent` entries from `WireEvent::PsipEitChanged` by `source_id`, selecting airings whose interval `[start_utc_s, start_utc_s + length_seconds]` overlaps the session broadcast window. Convert `EitEvent.start_time_gps` to Unix UTC seconds via `i64::from(start_time_gps) + GPS_EPOCH_UNIX_SECS - i64::from(gps_utc_offset)` using the session's observed `PsipStt.gps_utc_offset` (falling back to `18` seconds if `EIT` arrived without `STT`). For offline `OfflineFile` / `OfflineHttp` captures (where `manifest.started_at_utc_ms` records the short ingest wall-clock run rather than broadcast airtime), derive the broadcast window from observed `PsipStt.utc_ms` bounds first, falling back to `manifest.started_at_utc_ms`..`ended_at_utc_ms` only for live captures.
3. Populate `content_rating` from `EitEvent.advisories` when present, and attach matching `PsipEtt.text` descriptions when `PsipEtt.source_id` and `event_id` match. Because ATSC PSIP `EIT` carries no `genres`, `is_live`, or `series_id` fields, those remain empty/default under `PsipOnly`.
4. On offline `SingleProgram` sessions (`CaptureScope::SingleProgram` without `PID 0x1FFB`), `SessionContext` binds `ChannelContext` entries to `ProgramFacts` by explicit `program_number` first, or directly to the sole observed program when `channels.len() == 1` and `programs.len() == 1` (mapping `AiringPrior.start_utc_s` onto `pts_90khz` offsets via `broadcast_start_utc_s` when provided). When `context.json` is absent on a `SingleProgram` recording, `channels` is empty; wire-universal invariants (`INV-104`, `INV-202` raw timing bounds, `INV-203`) still run while genre-dependent predicates cleanly return `Inapplicable`.

#### `ContextSuspect` downgrade rules

In North American ATSC 1.0, both external EPG feeds and on-air PSIP `EIT` tables are statically exported from traffic schedules rather than wired to the live master-control switcher, so the real epistemic boundary is **pre-scheduled traffic priors (`ExternalEpg` and `PsipOnly`)** versus **verified ground truth (`ManualCurated`)**. A predicate downgrades `Violated` to `ContextSuspect` if and only if all three conditions hold:

1. The invariant is `Tier2`, `Tier2Candidate`, or `Tier3` (never `Tier1` wire/parser invariants).
2. The failing assertion relied on an airing claim from `GuideSource::ExternalEpg` or `GuideSource::PsipOnly`, never `GuideSource::ManualCurated`.
3. `SessionFacts` exhibits a **positive live-regime wire contradiction** with the prior's expected broadcast regime: specifically, an airing expected to carry rated scripted or syndicated programming (`PopOn`) instead carries sustained `RollUp` captions (`>= 60%` of active caption frames over a `>= 180s` span) paired with `XDS = None`/absent, or a clean mid-session regime cut (`RollUp + XDS=None` switching simultaneously to `PopOn + XDS=rated`) consistent with an overrun handoff. When `PopOn` captions confirm the expected scripted or syndicated regime (for example, sustained `PopOn` drama dialogue with `0` valid `XDS 0x01:0x05` on a profiled `InjectsNone` station), the predicate **never** downgrades to `ContextSuspect` — it surfaces cleanly as `ANOMALY` or `DRIFT`.

### `StationProfile` schema (`profiles.json`) and auto-synthesis

Because an ATSC 1.0 physical RF carrier multiplexes a primary HD affiliate alongside channel-sharing partners and SD diginets with distinct wire behaviors, the station-profile catalog (`StationProfileSet` in `profiles.json`) cleanly separates **multiplex-level capabilities** (`MultiplexProfile`, shared across the physical RF carrier) from **per-program service capabilities** (`ProgramProfile`, scoped to one virtual channel or MPEG program). Profile files are market-agnostic, strictly optional, and kept outside the public repository.

```json
{
  "schema_version": 1,
  "multiplexes": [
    {
      "id": "affiliate-a-mux",
      "match": {
        "rf_channel": 24,
        "transport_stream_id": 1024
      },
      "stt_skew_ms": { "min": 24000, "max": 29000 },
      "mgt_guide_pids": {
        "eit": ["0x1d00-0x1d07"],
        "ett": ["0x1e00-0x1e07"]
      },
      "programs": [
        {
          "id": "affiliate-a-hd",
          "match": {
            "program_number": 3,
            "virtual_channel": "2.1"
          },
          "pmt_advisory": "present",
          "xds_ad_bus": "injects_none",
          "afd_mode": { "kind": "locked", "code": 10 },
          "ac3_tracks": [
            { "pmt_lang": "eng", "layout": "5.1", "bitrate_kbps": 384, "dialnorm": 24, "bsmod": 0 },
            { "pmt_lang": "spa", "layout": "2.0", "bitrate_kbps": 192, "dialnorm": 24, "bsmod": 0 }
          ],
          "cea708_profile": {
            "mode": "upconverted_32col",
            "active_services": [1]
          },
          "clw_profile": "multi_service_splice_flush"
        }
      ]
    }
  ]
}
```

The schema encodes the exact wire properties verified in `PER 0003` and `PER 0004`:

- **`pmt_advisory`:** `present` (emits `PMT` descriptor `0x87` on rated programming, absent only on unrated news/sports), `absent` (omits `PMT 0x87` across all programs, as observed on the tested CBS and public-TV primary HD feeds), or `program_dependent`.
- **`xds_ad_bus` (backward-compatible serde alias `xds_archetype`):** `injects_none` (alias `explicit_none`, local ad bus actively asserts `None` on local avails while upstream feed stays rated through national pods), `silent_vanc` (alias `vchip_silence`, local ad bus omits Field-2 XDS during commercials, yielding `XdsSilence`/`XdsResumed` whenever an XDS-bearing feed cuts to ads), or `upstream_absent` (alias `absent`, primary upstream network feed normally omits `0x01:0x05` V-Chip while still permitting syndicated tapes on the same transmitter to exhibit `silent_vanc`).
- **`afd_mode`:** `locked { code: u8 }` (e.g., `10` or `8`), `absent` (`0` `DTG1` payloads under anchor-interval Sequence/GOP retention), or `local_insert_toggles { nominal: u8, insert: u8 }` (e.g., `8 <-> 0` as in `INV-308`).
- **`ac3_tracks`:** Expected per-track `pmt_lang`, `layout`, `bitrate_kbps`, positive 5-bit `dialnorm` (`24` for `-24 dB`, `27` for `-27 dB`, matching `aircheck_wire::Ac3Header::dialnorm`), and `bsmod` (`0 = CM`, `2 = VI`, `4 = D`). Any unexpected post-lock change triggers `INV-203` (`ANOMALY`), while a steady-state change across sessions (such as `bsmod` flipping from `0` to `2`) triggers `DRIFT`.
- **`cea708_profile`:** `upconverted_32col` (`col_count == 32` on 100% of `DefineWindow` commands) or `native_42col` (e.g., `col_count == 42`, optional `relative_positioning`), plus expected `active_services` (such as `[1, 2, 3]` on Spanish-captioned feeds from `INV-309`).
- **`clw_profile`:** `multi_service_splice_flush` (`s1..s6` synchronized `CLW(0xFF)`, `INV-305`), `single_service_idle_clear` (`s1` or `s2` periodic keepalive), or `absent`.

#### Matching semantics and `--emit-profiles` synthesis

Multi-field `match` blocks use **conjunctive (`AND`) semantics**: every field present in `match` must agree with the observed stream (`rf_channel` and optional `transport_stream_id` for `MultiplexProfile`; `program_number`, `source_id`, `virtual_channel`, and `short_name` for `ProgramProfile`), with the most specific matching entry winning if multiple rules match. For offline `SingleProgram` recordings whose remuxed `program_number` may differ from OTA and which lack `rf_channel`/`TVCT`, callers may pass `--profile <program-id>` explicitly to bind a `ProgramProfile` directly to the sole observed program; otherwise, universal Tier-1/Tier-2 invariants run profile-free and drift checks are skipped cleanly.

Passing `--emit-profiles <FILE>` synthesizes candidate `MultiplexProfile` and `ProgramProfile` entries from any RF-clean, complete session (`TE% <= 0.15%`, `GopBufferOverflow == 0`, observed `pts_90khz` media duration `>= 300s` for `STT`/`MGT`/`PMT 0x87`/`AC-3`/`AFD`/`708`, and `>= 1` rated airing or observed `XDS` traffic/liveness for `xds_ad_bus`), writing a standalone JSON file that the operator can inspect and merge into their private baseline rather than silently mutating `profiles.json` in place.

### Deterministic `SessionFacts` extraction and unified predicate architecture

Every measurement bug caught in `PER 0003` and `PER 0004` stemmed from re-implementing ad-hoc event scans in scripts. `aircheck-invariants` eliminates that class of error by funneling every real corpus session and every synthetic test stream through one pure, single-pass extractor:

```rust
pub struct SessionFacts {
    pub manifest: SessionManifest,
    pub truncated_input: bool,
    pub total_records: u64,
    pub rf: RfHealthFacts,
    pub psip: PsipMultiplexFacts,
    pub programs: BTreeMap<u16, ProgramFacts>,
}

impl SessionFacts {
    pub fn from_records<I>(manifest: SessionManifest, records: I, truncated_input: bool) -> Self
    where
        I: IntoIterator<Item = CorpusRecord>;
}
```

Four non-negotiable measurement invariants are enforced centrally inside `SessionFacts::from_records`:

1. **Signed 33-bit `pts_90khz` timing only:** Every inter-event duration (including `PaintOn -> PopOn` reversion deltas, `XDS` blink lengths, `AFD` toggle durations, `CEA-708` block-silence spans, and local RF-error correlation windows) is computed via `aircheck_wire::pts_delta_90khz` / `pts_delta_secs`, never `observed_at_utc_ms`. `SessionFacts` also records `stt_skew_ms` samples (`observed_at_utc_ms - table.utc_ms`) separately from `pts_90khz` for `INV-104` and station drift checks.
2. **Explicit RF cleanliness and local-window correlation:** `RfHealthFacts` computes session-wide `te_rate = transport_errors as f64 / packets_seen as f64` (using `SessionEnded.packets_seen` or `manifest.packets_seen`, marking `UnverifiedRf` if `packets_seen == 0`), counts `DiscontinuityKind::GopBufferOverflow`, `SectionCrcError`, `ContinuityGap`, and `TsSyncLoss`, and retains an indexed timeline of per-PID `TransportError` and `ContinuityGap` `pts_90khz` timestamps. Every `PaintOnEvent` and `XdsTransition` recorded in `ProgramFacts` carries exact counts of video-PID `TE` and `CG` events falling inside its local correlation window (`[-1.5s, +6.0s]` around `PaintOn`, `[-3.0s, +3.0s]` around `XDS`), reproducing the `PER 0003`/`PER 0004` cleanliness attribution automatically.
3. **Full-population caption and `XDS` accounting:** `ProgramFacts` computes `CEA-708` per-service silence across *all* `Cea708ServiceBlock` arrivals (and separately across non-whitespace `Cea708Command::Text` blocks) rather than between `DeleteWindows(0xFF)` clears, preventing the `ToggleWindows` false-gap trap. It also tags 5-frame (`<= 250 ms`) `PaintOn -> PAC -> "." -> EDM` wake pulses (`is_sync_dot_wake`), records `col_count` / `relative_positioning` / `anchor_vertical` histograms across every standard-service (`s1..s6`) `DefineWindow`, detects synchronized `s1..s6 ClearWindows(0xFF)` bursts (partitioning rapid `< 2.0s` `>= 3`-burst wipe trains separately), and tracks valid `XdsPacket` transitions (including `D/L/S/V`, `ProgramName`, `MpaaRating`, `NetworkName`, and `CallLetters`) separately from `checksum_valid == false` RF fragments (reporting `invalid_near_rf_burst` instead of naive post-dedup ratios).
4. **Honest crash and truncation detection:** Because `JsonlZstdSink` flushes complete bounded zstd frames periodically but only writes `manifest.end_reason` and final `packets_seen` in `finish()`, a `SIGKILL` immediately after a frame flush leaves `was_truncated() == false` while `manifest.end_reason == None` and `packets_seen == 0`. `SessionFacts` therefore tracks both `truncated_input` (`iter_records_tolerant::was_truncated()`) and `session_complete` (`!truncated_input && (manifest.end_reason.is_some() || observed_session_ended_with_packets)`), so `require_complete_session` flags any crashed partial capture as `UnverifiedRf` rather than counting it as a full hour.

#### Unified `Invariant` trait and `proptest` dual execution

Each canon rule implements one uniform trait taking a resolved profile view (`ResolvedProfiles` holds `Option<&MultiplexProfile>` plus the resolved per-program `BTreeMap<u16, &ProgramProfile>`, which seamlessly carries `--profile <ID>` bindings on offline `SingleProgram` recordings):

```rust
pub struct RfGate {
    pub max_session_te_rate: Option<f64>,   // e.g., Some(0.0015) for 0.15%
    pub require_zero_gop_overflow: bool,
    pub require_complete_session: bool,
}

pub struct ResolvedProfiles<'a> {
    pub multiplex: Option<&'a MultiplexProfile>,
    pub programs: BTreeMap<u16, &'a ProgramProfile>,
}

pub trait Invariant: Send + Sync {
    fn id(&self) -> &'static str;
    fn tier(&self) -> EpistemicTier;
    fn rf_gate(&self) -> RfGate;

    fn evaluate(
        &self,
        facts: &SessionFacts,
        priors: &SchedulePriors,
        profiles: &ResolvedProfiles<'_>,
        options: &AuditOptions,
    ) -> Vec<InvariantOutcome>;
}
```

Dual execution spans two complementary `proptest` layers inside `cargo test`:

- **Wire-parser properties in `aircheck-wire`:** Property tests over generated byte slices and packet sequences assert `pts_delta_90khz` antisymmetry and wraparound invariants, `Cea608Decoder` CC1/CC2 isolation and `(0x00, 0x00)` null-gap dedup resets, `XdsDecoder` checksum rejection, `Mpeg2VideoScanner` display-order emission across Open GOPs and 10-bit `temporal_reference` wraps, `parse_dtg1_afd` trailing-zero stuffing invariance, and `parse_ac3_syncframe_header` field bounds.
- **Invariant-engine properties in `aircheck-invariants`:** Composable `proptest` strategies generate synthetic `CorpusRecord` timelines directly (valid and adversarial `PaintOn -> PopOn` pulses across 33-bit PTS wraparound boundaries, injected video-PID `TransportError` bursts inside reversion windows, `PaintOn(".") -> EDM` wake pulses, `VchipSilenceTracker` silence/resumption cycles, `ToggleWindows` Spanish dialogue vs. true break silence, and `ExternalEpg` vs. `ManualCurated` prior contradictions) and invoke the *exact same* `SessionFacts::from_records` + `Invariant::evaluate` pipeline that `aircheck audit` executes on real captures.

### Initial canon invariant registry and Active Queue accumulators

The initial registry in `aircheck-invariants` maps 1:1 to every active entry in [`docs/canon/broadcast-signal-invariants.md`](../canon/broadcast-signal-invariants.md). Physical or regulatory framing invariants (`INV-101`, `INV-102`, `INV-103`) explain *why* wire behaviors occur rather than asserting a boolean packet check on their own; the registry models their testable wire consequences and prerequisites explicitly rather than inventing bogus checks.

| Canon ID | Tier | RF Gate | Inputs Used | Executable Check / Measurement |
|---|---|---|---|---|
| **`INV-101`** | `Tier1` | Parser-only | `SessionFacts` | Verifies EIA-608 CC1/CC2 framing invariants (`raw_pairs` decoded without leaking control `b2` into text) and `PopOn` pre-roll consistency in synthetic `proptest` streams. |
| **`INV-102`** | `Tier1` | None *(observational)* | `Facts` + `Priors` | Purely observational cross-check: preserves `PMT 0x87`, full `XDS` provenance (`D/L/S/V` sub-rating shifts, `ProgramName`, `MpaaRating`, `NetworkName`, `CallLetters`), `PRIOR_DISAGREEMENT` notices, and `ContextSuspect` overrun signals (never emits `Violated` / `FAIL`). |
| **`INV-103`** | `Tier1` | None *(observational)* | `Facts` | Purely observational coverage audit: reports uncaptioned `XDS == None` / `AFD == 0` / `CLW` bursts, rapid `CLW` wipe trains, `SCTE-35` sections, and `CC2`/text-mode frames as measurable evidence of the FCC commercial captioning blind spot (never emits `Violated`). |
| **`INV-104`** | `Tier1` | Parser-only | `Facts` | Asserts `GopBufferOverflow == 0` (unless `--allow-legacy-gop-overflow` is set for pre-anchor-interval archives), valid signed 33-bit `pts_90khz` deltas, and records `observed_at_utc_ms - PsipStt.utc_ms` skew plus `TunerRfStats` telemetry (baseline and step-drop drift owned by `compare_profile_drift`). |
| **`INV-201`** | `Tier2` | `<= 0.15% TE` | `Facts` | Verifies dynamic `MGT` discovery of `EIT`/`ETT` PIDs (`>= 30s` dwell before flagging absent `ETT`) and extracts the per-multiplex/program capability fingerprint consumed by `compare_profile_drift`. |
| **`INV-202`** | `Tier2` | `<= 0.15% TE` + local `0 TE/CG` | `Facts` + `Priors` | Evaluates every `CC1 PaintOn` pulse: excludes continuous-`PaintOn` streams, Act-end non-reverting cues (`> 5.50s`), and tagged 5-frame `PaintOn(".") -> EDM` wake pulses; pairs reversions within the `5.50s` window and flags clean `0-TE/0-CG` single-cue commercial reversions exceeding the `4.50s` anomaly ceiling (`PER 0005`) as `Violated` (`ANOMALY`), downgrading locally RF-hit outliers to `UnverifiedRf`. |
| **`INV-203`** | `Tier2` | `<= 0.15% TE` | `Facts` + `Profiles` | Audits program-level `CEA-708 DefineWindow col_count == 32` (`Violated` / `ANOMALY` on program-level non-32-col shifts [`col >= 38` sustained, `>= 10% > 32-col`, or `>= 5%` with `>= 3` non-32-col windows] unless `ProgramProfile.cea708_profile` expects `native_42col`, while preserving isolated commercial shrink-wrapped spots and extended-service beacons), `Reset (0x8F) == 0`, and `0` post-lock `AC-3` structural transitions (`acmod`, bitrate, `dialnorm`, `bsmod`). Steady-state `bsmod` changes across sessions are owned by `compare_profile_drift`. |
| **`INV-204`** | `Tier2` | `<= 0.15% TE` | `Facts` + `Priors` + `Profiles` | Evaluates the two-layer SDI VANC splice model (`injects_none`, `silent_vanc`, `upstream_absent`) and checks intra-session behavioral consistency (`rated <-> None` local avail injection vs. sustained break-level `XdsSilence`, permitting unrated `XDS = None`-in-acts tapes on `silent_vanc` buses; subject to `ContextSuspect` under pre-scheduled priors; steady-state shifts against `ProgramProfile.xds_ad_bus` are emitted by `compare_profile_drift`). |
| **`INV-302`** | `Tier3` | `<= 0.15% TE` | `Facts` + `Priors` + `Profiles` | On `injects_none` syndicated airings, tracks `XDS` break-entry/exit structure, corroborated `< 1s` micro-blinks (paired with `CLW` or following `PaintOn`/`XDS=None`), and uncaptioned promotional islands. |
| **`INV-303`** | `Tier2Candidate` | `<= 0.15% TE` | `Facts` + `Priors` + `Profiles` | On `injects_none` rated primetime/syndicated airings, links local `XDS -> None` avails (`15.0s..=300.0s`, preserving `> 300s` unrated live spans separately) to preceding `180s` national `PaintOn` pods and local `0x01:0x03 ProgramName` clip slates. |
| **`INV-304`** | `Tier2Candidate` | `<= 0.15% TE` | `Facts` + `Priors` | On live-news airings, tracks `RollUp -> (PopOn | PaintOn)` break starts, mid-pod `RollUp(2)` commercials, uncaptioned break misses, and `RollUp -> PopOn` genre transitions. |
| **`INV-305`** | `Tier3` | `<= 0.15% TE` | `Facts` + `Profiles` | On stations whose `ProgramProfile.clw_profile` is `multi_service_splice_flush`, verifies isolated synchronized `s1..s6 CLW(0xFF)` local splice-flushes (`0` mid-act false positives outside `XDS` edges) while partitioning and preserving rapid `< 2.0s` (`>= 3` burst) live screen-wipe trains in `clw_wipe_trains`. |
| **`INV-306`** | `Tier3` | None *(observational)* | `Facts` + `Priors` | Observational tracker on back-to-back same-rating syndicated airings: records closing caption credits, short `XDS` handoff drops, and caption-row geometry jumps when present. |
| **`INV-308`** | `Tier3` | `<= 0.15% TE` | `Facts` + `Profiles` | On `local_insert_toggles` stations, verifies `DTG1` AFD `8 -> 0 -> 8` spans fall inside spot-length (`13.0–62.5s`) in-break windows with `0` mid-show false positives. |
| **`INV-309`** | `Tier2Candidate` | `<= 0.15% TE` | `Facts` + `Priors` + `Profiles` | Tracks `SilentVanc` `XdsSilence` / `XdsResumed` break alignment (`last_vchip_pts_90khz` latency) across networks and full-block `CEA-708 Service 2/3` Spanish-track break silence (`>= 60s` vs. mid-show max gap). |

#### Multi-session Active Falsification Queue accumulators

Across an audit invocation covering multiple sessions, `aircheck-invariants` rolls up clean (`Pass` / `TE <= 0.15%` / `0 GopBufferOverflow` / non-truncated) evidence against Section 5 of `broadcast-signal-invariants.md`:

- **Queue Item 1 (`INV-303` & `INV-304` Tier-2 gates):** Counts distinct genres and cumulative clean local avails per `InjectsNone` broadcaster (toward `>= 5` on a second FOX genre) and caught live-news breaks per broadcaster (toward `>= 5` each on CBS and FOX).
- **Queue Item 2 (`PaintOn` Act-return disambiguation):** Counts clean `PaintOn(".") -> EDM` wake pulses vs. commercial `PaintOn` spots across genres and broadcasters.
- **Queue Item 3 (`INV-309` & `XdsResumed` replication):** Aggregates observed `XdsResumed` break-exit latencies and `Service 2/3` Spanish-track pause counts across shows and broadcasters.
- **Queue Item 4 (New broadcaster profiles):** Lists newly surveyed multiplexes not yet recorded in `profiles.json` with their observed signal matrix.

**Strict governance rule:** `aircheck audit` **never auto-mutates `docs/canon/`**. Reaching `5 / 5` on a queue counter emits a `QUEUE_PROGRESS` notification stating that the empirical gate appears met; actually promoting a `Tier 3` rule to `Tier 2` or archiving a falsified rule still requires the human + independent skeptical colleague review loop defined in [`invariant-authoring-guide.md`](../canon/invariant-authoring-guide.md).

### `aircheck audit` CLI surface and exit-code contract

```text
aircheck audit <PATH>...
    [--profiles <FILE>]       Optional local StationProfile JSON file
    [--profile <ID>]          Optional explicit ProgramProfile ID for single-program offline files
    [--since <DURATION>]      Only audit sessions with started_at_utc_ms within DURATION (e.g. 24h, 7d)
    [--format <md|json>]      Report format (default: md)
    [--only-exceptions]       Omit all-green sessions and partial QUEUE_PROGRESS (< target) from Markdown output; retain reached queue milestones (JSON always retains full counts)
    [--emit-profiles <FILE>]  Write synthesized candidate profiles for clean unprofiled sessions
    [--allow-legacy-gop-overflow]  Treat GopBufferOverflow in pre-anchor-interval archives as UnverifiedRf instead of INV-104 FAIL
    [--strict]                Elevate ContextSuspect and UnverifiedRf diagnostic callouts to exit code 4
```

Each `<PATH>` argument may be either a single corpus session directory (containing `session.json`) or a parent directory walked recursively for all `session.json` leaves, sorted chronologically by `started_at_utc_ms`. On-wire `PsipOnly` context is always synthesized from `SessionFacts` and paired inside `SchedulePriors` alongside any sibling `<session-dir>/context.json` when present.

Exit codes follow strict precedence **`1 > 2 > 3 > 4 > 0`** so lightweight wrappers checking `rc >= 2` catch every broadcast or parser exception while smarter automation can route urgent canon counterexamples (`3`) separately from sticky station-profile upkeep (`4`):

| Exit Code | Meaning |
|---|---|
| **`0`** | Clean run: `0` `FAIL`, `0` `ANOMALY`, `0` `DRIFT` (`Pass`, `Inapplicable`, `QUEUE_PROGRESS`, and, unless `--strict` is set, `ContextSuspect` and `UnverifiedRf`). |
| **`1`** | Runtime, I/O, CLI usage, or malformed `profiles.json` / `context.json` schema error. |
| **`2`** | One or more **`FAIL`** outcomes (Tier-1 invariant or parser/clock integrity violation). |
| **`3`** | Zero `FAIL`, but one or more **`ANOMALY`** findings (clean Tier-2, Tier-2-Candidate, or profile-scoped Tier-3 invariant violation challenging the canon). |
| **`4`** | Zero `FAIL` and zero `ANOMALY`, but one or more **`DRIFT`** findings (station-profile baseline shift or unprofiled multiplex when `--profiles` is supplied) — or, under `--strict`, one or more `CONTEXT_SUSPECT` / `UNVERIFIED_RF` diagnostic callouts. |

### Boundary with future RFC 0003 (`broadcast-truth-signals`)

`0002-executable-canon` is strictly **retrospective and offline**: it evaluates completed corpus sessions to keep `docs/canon/` honest, detect station configuration drift, and accumulate replication evidence. It does not emit real-time break/show state transitions, DVR commercial-cut EDLs, or live recording-extension decisions.

That boundary is designed to be a clean handoff rather than duplicated work. `aircheck-invariants` will expose its pure signal-level primitives (`SchedulePriors`, `SessionContext`, `StationProfile`, `PaintOn` reversion & sync-dot detection, `CEA-708` per-service block-silence measurement, and `XdsAdBusMode` state tracking) as incremental `push_record` accumulators driven by `SessionFacts::from_records` offline, so that future [RFC 0003 (`broadcast-truth-signals`)](ideas/broadcast-truth-signals.md) can drive the exact same tested state trackers over live streams without rewriting them.

## Drawbacks

Turning canon invariants into executable Rust code introduces a real dual-maintenance obligation. Whenever a field study refines a boundary condition or adds a new Tier-3 discovery to `docs/canon/broadcast-signal-invariants.md`, the corresponding predicate in `aircheck-invariants` must be updated in lockstep (and vice versa). If prose and code drift apart, the executable audit loses its authority as a mirror of the canon.

Adding optional `context.json` and `profiles.json` files also creates modest operational surface outside `aircheck`. Operators who want genre-aware `Tier 2` and `Tier 3` verification beyond what OTA `PSIP EIT` provides will need a small local guide-adapter script to populate `context.json` alongside captures, and will occasionally review and merge `--emit-profiles` updates when broadcasters change encoders or clocks.

There is also a calibration risk during early rollout. Over-tight `DRIFT` envelopes (for example, a narrow `stt_skew_ms` range on a station whose PSIP clock wanders by a couple seconds) or poorly tuned `ContextSuspect` rules could generate noisy daily reports and induce alert fatigue, while overly permissive `ContextSuspect` heuristics could mask genuine broadcaster regressions. Mitigating that requires observing real daily audit runs during Stage 3 before freezing triage rules.

Finally, an all-green `aircheck audit` run only proves consistency with the non-visual wire signals `aircheck-wire` currently extracts and the invariants already encoded. Like RFC 0001 before it, it cannot prove visual ground truth on screen when a broadcaster invents an entirely novel captioning or playout behavior outside existing predicates.

## Rationale and Alternatives

### Alternative 1: Keep synthetic `proptest` in `aircheck-wire` and audit real corpora with Python scripts

The strongest competing approach is not to create `aircheck-invariants` at all: add `proptest` unit tests inside `aircheck-wire` for low-level decoders, and keep verifying empirical broadcast invariants over `.jsonl.zst` archives using Python scripts. That path has genuine appeal. Python scripts require zero Rust compile cycle when probing a brand-new hypothesis, make ad-hoc tabular exploration effortless, and keep noisy real-world broadcast heuristics completely decoupled from the Rust workspace.

Two concrete forces from our own field studies tip the balance toward a unified Rust crate. First, every time an empirical check was re-implemented in a one-off Python script, subtle measurement discrepancies crept in: `PER 0004`'s `84.42s` `DLW(0xFF)` silence artifact versus `31.60s` true `Service 2` block silence, naive post-dedup invalid `XDS` percentages on CBS, and earlier `observed_at_utc_ms` grouping errors (`FALSIFIED-003`). Putting `SessionFacts` extraction and signed 33-bit `pts_90khz` correlation in one tested Rust pass eliminates an entire category of recurring measurement bugs. Second, exploratory Python scripts are still completely welcome for one-off `docs/per/` recon when chasing an unknown mystery; the shift here is that once a finding graduates into `docs/canon/`, it earns a single executable predicate tested identically on synthetic `proptest` edge cases and daily real corpora.

### Alternative 2: Co-design the invariant harness inside future `RFC 0003` (`broadcast-truth-signals`)

Another sensible option is to skip a dedicated canon-audit RFC and fold signal extractors, `SessionContext`, and `StationProfile` directly into `RFC 0003` (`broadcast-truth-signals`). That avoids coordinating two sequential RFCs over overlapping domain types and gets household DVR users closer to live commercial/overrun detection sooner.

The catch is epistemic order. Today, our canon rests largely on one-hour snapshots across five affiliates, with several key questions still open in the Active Falsification Queue (second-genre FOX `INV-303` replication, CBS/FOX `INV-304` live-news replication, NBC `XdsResumed` latency, and unexamined non-commercial/CW/Spanish multiplexes). Building a live real-time state machine directly on those assumptions mixes two very different problems: deciding whether a broadcast invariant is actually true across weeks and markets (retrospective, full-window, tolerant of 30-second lookahead), versus classifying a live second of television with low latency. Landing `0002` first hardens the signal extractors, station profiles, and empirical laws in production before any DVR recording schedule depends on them.

### Alternative 3: Stay strictly wire-only and omit the `SessionContext` sidecar

A purist alternative preserves RFC 0001's strict wire-only boundary by refusing any external EPG sidecar (`context.json`) and relying solely on OTA `PSIP EIT`/`ETT` plus in-band wire signals. The upside is real: zero external schemas to maintain, zero risk of stale third-party guide data, and complete self-containment.

In practice, OTA `PSIP EIT` omits `genres`, `is_live`, `series_id`, and `is_new` tags ([`atsc-wire-baseline.md`](../canon/atsc-wire-baseline.md) Section 2). Without an independent external prior, verifying genre-scoped invariants (`INV-202` scripted drama boundaries, `INV-204` rated primetime VANC modes, `INV-304` live news breaks) forces either circular wire-based genre guessing or manual hand-labeling of every daily capture. Making `context.json` strictly optional, tool-agnostic, defaulting cleanly to `psip_only` when absent, and guarding `external_epg` priors with `ContextSuspect` captures the diagnostic power of external schedules without leaking any vendor EPG logic into `aircheck-wire` or `aircheck-corpus`.

### Impact of doing nothing

Without an executable canon, every new week of multi-tower captures either goes unaudited (allowing encoder upgrades and clock fixes to rot `docs/canon/` silently) or demands repetitive manual Python audits that keep re-introducing measurement bugs. Worse, `RFC 0003` would eventually have to build its real-time broadcast classifier on top of unmonitored, potentially stale single-day assumptions.

## Prior Art

This proposal draws directly on property-based testing (`QuickCheck`, Python's `Hypothesis`, and Rust's `proptest`) and deterministic simulation testing (as popularized by FoundationDB and TigerBeetle), where one pure specification executes identically against shrinking synthetic fault-injection timelines and replayed production traces. Sharing `SessionFacts` and `Invariant::evaluate` across `proptest` and `aircheck audit` applies that same discipline to broadcast signal analysis.

In broadcast engineering, `TSDuck` and ETSI TR 101 290 define tiered transport-stream monitoring (separating hard Priority 1 sync/PAT/PMT errors from Priority 2 CRC/PTS errors and Priority 3 SI/PSIP table repetition intervals). `aircheck-invariants` echoes that tiered severity mindset in its `FAIL` / `ANOMALY` / `DRIFT` split, while extending it beyond transport compliance to North American ATSC 1.0 playout conventions, epistemic promotion gates, and fallible schedule priors. Separating hard invariant violations from expected-baseline `DRIFT` also follows the pattern established by data-contract and expectation validators (such as Great Expectations), where stable distributional baselines catch upstream schema or behavior shifts without masquerading as hard logic bugs.

## Unresolved Questions

All Stage 1 Design Steering questions (sharing the `ContextSuspect` guard across `ExternalEpg` and `PsipOnly` priors, separating `ANOMALY` [exit `3`] from `DRIFT` [exit `4`] with `--strict` elevating diagnostic callouts to `4`, and milestone-only `QUEUE_PROGRESS` under `--only-exceptions`) are settled in `Reference-Level Explanation` above. The remaining questions belong to Stage 2 implementation and Stage 3 real-use observation.

### During Stage 2 (Implementation)

#### Synthetic `proptest` corpus generator coverage vs. golden fixture replay

Implementation will need to strike a practical balance between general `proptest` `CorpusRecord` timeline generators (ideal for 33-bit `pts_90khz` wraparound, random `TE`/`CG` burst injection, and `VchipSilenceTracker` timing races) and minimal, hand-crafted synthetic regression fixtures committed under `crates/aircheck-invariants/tests/` (ideal for faithful reproductions of `PER 0004`'s `ToggleWindows` Spanish dialogue, `0.10s` corroborated `XDS` micro-blinks, and 5-frame `PaintOn(".") -> EDM` wake pulses).

#### Cross-day Active Falsification Queue accumulation mechanics

Multi-day replication gates (such as accumulating `>= 5` FOX local avails across a second genre over several nights) can either be computed statelessly whenever an operator runs `aircheck audit ./corpus/daily --since 14d`, or persisted in an optional lightweight rollup JSON state file updated across nightly runs. Implementation should test whether stateless multi-day scanning over compressed `.jsonl.zst` archives is fast enough (likely a few seconds for two weeks of metadata) to avoid stateful rollup files altogether.

### In Stage 3 (Real-Use Observation)

#### Human triage surface, drift deduplication, and notification cadence

Once `aircheck audit` is running nightly and writing daily `YYYY-MM-DD.{md,json}` reports across real multi-tower captures, we deliberately defer designing the higher-level human triage surface to Stage 3 dogfooding. Real multi-day operation will show how repeated `DRIFT` alerts behave across consecutive nights before the operator updates `profiles.json`, whether `ANOMALY` findings should deduplicate by `(invariant_id, station, signature)`, and what summary layout and notification cadence keeps the canon trustworthy without creating inbox fatigue.

## Future Possibilities

Once `aircheck-invariants` has validated the Active Falsification Queue across weeks of rotating captures and newly surveyed multiplexes, several natural follow-ons sit cleanly outside this RFC's scope:

- [Broadcast Truth Signals & Accurate Recording](ideas/broadcast-truth-signals.md) (`RFC 0003`) will build a low-latency streaming broadcast-state classifier directly on top of `SessionContext`, `StationProfile`, and the proven signal extractors in `aircheck-invariants`.
- Optional companion guide-adapter tools (kept outside `aircheck-wire` and `aircheck-corpus`) can snapshot local XMLTV or DVR guide metadata into `context.json` alongside `aircheck capture` and `aircheck survey`.
- Pairing `aircheck replay` with `aircheck audit --format json` makes it straightforward to run private multi-week parser-regression diffs whenever a pull request modifies `aircheck-wire`, catching unintended verdict changes before merge.
- If `aircheck-wire` later adds H.264/AVC (`stream_type 0x1B`) `GA94` SEI caption extraction or unencrypted ATSC 3.0 transport support, `SessionFacts` and `StationProfile` can extend naturally to audit those streams under the same invariant machinery.
