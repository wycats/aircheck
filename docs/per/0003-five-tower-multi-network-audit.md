# Empirical Field Study: Five-Tower Clean-Parser Replication & Multi-Network Signal Audit

- **Linked RFC:** [0001-metadata-corpus-collector.md](../rfcs/0001-metadata-corpus-collector.md) (`stage: accepted`)
- **Feeds into:** [broadcast-signal-invariants.md](../canon/broadcast-signal-invariants.md), [atsc-wire-baseline.md](../canon/atsc-wire-baseline.md)
- **Date:** 2026-12-30
- **Tooling provenance:**
  - The 7 primary 53m/1h sessions and ABC evening slice A ran `aircheck` `bcb3ab8` (`0` `gop_buffer_overflow`, verified CC1/CC2 separation, null-pair reset, and `CEA-708 Reset 0x8F` decoding; GOP-buffered, picture-level `DTG1` AFD only, pre-Wave-2 `TE` without `program`/`pts_90khz`).
  - The 25s CBS `--filter auto` probe and ABC evening slice B ran `aircheck` `819f7e3` (Wave 2: anchor-interval MPEG-2 reordering, Sequence/GOP `DTG1` retention, wire-driven `MGT` `--filter auto`).
  - Commit `f0265a1` subsequently fixed the per-PID `PSIP ETT` deduplication bug surfaced by this audit.

This field study executes the Active Falsification Queue from [broadcast-signal-invariants.md](../canon/broadcast-signal-invariants.md) across five independent North American ATSC 1.0 broadcasters (**ABC, CBS, NBC, FOX, and ION**) totaling **`109,676,140` (`~109.7M`)** MPEG-TS packets across 10 sessions (`0` `gop_buffer_overflow` on every session).

---

## 1. Corpus Quality & RF Cleanliness Matrix

To enforce the [Invariant Authoring Guide](../canon/invariant-authoring-guide.md) gate against promoting claims from RF-stressed captures, exact transport-error rates (`TE / packets_seen`) and parser builds are reported for every session:

| Session Profile | Parser | Programming Observed | Duration | Packets | `TE` (`%`) | `CG` | `GOP_OVF` | `708 DW` (`col=32`) | Quality Class |
|---|---|---|---:|---:|---:|---:|---:|---:|---|
| **FOX affiliate (evening)** | `bcb3ab8` | Local news + ads | `3,200s` | `14,467,929` | `0` (`0.0000%`) | `6` | `0` | `1,625 / 1,625` | Spotless |
| **CBS affiliate (`--filter auto`)** | `819f7e3` | Evening news + PSIP | `25s` | `99,673` | `0` (`0.0000%`) | `0` | `0` | `13 / 13` | Spotless |
| **ABC affiliate (evening slice A)** | `bcb3ab8` | Local news + ads | `782s` | `2,538,956` | `127` (`0.0050%`) | `10` | `0` | `362 / 362` | Very clean |
| **ABC affiliate (evening slice B)** | `819f7e3` | Local news + ads | `596s` | `2,077,586` | `157` (`0.0076%`) | `7` | `0` | `231 / 231` | Very clean |
| **CBS affiliate (afternoon)** | `bcb3ab8` | Local news + ads | `3,200s` | `13,400,989` | `5,031` (`0.0375%`) | `645` | `0` | `1,430 / 1,430` | Clean |
| **ABC affiliate (evening 1h)** | `bcb3ab8` | National/local news + ads | `3,600s` | `12,111,190` | `14,039` (`0.1159%`) | `1,920` | `0` | `1,758 / 1,758` | Clean |
| **ION national mux (1h)** | `bcb3ab8` | Scripted syndicated drama (`2` ep.) | `3,600s` | `12,579,630` | `17,515` (`0.1392%`) | `2,938` | `0` | `3,258 / 3,258` | Clean |
| **NBC affiliate (evening)** | `bcb3ab8` | Local news + ads | `3,200s` | `18,639,901` | `71,165` (`0.3818%`) | `7,070` | `0` | `2,501 / 2,501` | Moderate RF fade |
| **NBC affiliate (daytime)** | `bcb3ab8` | News + syndicated show | `3,600s` | `19,983,712` | `78,154` (`0.3911%`) | `8,636` | `0` | `1,911 / 1,911` | Moderate RF fade |
| **CBS affiliate (daytime, noisy RF)** | `bcb3ab8` | Scripted daytime drama | `3,600s` | `13,776,574` | `184,570` (`1.3397%`) | `23,858` | `0` | `1,329 / 1,329` | Elevated RF noise (supporting only) |
| **Total (10 sessions)** | — | — | `25,403s` | **`109,676,140`** | — | — | **`0`** | **`14,418 / 14,418`** | — |

