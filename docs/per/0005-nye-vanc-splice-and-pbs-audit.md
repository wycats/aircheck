# Empirical Field Study: New Year's Eve Crossover, Two-Layer VANC `XDS` Splice Model, and Public Television Audit

- **Linked RFC:** [0002-executable-canon.md](../rfcs/0002-executable-canon.md) (`stage: accepted`)
- **Feeds into:** [broadcast-signal-invariants.md](../canon/broadcast-signal-invariants.md), [atsc-wire-baseline.md](../canon/atsc-wire-baseline.md), [invariant-authoring-guide.md](../canon/invariant-authoring-guide.md)
- **Date:** 2027-01-01
- **Tooling provenance:**
  - All `10` primary sessions in this study ran `aircheck 0.1.0+a2e779b` (Wave-2 anchor-interval MPEG-2 reordering, Sequence/GOP `DTG1` AFD retention, wire-driven `MGT` `--filter auto`, `XdsSilence` + `XdsResumed`, `AC-3 bsmod` labels, and `aircheck-invariants` Stage 2).
  - Cross-session CW channel-share `XdsResumed` replication audited `18` completed continuous multiplex sessions (`112` events), and 72-hour `STT` stability + RF telemetry step-drop forensics audited continuous multi-day captures (`2026-12-29` through `2027-01-01`).

This field study exercises the executable canon (`aircheck audit`) across New Year's Eve midnight crossovers, New Year's Day holiday preemptions, and our first full 1-hour public television (PBS) capture, totaling **`199,599,947` (`~199.6M`)** MPEG-TS packets across `10` primary sessions under uniformly spotless/near-spotless RF (`0.0000%–0.0002% TE`, `0` `gop_buffer_overflow` on every session). The empirical results falsify our earlier static per-station "Three-Archetype `XDS`" mental model (`FALSIFIED-008`), establish the **Signal Preservation Axiom**, and drive a full architectural distillation of `aircheck-invariants`.

---

## 1. Corpus Quality & RF Cleanliness Matrix

Every primary session ran under `aircheck 0.1.0+a2e779b` with zero parser buffer overflows and `<= 0.0002%` transport errors:

| Session Profile | Programming Observed | Duration | Packets | `TE` (`%`) | `CG` | `GOP_OVF` | `708 DW` (`col=32`) | `rel_pos` / `v=99` | `PSIP EIT / ETT` | `XdsSilence / Resumed` |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| **PBS affiliate (daytime 1h)** | Documentary (`TV-14`, non-commercial) | `3,600.2s` | `19,078,458` | `0` (`0.0000%`) | `0` | `0` | `3,223 / 3,223` | `3,223 / 2,900` | `96 / 288` | `0 / 0` |
| **NBC affiliate (holiday 1h)** | Live 138th Rose Parade (`TV-PG (D)`) | `3,600.2s` | `22,969,786` | `0` (`0.0000%`) | `0` | `0` | `1,635 / 1,635` | `0 / 0` | `96 / 349` | `6 / 6` |
| **CBS affiliate (overnight 1h)** | Syndicated entertainment magazine → CBS News | `3,600.2s` | `16,444,141` | `0` (`0.0000%`) | `0` | `0` | `979 / 979` | `0 / 0` | `48 / 164` | `4 / 3` |
| **CBS affiliate (daytime 1h)** | Daytime game show | `3,600.2s` | `14,881,475` | `0` (`0.0000%`) | `0` | `0` | `899 / 899` | `4 / 4` | `48 / 173` | `0 / 0` |
| **FOX affiliate (daytime 1h)** | Syndicated court (`TV-G`) → midday news → `TV-PG` | `3,600.2s` | `15,369,487` | `0` (`0.0000%`) | `0` | `0` | `1,664 / 1,664` | `0 / 0` | `96 / 388` | `1 / 1` |
| **FOX affiliate (overnight 1h)** | Syndicated game (`TV-PG`) → overnight transition | `3,600.0s` | `15,434,419` | `19` (`0.0001%`) | `2` | `0` | `1,748 / 1,748` | `0 / 0` | `96 / 350` | `1 / 0` |
| **ION national mux (daytime 1h)** | Scripted drama (`PMT 0x87 = TV-14`, `0` XDS) | `3,600.2s` | `13,255,711` | `27` (`0.0002%`) | `8` | `0` | `3,260 / 3,260` | `3,260 / 3,068` | `192 / 748` | `0 / 0` |
| **ABC + CW mux (NYE primetime 1h)** | Live NYE special (ABC) + sitcoms (CW share) | `3,600.2s` | `45,713,906` | `49` (`0.0001%`) | `10` | `0` | `6,166 / 6,171` | `1,806 / 289` | `32 / 134` | `9 / 8` *(CW)* |
| **ABC affiliate (NYE midnight DVR)** | Live NYE ball drop (`63m`, offline single-prog) | `3,780s` *(PTS)* | `16,212,204` | `0` (`0.0000%`) | `0` | `0` | `1,429 / 1,429` | `2 / 0` | N/A *(single-prog)* | `0 / 0` |
| **CBS affiliate (NYE midnight DVR)** | Live NYE countdown (`71m`, offline single-prog) | `4,260s` *(PTS)* | `20,240,360` | `0` (`0.0000%`) | `0` | `0` | `2,070 / 2,070` | `1,879 / 27` | N/A *(single-prog)* | `0 / 0` |
| **Total (`10` primary sessions)** | — | — | **`199,599,947`** | all `<= 0.0002%` | — | **`0`** | **`23,073 / 23,078`** | — | — | — |

