# North American ATSC 1.0 Broadcast Signal Invariants

Living, present-tense specification of non-visual broadcast signal invariants observed on unencrypted North American ATSC 1.0 (8VSB) terrestrial television.

Unlike static protocol manuals, real broadcast plants mix mandatory standards, industry QC conventions, and station-specific master-control quirks. Every claim in this document is therefore pinned to an **epistemic tier**, a **mechanism**, **exact denominators and evidence scope**, and **explicit boundary conditions**. To add, revise, promote, or falsify entries, follow the [Invariant Authoring & Colleague-Validation Guide](invariant-authoring-guide.md).

---

## Epistemic Tiers

| Tier | Label | Promotion Requirement | How Downstream Code May Rely on It |
|---|---|---|---|
| **Tier 1** | **Standard / Physical / Regulatory** | Forced by wire encoding math, ATSC/CEA specification, or FCC rule (`47 CFR`). | Safe as a hard baseline assumption across North American ATSC 1.0. |
| **Tier 2** | **Industry Convention (Multi-Network)** | Verified across `>= 2` independent broadcasters/networks with clean RF, verified parser (zero buffer overflows), and audited precision + recall. | Safe as a general heuristic *only* within its documented boundary conditions and failure modes. |
| **Tier 3** | **Station-Specific / Single-Tower Empirical** | Verified thoroughly on 1 RF multiplex (or short/unclean snapshots across towers) without clean longitudinal multi-network replication. | Use only behind per-station profiles, auto-discovery, or provisional testing; **never** assume network-wide generality. |
| **Falsified** | **Disproven Hypothesis (Archived)** | Contradicted by empirical corpus data or parser/clock audit. | Kept permanently so future design work does not re-introduce the same misconception. |

---

## 1. Tier 1 — Physical, Wire & Regulatory Invariants

### INV-101: EIA-608 2-Byte/Frame Bandwidth Floor Forces Pre-Roll Before Pop-On

- **Scope:** All North American EIA-608 Field 1 (`CC1`, `cc_type == 0`) captions.
- **Physical wire mechanism:** EIA-608 Field 1 carries at most **2 ASCII bytes per `29.97 Hz` frame** (`~60 chars/sec`). `Pop-On` (`0x14 0x20` RCL → off-screen load → `0x14 0x2F` EOC) physically requires **`N/2 + control_pairs` frames** of silent pre-roll before `EOC` can display a cue (e.g., `~10` frames for a short 4-char cue, up to `~40–47` frames / `~1.3–1.6s` for a full 64-char two-line caption).
- **Industry QC codification:** Commercial QC hubs (Extreme Reach, Comcast AdDelivery, Yangaroo, CaptionMaker/MacCaption workflows) turn this physical floor into a standard rule of thumb: forbid `Pop-On` before `>= 1.0s` (`~20–30` frames) and prefer **`Paint-On` (`0x14 0x29`, RDC)** at frame `>= 5` for Cue #1 when dialogue starts immediately at `00:00:00;00`, switching to `Pop-On` (`0x14 0x20`) once `>= 1.0s` has elapsed.
- **Why this matters:** The underlying cause is **zero pre-roll**, not "commercial-ness." Any non-commercial segment whose speech begins `< 1.0s` after a splice (such as tight scripted drama Act returns) hits the exact same constraint (see `INV-301`).

### INV-102: FCC V-Chip Mandate vs. Exemption Split (`PMT 0x87` vs. `XDS 0x01:0x05`)

- **Scope:** North American ATSC 1.0 broadcasts subject to FCC V-Chip rules (`47 CFR § 15.120` / TV Parental Guidelines).
- **Mechanism:** Syndicated entertainment and scripted network programming carry upstream `XDS Class 0x01 Type 0x05` content-advisory packets in EIA-608 Field 2 (`cc_type == 1`), whereas **live sports, local news, and commercials are legally exempt**. Local station playout automation generates `PMT` descriptor `0x87` from the planned schedule grid, so `PMT 0x87` can flip on wall-clock schedule during live sports overruns or lag an early show start, whereas upstream `XDS 0x01:0x05` rides in the actual video program feed.
- **Boundary condition:** Carrying `XDS` at all is broadcaster-dependent (`INV-201`): some national multiplexes omit `XDS` entirely even while populating `PMT 0x87`.

