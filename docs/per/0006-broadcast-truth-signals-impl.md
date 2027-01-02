# PER 0006 — Implementing `aircheck-truth` & CLI Consumers (`RFC 0003`)

- **Linked RFC:** [0003-broadcast-truth-signals.md](../rfcs/0003-broadcast-truth-signals.md) (`stage: accepted`)
- **Date:** 2027-01-01
- **Status:** Complete (Prepare → Execute → Colleague Review `PASS` → Live Multi-Tower Validation → Deployed)

---

## 1. Prepare — Scope & Falsifiable Expectations

Following Stage 1 Design Steering on `RFC 0003`, this cycle implements the pure sans-I/O `crates/aircheck-truth` broadcast-truth engine and its two strictly DVR-agnostic CLI consumers (`aircheck truth` and single-process `aircheck watch --out`), sharing low-level signal tracking with `aircheck-invariants` rather than copy-pasting `EIA-608`/`CEA-708`/`XDS`/`PSIP` state machines.

### Factoring Seams Identified Before Implementation
1. **`aircheck-wire` (`WireDemuxer`):** Expose `program_origin_pts(&self) -> BTreeMap<u16, u64>` recording each program's initial video PES PTS (falling back to initial PCR) so `aircheck truth <RECORDING.ts>` anchors `.edl` timestamps to container `t = 0` even when captions begin seconds into a file.
2. **`aircheck-invariants` (`facts.rs`, `context.rs`, `profile.rs`):**
   - Add `SessionFactsAccumulator::push_record_with_deltas(&mut self, rec: &CorpusRecord) -> Vec<SignalDelta>` emitting immediate incremental wire deltas (`SyncDotWakeObserved` right on `EDM <= 250ms`, `PaintOnOpened` / `PaintOnClosed`, `ClwBurstCompleted`, `RollUpModeEntered` / `RollUpModeExited`, `CaptionTextObserved` / `CaptionRowObserved`, `XdsRatingObserved`, `XdsProgramNameObserved`, `XdsSilenceObserved` / `XdsResumedObserved`, `AfdTransitionObserved`, `Cea708ServiceBlockObserved`, `PsipTvctUpdated`, `PsipEitUpdated`, `PsipSttObserved`, `TunerTelemetryObserved`, `VideoRfDiscontinuityObserved`), plus live read-only accessors (`active_service_silence_secs`, `current_cc1_mode`, `video_pid`, `psip`, `rf`).
   - Make `context::titles_compatible` public and expose an incremental window disagreement helper on `SchedulePriors`.
   - Add `profile::resolve_profiles_scoped` accepting `Option<(Option<u16>, &str)>` so `--profile <ID> --program <NUM>` binds cleanly on multi-program streams while preserving `resolve_profiles`.
3. **`aircheck-cli` (`capture.rs`):** Generalize `run_capture_session` with a lightweight record observer callback + optional on-disk sink (`Option<&Path>`) so `aircheck watch` reuses 100% of the unlocked port `65001` UDP capture, `TelemetryPoller`, polite backoff, and crash-safe rotation loop without duplicating tuner code.

### Explicit Verification Expectations
1. **Zero regressions on `RFC 0001` / `RFC 0002`:** Existing `60/60` workspace tests stay green and `aircheck audit` output is unchanged.
2. **Pure sans-I/O crate boundary:** `crates/aircheck-truth` compiles with zero network, HTTP, disk, or async dependencies.
3. **Synthetic property suite (`crates/aircheck-truth/tests/truth_proptests.rs`):** Verifies all RFC 0003 mechanics under arbitrary 33-bit `pts_90khz` wraparound: `InjectsNone` two-half break fusion + `CLW(0xFF)` `30s`-multiple barter-pod back-dating + corroborated `< 1s` micro-blinks; `SilentVanc` `PaintOn -> XdsSilence(30s) -> XdsResumed` + 5-frame `PaintOn(".") -> EDM` wake pulse suppressing Act-head Cue #1; `+4.86s` production-card exit clamping; `> 300s` live unrated countdown exclusion; `RollUp(2)` mid-pod absorption; `ExternalEpg` vs. `PSIP EIT` `SchedulePreempted`; `LiveOverrun` ignoring `PMT 0x87` + `UpstreamAbsent > 300s` exit guard + `TargetAiringWindow` + `--include-non-target` EDL; `Partial` CBS/FOX `UnverifiedWindow` extraction; and RF `TE`/`CG` / `GopBufferOverflow` / `TunerTelemetry symbol_quality == Some(0)` / `truncated_input` degradation.
4. **Live archived corpus validation across six broadcast profiles:**
   - `InjectsNone` + `MultiServiceSpliceFlush` syndicated quiz show (including a live evening capture with back-to-back syndicated shows): `CoverageClass::Full`, exact break detection, `0` mid-act false cuts, and accurate `TargetAiringWindow` isolation.
   - `SilentVanc` + `CEA-708 Service 2` primetime/syndicated feeds: `CoverageClass::Full` with clean `XdsSilence`/`XdsResumed` spans.
   - Non-commercial public-television feed: `CoverageClass::Full` (`non_commercial_continuous`, `0` breaks).
   - `UpstreamAbsent` network drama vs. overnight syndicated `SilentVanc` on the same carrier: drama scores `Partial` (`NoLocalAvailBoundary` + per-break `unverified_windows`, exiting `5` on `--format edl --min-coverage full`), while syndicated `SilentVanc` upgrades to `Full`.
   - `InjectsNone` primetime feed with network-only uncaptioned promo tails: detects `UncaptionedNetworkPromoTail` and emits per-break `unverified_tail` windows cleanly.