---

## 2. Two-Layer SDI VANC Splice Model Falsifies Static Per-Station `XDS` Archetypes (`FALSIFIED-008`)

In `PER 0004`, clean primetime captures across five networks suggested three mutually exclusive station-wide `XDS` archetypes: `A` (explicit `None`, ABC/FOX), `B` (`XdsSilence`, NBC), and `C` (absent, CBS/ION). Auditing daytime, overnight, holiday, and channel-share programming across those exact same transmitters falsified the idea that a station owns one static `XDS` policy:

1. **Tested CBS affiliate (previously labeled "Archetype C: Absent") emitted `3 / 3` clean `SilentVanc` commercial breaks during syndicated programming:**
   - Network feeds (*CBS* daytime game show, primetime comedy in `PER 0004`, and *CBS News* overnight) carried **`0` V-Chip `0x01:0x05` packets** and emitted only `0x05:0x01 = "CBS"` network name.
   - Yet on the **exact same transmitter**, the syndicated overnight entertainment magazine (`nye-2027` CBS 1h, `0.0000% TE`) carried continuous **`XDS 0x01:0x05 = None`** throughout show acts (`t=0.6s`) and cut to XDS-free local commercials across **`3 / 3` exact two-minute breaks**, producing **`XdsSilence -> XdsResumed = [123s, 124s, 124s]`** (`t=340.0->433.0s`, `706.3->800.7s`, `1034.7->1129.5s`).
   - At show end (`t=1261.6s`), `XdsSilence` fired once more; `67.5s` later (`t=1329.1s–1329.4s`), master control switched routers to the CBS overnight news feed, instantaneously emitting `program_name: "Program Name"` (literal unconfigured placeholder string), `call_letters: ""`, and `network_name: "CBS"` with zero V-Chip traffic for the rest of the hour.
2. **Tested FOX affiliate (previously labeled "Archetype A: Explicit `None`") switched cleanly to `SilentVanc` transitions outside network-fed local avails:**
   - During primetime network programming (`PER 0004`), local avails explicitly flipped `TV-14 -> None` (`3 / 3` avails + production card) and injected local playout-server `ProgramName` clip slates.
   - On the **exact same transmitter**, daytime syndicated court (`TV-G` at `0.2s` -> `XdsSilence` at `211.3s` across `3,402s` of unrated midday programming -> `XdsResumed` with `TV-PG` at `3584.1s`) and overnight syndicated programming (`TV-PG` at `0.7s` -> `XdsSilence` at `1736.5s` at show end) emitted **`0` `XDS = None` packets**.
3. **Tested CW channel-share partner (multiplexed on the exact same physical RF carrier as the `InjectsNone` ABC primary) replicated `SilentVanc` across `112` breaks:**
   - Across `18` continuous multiplex sessions on the shared RF carrier, syndicated sitcoms on the CW partner emitted **`112` clean `XdsResumed` events** (including `8` in the 1-hour NYE primetime session alone: `32s, 150s, 92s, 60s, 130s, 91s, 32s, 137s`), while the ABC primary on the same transmitter consistently injected explicit `XDS = None`.