### INV-103: FCC Commercial Captioning Exemption (`47 CFR § 79.1`) Creates a Structural Blind Spot on Local Avails

- **Scope:** All North American commercial breaks.
- **Mechanism:** Under `47 CFR § 79.1`, advertisements of 5 minutes or less are **legally exempt** from closed captioning. National brands caption commercials voluntarily through centralized ad-delivery hubs; local affiliate commercial avails and station promos are overwhelmingly **uncaptioned (`0` caption bytes)**.
- **Consequence:** No purely caption-based signal (whether `PaintOn`, `RollUp → PopOn`, or caption text) can achieve high recall on uncaptioned local commercial reels. Complete break detection on local avails requires combining captions with non-caption wire signals (`XDS 0x01:0x05 → None`, station-specific splice-flushes like `INV-305`, or audio/video fallbacks).

### INV-104: Three Distinct Clocks Exist on the Wire (`NTP`, `PSIP STT`, `PTS`)

- **Scope:** All ATSC 1.0 captures.
- **Mechanism:**
  1. `observed_at_utc_ms` (host NTP clock) is recorded at GOP flush boundaries (`~0.5–1.5s` quantization), assigning identical wall-clock timestamps to every picture inside a flushed GOP.
  2. `PSIP STT` (`PID 0x1FFB`, `table_id 0xCD`) reflects the broadcaster's PSIP generator clock and can lag NTP UTC by tens of seconds on misconfigured affiliates (`+0.4s` to `+26.5s` observed across 5 local multiplexes on 2026-12-29).
  3. MPEG-2 `pts_90khz` provides exact `11.1 µs` relative media timing across video, audio, and `GA94` captions within one program stream.
- **Rule:** Never infer sub-second causal ordering between video-bound events from `observed_at_utc_ms`, and never equate `PSIP STT` with wall-clock UTC without measuring per-tower skew.

---

## 2. Tier 2 — Industry Playout & Delivery Invariants (Multi-Network Replicated)

### INV-201: Broadcast Signal Matrices Are Broadcaster-Specific (No Single Universal Signal)

- **Verified evidence (5-tower local RF multiplex survey, 30 virtual channels, clean 20s captures on 2026-12-29; see [PER 0002](../per/0002-empirical-wire-findings.md)):**
  - **FOX affiliate + partner (VHF-Hi, 6 subchannels):** `PMT 0x87` present (absent on unrated news/show), `ETT` present, `XDS 0x01:0x05` present, `STT` skew `+0.6s`.
  - **ION national mux (UHF, 8 subchannels):** `PMT 0x87` present, `ETT` present, **`XDS` absent on all 8**, `STT` skew `+0.4s`, long `>64`-picture GOPs (`1.502s` recurring overflow cadence, consistent with ~90-picture `59.94p`/field-coded GOPs).
  - **ABC affiliate + partner (UHF, 4 subchannels):** `PMT 0x87` present, `ETT` present, `XDS 0x01:0x05` present, **`STT` skew `+26.5s` slow**.
  - **CBS affiliate + partner (UHF, 6 subchannels):** **`PMT 0x87` absent on all 6**, **`ETT` absent (`0`)**, sparse `XDS 0x01:0x05`, `STT` skew `+1.8s`, active `DTG1` AFD toggling (`8 ↔ 0`) on an SD subchannel, continuous-`PaintOn` classic TV on an SD classic-TV subchannel.
  - **NBC affiliate + partner (UHF, 6 subchannels):** `PMT 0x87` present, `ETT` present, `XDS 0x01:0x05` + live **`XDS 0x01:0x03 ProgramName`**, `STT` skew `+3.1s`, long `>64`-picture GOPs.