---

## 2. Exact `pts_90khz` Replication of `PaintOn → PopOn` Across All 5 Networks

Measuring every `EIA-608 CC1` `PaintOn` (`0x14 0x29`) command against the exact `pts_90khz` timestamp of the subsequent non-`PaintOn` mode command (`PopOn` `0x14 0x20`)—and correlating against nearby video-PID `TE`/`CG` bursts—replicated the single-cue `PaintOn → PopOn` pulse across all five broadcasters:

| Broadcaster & Session | Total `PaintOn` | Reverted `<= 5.5s` | Exact `pts_90khz` Delta (`min / med / max` among clean `<= 5.5s`) | Audited Context & Caveats |
|---|---:|---:|---|---|
| **ABC affiliate (evening 1h, clean)** | `15` | `15 / 15` (`100%`) | `0.17s / 1.00s / 2.00s` *(1 RF-hit outlier at `4.07s`)* | All `15` commercial spots (`14.6–60.0s` multiples). The single `4.07s` outlier (`t=1226.3s`) coincided with **`153` video-PID `TE` packets + `2` `CG`s at `+0.93s`** that wiped out the initial `PopOn` command. |
| **ION national mux (1h clean drama)** | `27` | `22 / 27` (`81.5%`) | `0.30s / 0.83s / 1.94s` | Full `27/27` audit below (`26/27` had `0 TE`/`0 CG` in `[-1.5s, +6.0s]`): `17` ads, `4` Act returns/cold opens, `1` mid-scene, and `5` clean Act-end non-reverting cues. |
| **FOX affiliate (evening, spotless)** | `2` | `2 / 2` (`100%`) | `1.33s / 1.75s / 2.17s` | Small sample (`n=2`, both spots from the same regional campaign); both opened captioned ad pods out of `RollUp(2)` news. |
| **CBS affiliate (afternoon, clean)** | `1` | `1 / 1` (`100%`) | `0.73s` | Small sample (`n=1`, same national ISP spot also observed on NBC); opened a captioned ad pod out of `RollUp(2)` news. |
| **NBC affiliate (evening + daytime)** | `7` | `7 / 7` (`100%`) | Ads (`n=5`): `0.73s / 1.10s / 1.70s` | **`5` commercial spots** + **`2` `PaintOn` commands `0.20s` apart (`0.67s`, `0.87s`) on ONE non-commercial show-return bumper** (`"WE NOW RETURN TO THE MORE YOU KNOW ON NBC."`, `t=3338.4s`). |
| **CBS affiliate (daytime, noisy RF)** | `30` | `28 / 30` (`93.3%`) | Supporting only (`19/30` near `TE` bursts; `0.27s–4.07s`) | `1.34% TE`; commercial pods (`14.7–15.3s`, `30.2s` cadences) + drama Act returns (`1` clean Act return took `7.41s`; `1` show-break bumper stayed `96.26s`). |

**Clean ceiling across all 5 networks:** Excluding RF-corrupted dropouts (`ABC t=1226.3s` and `CBS daytime`), every clean single-cue `PaintOn → PopOn` pulse across all 5 networks reverted in **`0.17s–2.17s`**.

### Full 27 / 27 Population Audit on Clean ION Scripted Drama

Auditing all 27 `PaintOn` events in the clean 1-hour ION scripted-drama capture (`0` sampling; **`0 TE` / `0 CG` on all `5 / 5` non-reverting Act-end cues**) exposed four distinct regimes:

1. **National commercials (`17 / 27`, all `<= 1.53s` reversion to `PopOn`):** `16 / 17` were Mixed-Case; **`1 / 17`** (`t=2887.7s`, `1.30s` reversion) was an **ALL-CAPS national commercial** inside a Mixed-Case pod, proving text casing alone cannot serve as a 100% discriminator between ads and ALL-CAPS drama.
2. **Drama Act returns & episode cold open (`4 / 27`, all `0.80s–1.94s` reversion, ALL-CAPS):** Including an Act return (`t=3068.2s`, `1.50s` reversion) arriving **`+30.3s`** after the preceding commercial's `PaintOn` (`t=3037.9s`) — directly inside a `30s ± 1.5s` commercial grid.
3. **Rapid mid-scene drama dialogue (`1 / 27`, `t=2761.5s`, `1.10s` reversion, ALL-CAPS):** Single zero-preroll cue mid-scene with no break before or after.
4. **Drama Act-end final cue immediately before break cut (`5 / 27`, all `0 TE` / `0 CG`, non-reverting for `6.61s`, `20.82s`, `26.96s`, `27.36s`, `142.71s`, ALL-CAPS):** Every single `PaintOn` that did *not* revert to `PopOn` within `5.5s` on this drama was the **final dramatic line right before cutting to commercial** (leaving `PaintOn` active across the break cut until the next captioned ad or cold open arrived; at `t=836.6s`, the next ad's `PaintOn` arrived at `+5.07s` and reverted to `PopOn` at `+6.61s`).

---

## 3. Live `RollUp → (PopOn | PaintOn)` Break Audit Across 4 Live-News Networks

Auditing live-news commercial breaks (including full `80–187s` uncaptioned `RollUp → RollUp` silences missed by captions) across four independent live-news affiliates revealed both the genuine advantage over `PaintOn` alone and four critical limitations:

| Broadcaster & Session | Real Breaks Observed | Caught by `RollUp → (PopOn \| PaintOn)` | Sub-Blocks Emitted | Uncaptioned Breaks Missed | Notes & False Positives |
|---|---:|---:|---:|---:|---|
| **FOX evening (spotless)** | `5` | `2 / 5` (`40.0%`) | `2` | `3` (`137–147s`) | `BLK#1` lagged `+51.5s` behind uncaptioned local avail |
| **CBS afternoon (clean)** | `6` | `1 / 6` (`16.7%`) | `1` | `5` (`146–152s`) | `BLK#1` lagged `+21.3s` behind uncaptioned local avail |
| **NBC evening (moderate fade)** | `6` | `4 / 6` (`66.7%`) | `4` | `2` (`134–161s`) | `2/4` caught were `PopOn`-only (`0 PaintOn`); `3/4` lagged `+45.7–111.3s` behind uncaptioned avails; `1` **`RollUp(2)` life-insurance ad** (`t=3073.5s`) |
| **NBC daytime (news portion)** | `9` | `3 / 9` (`33.3%`) | `3` | `6` (`81–187s`) | `1/3` caught was `PopOn`-only (`100.4s`), `1/3` lagged `+120.5s`; **+1 genre-transition FP at `t=2853.7s`** (`RollUp(3)` news → `PopOn` rated `TV-G` syndicated show) |
| **ABC evening 1h (mid-hour)** | `5` *(+2 edge breaks)* | `5 / 5` *(+0/2 edge)* | **`10`** | `0` mid-hour *(`2` at file edges)* | **`3` pods split into `8` sub-blocks** by mid-pod `RollUp(2)` ads (`>= 7` `RollUp(2)` ads total); `1/5` breaks was `PopOn`-only (`146.1s`, lagged `+47.4s`) |
| **Combined (4 networks)** | **`31`** | **`15 / 31` (`48.4%`)** | `20` | **`16`** | **`10 / 26` (`38.5%`) recall on local news**; `1` program-genre transition FP (`NBC daytime`) |

**Key findings:**
1. **Still beats `PaintOn` alone on captioned breaks:** Across the `15` caught breaks (`20` sub-blocks), `RollUp → (PopOn | PaintOn)` fired at `t = 0.0s` of the *first `PopOn`/`PaintOn`-captioned spot*, whereas `PaintOn` alone missed `4` breaks completely (`PopOn`-only) and lagged an additional `13.8–15.3s` on `3` more.
2. **Modest total break recall & local-avail entry lag:** Overall break recall was **`15 / 31` (`48.4%`)** (`16` uncaptioned local breaks completely missed), and `7 / 15` caught breaks fired **`21.3s–120.5s` late** because an uncaptioned local avail opened the break.
3. **Not commercial-exclusive (`RollUp → PopOn` genre transition):** When live `RollUp` news ends and transitions directly into a `PopOn` syndicated/scripted program (`NBC daytime t=2853.7s`), `RollUp → PopOn` fires as a **show transition**, not a commercial break.
4. **`RollUp(2)` commercials occur on multiple networks:** Observed `>= 7` times on ABC evening news (`5` mid-pod splits + `2` pod-edge spots) and `1` time on NBC evening news (`t=3073.5s`).

---

## 4. Station-Specific Discovery: `DTG1` AFD (`8 → 0 → 8`) Marks Local Playout-Server Inserts on Tested NBC Affiliate

Across **two independent 1-hour captures** (daytime + evening) on the tested NBC affiliate primary HD feed, `DTG1` Active Format Description toggled cleanly between `code = 8` (full frame) and `code = 0` (undefined) on **`12` exact `14.4s–60.2s` in-break commercial/promo durations**:

- **Precision (`12 / 12` in-break, `0` mid-show FPs):**
  - **Daytime (`7` `code=0` spans):** `60.2s`, `60.2s`, `30.2s`, `14.4s`, `58.7s`, `31.8s`, `58.0s`. **`6 / 7` were uncaptioned** (`0` 608 frames), while **`1 / 7` (`t=1624.9s`, `30.2s`) was a captioned commercial (`255` EIA-608 frames, `PaintOn` at `+0.9s`)**.
  - **Evening (`5` `code=0` spans):** `14.9s`, `15.0s`, `15.1s`, `30.2s`, `15.1s` — **all `5 / 5` were uncaptioned (`0` 608 frames)** local spots/promos adjacent to live news.
- **Break-level recall (`9 / 16` = `56.3%`, partial-pod coverage):**
  - **Daytime:** hit **`7 / 10` (`70.0%`)** breaks, missing `3` breaks including a **`188.5s` uncaptioned break inside rated `TV-G` programming (`3150–3339s`)** where AFD stayed locked at `8`. Several hit breaks had partial coverage (e.g., `14.4s` of a `127.5s` break, `31.8s` of a `128.0s` break).
  - **Evening:** hit **`2 / 6` (`33.3%`)** breaks, missing `4` breaks including a `161.3s` uncaptioned local break (`1647–1808s`).
- **Mechanism:** Local playout-server inserts on this affiliate omit AFD (`code = 0`) regardless of whether the inserted spot carries captions, whereas the studio/network path asserts `code = 8`. It is a **high-precision partial-recall Tier 3 supplement**, not a complete solution to `INV-103`.

---

## 5. Multi-Network Verification of `CEA-708`, `AC-3`, `DTG1`, `XDS`, and `PSIP ETT`

| Signal | ABC | CBS | NBC | FOX | ION | Conclusion |
|---|---|---|---|---|---|---|
| **`CEA-708 col_count == 32`** | `2,351 / 2,351` (`100%`) | `2,772 / 2,772` (`100%`) | `4,412 / 4,412` (`100%`) | `1,625 / 1,625` (`100%`) | `3,258 / 3,258` (`100%`) | **Tier 2 (`14,418 / 14,418`, `100.0%`):** All 5 tested primary HD feeds (and all 30 subchannels in `PER 0002`) use 32-col `608→708` up-converters. Pipeline offset varies by plant (`+16.7ms` 720p ABC/FOX, `+33.4ms` 1080i CBS, `0.0ms` ION, **`-33.4ms` 708-ahead** on 1080i NBC). |
| **`CEA-708 Reset (0x8F)`** | `0` | `0` | `0` | `0` | `0` | Absent across all 5 tested networks (`0` across `109.7M` packets). |
| **`CEA-708 CLW(0xFF)`** | `s1..s6` synced (`15s/60s` local splices) | `s2` only (`15.9s/31.9s` periodic keepalive; `s3..s6` `DLW`) | `0` (`DLW(0xFF)` on `s1/s3`) | `s1` only (`16.0s/31.9s` idle clear; `s2..s6` `DLW`) | `0` | **Confirmed Tier 3 (station-specific):** `s1..s6` multi-service splice-flush is unique to the tested ABC affiliate. |
| **`AC-3` shifts after lock** | `0` (`5.1` `384k` / `2.0` `192k`) | `0` (`5.1` `384k` / `2.0` `192k`) | `0` (`5.1` `384k` / `2.0` `192k`) | `0` (`5.1` `384k` / `2.0` `192k`) | `0` (`2.0` `192k` ×2) | **Tier 2 negative invariant:** Constant `AC-3` (`dialnorm=-24`) across all 5 primary feeds. |
| **`DTG1` AFD on primary HD** | Locked at `10` | Locked at `8` | Toggles `8 ↔ 0` (`12` local inserts, `INV-308`) | **Unverified pre-Wave-2** *(0 picture-level; Sequence/GOP dropped by `bcb3ab8`)* | Locked at `8` | FOX primary HD AFD requires re-capture under Wave 2 (`819f7e3+`). |
| **`PSIP ETT` descriptions** | Present (`0x1E00–0x1E80`) | **Present (`81` on `0x13EC–0x13F3` via `--filter auto`)** | Present (`163` unique on `0x1E00–0x1E07`) | Present (`240` on `0x1E00+`) | Present (`752` on `0x1E00+`) | **Corrects `INV-201`:** All `5 / 5` multiplexes carry `PSIP ETT`. Two distinct causes blinded prior CBS captures (see below). |
| **`XDS 0x01:0x05`** | Present (`None` on news; rated on syndicated/drama) | `0` in 53m afternoon news; `None` + `0x05:0x01 "CBS"` in 25s evening news; `0` valid `01:05` on noisy daytime drama primary HD (`TV-14` on SD subchannel in `PER 0002`) | Present on rated syndicated show (`TV-G` + `0x01:0x03 ProgramName`); `0` on local news | `0` on local news | **`0` finalized packets** even during `PMT 0x87 = TV-14` drama (`prog=3` 1h + 20s unfiltered across all 8 in `PER 0002`) | Confirms `INV-102` (news exempt) and confirms ION emits no finalized `XDS` even on rated drama. |

### Two Root Causes Diagnosed in This Audit

1. **Why CBS appeared to have `0 ETT` previously (dual root cause — `FALSIFIED-007`):**
   - In `PER 0002` (20s **unfiltered** full-mux capture, `254,169` packets, `40` `EIT` sections received on `0x1388–0x138F`), CBS's `MGT` was parsed correctly, **but CBS runs a slow/bursty `ETT` carousel**: even in the 25s `--filter auto` capture, **zero `ETT` packets arrived for the first `11.29s`** and `ETT-0` (`0x13EC`) did not arrive until **`18.32s`** (compared to `0.31–0.46s` on FOX/ION/NBC). A 20s snapshot can easily land inside an inter-burst gap.
   - In the Dec 30 53m/1h **filtered** port-65001 captures (`0` `EIT`, `0` `ETT`), the hardcoded `0x1d00–0x1e80` filter physically excluded CBS's `MGT`-declared `0x1388–0x138F` and `0x13EC–0x13F3` PIDs.
2. **Wire-parser bug surfaced on NBC (`ETT` per-PID deduplication):**
   - On the NBC evening capture, `psip_ett_changed` emitted `5,983` records for only `163` unique `etm_id` values: `5,822` (`97.3%`) came from two programs spanning a 3-hour `EIT` boundary (`etm_id` repeated on both `ETT-0` and `ETT-1` with different `table_id_extension` bytes), ping-ponging `WireDemuxer::last_ett_raw` because it was keyed by `etm_id` alone instead of `(pid, etm_id)`. Fixed in `aircheck-wire` (`f0265a1`) and documented in [atsc-wire-baseline.md](../canon/atsc-wire-baseline.md) Section 4 Item 5.