4. **Tested NBC affiliate replicated `SilentVanc` on live holiday programming (`6 / 6` breaks):**
   - During the live 138th Rose Parade (`0.0000% TE`, `TV-PG (D)`), `XdsSilence -> XdsResumed` caught all **`6 / 6` commercial breaks** cleanly (`179s, 171s, 166s, 166s, 186s, 121s`), alongside `7` `DTG1` AFD `{0, 8}` transitions (`INV-308`).

### Physical Mechanism: Two-Layer SDI VANC Superposition

`EIA-608 Field 2 (XDS)` travels inside upstream **SMPTE 334M SDI VANC** and passes straight through the master-control router/switcher. What arrives on the air is therefore the **superposition of two independent sources**:

- **Source A (upstream program feed or syndicated tape):** Independently carries rated V-Chip (`TV-G`, `TV-PG`, `TV-14`), continuous unrated `XDS = None` (e.g., syndicated entertainment tapes), or omits Field-2 V-Chip altogether (e.g., CBS network feeds, ION national mux, unrated local news).
- **Source B (local master-control ad-insertion / playout bus):** Either actively injects explicit `XDS = None` during local avails (`InjectsNone`), leaves Field-2 XDS absent (`SilentVanc`), or sits behind a primary network feed whose upstream V-Chip is normally absent (`UpstreamAbsent`, while still allowing syndicated tapes on the same transmitter to trigger `SilentVanc`).

**Architectural consequence:**
- **`XdsSilence -> XdsResumed` (`SilentVanc`) is not an NBC-only Tier-3 quirk.** It is a universal Tier-2 physical consequence whenever *any* XDS-bearing upstream feed (rated or unrated `XDS = None`) switches to an XDS-free source: replicated at commercial-break granularity across **3 independent networks** (NBC, CW channel-share, and CBS syndicated) and at program-boundary unrated transitions on a **4th** (FOX daytime/overnight local-server transitions).
- Mixing `XDS = None` (in show acts) with sustained `XdsSilence` (in breaks) is **valid `SilentVanc`**, not an `INV-204` violation; an intra-session contradiction occurs only when a stream mixes explicit **`rated <-> None`** transitions with sustained break-level `XdsSilence`.

---

## 3. First Full 1-Hour Public Television (PBS) Profile (`INV-201` / `INV-203`)

Capturing one spotless hour (`19,078,458` packets, `0.0000% TE`, `0` `CG`, `0` `GOP_OVF`) on a tested non-commercial PBS affiliate during a rated `TV-14` documentary established a distinct non-commercial baseline and falsified an earlier probe assumption:

- **`PSIP` & `STT`:** `96` `EIT` and `288` `ETT` events discovered dynamically via `MGT` (`24` `EIT` PIDs + `24` `ETT` PIDs, distinct hex range from big-four `0x1D00–0x1E07`); `STT` skew `+1.67s`.
- **`PMT 0x87` vs. `XDS 0x01:0x05`:** `PMT 0x87` **absent (`0`)**, while upstream `XDS 0x01:0x05` carried **`TV-14`** steadily for the full hour (`0` `XdsSilence`, `0` `PaintOn` pulses — non-commercial).
- **`DTG1` AFD:** Locked at `code = 8` (`1` initial lock, `0` transitions).
- **`AC-3` Audio Tracks:** Primary `2.0` `384 kbps` `dialnorm=-24` `bsmod=0 (CM)` (`PMT lang="eng"`) paired with a secondary **`1.0` mono `192 kbps` `dialnorm=-27` `bsmod=4 (Dialogue)`** track under `PMT lang="spa"` — adding a third real-world `AC-3 bsmod` value (`0 = CM`, `2 = VI`, `4 = D`) under the same `PMT lang="spa"` label!
- **`CEA-708` Geometry (`3,223 / 3,223` `DW col_count == 32`):** All **`3,223 / 3,223` (`100.0%`)** `DefineWindow` commands used `col_count == 32`, **even though `3,223 / 3,223` (`100.0%`) set `relative_positioning = true` and `2,900 / 3,223` (`90.0%`) set `anchor_vertical = 99`**. The tested ION daytime drama (`3,260 / 3,260` `DW32`, `3,260` `relative_positioning = true`, `3,068` `anchor_vertical = 99`) showed the exact same signature. Therefore, `relative_positioning = true` + `anchor_vertical = 99` is a valid `col_count == 32` up-converter output and **must not be used as a shortcut proxy for native 42-column `CEA-708`**.

---

## 4. Three-Way Schedule & Metadata Provenance Divergence (`1/1` Preemption & Stale Encoder Preset)