- **Consequence:** Any classifier or DVR adapter built on `aircheck` must represent station capabilities explicitly rather than hardcoding one network's signal matrix.

---

## 3. Tier 3 — Station-Specific & Single-Tower Empirical Findings

> **Gate:** Every invariant in this section is verified thoroughly on **one RF multiplex** (19h continuous capture + archived recordings on the tested ABC affiliate, 2026-12-28 through 2026-12-30). Where a preliminary sighting exists on a second multiplex under uncleaned parser/RF conditions, it is labeled **Tier-2 Candidate** and remains in Tier 3 until clean multi-tower replication clears the Active Falsification Queue in Section 5.

### INV-301 *(Tier-2 Candidate)*: Single-Cue `PaintOn → PopOn` Hybrid Pulse Marks Zero-Preroll Segment Starts (High Commercial Density, Not Commercial-Exclusive)

- **Signal definition:** An EIA-608 Field 1 `CC1` (`0x14 0x29`) `PaintOn` command followed rapidly by `PopOn` (`0x14 0x20`), transitioning into sustained `PopOn` captioning (target `PTS` window `~0.4s–5.2s`, pending exact `PTS` re-measurement across the full 19h corpus). **Bare `PaintOn` (without rapid reversion to `PopOn`) is excluded**—classic-TV diginets and some paid programs run continuous `PaintOn` for entire shows (`FALSIFIED-002`).
- **Mechanism:** Direct consequence of `INV-101` combined with North American commercial QC delivery rules (Extreme Reach, Comcast AdDelivery, Yangaroo, CaptionMaker/MacCaption), which mandate Cue #1 `Paint-On` when dialogue starts inside the first second of a 15s/30s/60s spot.
- **Verified evidence:**
  - **Tested ABC affiliate (UHF, 19h continuous capture, 2026-12-29/30):** `162` total `0x14 0x29` CC1 `PaintOn` hits (verified zero `0x1C 0x29`); **`158 / 162` (`97.5%`)** reverted to `PopOn` within `<= 5.2s` (typically `0.5–3.9s`; measured on GOP-flushed `observed_at_utc_ms`, pending exact `PTS` re-measurement); **`91 / 102` (`89.2%`)** consecutive inter-hit deltas `<= 125s` fell within `±1.5s` of exact 15s commercial multiples (`15/30/45/60s`).
  - **Preliminary second-network sighting (tested ION national multiplex, 5.5m live peek on 2026-12-30 — pre-GOP-fix with `245+ gop_buffer_overflow` and `3,056 transport_error`s, so NOT yet valid for Tier 2 promotion):** **5 / 5 captioned commercials observed in one 5-minute break** (`SoFi`, `Colonial Penn`, `Force Factor`, `Prilosec OTC`, `Tide evo`; with 15–28s uncaptioned gaps between them) fired `PaintOn → PopOn` (`0.44–1.31s` reversion) with clean `prev=[]` preamble.
- **Mandatory boundary conditions & failure modes:**
  1. **Drama Act-Return False-Positive Trap (Observed on Both ABC and ION):** Scripted dramas returning from break with `< 1.0s` pre-roll before dialogue emit the **identical `PaintOn → PopOn` pulse**. Observed on the tested **ABC** affiliate (*High Potential*, 4 isolated hits across 2h, including Act 2 and Act 4 returns) AND on the preliminary **ION** peek (*Law & Order: SVU* returning from break with a `2.44s` `PaintOn → PopOn` pulse at **`+29.2s`** after the final commercial—squarely inside a `30s ± 1.5s` commercial cadence!). **Do not use `last_PaintOn + 30s` to mark break end**; it will clip the opening ~30s of drama acts unless disambiguated by show-level signals (casing shift such as Mixed-Case ads vs. ALL-CAPS drama, caption geometry, `XDS`, or sustained post-pulse `PopOn` duration).
  2. **Uncaptioned Local Avail Blind Spot:** ~`0%` recall on uncaptioned local affiliate commercial reels (`INV-103`)—observed across 100% of 4 PM and 11 PM local newscast breaks (9/9 breaks, `0 PaintOn`), syndicated quiz-show local breaks, and daytime talk-show local reels on the tested ABC affiliate.
  3. **`PopOn`-Only National Commercials:** National spots whose speech begins `>= 1.0s` into the spot validly use `PopOn` from Cue #1. Observed in live national morning news (`GMA` on tested ABC affiliate): a full 52s national *Zepbound* commercial emitted `24` `PopOn` cues and `0 PaintOn`, and 4 additional `GMA` pods opened with `27–44s` of `PopOn`-only national spots before the first `PaintOn`.
  4. **Paid Programming / Infomercial Intros:** Long-form overnight infomercials can open with isolated `PaintOn → PopOn` pulses (`2` observed overnight on tested ABC affiliate) or multi-cue `PaintOn` chains (`3` consecutive cues during a religious broadcast).

