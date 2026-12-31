# Empirical Field Study: Primetime Multi-Network `XDS`, `DTG1` AFD, `PaintOn`, and Syndicated Splice Audit

- **Linked RFC:** [0001-metadata-corpus-collector.md](../rfcs/0001-metadata-corpus-collector.md) (`stage: accepted`)
- **Feeds into:** [broadcast-signal-invariants.md](../canon/broadcast-signal-invariants.md), [atsc-wire-baseline.md](../canon/atsc-wire-baseline.md)
- **Date:** 2026-12-31
- **Tooling provenance:**
  - All 5 primary sessions in this study ran `aircheck 0.1.0+f0265a1` (Wave 2: anchor-interval MPEG-2 picture reordering, Sequence/GOP-level `DTG1` AFD retention, wire-driven `MGT` `--filter auto`, `VchipSilenceTracker` 30s liveness tracking, per-PID `PSIP ETT` deduplication, and signed 33-bit `pts_90khz` deltas).
  - Supporting ABC `XdsSilence` / `AC-3 bsmod` baseline checks additionally audited `14` completed `0.1.0+f0265a1` continuous sessions (`12.3h` total: `12` full 1h sessions + `14.9m` + `3.0m`; `12.5h` across `16` completed Wave-2 `819f7e3+` sessions).
  - Commit `95ee554` subsequently added `XdsResumed` (with `last_vchip_pts_90khz`) and human-readable `AC-3 bsmod` labels (`CM`/`VI`) motivated directly by this audit.

This field study executes four open items from the Active Falsification Queue of [broadcast-signal-invariants.md](../canon/broadcast-signal-invariants.md) (Items 1, 2, 5, and 6) across **`66,650,529` (`~66.7M`)** MPEG-TS packets under uniformly clean RF (`< 0.1% TE`, `0` `gop_buffer_overflow` on every session): three consecutive 1-hour primetime captures on **FOX, CBS, and NBC** (`52,797,759` packets), plus two offline syndicated recordings on the tested **ABC** affiliate (`13,852,770` packets).

---

## 1. Corpus Quality & RF Cleanliness Matrix

Every session in this audit ran under Wave-2 (`0.1.0+f0265a1`) with zero parser buffer overflows and `< 0.1%` transport errors:

| Session Profile | Programming Observed | Duration | Packets | `TE` (`%`) | `CG` | `GOP_OVF` | `708 DW` (`col=32`) | `PSIP EIT / ETT` | Quality Class |
|---|---|---:|---:|---:|---:|---:|---:|---:|---|
| **FOX affiliate (primetime 1h)** | Reality competition (`2` ep. boundary, `TV-14`) | `3,600.2s` | `16,748,207` | `0` (`0.0000%`) | `0` | `0` | `2,463 / 2,463` | `48 / 176` | Spotless (`SS 100 / SNQ med 91 / SEQ 100`) |
| **CBS affiliate (primetime 1h, `--filter auto`)** | Scripted network comedy (`3` ep. segments) | `3,600.2s` | `14,585,669` | `11,080` (`0.0760%`) | `2,093` | `0` | `2,386 / 2,386` | `96 / 323` | Clean (`SS med 98 / SNQ med 81`) |
| **NBC affiliate (primetime 1h)** | Scripted network drama (`TV-14`) → late local news | `3,600.2s` | `21,463,883` | `20,705` (`0.0965%`) | `2,461` | `0` | `3,685 / 3,685` | `96 / 338` | Clean (`SS 100 / SNQ med 95`) |
| **ABC affiliate (offline Recording #1)** | Syndicated quiz show (`TV-G`, padded) | `2,158.7s` *(PTS)* | `6,620,723` | `319` (`0.0048%`) | `30` | `0` | `944 / 944` | N/A *(single-prog)* | Very clean |
| **ABC affiliate (offline Recording #2)** | Syndicated word-puzzle game (`TV-G`, padded) | `2,160.4s` *(PTS)* | `7,232,047` | `282` (`0.0039%`) | `17` | `0` | `1,074 / 1,074` | N/A *(single-prog)* | Very clean |
| **Total (`5` Wave-2 sessions)** | — | `15,119.7s` | **`66,650,529`** | all `< 0.1%` | — | **`0`** | **`10,552 / 10,552`** | — | — |

**Parser & tooling regressions verified clean in production:**
- **CBS `--filter auto` full-hour replication:** Automatically discovered `0x1388–0x138F` (`EIT`) and `0x13EC–0x13F3` (`ETT`), capturing `96` `EIT` and `323` `ETT` events over 1h (confirming `FALSIFIED-007` over a full production hour).
- **NBC per-PID `ETT` deduplication (`f0265a1`):** Dropped NBC 1-hour `psip_ett_changed` volume from `5,983` (in `PER 0003`) to **`338`** (`-94.4%`), eliminating cross-boundary `etm_id` ping-pong.
- **Cumulative `CEA-708 DefineWindow col_count == 32` across `PER 0003` + `PER 0004` (`15` reconciled sessions):** **`24,970 / 24,970` (`100.0%`)** across **`176,326,669` packets** (`162,473,899` packets and `22,952 / 22,952` `DW32` across the `13` live RF sessions, plus `13,852,770` packets and `2,018 / 2,018` `DW32` across the `2` offline ABC recordings), with **`0`** `CEA-708 Reset (0x8F)` events and **`0`** post-lock `AC-3` structural transitions across all `15` sessions.

---

## 2. Three Distinct Primetime `XDS` Architectures Across Five Networks (Closes Active Queue Item 1)

Capturing clean rated primetime entertainment across FOX, CBS, and NBC alongside the existing ABC and ION evidence revealed **three fundamentally distinct broadcaster `XDS` architectures** rather than a single universal behavior (`INV-204`):

| Archetype | Broadcasters | `PMT 0x87` on Primetime | `XDS 0x01:0x05` During Show | `XDS 0x01:0x05` During Breaks | `XDS 0x01:0x03 ProgramName` Behavior |
|---|---|---|---|---|---|
| **A. Explicit `None` on Local Avails + National Retention** | **ABC, FOX** | Present (`TV-14` / `TV-G`) | Explicit rating (`TV-14` / `TV-G`) | **Stays rated across national pods**; flips explicitly to **`None` on local affiliate avails** (`0` `XdsSilence` over `12.3h` / `14` `f0265a1` ABC sessions — `4` rated hours + `8.3h` continuous `None` — and `1h` FOX) | FOX clears show title to `""` and emits **local playout-server traffic clip titles** during local avails (`0x01:0x03` absent on tested ABC) |
| **B. V-Chip Silence at National Pod Entry** | **NBC** | Present (`TV-14` → `ABSENT` at late news) | Explicit rating (`TV-14`) | **Never emits `None`**; stops transmitting `0x01:0x05` within **`~1.1–4.0s` of national pod entry**, triggering `XdsSilence` on **`5 / 5` (`100%`)** boundaries (`4/4` breaks + `1/1` show end) | Emits show title (`"CHICAGO PD"`) at lock; never explicitly clears to `""` or changes strings *(post-dedup `events.jsonl.zst` does not observe whether identical `0x01:0x03` repeats kept arriving or went silent alongside `0x01:0x05`)* |
| **C. Rating Signaling Absent** | **CBS, ION** | **Absent** on CBS (`0`); present (`TV-14`) on ION | **`0` valid `0x01:0x05` packets** even during clean rated primetime (`0.0760% TE` CBS, `0.1392% TE` ION) | N/A (`0%` applicability) | CBS emits only `0x05:0x01 = "CBS"` network name + empty `0x05:0x02` (`45` of `47` emitted post-dedup XDS records were checksum-invalid RF fragments, `42/44` post-startup within `±3s` of video `TE`/`CG`, while valid repeats of `"CBS"` / `""` were deduplicated to the initial `2` records); ION emits `0` finalized `XDS` packets |

### Archetype A Deep-Dive: FOX Primetime Replicates Two-Half Ad Architecture (`INV-303` Tier-2 Candidate)

Across the spotless 1-hour FOX primetime capture (`0.0000% TE`, `5` commercial breaks + `1` episode-handoff production card):

1. **Two-half breaks with local avails (`3 / 5` commercial breaks = `60.0%` break recall; `3 / 3` = `100%` local-avail recall; breaks `#2`, `#4`, `#5`):** Each break opened with a **national network pod** where `XDS 0x01:0x05` stayed `TV-14` and `ProgramName` stayed `"Hell's Kitchen"` while national commercials emitted `PaintOn → PopOn` pulses (`#5–#6` in Break #2; `PopOn`-only ad + `#12–#13` in Break #4; `#16–#19` in Break #5). When control cut to the **local affiliate avail**, `XDS 0x01:0x05` dropped explicitly to `None` **`+1.79s` to `+2.02s`** after the first local spot's `PaintOn` (`984.08s` after `#7` at `982.29s`; `2075.37s` after `#14` at `2073.58s`; `2731.06s` after `#20` at `2729.04s`), and `XDS 0x01:0x03 ProgramName` cleared to `""` before broadcasting the local playout server's literal traffic clip strings (`'T-MOBILE "T Mix / Office" :15 00'`, `'TMOBILE HOLIDAY IPHONE 18 PRO :1'`, `'BAYWATCH/ "Hero Speech - Hobie"'`, `'Progressive TUNING IN - FREE TRI'`), then restored `TV-14` + `"Hell's Kitchen"` at Act return (`1154.21s`, `2218.78s`, `2836.06s`).
2. **Episode-handoff production card & restoration lag (`3178.10s → 3184.88s`, `6.8s`; `3 / 4 = 75.0%` commercial-break precision, `4 / 4` local-insert precision):** Between Episode 1 and Episode 2, `XDS 0x01:0x05` dropped to `None` at `3178.10s`, Episode 2 recap captions began at **`3180.02s`**, `'FOX ORIGINAL PRODUCTION CARD - 2'` arrived at `3181.40s`, and `TV-14` / `"Hell's Kitchen"` did not restore until **`3184.88s` / `3187.68s`** (**`+4.86s` / `+7.66s` after Episode 2 captions started**). Downstream classifiers cutting blindly at `XDS → TV-14` would clip the opening ~5s of Episode 2's recap.
3. **Critical boundary condition — network-only breaks (`2 / 5` breaks: `#1` `302–512.5s` and `#3` `1493–1704.3s`):** Both breaks contained national `PaintOn` pods (`4` spots each, plus a `RollUp(2)` ad in Break #3) followed by `63.3s–78.8s` uncaptioned network promo tails—**with zero local affiliate avail**, so `XDS` stayed `TV-14` + `"Hell's Kitchen"` across the entire break. To maintain consistency with `INV-304`'s `>= 5`-break replication bar, `INV-303` (the Archetype-A two-half rule) is elevated to **`Tier-2 Candidate`** pending a second FOX genre/hour supplying `>= 5` local avails, while the 5-network Three-Archetype `XDS` Split is promoted to **`Tier 2` (`INV-204`)**.

### Archetype B Deep-Dive: NBC V-Chip Silence Covers Full Breaks Including National Pods

Across the clean 1-hour NBC primetime drama → late local news capture (`0.0965% TE`, `4` mid-show commercial breaks + `1` show-end news handoff):

| Boundary | Break Start (`PaintOn` / Show End) | `XdsSilence` Fired (`30s` gate) | Inferred V-Chip Stop (`t - 30s`) | Lag (`Inferred Stop - Start`) | Break Exit / Schedule Reference |
|---|---:|---:|---:|---:|---|
| **Break 1** | `180.71s` (`#1`) | `211.81s` | `~181.8s` | **`+1.1s`** | `467.43s` (`Act 2`) |
| **Break 2** | `775.84s` (`#9`) | `808.27s` | `~778.3s` | **`+2.5s`** | `1061.39s` (`Act 3`) |
| **Break 3** | `1504.67s` (`#17`) | `1537.74s` | `~1507.7s` | **`+3.0s`** | `1793.39s` (`Act 4`) |
| **Break 4** | `2345.68s` (`#21`) | `2379.68s` | `~2349.7s` | **`+4.0s`** | `2631.36s` (`Act 5`) |
| **Show End → Late News** | `3097.8s` (`♪` end card; final `EDM` `3104.97s`) | `3138.17s` | `~3108.2s` | **`+10.4s`** *(`+3.2s` after `EDM`)* | Late news `RollUp(3)` at `3147.38s` (`XdsSilence` `-9.2s` ahead); `PMT 0x87 → ABSENT` at `3165.26s` (inferred stop **`-57.1s`** ahead; 30s-gated alarm **`-27.1s`** ahead) |

Because `VchipSilenceTracker` only increments `vchip_valid_seen` on `checksum_valid && class == 0x01 && packet_type == 0x05` and only re-arms when `vchip_count` strictly increases (verified directly against `ts.rs` and `aircheck-corpus/src/lib.rs`, with `0 TE / 0 CG` around Breaks 2, 3, and Show End), firing `5` sequential `XdsSilence` events proves V-Chip transmission resumed during every Act (`Acts 2–5`) and halted immediately at every break entry (`5 / 5` precision and recall). Unlike `ABC`/`FOX` (where `XDS` stays rated through national pods), NBC stops transmitting `XDS 0x01:0x05` right at **national pod entry** (`~1.1–4.0s` after Commercial #1). Commit `95ee554` adds `XdsResumed` (stamped at the first returning V-Chip `pts_90khz`) so future captures record exact break exit alongside entry.

---

## 3. Clean Primetime `PaintOn → PopOn` Replication, NBC Act-Return Sync Dots, and Cross-Network `RollUp(2)` Commercials (Closes Item 6)

Auditing every `EIA-608 CC1` `PaintOn` (`0x14 0x29`) command across all three clean `< 0.1% TE` primetime hours (`71` total events) against exact 33-bit `pts_90khz` deltas and video-PID `TE`/`CG` bursts in `[-1.5s, +6.0s]`:

| Broadcaster (Primetime 1h) | Real Breaks | Breaks Hit by `PaintOn` | Total `PaintOn` | Commercial Spots | Clean `0-TE` Ads (`min / med / max`) | Act-Return `PaintOn` FPs | Outliers & Notes |
|---|---:|---:|---:|---:|---|---:|---|
| **FOX (spotless `0.0000% TE`)** | `5` | **`5 / 5`** (`100%`) | `20` | `20` | `n=20`: `0.50s / 1.53s / 2.57s` | **`0`** | Break #4 opened with a `PopOn`-only spot (`+30.2s` before `PaintOn #12`); `1` `RollUp(2)` commercial mid-pod in Break #3 (`t=1568.1s`). |
| **CBS (clean `0.0760% TE`)** | `6` | **`6 / 6`** (`100%`) | `21` | `21` | `n=17`: `0.23s / 0.77s / 2.37s` | **`0`** | `20 / 21` reverted `0.23s–2.37s` (3 mildly RF-touched ads still reverted `0.83–1.20s`). Sole `> 5.5s` outlier (`#15`, `t=2477.34s`, `6.17s`) coincided with **`1,344` video-PID `TE` / `271` `CG`** corrupting text. `2` `RollUp(2)` ads (`1216.8s`, `2376.7s`). |
| **NBC (clean `0.0965% TE`)** | `4` | **`4 / 4`** (`100%`) | `30` | `22` | `n=18`: `0.40s / 0.80s / 3.27s` | **`8`** *(on `4 / 4` Acts)* | All `22 / 22` ads (`18` clean + `4` mildly RF-touched) reverted `0.40s–3.27s`. Clean ceiling `3.27s` verified frame-by-frame at `t=2435.40s` (`0 TE / 0 CG`, single two-line commercial Cue #1). |

### Three New Structural Findings From This Population

1. **Raised clean 5-network commercial `PaintOn → PopOn` ceiling (`0.17s–3.27s`):** Across all `55` clean (`0 TE / 0 CG`) primetime commercials above (`20` FOX + `17` CBS + `18` NBC), `55 / 55` reverted in **`0.23s–3.27s`**, raising the clean 5-network commercial ceiling from `2.17s` (`PER 0003`) to **`3.27s`** (`NBC t=2435.40s`, verified single two-line `PaintOn` cue ending with `EDM` at `+2.87s` and `PopOn` at `+3.27s`)—still comfortably inside the `<= 5.5s` nominal guard.
2. **NBCUniversal 5-Frame (`133.5 ms`) Act-Return `"."` Sync-Dot Signature (`4 / 4` Acts of 1 drama, `0 / 22` commercials, `0 TE / 0 CG`):** Every single Act return in the NBC drama (`467.43s`, `1061.39s`, `1793.39s`, `2631.36s`) emitted the byte-for-byte identical 5-frame sequence at the exact Act-return frame (and mirrored it into `CEA-708 Service 2`):
   - `[0x14 0x29]` `PaintOn` → `[0x14 0x76]` `PAC (row=15, indent=12)` → `[0x17 0x23]` `TabOffset(+3)` (center bottom row) → `[0x2E 0x00]` `"."` → `[0x14 0x2C]` `EDM` (`133.5 ms` total), immediately followed `1.4–2.0s` later (or `14.65s` later on Act 5's music-only opening) by a second `PaintOn` for Cue #1 (`1.33s–2.54s` reversion; `3.04s–3.37s` from dot on Acts 2–4, `17.18s` on Act 5).
   - **Consequence:** A single-period `PaintOn(".") → EDM` filter eliminates these wake pulses as commercial false positives *and* turns them into a high-precision **Act-return anchor** on this drama pipeline (single-drama scope pending cross-show replication in Queue Item 3).
3. **`RollUp(2)` national commercials confirmed on all 4 major networks:** The identical national direct-response life-insurance campaign aired in `EIA-608 RollUp(2)` during FOX primetime (`t=1568.1s`) and twice during CBS primetime (`t=1216.8s`, `t=2376.7s`), complementing the ABC and NBC evening-news `RollUp(2)` ads in `PER 0003`.

---

## 4. Closing FOX `DTG1` AFD, NBC Primetime `AFD` + `708 Service 2/3` Spanish Captions, Syndicated Micro-Blinks, and `AC-3 bsmod = VI` (Closes Items 2 & 5)

1. **FOX primary HD `DTG1` AFD = `0` under Wave 2 (Closes Item 2):** With Wave-2 Sequence/GOP `DTG1` retention verified in `mpeg2.rs` across `16,748,207` spotless (`0.0000% TE`) packets, FOX primary HD emitted **`0`** `DTG1` AFD headers. Four of five tested primary HD feeds (`ABC`, `CBS`, `FOX`, `ION`) have zero `DTG1` break transitions.
2. **NBC primetime `INV-308` (`DTG1` `8 → 0 → 8`) precision & recall (Closes Item 5a):** Two clean `15.1–15.2s` `code = 0` spans (`1658.46–1673.61s` [`15.15s`] and `1748.55–1763.63s` [`15.08s`]), both uncaptioned local inserts inside Break #3 (`136.0s` local avail): **`2 / 2` (`100%`) precision**, **`0` mid-show FPs**, **`1 / 4` (`25.0%`) primetime break recall**. Combined with `PER 0003` across 3 independent hours (daytime news, evening news, primetime drama): **`14 / 14` (`100%`) in-break precision**, **`10 / 20` (`50.0%`) break recall**.
3. **NBC `CEA-708 Service 2` & `Service 3` Spanish caption tracks (Closes Item 5b):** Inspecting raw `CEA-708` service blocks resolves `DLW(0xFF) s2` (`103` events) and uncovers a twin **`Service 3`** track (`11,066` blocks, `869` `DW col=32` matching `Service 2`'s `869` `DW col=32` — accounting for NBC's `3,685` total `DW32`: `1,947 s1 + 869 s2 + 869 s3`):
   - Both **`Service 2` (`9,617` blocks)** and **`Service 3` (`11,066` blocks, `-33.4 ms` ahead of `s2`)** carry real Spanish drama captions (`"Pero c..."`, `"Trabajas con Thomas Marr. ¿Dónde está?"`, `"- Vamo..."`).
   - Across **all Service-2 blocks**, all **`4 / 4` commercial breaks** are completely silent (**`296.83s`, `290.12s`, `292.19s`, `293.29s`**; `290.06s–296.76s` on `Service 3`), and Service-2 `DefineWindow` resumes on the **exact same PTS frame (`+0.000s`)** as `608 PaintOn(".")` at all `4 / 4` Act returns (`467.434s`, `1061.394s`, `1793.392s`, `2631.362s`), with `"."` text + `DLW(0xFF)` arriving `+0.033s` (`1` frame) later.
   - **Why `DLW(0xFF)` gaps alone are misleading vs. block/text silence:** Measuring only inter-`DLW(0xFF) s2` gaps produced mid-show gaps up to **`84.42s`** (`1949.58s → 2034.00s`)—**not** because the scene was silent, but because rapid-fire interrogation dialogue (`689` Service-2 blocks!) used continuous `ToggleWindows` caption swaps without issuing full-screen `DLW(0xFF)` clears. Measuring **actual Service-2 block silence** drops the longest mid-show gap in the entire drama to just **`31.60s`** (`101.67s → 133.27s`, `31.56s` on `Service 3`; or **`38.44s`** across `8,170` non-whitespace text blocks, `94.83s → 133.27s`)—cleanly separated from `290–297s` commercial breaks (a `>= 60s` block/text silence threshold separates `4/4` breaks from every mid-show scene with zero FPs on this capture). Meanwhile `DLW(0xFF) s1` (`9` events) was sparse in-break/transition clears, not a periodic heartbeat.
4. **Syndicated `< 1s` `XDS` micro-blinks as corroborated splice anchors (`INV-302` refinement):** On the two clean Wave-2 offline syndicated captures on the tested ABC affiliate (`0` other valid `< 1s` blinks in either recording):
   - **Recording #2 (`0.0039% TE`):** `CLW(0xFF) s1..s6` at `1204.34s` → `XDS → None` at `1204.64s` → `XDS → TV-G` at `1204.74s` (**`0.10s` blink**, `0.1001s` exact PTS) → `PaintOn` national barter pod (`1214.73s`, `1229.92s`) → `CLW(0xFF) s1..s6` at `1274.41s` → `XDS → None` at `1274.64s` (exact `70.0s` national barter pod before local avail).
   - **Recording #1 (`0.0048% TE`):** `CLW(0xFF) s1..s6` at `1617.27s` → `XDS → None` at `1617.62s` → `XDS → TV-G` at `1618.28s` (**`0.67s` blink**, `0.6673s` exact PTS) → `CLW(0xFF) s1..s6` at `1622.25s` → `XDS → None` at `1622.49s` (exact `5.0s` sponsor/bumper card before local avail).
   - **Refinement:** Reject standalone `< 1s` `XDS` blinks as independent break openers, **but retain them as exact splice anchors** when corroborated by `CLW(0xFF) s1..s6` and/or a following `PaintOn` pod or `XDS → None` local avail.
5. **`AC-3 bsmod = 2 (VI)` Audio Description under `PMT lang="spa"` (5-network verification):** Auditing `PMT` ISO 639-2 language tags against decoded `AC-3` bitstream mode (`bsmod`, verified against ATSC A/52 Section 5.4.2 / Table 5.7) across all 5 tested primary HD feeds shows **all 5** label their secondary `2.0` `192 kbps` audio stream (discovered via `PMT` `stream_type == 0x81`; `PID 0x0035` on `prog=3` in the tested market) as `PMT language = "spa"`, while **FOX and CBS** actually set **`AC-3 bsmod = 2` (`VI` — Visually Impaired / Audio Description)** and **ABC (`12.3h` / `14` `f0265a1` sessions + offline recordings checked), NBC, and ION** set `AC-3 bsmod = 0` (`CM` — Complete Main). Downstream audio-track classifiers must inspect `AC-3 bsmod` rather than trusting `PMT` language descriptors alone.