During the `09:00–10:00` New Year's Day capture on the tested NBC affiliate, three independent metadata sources originating at three distinct points in the broadcast chain disagreed simultaneously on what program was airing:

| Origin Point in Broadcast Plant | Source / Wire Mechanism | Program Reported |
|---|---|---|
| **Cloud EPG vendor** | External `context.json` snapshot (`captured_at: 09:00:10` local) | `"Today 3rd Hour"` (`60m`, regular weekday schedule) |
| **Local station PSIP generator** | On-wire `PSIP EIT` (`PID 0x1D00+`) | `"NBC Special: 138th Rose Parade Presented by Honda"` (`120m`) |
| **Upstream network VANC encoder** | On-wire `XDS 0x01:0x03 ProgramName` (`t=2.2s`) | **`"137TH ROSE PARADE"`** *(stale 2026 holiday preset left in network encoder!)* |

This single hour exposed a core architectural defect in the Stage-2 `load_or_synthesize_context` design: whenever `context.json` existed on disk, `aircheck` discarded on-wire `PSIP EIT` completely (`if ctx_path.exists() { use external } else { synthesize psip }`). That silently threw away the exact on-wire signal that knew a holiday special had preempted weekday programming.

In response, we codified the **Signal Preservation Axiom** (see [broadcast-signal-invariants.md](../canon/broadcast-signal-invariants.md) and [invariant-authoring-guide.md](../canon/invariant-authoring-guide.md)) and replaced single-context fallback with dual-provenance **`SchedulePriors { external: Option<SessionContext>, psip: SessionContext }`**: both sources are always retained, divergence between `ExternalEpg` and on-wire `PSIP EIT` surfaces as a first-class **`PRIOR_DISAGREEMENT`** finding (suppressing false `pmt_advisory`/`xds_ad_bus` drift), and `XDS` `ProgramName`, `NetworkName`, `CallLetters`, `MpaaRating`, and `D/L/S/V` content descriptors are preserved end-to-end.

---

## 5. Midnight Year-Rollover, `INV-202` Ceiling, Commercial 708 Shrink-Wrapping, and Rapid `CLW` Wipe Trains

Auditing NYE midnight captures and multi-day continuous multiplex archives uncovered five concrete operational boundaries that tightened `aircheck-invariants`:

1. **NYE Midnight Ball Drop & `INV-303` `<= 300s` Local-Avail Ceiling:**
   - On the tested ABC affiliate's spotless NYE midnight capture (`0.0000% TE`), `XDS 0x01:0x05` dropped from **`TV-PG (D, S, V)`** to **`None`** at `23:57:01` local time and stayed `None` for **`11m 13s` (`673s`)** across the live countdown, restoring at `00:08:14` as **`TV-PG (D, V)`** (`S` dropped — a real sub-rating shift across unchanged base rating!).
   - **Distillation:** `INV-303` now bounds commercial local avails to **`15.0s <= dur <= 300.0s`** (preserving `> 300s` unrated live segments separately in `unrated_long_spans_gt_300s`), and `SessionFacts` preserves all four `D/L/S/V` flags (`xds_subrating_shifts`).
   - On the tested CBS affiliate's spotless NYE midnight capture (`0.0000% TE`), an exact upstream router handoff at `00:30:10` emitted `call_letters=""` + `network_name="CBS"` right at the live-special switch, demonstrating why `XdsDecoded::NetworkName` and `CallLetters` must remain preserved in `SessionFacts`.
2. **72-Hour `PSIP STT` Clock Stability Across UTC & Local Year Rollover:**
   - Across `2026-12-29` through `2027-01-01` (spanning both UTC `00:00:00` and local `00:00:00`, `gps_utc_offset = 18`), the `+27s`-offset ABC multiplex remained tightly frequency-locked (`+27,006 ms -> +27,050 ms -> +27,033 ms -> +27,031 ms`) with zero `1/1` rollover discontinuities.
3. **`INV-202` Clean Commercial `PaintOn -> PopOn` Ceiling Expanded (`3.27s -> 4.50s`):**
   - Multi-day clean `0-TE / 0-CG` continuous captures on the tested ABC/CW multiplex surfaced genuine national commercials whose Cue #1 `PaintOn` cleanly held past `3.27s` before reverting to `PopOn` — including `3.34–3.37s`, `3.44s`, `3.50s` (`105` frames across two distinct national campaigns), `4.17s` (`125` frames, observed `3` times), and `4.34–4.44s` (`[music]`/`♪♪` commercial openers) — while `(dramatic music)` non-commercial cues at `5.71s` remained cleanly above the unchanged `5.50s` pairing window.
   - **Distillation:** Raised `INV_202_CLEAN_CEILING_SECS` from `3.27s` to **`4.50s`** while keeping `INV_202_PAIRING_WINDOW_SECS = 5.50s`.