### INV-302: Sub-Second `XDS 0x01:0x05` Precision on Syndicated Program Breaks (Tested ABC Affiliate)

- **Evidence:** Across 3 archived syndicated recordings (~5.75 GB) and an additional live evening airing compared against video-based Comskip cuts using exact `PTS` timestamps:
  - Break entry (`TV-G → None`) matched visual cuts within **`+0.1s` to `+0.3s`**.
  - Break exit (`None → TV-G`) matched visual cuts within **`+0.8s` to `+1.4s`** (except where the syndicator aired an uncaptioned ~19s return bumper, in which case `XDS` flipped `TV-G` accurately at bumper start `-18.8s` early while the first spoken line arrived `+0.7s` after the visual cut).
  - Live sports overrun handoff (`None → TV-G`) matched visual cut within **`+0.3s`**, while `PMT 0x87` flipped on wall-clock schedule (or up to `+85s` late when an episode started `72s` early).
- **Required guards:** Reject single-packet `0.33s` `None` micro-blinks with a `2–3s` debounce, and distinguish uncaptioned mid-break `TV-G` promotional islands (`~19s` with `0` captions) from real show segments (captions resume within `0.1–2.0s`).

### INV-303: Complementary Two-Half Ad Architecture — National Pods vs. Local Avails (Tested ABC Affiliate)

- **Observation:** On tested ABC primetime (`TV-14`) and syndication (`TV-G`), commercial breaks split into two wire-distinct halves:
  1. **National network / syndication barter pod:** Upstream `XDS 0x01:0x05` **stays rated** (`TV-14` or `TV-G`), while captioned national commercials emit dense **`PaintOn → PopOn` clusters** (`68` of `72` `XDS != None` `PaintOn` hits over 19h were national/barter commercials; the other `4` were drama cold opens/Act returns).
  2. **Local affiliate avail (`60–90s`, typically immediately following):** Upstream `XDS` drops to **`None`**, while local ads/promos are mostly uncaptioned (`0` `PaintOn`).
- **Evidence:** Excluding 2 full local newscasts from the 19h `XDS == None` spans leaves **31 actual `XDS == None` commercial breaks**; expanding the lookback window to `180s` linked **5 / 5 primetime and 4 / 5 late-night (`9 / 10` total) `TV-14` local avails** directly to a preceding national `PaintOn` pod.
- **Open falsification test:** Whether CBS, NBC, and FOX also preserve `XDS` across national pods or drop `XDS → None` at national pod entry.

### INV-304: Live `RollUp → PopOn` Transition Outperforms `PaintOn` on Live News & Morning TV (Tested ABC Affiliate)

- **Observation:** During live `RollUp(2)` national programming (`GMA`, `07:05–08:05`), the caption mode transition **`RollUp → PopOn`** detected **10 / 10** captioned commercial blocks from second `0`, including a 52s `PopOn`-only national *Zepbound* ad (`0 PaintOn`) and 4 pods whose opening `27–44s` were `PopOn`-only national spots. It also caught `PopOn`-only local PSAs during 4 PM local news (`0 PaintOn`).
- **Boundary condition:** Still blind to 100%-uncaptioned local ad reels (`INV-103`).