5. **Independent colleague review (`PASS`):** Adversarial review of factoring seams, state machine edge cases, clock-domain hygiene, CLI exit codes, and public-repo hygiene before deployment.

---

## 2. Execution Log & Findings

### Architecture & Implementation Summary
1. **`crates/aircheck-wire` (`ts.rs`):** Added `WireDemuxer::program_origin_pts()`, `program_stream_time(program)`, and `latest_stt_utc_ms()` so offline MPEG-TS evaluation aligns `.edl` timestamps to container frame `0` (preferring initial video PES PTS with PCR fallback) and continuous watch rotation stamps live media/STT state cleanly.
2. **`crates/aircheck-invariants` (`facts.rs`, `context.rs`, `profile.rs`, `lib.rs`):**
   - Factored `SessionFactsAccumulator::push_record_with_deltas` + `SignalDelta` out of batch-only accumulation, adding `prune_streaming_history(keep_secs)` for bounded 24/7 streaming memory and 26.5-hour 33-bit PTS wraparound safety (`INV-104`), exact `start_pts_90khz`/`end_pts_90khz` on `AfdToggleSpan`, and `(1..=6)` service filtering on multi-service `CLW(0xFF)` bursts.
   - Made `context::titles_compatible` and `find_window_disagreement` reusable by streaming preemption detection; added `resolve_profiles_scoped` and `resolve_program_profile_live` for multi-program `--profile` overrides and incremental profile lookup.
   - Refined `has_sustained_xds_silence` so hour-long unrated newscast silences (`> 420s`, matched 1:1 with plausible resumes) do not falsely classify as `SilentVanc` while preserving `< 28s` boundary grazes and unmatched unresumed silences.
3. **`crates/aircheck-truth` (pure sans-I/O crate):**
   - Implemented `BroadcastTruthEngine` (`push_record`, `update_external_context`, `set_program_origin_pts`, `set_program_origins`, `current_regime`, `finalize`), append-only zero-latency `TruthEvent` emission, `TruthTimeline` (`ProgramSegment`, `BreakSpan`, `TargetAiringWindow`, `UnverifiedWindow`, `CoverageAssessment`, `OverrunWindow`, `PreemptionNotice`), and `.edl` formatter (`format_edl`).
   - Verified zero network, HTTP, disk, async, or OS-clock dependencies (`cargo tree -p aircheck-truth`: `aircheck-wire`, `aircheck-corpus`, `aircheck-invariants`, `serde`, `serde_json` only).
4. **`crates/aircheck-cli` (`truth.rs`, `watch.rs`, `capture.rs`, `main.rs`):**
   - Added strictly DVR-agnostic `aircheck truth` (`.edl` / JSON, `--target-title`, `--include-non-target`, `--min-coverage full|partial` with `exit 5` + zero `stdout` bytes on insufficient coverage, lowercase `coverage:` telemetry on `stderr`, incremental `program_origin_pts` sync, and fail-fast `--profile` validation).
   - Added single-process `aircheck watch` (default `--filter auto:all`, pure NDJSON `stdout`, plain LAN `http://` `--webhook` via TLS-free `ureq` + `--exec` with `stdout` redirected to null, filtered strictly to `Confidence::High` schedule shifts, `live_streaming_mode: true`, and continuous `run_watch_stream` with seamless in-loop `--out` disk-sink rotation via `SliceBootstrapCache` that never releases the tuner, resets `WireDemuxer`/`VchipSilenceTracker`, or injects synthetic `SessionEnded`/XDS-replay spikes into `BroadcastTruthEngine`).