4. **Commercial Shrink-Wrapped `CEA-708` Windows (`< 5%`) & Extended Service 28 Beacons (`INV-203`):**
   - Across `RF` continuous captures on `Upconverted32col` channels (`23,073 / 23,078` `DW32` in the primary matrix), isolated national commercial spots occasionally carried shrink-wrapped `DefineWindow` widths (`col_count = 18..35`, `< 2%` of windows) and transient **CEA-708 Extended Service 28** ad-verification beacons (`~29.5s`, `298` frames, opaque token payloads).
   - **Distillation:** `INV-203` and `compare_profile_drift` now separate program-level non-32-col shifts (`max_col >= 38`, `gt32_ratio >= 10%`, or `non_32_ratio >= 5%`) from isolated commercial shrink-wrapping (`< 5%`, `col < 38`), passing cleanly while preserving exact counts in `commercial_shrink_wrapped_dw` and `extended_service_blocks`.
5. **Rapid `CLW(0xFF)` Screen-Wipe Trains vs. Isolated Local Splice-Flushes (`INV-305`):**
   - During the live NYE musical special on the tested ABC affiliate (ABC + CW mux NYE primetime 1h), `55` of `76` synchronized `s1..s6 CLW(0xFF)` bursts formed a single **`15.3s` (`596.7s–612.0s`), `3.6 Hz` rapid screen-wipe train** during a musical performance; among the remaining `21` isolated bursts, `20 / 21` landed squarely on `XDS` break edges (`1` isolated mid-act burst at `150.1s`).
   - **Distillation:** `SessionFacts` partitions rapid `< 2.0s`-spaced (`>= 3` burst) `s1..s6 CLW(0xFF)` sequences into `clw_wipe_trains` while preserving isolated splice-flushes in `multi_service_clw_bursts` so `INV-305` evaluates splice-flush precision without false alarms on live-music wipe trains.

---

## 6. RF Telemetry Step-Drop Forensics & Deliberate `last_xds_raw` Storage Boundary

1. **Physical Antenna Displacement Detection via `TunerTelemetry`:**
   - During continuous multi-day monitoring, an indoor flat antenna physically detached and fell onto a desk while remaining aimed toward the transmitter wall, causing zero transport-error spike (`TE` remained `< 0.1%`) yet dropping RF margin permanently (`SS 100 -> 90`, `SNQ 85 -> 67`) for `37` hours until re-mounted.
   - Because Stage 2 ignored `CorpusEvent::TunerTelemetry` inside `SessionFacts`, that physical degradation went unnoticed by `aircheck audit`. `SessionFacts` now summarizes `TunerTelemetry` into `TunerRfStats` and compares symmetric 4-sample rolling medians with 2-sample onset confirmation (rejecting single-sample lock transients while still catching permanent `seq == 0` lock-loss falls), surfacing sustained drops (`ss_drop >= 5` or `snq_drop >= 12 && ss_drop >= 2`) as `rf_telemetry_step_drop` `DRIFT` pinpointed to the exact 15-second telemetry tick even when a severe fall drives `TE > 0.15%`.
2. **Deliberate Storage Boundary — `WireDemuxer` `last_xds_raw` Identical-Packet Deduplication:**
   - In `crates/aircheck-wire/src/ts.rs`, `WireDemuxer` intentionally deduplicates consecutive byte-identical valid `XDS` packets per `(program, class, packet_type)` (`last_xds_raw`) so 1–3 Hz steady-state V-Chip and `ProgramName` heartbeats do not multiply compressed archive sizes by `~10x`.
   - To satisfy the Signal Preservation Axiom without storage bloat, liveness presence/absence for `XDS 0x01:0x05` is preserved separately via `VchipSilenceTracker` (`CorpusEvent::XdsSilence` and `CorpusEvent::XdsResumed`, stamped with `last_vchip_pts_90khz`). Analysts reading `events.jsonl.zst` must keep this boundary in mind: `xds_packet` records capture every *change* in decoded XDS payload (and every checksum-invalid fragment), while `xds_silence` / `xds_resumed` capture V-Chip liveness loss and recovery.