### INV-305: Master-Control Multi-Service `CEA-708 CLW(0xFF)` Local Splice-Flush (Tested ABC Affiliate — Proven Station-Specific)

- **Signal definition:** Synchronized `CEA-708 ClearWindows(0xFF)` broadcast across **all six services `s1..s6`** paired with `EIA-608` CC1+CC2 clears (`14 2C / 1C 2C / 14 2E / 1C 2E`).
- **Evidence (19h tested ABC affiliate corpus):** Fired **730 deduped times**:
  - **`31 / 31` (`100.0%`) recall** on **every** `XDS == None` commercial break—including 100%-uncaptioned local reels (`4 PM News`, `11 PM News`, syndicated quiz-show breaks, and daytime talk-show breaks), ticking off individual 15s / 30s / 60s local spot splices to the second.
  - **Across 3 primetime/late-news sessions (`20:14–23:14`, `42` total bursts):** `0` hits inside `XDS == TV-14` drama acts (`> 5s` from `XDS` edges), `1` hit at the exact hour-boundary episode cut, and all other `TV-14`-adjacent bursts strictly on local avail splices (with 1 mid-news burst after `23:00` in the tail of the `22:14` session).
  - Fired `0` times during national ABC network pods (confirming it originates in the local affiliate's video-bus splice / caption inserter).
- **Explicit non-universality proof:** **`0` occurrences** on the live tested ION national multiplex (`0` multi-service `CLW(0xFF)`, `0` `0x1C` CC2 frames). Candidate for per-station auto-discovery across CBS/NBC/FOX, never a universal rule.

### INV-306: Back-to-Back Same-Rating Syndicated Show Separation (Tested ABC Affiliate)

- **Observation:** When two `TV-G` `PopOn` syndicated shows air back-to-back, three non-visual cues separate them cleanly: (1) closing caption credit (`"Captioned by ..."`), (2) a `~4.3s` `XDS` drop (`TV-G → None → TV-G`) across the syndication handoff bumper, and (3) an instantaneous caption-geometry jump from lower rows (`13–15`, `708 v=65..73`) to top rows (`1–2`, `708 v=0`) within `0.2s`.

### INV-307: Constant AC-3 & `DTG1` AFD on Tested ABC Primary Feed

- **Observation:** Across 19 continuous hours of live sports, syndicated shows, local news, primetime drama, and commercials on the tested ABC affiliate 720p59.94 feed, `AC-3` stayed locked (`5.1` 384 kbps `dialnorm=-24` primary; `2.0` 192 kbps `-24` secondary) and `DTG1` AFD stayed locked at `10` (`0` transitions). Already known not to generalize to every subchannel (an SD subchannel on the tested CBS multiplex toggled `AFD 8 ↔ 0` within 20s).

---

## 4. Falsified Hypotheses (Archived)

Keeping disproven claims here prevents future work from re-introducing traps that already looked convincing on partial data.

| ID | Date Falsified | Disproven Claim | Counterexample & Root Cause |
|---|---|---|---|
| **FALSIFIED-001** | 2026-12-29 | "`XDS 0x01:0x05` break exit lags visual return by ~15–20s." | Exact `PTS` audit (`PER 0002`) showed `+0.8–1.4s` on standard breaks; the ~19s case was actually **`-18.8s` early** because `XDS` flipped at the start of an uncaptioned 19s syndicated return bumper (`+0.7s` to first spoken line). Original error came from 3s byte-offset polling. |
| **FALSIFIED-002** | 2026-12-30 | "Bare `EIA-608 PaintOn` (`0x14 0x29`) implies a commercial." | An SD classic-TV subchannel on the tested CBS multiplex ran continuous `PaintOn` across a Western TV show (`6` cues in `15.5s`, `0 PopOn`); paid religious programming emitted 3-cue `PaintOn` chains; scripted drama Act returns emit single-cue `PaintOn → PopOn` (`INV-301`). |
| **FALSIFIED-003** | 2026-12-30 | "`ENM → RCL → EDM → PaintOn` (`14 2E → 14 20 → 14 2C → 14 29`) in a single burst is a commercial `.SCC` preamble." | Audited across all `162` tested ABC affiliate hits: appeared on only `17 / 162` (`10.5%`), and `0 / 5` on the tested ION multiplex (`prev=[]`). `PTS` inspection proved it was a **GOP-flush `observed_at_utc_ms` quantization artifact** merging the affiliate's local splice-flush (`142c/1c2c/142e/1c2e[/1420]`) with the commercial's `EDM → PaintOn` arriving `300–634 ms` later. |
| **FALSIFIED-004** | 2026-12-29 | "Bare `PMT` version increments mark program transitions." | Observed mid-show `PMT` version roll (`v=31 → v=0`, unchanged `TV-G` advisory) 5 minutes into a syndicated program (`PER 0002`). |
| **FALSIFIED-005** | 2026-12-29 | "`AC-3 acmod`/`dialnorm` or `DTG1` AFD universally shift at commercial breaks." | Zero transitions across 19 continuous hours on the tested ABC affiliate (`INV-307`). |
| **FALSIFIED-006** | 2026-12-30 | "`CEA-708` `DLW` / `DF(vis=1)` act as an independent signal from `EIA-608` on all stations." | Frame-by-frame audit on the tested ABC affiliate proved `CEA-708` is a 1-frame-delayed (`+16.7ms`) real-time 608→708 up-converter (`col_count == 32`, 2 chars/packet). `DLW` mirrors `608 EDM/RCL/RDC`; `DF(vis=1)` mirrors `608 PaintOn`. |

---

## 5. Active Falsification Queue (Multi-Tower Verification Plan)

Before promoting any Tier 3 invariant to Tier 2 (or opening a Stage 1 `broadcast-truth-signals` RFC), run the following measurements across 1-hour clean captures of **ION, CBS, NBC, and FOX** *(requires `aircheck-wire` with `MAX_GOP_PICTURES = 256`, `temporal_reference` wraparound handling, CC1/CC2 separation + null-reset `last_ctrl`, and `708 Reset 0x8F` decoding — landed in `aircheck-wire` on 2026-12-30 — plus clean RF with zero `gop_buffer_overflow`)*:

1. **Spot-level `PaintOn → PopOn` recall & `PopOn`-only ad rate:** Audit 2–3 full pods per network, counting (a) `PaintOn → PopOn` spots, (b) `PopOn`-only captioned spots, (c) uncaptioned spots/promos, and (d) continuous-`PaintOn` programs; re-measure `PaintOn → PopOn` reversion deltas on exact `pts_90khz`.
2. **Drama Act-return / cold-open `PaintOn → PopOn` disambiguation:** Measure non-commercial `PaintOn → PopOn` frequency and delta from preceding ad spots; test whether casing shifts (Mixed-Case vs. ALL-CAPS), `PAC` row / `708` anchor jumps, or `708` window styles cleanly separate Act returns from commercials.
3. **National-pod vs. local-avail `XDS` architecture:** Determine per network whether `XDS 0x01:0x05` stays rated across national pods (as on ABC) or drops to `None`, and whether NBC's live `XDS 0x01:0x03 ProgramName` clears during commercial breaks.
4. **Local playout splice-clear fingerprints:** Check CBS, NBC, and FOX for affiliate-style (`INV-305`) multi-service `708 CLW(0xFF)`, `DLW(0xFF)`, `Reset (0x8F)`, or `0x1C` CC2 sweeps on uncaptioned local breaks, plus full-hour `AC-3` and `DTG1` AFD stability.
5. **Native `CEA-708` vs. 608→708 up-conversion:** Check `col_count` (`32` vs. `42`) and packetization cadence per network to learn which networks carry native 708 geometry.
6. **Live `RollUp` show breaks across networks:** Compare `RollUp → PopOn` vs. `PaintOn → PopOn` recall and entry latency on CBS, NBC, and FOX daytime news/talk/live sports.