### Independent Colleague Review (3 Rounds → `PASS`)
- **Round 1 (`CHANGES REQUESTED`, 9 blockers + 6 non-blocking):**
  - Caught real state-machine and operational bugs: `B1` (`check_live_overrun` needed actual sustained `RollUp` duration + `sustained_popon_airing_start` so mid-show `RollUp(2)` commercials never fire `LiveOverrun`), `B2` (`UpstreamAbsent` overrun exit `+300s` clock-domain error, sticky `saw_rated_xds`, and unresettable `painton_pulses_in_popon_run` after cold-open breaks), `B3` (`SchedulePreempted` absorbing state), `B4` (`30s`-multiple `CLW(0xFF)` back-dating grabbing a prior break's exit `CLW`), `B5` (isolated Act-return / mid-act `PaintOn` cuts on `InjectsNone`), `B6` (awarding `CoverageClass::Full` from static `profile_bus` when `observed_bus == None`), `B7` (`--exec` stdout inheritance, hourly tuner teardown / demuxer reset on `watch`, unbounded memory + 26.5h PTS wraparound aliasing), `B8` (`has_sustained_xds_silence` graze/unresumed regression), and `B9` (`XdsResumed` shrinking `SyncDotWake`'s 20s suppression window to 5s), plus 6 non-blocking items (`build_segments` overrun range & `dedup_by` order, AFD PTS origin, incremental `.ts` origin sync, `TargetAiringWindow` handoff-cue & mid-show duration, `--profile` validation, micro-blink anchoring, PSIP cache, `watch` transient `Uncertain` state).
  - Writing regression tests for `B1`–`B9` surfaced 3 additional edge cases (stale `cur_regime` overwriting fresh `LiveOverrun`, `CommercialBreak` guard blocking pre-airing live sports after a prior rated show, and `assemble_captioned_pod_breaks` skipping active dialogue via `find_map`), all fixed immediately.
- **Round 2 (`CHANGES REQUESTED`, 2 blockers + 2 non-blocking in newly added B7 code):**
  - Caught `R2-B1` (`SliceBootstrapCache` leaking Hour-1 `stream_time`/`stt_utc_ms` into rotated slices, omitting `AfdChanged`/`PsipEttChanged`, `EIT` PID key collision, and unbounded lower `vchip_liveness` delta) and `R2-B2` (`last_step_drop_count` failing to detect subsequent antenna drops after `tuner_samples` pruning). Replaced with explicit `stream_time`/`stt_utc_ms` rewriting, `(pid, source_id, section_number)` / `(pid, etm_id)` / `AfdChanged` replay, bounded `(-5s..+15s)` V-Chip liveness, and monotonic `last_step_drop_utc_ms: Option<i64>`.
- **Round 3 (`PASS`):** All Round-1/Round-2 blockers and non-blocking items verified directly on disk with `88/88` tests passing.

### Live Archived Multi-Tower Corpus Validation & Post-Review Refinements
Validating the post-Round-3 release image across six distinct archived broadcast profiles caught two further broadcast-physics refinements (bringing the suite to **89/89** passing tests with zero Clippy warnings):
1. **Barter-pod micro-blink (`INV-302`) vs. break-exit suppression:** An evening syndicated quiz-show archive contained a real `100ms` `XDS: None -> TV-G` barter-pod micro-blink followed `0.18s` later by the opening barter commercial's `PaintOn`. Restricting Act-return `PaintOn` suppression to `None -> Rated` transitions preceded by `>= 15s` of `None` preserves full barter-pod detection without losing Act-return suppression after real breaks.
2. **Early-starting airing & inter-show station-break anchoring:** When a syndicated airing started `~39s` ahead of its wall-clock schedule with continuous dialogue and zero intervening breaks, `resolve_target_airing_window` now anchors `target_start_pts` at `t = 0` rather than slicing the opening monologue, and snaps `target_end_pts` cleanly to the exit of an inter-show station break spanning `approx_end` without ever snapping backward into a finale Act.

**Verified corpus outcomes across all six broadcast archetypes:**
- `InjectsNone` + `MultiServiceSpliceFlush` back-to-back syndicated quiz-show pair: `coverage: full`, `0` mid-act false cuts, `+0.62s`/`+1.02s` break-exit clamping, exact barter-pod back-dating, and clean `--target-title --include-non-target` EDL isolation.
- Non-commercial public-television feed: `coverage: full` (`non_commercial_continuous`, `0` breaks, `exit 0`).
- `SilentVanc` + `AFD` holiday parade preemption: `coverage: full`, `6` clean breaks, `1` `SchedulePreempted` notice emitted automatically from `ExternalEpg` vs. `PSIP EIT`.
- `InjectsNone` live unrated daytime newscast (`56m` `XdsSilence`): `coverage: partial`, `exit 5` under default `--min-coverage full`, and `3` clean `~2m15s` live-news breaks under `--min-coverage partial` (`exit 0`).
- `UpstreamAbsent` network drama and live unrated prime-time special: honestly downgraded to `coverage: partial` (`NoLocalAvailBoundary`), refusing `.edl` export (`exit 5`, `0` stdout bytes) under `--min-coverage full`.
- `aircheck audit` regression check against prior production image: identical anomaly/drift/fail counts (`0` regressions).

---

## 3. Readiness Assessment

- **Test suite:** `89/89` workspace tests passing (`aircheck-cli` 5, `aircheck-corpus` 5, `aircheck-invariants` 24, `aircheck-truth` 1+24, `aircheck-tuner` 5, `aircheck-wire` 18+7); `cargo clippy --no-deps -p aircheck-invariants -p aircheck-truth --all-targets -- -A clippy::collapsible_if -D warnings` clean.
- **Public-repo hygiene:** Clean (`0` local callsigns, city names, LAN IPs, host paths, or personal names).
- **RFC 0003 status:** Remains at Stage 2 (`accepted`) pending explicit human confirmation for Stage 2 → Stage 3 (`available`) Readiness Steering.
