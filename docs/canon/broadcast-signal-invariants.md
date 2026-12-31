# North American ATSC 1.0 Broadcast Signal Invariants

Living, present-tense specification of non-visual broadcast signal invariants observed on unencrypted North American ATSC 1.0 (8VSB) terrestrial television.

Unlike static protocol manuals, real broadcast plants mix mandatory standards, industry QC conventions, and station-specific master-control quirks. Every claim in this document is therefore pinned to an **epistemic tier**, a **mechanism**, **exact denominators and evidence scope**, and **explicit boundary conditions**. To add, revise, promote, or falsify entries, follow the [Invariant Authoring & Colleague-Validation Guide](invariant-authoring-guide.md).

---

## Epistemic Tiers

| Tier | Label | Promotion Requirement | How Downstream Code May Rely on It |
|---|---|---|---|
| **Tier 1** | **Standard / Physical / Regulatory** | Forced by wire encoding math, ATSC/CEA specification, or FCC rule (`47 CFR`). | Safe as a hard baseline assumption across North American ATSC 1.0. |
| **Tier 2** | **Industry Convention (Multi-Network)** | Verified across `>= 2` independent broadcasters/networks with clean RF, verified parser (zero buffer overflows), and audited precision + recall. | Safe as a general heuristic *only* within its documented boundary conditions and failure modes. |
| **Tier 3** | **Station-Specific / Single-Tower Empirical** | Verified thoroughly on 1 RF multiplex (or short/unclean/small-sample snapshots across towers) without clean longitudinal multi-network replication. | Use only behind per-station profiles, auto-discovery, or provisional testing; **never** assume network-wide generality. |
| **Falsified** | **Disproven Hypothesis (Archived)** | Contradicted by empirical corpus data or parser/clock audit. | Kept permanently so future design work does not re-introduce the same misconception. |

---

## 1. Tier 1 — Physical, Wire & Regulatory Invariants

### INV-101: EIA-608 2-Byte/Frame Bandwidth Floor Forces Pre-Roll Before Pop-On

- **Scope:** All North American EIA-608 Field 1 (`CC1`, `cc_type == 0`) captions.
- **Physical wire mechanism:** EIA-608 Field 1 carries at most **2 ASCII bytes per `29.97 Hz` frame** (`~60 chars/sec`). `Pop-On` (`0x14 0x20` RCL → off-screen load → `0x14 0x2F` EOC) physically requires **`N/2 + control_pairs` frames** of silent pre-roll before `EOC` can display a cue (e.g., `~10` frames for a short 4-char cue, up to `~40–47` frames / `~1.3–1.6s` for a full 64-char two-line caption).
- **Industry QC codification:** Commercial QC hubs (Extreme Reach, Comcast AdDelivery, Yangaroo, CaptionMaker/MacCaption workflows) turn this physical floor into a standard rule of thumb: forbid `Pop-On` before `>= 1.0s` (`~20–30` frames) and prefer **`Paint-On` (`0x14 0x29`, RDC)** at frame `>= 5` for Cue #1 when dialogue starts immediately at `00:00:00;00`, switching to `Pop-On` (`0x14 0x20`) once `>= 1.0s` has elapsed.
- **Why this matters:** The underlying cause is **zero pre-roll**, not "commercial-ness." Any non-commercial segment whose speech begins `< 1.0s` after a splice (such as tight scripted drama Act returns, show-return bumpers, or rapid mid-scene dialogue) hits the exact same constraint (see `INV-202`).

### INV-102: FCC V-Chip Mandate vs. Exemption Split (`PMT 0x87` vs. `XDS 0x01:0x05`)

- **Scope:** North American ATSC 1.0 broadcasts subject to FCC V-Chip rules (`47 CFR § 15.120` / TV Parental Guidelines).
- **Mechanism:** Syndicated entertainment and scripted network programming carry upstream `XDS Class 0x01 Type 0x05` content-advisory packets in EIA-608 Field 2 (`cc_type == 1`), whereas **live sports, local news, and commercials are legally exempt**. Local station playout automation generates `PMT` descriptor `0x87` from the planned schedule grid, so `PMT 0x87` can flip on wall-clock schedule during live sports overruns or lag an early show start, whereas upstream `XDS 0x01:0x05` rides in the actual video program feed.
- **Boundary condition:** Carrying `XDS` at all is broadcaster-dependent (`INV-201`): some national multiplexes (e.g., tested ION mux) emit `0` finalized `XDS` packets even during `PMT 0x87 = TV-14` scripted drama.

### INV-103: FCC Commercial Captioning Exemption (`47 CFR § 79.1`) Creates a Structural Blind Spot on Local Avails

- **Scope:** All North American commercial breaks.
- **Mechanism:** Under `47 CFR § 79.1`, advertisements of 5 minutes or less are **legally exempt** from closed captioning. National brands caption commercials voluntarily through centralized ad-delivery hubs; local affiliate commercial avails and station promos are overwhelmingly **uncaptioned (`0` caption bytes)**.
- **Consequence:** No purely caption-based signal (whether `PaintOn`, `RollUp → PopOn`, or caption text) can achieve high recall on uncaptioned local commercial reels. Complete break detection on local avails requires combining captions with non-caption wire signals (`XDS 0x01:0x05 → None`, station-specific splice-flushes like `INV-305`, station-specific `DTG1` AFD gaps like `INV-308`, or audio/video fallbacks).

### INV-104: Three Distinct Clocks Exist on the Wire (`NTP`, `PSIP STT`, `PTS`)

- **Scope:** All ATSC 1.0 captures.
- **Mechanism:**
  1. `observed_at_utc_ms` (host NTP clock) is subject to network/OS jitter and picture-reorder buffering (`~0.5–1.5s` in GOP-buffered archives; `~33–100 ms` under anchor-interval reordering).
  2. `PSIP STT` (`PID 0x1FFB`, `table_id 0xCD`) reflects the broadcaster's PSIP generator clock and can lag NTP UTC by tens of seconds on misconfigured affiliates (`+0.4s` to `+26.5s` observed across 5 local multiplexes on 2026-12-29).
  3. MPEG-2 `pts_90khz` provides exact `11.1 µs` relative media timing across video, audio, and `GA94` captions within one program stream (requires signed 33-bit modulo arithmetic).
- **Rule:** Never infer sub-second causal ordering between video-bound events from `observed_at_utc_ms`, and never equate `PSIP STT` with wall-clock UTC without measuring per-tower skew.

---

## 2. Tier 2 — Industry Playout & Delivery Invariants (Multi-Network Replicated)

### INV-201: Broadcast Signal Matrices Are Broadcaster-Specific (and PSIP Guide PIDs Must Be Discovered via `MGT`)

- **Verified evidence (5-tower local RF multiplex survey, 30 virtual channels, plus clean `< 0.1% TE` Wave-2 primetime 1h captures on FOX/CBS/NBC and `12.3h` / `14` `f0265a1` continuous ABC sessions; see [PER 0002](../per/0002-empirical-wire-findings.md), [PER 0003](../per/0003-five-tower-multi-network-audit.md), & [PER 0004](../per/0004-primetime-xds-and-afd-audit.md)):**
  - **All 5 / 5 tested multiplexes** transmit real `PSIP ETT` extended episode descriptions—**but guide PID numbering and carousel cadence are station-specific** (e.g., `0x1D00–0x1E80` on ABC/NBC/FOX/ION vs. `0x1388–0x138F` `EIT` and `0x13EC–0x13F3` `ETT` with slow/bursty `>11–18s` `ETT` intervals on CBS; see `FALSIFIED-007`).
  - **FOX affiliate + partner (VHF-Hi, 6 subchannels):** `PMT 0x87` present (absent on unrated news), `ETT` present, `XDS 0x01:0x05` present (stays rated across national pods, flips explicitly to `None` on local avails; `INV-204`/`INV-303`) plus live **`XDS 0x01:0x03 ProgramName`** emitting both show titles and local playout-server traffic clip titles during local avails, primary HD **`DTG1` AFD = `0`** verified under Wave 2 (`16.75M` spotless packets), secondary `AC-3` (`PMT lang="spa"`) carries `bsmod=2 (VI)` Audio Description, `STT` skew `+0.6s`.
  - **ION national mux (UHF, 8 subchannels):** `PMT 0x87` present (`TV-14` during drama), `ETT` present, **`0` finalized `XDS` packets** across all 8 subchannels in 20s unfiltered survey and across 1h primary HD rated drama, secondary `AC-3` `bsmod=0 (CM)`, `STT` skew `+0.4s`, long `>64`-picture GOPs.
  - **ABC affiliate + partner (UHF, 4 subchannels):** `PMT 0x87` present, `ETT` present, `XDS 0x01:0x05` present (stays rated across national pods, flips explicitly to `None` on local avails; `0` `XdsSilence` over `12.3h` / `14` `f0265a1` continuous sessions [`4` rated hours + `8.3h` continuous `None`]), **`STT` skew `+26.5s` slow**, `DTG1` AFD locked at `10` on primary HD feed, secondary `AC-3` `bsmod=0 (CM)`.
  - **CBS affiliate + partner (UHF, 6 subchannels):** **`PMT 0x87` absent on all 6** and **`0` valid `XDS 0x01:0x05` on primary HD even during clean `0.0760% TE` rated primetime comedy** (only `0x05:0x01 = "CBS"` network name + empty `0x05:0x02`; `TV-14` observed only on an SD subchannel in `PER 0002`), `EIT`/`ETT` present on `MGT`-declared `0x1388–0x13F3` (`96 EIT / 323 ETT` in 1h via `--filter auto`), secondary `AC-3` (`PMT lang="spa"`) carries `bsmod=2 (VI)` Audio Description, `STT` skew `+1.8–2.7s`, `DTG1` AFD locked at `8` on primary HD (toggles `8 ↔ 0` on an SD subchannel), continuous-`PaintOn` classic TV on an SD subchannel.
  - **NBC affiliate + partner (UHF, 6 subchannels):** `PMT 0x87` present, `ETT` present (cross-boundary `etm_id` sharing across adjacent `ETT-k` PIDs, deduplicated cleanly by `(pid, etm_id)`), `XDS 0x01:0x05` + live `XDS 0x01:0x03 ProgramName` (**never emits `None`; instead stops transmitting at national pod entry**, `INV-309`), `CEA-708 Service 2` & `Service 3` carry real Spanish show captions pausing cleanly during breaks (`INV-309`), active `DTG1` AFD (`8 ↔ 0`) on local playout inserts (`INV-308`), secondary `AC-3` `bsmod=0 (CM)`, `STT` skew `+3.1–3.3s`, long `>64`-picture GOPs.
- **Consequence:** Any collector or classifier built on `aircheck` must discover guide PIDs dynamically from `MGT`, allow `>= 30s` before treating `ETT` as absent, inspect `AC-3 bsmod` rather than trusting `PMT` language tags alone, and represent per-station signal capabilities explicitly.

### INV-202: Single-Cue `PaintOn → PopOn` Hybrid Pulse Marks Zero-Preroll Segment Starts Across Networks (High Commercial Density, Not Commercial-Exclusive)

- **Signal definition:** An EIA-608 Field 1 `CC1` (`0x14 0x29`) `PaintOn` command followed rapidly (clean commercial ceiling `0.17s–3.27s`, nominal guard `<= 5.5s` on exact MPEG-2 `pts_90khz`) by `PopOn` (`0x14 0x20`), transitioning into sustained `PopOn` captioning. **Bare `PaintOn` (without rapid reversion to `PopOn`) is excluded**—classic-TV diginets run continuous `PaintOn` (`FALSIFIED-002`), scripted dramas emit Act-end `PaintOn` cues that stay un-reverted for `6.6–142.7s` across a break, and NBCUniversal dramas emit a 5-frame (`133.5 ms`) `PaintOn(".") → EDM` Act-return wake pulse that can sit `17.18s` ahead of `PopOn` during a music-only opening.
- **Mechanism:** Direct consequence of `INV-101` combined with North American commercial QC delivery rules (Extreme Reach, Comcast AdDelivery, Yangaroo, CaptionMaker/MacCaption), which mandate Cue #1 `Paint-On` when dialogue begins inside the first second of a 15s/30s/60s spot.
- **Verified multi-network evidence (clean `< 0.15% TE` replication across ALL 5 tested broadcasters — ABC, ION, FOX, CBS, NBC — all `0` `gop_buffer_overflow`, exact `pts_90khz` deltas; [PER 0003](../per/0003-five-tower-multi-network-audit.md) & [PER 0004](../per/0004-primetime-xds-and-afd-audit.md)):**
  - **ABC affiliate (clean `0.1159% TE`, 1h + 19h prior corpus):** `15 / 15` (`100%`) reverted `<= 5.5s`, all commercials (`14.6–60.0s` multiples); clean `14 / 14` reverted in **`0.17s–2.00s`** (med `1.00s`), while `1` RF-hit outlier at `4.07s` coincided with `153` video-PID `TE` packets at `+0.93s`. Consistent with `158 / 162` (`97.5%`) in the 19h corpus.
  - **ION national mux (clean `0.1392% TE`, 1h scripted drama, full `27/27` audit):** `22 / 27` reverted `<= 5.5s` (`0.30s–1.94s`, med `0.83s`) — **`17 / 22` (`77.3%`)** national commercials, **`4 / 22` (`18.2%`)** drama Act returns/cold opens, and **`1 / 22` (`4.5%`)** rapid mid-scene dialogue. All **`5 / 5` non-reverting hits** (`6.61s–142.71s`) had **`0 TE` / `0 CG`** and were **drama Act-end final cues immediately before commercial cuts**.
  - **FOX affiliate (spotless `0.0000% TE`, 1h primetime reality + 53m evening news):** Primetime `20 / 20` (`100%`) commercials (`0` Act-return FPs, hitting `5 / 5` breaks), all `0 TE / 0 CG`, **`0.50s–2.57s`** (med `1.53s`), plus `2 / 2` evening-news spots (`1.33s`, `2.17s`).
  - **CBS affiliate (clean `0.0760% TE`, 1h primetime comedy + 53m afternoon news):** Primetime `21 / 21` (`100%`) commercials (`0` Act-return FPs, hitting `6 / 6` breaks): `17 / 17` clean `0-TE` hits reverted in **`0.23s–2.37s`** (med `0.77s`), `20 / 21` reverted `<= 2.37s`, and the sole `> 5.5s` outlier (`6.17s`) coincided with **`1,344` video-PID `TE` / `271` `CG`** corrupting caption text. Plus `1 / 1` clean afternoon-news spot (`0.73s`) and noisy daytime drama supporting run (`28 / 30 <= 5.5s`).
  - **NBC affiliate (clean `0.0965% TE`, 1h primetime drama + 2h daytime/evening news):** Primetime **`22 / 22` commercials** (`18 / 18` clean `0-TE` hits **`0.40s–3.27s`**, med `0.80s`, hitting `4 / 4` breaks; clean ceiling `3.27s` verified frame-by-frame on a single two-line Cue #1 commercial with `0 TE / 0 CG`) **plus `8` Act-return `PaintOn`s on `4 / 4` Acts** (`4` 5-frame `"."` sync dots + `4` Act-head Cue #1s at `1.33s–2.54s`; see boundary #1 below). Plus `5` news commercials (`0.73s–1.70s`) and `1` show-return bumper (`0.67s`/`0.87s`).
- **Mandatory boundary conditions & failure modes:**
  1. **Drama Act-Return & Show-Return Bumper False-Positive Trap (Observed on ABC, CBS, ION, and NBC):** Scripted dramas returning from break (`0.80–2.54s`) and network show-return bumpers (`"WE NOW RETURN TO..."` on NBC, `0.67s`/`0.87s`) emit the **identical `PaintOn → PopOn` pulse**, including on exact `30s ± 1.5s` commercial spacing (`+29.2s` and `+30.3s` after the final ad on ION). On `4 / 4` Acts of 1 tested NBC primetime drama (`PER 0004`, single-drama scope pending cross-show replication), Act returns additionally opened with a byte-identical **5-frame (`133.5 ms`) `PaintOn → PAC(row 15, indent 12) → TO3 → "." → EDM`** wake pulse (also mirrored into `CEA-708 Service 2`) followed `1.4–2.0s` (or `14.65s` on a music-only opening, giving `17.18s` to `PopOn`) later by Cue #1 `PaintOn`. **Never use `last_PaintOn + 30s` to close a break** without show-level disambiguation; note also that text casing is **not 100% deterministic** (`1 / 17` ION commercials was ALL-CAPS inside a Mixed-Case pod).
  2. **Uncaptioned Local Avail Blind Spot:** ~`0%` recall on uncaptioned local affiliate reels (`INV-103`).
  3. **`PopOn`-Only & `RollUp` Commercials:** Commercials whose speech starts `>= 1.0s` after splice validly use `PopOn` from Cue #1 (`INV-304`; e.g., opening Break #4 on FOX primetime `+30.2s` ahead of the first `PaintOn`), and national direct-response ads using **`RollUp(2)`** have now been observed on **all 4 major networks** (ABC, CBS, NBC, FOX).
  4. **Drama Mid-Scene & Act-End `PaintOn`:** Rapid mid-scene dialogue can trigger an isolated `PaintOn → PopOn` (`1 / 22` on ION), while clean Act-end `PaintOn` cues without reversion (`> 6s`) mark break *entry* rather than spot start (`5 / 27` on ION).
  5. **Paid Programming / Infomercial Intros & RF Dropouts:** Overnight infomercials can emit isolated `PaintOn → PopOn` pulses or multi-cue `PaintOn` chains, and RF `TE` bursts right after `PaintOn` can delay observed reversion beyond `3.27s` by dropping the first `PopOn` command (observed at `4.07s` on ABC with `153 TE` and `6.17s` on CBS with `1,344 TE`).

### INV-203: Primary HD Feeds Commonly Use 32-Column Real-Time `608→708` Up-Conversion and Constant `AC-3`

- **Verified multi-network evidence (all 5 tested broadcasters, `15` reconciled sessions totaling `176,326,669` packets — `13` live RF sessions [`162,473,899` pkts] + `2` offline ABC recordings [`13,852,770` pkts]; [PER 0003](../per/0003-five-tower-multi-network-audit.md) & [PER 0004](../per/0004-primetime-xds-and-afd-audit.md)):**
  - **`CEA-708 DefineWindow col_count == 32`:** **`24,970 / 24,970` (`100.0%`)** across ABC (`4,369`: `2,351` live + `2,018` offline), CBS (`5,158`), NBC (`8,097`), FOX (`4,088`), and ION (`3,258`), and `100%` across all 30 subchannels in `PER 0002`. Frame-by-frame `PTS` checks confirm `CEA-708` mirrors `EIA-608`'s 2-char/frame cadence rather than carrying an independent 42-column native caption track (`FALSIFIED-006`), with plant-specific `±1`-frame pipeline offsets (`+16.7ms` 720p ABC/FOX, `+33.4ms` 1080i CBS, `0.0ms` ION, `-33.4ms` 708-ahead on 1080i NBC).
  - **`CEA-708 Reset (0x8F)`:** **`0`** across all 5 tested networks (`0` transitions).
  - **`AC-3` structural audio headers (`acmod`, bitrate, `dialnorm`, `bsmod`):** **`0`** transitions after initial stream lock across all 5 primary HD feeds (4 major affiliates locked at `5.1` 384 kbps `dialnorm=-24` primary + `2.0` 192 kbps `-24` secondary; ION locked at `2.0` 192 kbps `-24` on both). All 5 label the secondary stream `PMT language = "spa"`, while **FOX and CBS** carry `AC-3 bsmod = 2 (VI)` Audio Description on that stream and **ABC (`12.3h` / `14` `f0265a1` sessions + offline checked), NBC, and ION** carry `bsmod = 0 (CM)`.
- **Boundary condition:** Cannot be assumed universal across every North American market (some stations and live sports broadcasts carry native 42-column `CEA-708` or toggle `AC-3` `5.1 ↔ 2.0` / `bsmod` per program), so downstream parsers must still inspect `col_count` and `AC-3` headers dynamically rather than discarding them.

### INV-204: Three Distinct Primetime `XDS` Architectures Across Broadcasters (Explicit-`None`, V-Chip Silence, and Absent)

- **Scope:** Rated North American ATSC 1.0 primetime and syndicated programming across independent networks (**verified across all `5 / 5` tested broadcasters under clean `< 0.15% TE` captures**: ABC, FOX, NBC, CBS, ION; [PER 0003](../per/0003-five-tower-multi-network-audit.md) & [PER 0004](../per/0004-primetime-xds-and-afd-audit.md)).
- **Mechanism:** Although `47 CFR § 15.120` mandates V-Chip support (`INV-102`), real broadcast plants implement upstream `XDS 0x01:0x05` around commercial breaks in **three mutually incompatible ways**:
  1. **Archetype A — Explicit `None` on local avails with national-pod retention (`ABC`, `FOX`):** Upstream `XDS 0x01:0x05` stays rated across national network/barter pods and flips explicitly to `None` when local master-control cuts in for a local affiliate avail (`0` `XdsSilence` over `12.3h` / `14` `f0265a1` ABC sessions and `1h` FOX; see `INV-303` below for break-level precision/recall and FOX network-only break limits).
  2. **Archetype B — V-Chip silence at national pod entry (`NBC`):** Never emits `XDS 0x01:0x05 = None`; instead stops transmitting `0x01:0x05` within `~1.1–4.0s` of national pod entry and resumes on Act return (`5 / 5` `XdsSilence` precision & recall on `1h` primetime drama → late news; see `INV-309`).
  3. **Archetype C — Complete absence on primary HD (`CBS`, `ION`):** Emits **`0` valid `XDS 0x01:0x05` packets** even during clean rated primetime (`0.0760% TE` CBS comedy, `0.1392% TE` ION drama), leaving rating-based segmentation at `0%` applicability on those feeds.
- **Consequence:** Downstream classifiers must auto-discover each station's `XDS` archetype (Explicit-`None` vs. Silence-Liveness vs. Absent) rather than assuming `XDS → None` works across networks or treating `0` `XDS = None` events as proof of continuous show content.

---

## 3. Tier 3 — Station-Specific & Single-Tower Empirical Findings

### INV-302: Sub-Second `XDS 0x01:0x05` Precision on Syndicated Program Breaks (Tested ABC Affiliate)

- **Evidence:** Across 3 archived syndicated recordings (~5.75 GB) and an additional live evening airing compared against video-based Comskip cuts using exact `PTS` timestamps:
  - Break entry (`TV-G → None`) matched visual cuts within **`+0.1s` to `+0.3s`**.
  - Break exit (`None → TV-G`) matched visual cuts within **`+0.8s` to `+1.4s`** (except where the syndicator aired an uncaptioned ~19s return bumper, in which case `XDS` flipped `TV-G` accurately at bumper start `-18.8s` early while the first spoken line arrived `+0.7s` after the visual cut).
  - Live sports overrun handoff (`None → TV-G`) matched visual cut within **`+0.3s`**, while `PMT 0x87` flipped on wall-clock schedule (or up to `+85s` late when an episode started `72s` early).
- **Required guards & corroborated micro-blinks ([PER 0004](../per/0004-primetime-xds-and-afd-audit.md)):** Do not open a break on an isolated `< 1s` `XDS → None → TV-G` micro-blink alone (`2–3s` debounce against standalone noise), **but preserve `< 1s` blinks (`0.10s` and `0.67s` observed, `0` other valid `< 1s` blinks in either recording) as exact splice anchors** when corroborated by an adjacent `CLW(0xFF) s1..s6` splice-flush (`-0.30s` to `-0.35s`) and a following `PaintOn` national barter pod (`+10s`) or follow-up `XDS → None` local avail (`+5s` bumper card). Distinguish uncaptioned mid-break `TV-G` promotional islands (`~19s` with `0` captions) from real show segments (captions resume within `0.1–2.0s`).

### INV-303 *(Tier-2 Candidate)*: Complementary Two-Half Ad Architecture on Explicit-`None` Broadcasters (ABC & FOX)

- **Scope:** Rated primetime and syndicated programming on Archetype-A (Explicit-`None`) `XDS` broadcasters (`INV-204`). Held at `Tier-2 Candidate` (matching `INV-304`'s replication bar) pending a second FOX genre/hour supplying `>= 5` local avails.
- **Mechanism:** Network and syndication feeds embed `XDS 0x01:0x05` upstream across both program acts and **national network / barter commercial pods**. Only when local affiliate master-control switches away from the upstream feed to insert a **local affiliate commercial avail** (or station production card) does the local plant assert `XDS 0x01:0x05 = None` (and on FOX, replace `XDS 0x01:0x03 ProgramName` with the local playout server's traffic clip title).
- **Evidence ([PER 0003](../per/0003-five-tower-multi-network-audit.md) & [PER 0004](../per/0004-primetime-xds-and-afd-audit.md)):**
  - **ABC affiliate (`19h` continuous + `12.3h` / `14` `f0265a1` sessions):** Excluding 2 full local newscasts leaves **31 actual `XDS == None` commercial breaks**; expanding the lookback window to `180s` linked **5 / 5 primetime and 4 / 5 late-night (`9 / 10` total) `TV-14` local avails** directly to a preceding national `PaintOn` pod (`68 / 72` `XDS != None` `PaintOn` hits over 19h were national/barter commercials; `0` `XdsSilence` over `12.3h`).
  - **FOX affiliate (spotless `0.0000% TE`, 1h primetime `TV-14` reality competition):** `XDS → None` caught **`3 / 5` (`60.0%`)** commercial breaks (**`3 / 3` = `100%`** local avails, **`0 / 2`** network-only breaks) + `1` non-break `6.8s` episode-handoff production card (**`3 / 4` = `75.0%`** commercial-break precision, **`4 / 4`** local-insert precision, `0` mid-act FPs). On all `3 / 3` local avails (`#2`, `#4`, `#5`), `XDS → None` followed local spot #1's `PaintOn` by `+1.79–2.02s`, with `0x01:0x03 ProgramName` printing literal local playout traffic clip titles (`'T-MOBILE ...'`, `'BAYWATCH/ ...'`, `'Progressive ...'`).
- **Mandatory boundary conditions:**
  1. **Network-only primetime breaks (`2 / 5` breaks on FOX):** Breaks `#1` and `#3` had no local affiliate avail, so `XDS` stayed `TV-14` across the entire break (including `63.3s–78.8s` uncaptioned network promo tails).
  2. **Production-card restoration lag into next episode:** On FOX's `6.8s` episode-handoff production card (`3178.10s → 3184.88s`), Episode 2 recap captions began at `3180.02s` while `XDS → TV-14` did not restore until **`+4.86s` later** (`3184.88s`). Cutting blindly on `XDS → TV-14` clips the opening ~5s of the following episode.
  3. **Explicitly non-universal across networks:** Applies only to Archetype-A broadcasters (`INV-204`); NBC uses V-Chip silence at national pod entry (`INV-309`), while CBS and ION emit `0` `XDS 0x01:0x05` on primary HD.

### INV-304 *(Tier-2 Candidate)*: Live `RollUp → (PopOn | PaintOn)` Outperforms `PaintOn` Alone on Captioned News Breaks

- **Signal definition:** Transitioning out of live `EIA-608 RollUp(2/3/4)` captioning into either `PopOn` (`0x14 0x20`) or `PaintOn` (`0x14 0x29`).
- **Evidence (`PER 0003` 4-network break audit + ABC morning news; held at Tier-2 Candidate pending `>= 5` caught breaks each on CBS and FOX):**
  - Across **4 live-news affiliates** (`31` total breaks audited in `PER 0003`: **ABC** `5/5` mid-hour — plus `10/10` morning in prior capture — **NBC** `7/15` across 2h, **FOX** `2/5` spotless, **CBS** `1/6` clean): caught **`15 / 31` (`48.4%`)** of all breaks overall (**`10 / 26` = `38.5%`** on local news; the other `16` were 100%-uncaptioned local breaks).
  - On the `15` caught breaks (emitting `20` sub-blocks because `RollUp(2)` ads split `3` ABC pods into `8` sub-blocks), `RollUp → (PopOn | PaintOn)` fired at `t = 0.0s` of the **first `PopOn`/`PaintOn`-captioned spot**, whereas `PaintOn` alone missed `4` breaks completely (`PopOn`-only) and lagged `13.8s–15.3s` late on `3` more.
- **Mandatory boundary conditions:**
  1. **Uncaptioned local avail blind spot & entry lag (`INV-103`):** Missed `16 / 31` (`51.6%`) uncaptioned local breaks entirely, and lagged **`21.3s–120.5s` after true break entry on `7 / 15` caught breaks** where an uncaptioned local avail opened the break before the first captioned spot.
  2. **Program-genre transition false positive:** Observed on `NBC` daytime (`t=2853.7s`), where live `RollUp(3)` news ended and transitioned directly into a `PopOn`-captioned rated `TV-G` syndicated program. Sustained `PopOn` past `~3–5` minutes (or `XDS`/title change) indicates a genre shift, not a commercial break.
  3. **`RollUp`-captioned commercials mid-pod:** Observed across **all 4 major networks** (`>= 7` times during ABC evening news, `1` time on NBC evening news, `1` time on FOX primetime, and `2` times on CBS primetime — including the identical national life-insurance campaign on FOX and CBS). Brief `8–25s` returns to `RollUp` inside an active break cannot immediately close the break without sustained-duration or anchor confirmation.

### INV-305: Master-Control Multi-Service `CEA-708 CLW(0xFF)` Local Splice-Flush (Tested ABC Affiliate — Confirmed Station-Specific Across 5 Towers)

- **Signal definition:** Synchronized `CEA-708 ClearWindows(0xFF)` broadcast across **all six services `s1..s6`** paired with `EIA-608` CC1+CC2 clears (`14 2C / 1C 2C / 14 2E / 1C 2E`).
- **Evidence (19h tested ABC affiliate corpus + clean evening verification):**
  - **`31 / 31` (`100.0%`) recall** on **every** `XDS == None` commercial break—including 100%-uncaptioned local reels (`4 PM News`, `11 PM News`, syndicated quiz-show breaks, and daytime talk-show breaks), ticking off individual 15s / 30s / 60s local spot splices (`s1_deltas = 15.0s, 15.0s, 59.9s`).
  - **Across 3 primetime/late-news sessions (`42` bursts):** `0` hits inside `XDS == TV-14` drama acts (`> 5s` from `XDS` edges), `1` hit at the exact hour-boundary episode cut, and all other `TV-14`-adjacent bursts strictly on local avail splices.
  - Fired `0` times during national ABC network pods (confirming local master-control origin).
- **Explicit 5-tower non-universality proof ([PER 0003](../per/0003-five-tower-multi-network-audit.md)):**
  - **CBS:** `s2` only (`72–163`/hr) on a strict `15.9s / 31.9s` periodic idle keepalive (with `s3..s6` `DLW`) — **not** a splice flush.
  - **FOX:** `s1` only (`23`/hr) on a `16.0s / 31.9s` idle-break clear (with `s2..s6` `DLW`).
  - **NBC:** `0` `CLW(0xFF)` (emits `DLW(0xFF)` on `s1`/`s3` instead).
  - **ION:** `0` `CLW(0xFF)`, `0` `DLW(0xFF)`.
  - Candidate strictly for per-station capability auto-discovery, never a universal rule.

### INV-306: Back-to-Back Same-Rating Syndicated Show Separation (Tested ABC Affiliate)

- **Observation:** When two `TV-G` `PopOn` syndicated shows air back-to-back, three non-visual cues separate them cleanly: (1) closing caption credit (`"Captioned by ..."`), (2) a `~4.3s` `XDS` drop (`TV-G → None → TV-G`) across the syndication handoff bumper, and (3) an instantaneous caption-geometry jump from lower rows (`13–15`, `708 v=65..73`) to top rows (`1–2`, `708 v=0`) within `0.2s`.

### INV-308: `DTG1` AFD Drop (`8 → 0 → 8`) Marks Local Playout-Server Inserts on Tested NBC Affiliate (High Precision, Partial Recall)

- **Signal definition:** `DTG1` Active Format Description dropping from `code = 8` (full frame) to `code = 0` (undefined) for exact `14.4s–60.2s` spot intervals before returning to `code = 8`.
- **Mechanism:** Local playout-server commercial/promo inserts on this affiliate omit AFD (`code = 0`) regardless of whether the spot is captioned or uncaptioned, whereas the studio/network feed asserts `code = 8`.
- **Evidence (3 independent 1h captures on tested NBC affiliate primary HD feed — daytime news/syndication, evening news, and clean `0.0965% TE` primetime drama; [PER 0003](../per/0003-five-tower-multi-network-audit.md) & [PER 0004](../per/0004-primetime-xds-and-afd-audit.md)):**
  - **Precision (`14 / 14` in-break, `0` mid-show FPs):** Daytime `7` intervals (`14.4s–60.2s`, `6/7` uncaptioned and `1/7` captioned); Evening `5` intervals (`14.9s–30.2s`, all `5/5` uncaptioned); Primetime drama `2` intervals (`15.2s` [`15.15s`], `15.1s` [`15.08s`], both uncaptioned local inserts inside Break #3).
  - **Break-level recall (`10 / 20` = `50.0%`, partial-pod coverage):** Daytime `7 / 10` (`70.0%`), Evening `2 / 6` (`33.3%`), Primetime drama `1 / 4` (`25.0%`), and `0 / 1` during a `188.5s` uncaptioned break inside rated `TV-G` programming where AFD stayed locked at `8`. Several hit breaks had partial coverage (e.g., `14.4s` of a `127.5s` break, `30.2s` of a `288.7s` primetime break).
- **Explicit non-universality:** Locked constant on tested ABC (`10`), CBS primary (`8`), and ION primary (`8`), and **verified `0` `DTG1` under Wave 2 on spotless FOX primary HD (`16.75M` packets)**. Supplements caption and `XDS` signals on this affiliate rather than replacing them.

### INV-309: NBC Primetime `XDS` Silence at National Pod Entry & `CEA-708 Service 2/3` Spanish-Track Break Pause (Tested NBC Affiliate)

- **Signal definitions:**
  1. **`XDS 0x01:0x05` V-Chip liveness silence (`XdsSilence` / `XdsResumed`):** Absence of valid `XDS 0x01:0x05` packets for `>= 30s` following active rated transmission, without any explicit `None` packet.
  2. **`CEA-708 Service 2` & `Service 3` (`CC3` Spanish caption tracks) block/text silence:** Extended silence (`>= 60s`) across **all** `Service 2` / `Service 3` blocks (not merely `DLW(0xFF)` clears) during Spanish-captioned primetime dramas.
- **Evidence (clean `0.0965% TE` Wave-2 primetime 1h drama → late local news capture; [PER 0004](../per/0004-primetime-xds-and-afd-audit.md)):**
  - **`XdsSilence` (`5 / 5` precision & recall):** Fired on all **`4 / 4` commercial breaks** (inferred V-Chip stop **`+1.1s` to `+4.0s`** after Commercial #1 opened the national pod!) plus **`1 / 1` show-end local-news handoff** (inferred stop `+10.4s` after end-card `♪` / `+3.2s` after final `EDM`, `-57.1s` ahead of `PMT 0x87 → ABSENT`; 30s-gated alarm `-27.1s` ahead of `PMT → ABSENT` and `-9.2s` ahead of `RollUp(3)` news). Sequential re-arming of `VchipSilenceTracker` (with `0 TE / 0 CG` around Breaks 2, 3, and Show End) proves V-Chip resumed in every Act (`Acts 2–5`); `XdsResumed` (`95ee554`) pending live verification for exact break-exit latency.
  - **`CEA-708 Service 2` (`9,617` blocks, `869` `DW32`) & twin `Service 3` (`11,066` blocks, `869` `DW32`, `-33.4 ms` ahead of `s2`) Spanish tracks:** Completely silent across all **`4 / 4` commercial breaks (`290.12s–296.83s` on `s2`; `290.06s–296.76s` on `s3`)**, resuming Service-2 `DefineWindow` at **`+0.000s`** (exact same PTS frame as `608 PaintOn(".")`, with `"."` text + `DLW(0xFF)` at `+0.033s`) on every Act return (`467.434s`, `1061.394s`, `1793.392s`, `2631.362s`), and stopping cleanly at show end (`3082.4s`). Across all `9,617` Service-2 blocks, the longest mid-show gap was only **`31.60s`** (`38.44s` across non-whitespace text blocks; `31.56s` on `s3`) — whereas measuring `DLW(0xFF) s2` gaps alone produced false `84.4s` mid-show gaps during continuous `ToggleWindows` dialogue (`689` blocks of rapid interrogation speech without full-screen clears).
- **Mandatory boundary conditions:** Single-tower, single-drama capture (`Tier 3`). Non-Spanish-captioned shows lack Service 2/3, Spanish-captioned commercials would break Service-2/3 silence, and dialogue-free scenes longer than `60s` remain possible; `XdsSilence` carries an inherent detection latency equal to its timeout window (`30s`) unless fused with immediate `PaintOn` or retrospective `last_vchip_pts_90khz`. Also note that because `WireDemuxer` deduplicates identical valid `XDS 0x01:0x03` packets, `events.jsonl.zst` proves `0x01:0x03` never cleared to `""` or changed strings, not whether identical repeats stopped alongside `0x01:0x05`.

---

## 4. Falsified Hypotheses (Archived)

Keeping disproven claims here prevents future work from re-introducing traps that already looked convincing on partial data.

| ID | Date Falsified | Disproven Claim | Counterexample & Root Cause |
|---|---|---|---|
| **FALSIFIED-001** | 2026-12-29 | "`XDS 0x01:0x05` break exit lags visual return by ~15–20s." | Exact `PTS` audit (`PER 0002`) showed `+0.8–1.4s` on standard breaks; the ~19s case was actually **`-18.8s` early** because `XDS` flipped at the start of an uncaptioned 19s syndicated return bumper (`+0.7s` to first spoken line). Original error came from 3s byte-offset polling. |
| **FALSIFIED-002** | 2026-12-30 | "Bare `EIA-608 PaintOn` (`0x14 0x29`) implies a commercial." | An SD classic-TV subchannel on the tested CBS multiplex ran continuous `PaintOn` across a Western TV show (`6` cues in `15.5s`, `0 PopOn`); paid religious programming emitted 3-cue `PaintOn` chains; scripted drama Act returns & show bumpers emit single-cue `PaintOn → PopOn`, and drama Act-ends emit clean non-reverting `PaintOn` (`INV-202`). |
| **FALSIFIED-003** | 2026-12-30 | "`ENM → RCL → EDM → PaintOn` (`14 2E → 14 20 → 14 2C → 14 29`) in a single burst is a commercial `.SCC` preamble." | Audited across all `162` tested ABC affiliate hits: appeared on only `17 / 162` (`10.5%`), and `0 / 5` on the tested ION multiplex (`prev=[]`). `PTS` inspection proved it was a **GOP-flush `observed_at_utc_ms` quantization artifact** merging the affiliate's local splice-flush (`142c/1c2c/142e/1c2e[/1420]`) with the commercial's `EDM → PaintOn` arriving `300–634 ms` later. |
| **FALSIFIED-004** | 2026-12-29 | "Bare `PMT` version increments mark program transitions." | Observed mid-show `PMT` version roll (`v=31 → v=0`, unchanged `TV-G` advisory) 5 minutes into a syndicated program (`PER 0002`). |
| **FALSIFIED-005** | 2026-12-29 | "`AC-3 acmod`/`dialnorm` or `DTG1` AFD universally shift at commercial breaks." | Zero `AC-3` shifts across all 5 tested primary HD feeds (`INV-203`); zero `DTG1` AFD shifts on 4 confirmed primary HD feeds (`ABC` locked `10`, `CBS` locked `8`, `ION` locked `8`, `FOX` verified `0` `DTG1` across `16.75M` spotless Wave-2 packets; `INV-308` is NBC-affiliate-specific). |
| **FALSIFIED-006** | 2026-12-30 | "`CEA-708` `DLW` / `DF(vis=1)` act as an independent signal from `EIA-608` on all stations." | Confirmed across all 5 tested networks (`24,970 / 24,970` `DefineWindow` commands `col_count == 32` across `15` sessions in `PER 0003` + `PER 0004`, `INV-203`): `CEA-708` on these primary HD feeds is a real-time 608→708 up-converter (`±1`-frame pipeline offset). |
| **FALSIFIED-007** | 2026-12-30 | "The tested CBS affiliate omits `PSIP ETT` extended descriptions (`0` events)." | Wire-driven `--filter auto` following `MGT` captured `32` `EIT` (`0x1388–0x138F`) and `81` real `ETT` (`0x13EC–0x13F3`) descriptions in 25s with `0` discontinuities (`PER 0003`). **Two distinct root causes** blinded earlier sessions: (1) `PER 0002`'s unfiltered 20s capture landed inside CBS's slow/bursty `ETT` carousel dead window (`11.3s` silence / `18.3s` to `ETT-0` even in the 25s probe); (2) the Dec 30 53m/1h filtered captures dropped both `EIT` and `ETT` via a hardcoded `0x1d00–0x1e80` filter. |

---

## 5. Active Falsification Queue (Remaining Open Tests)

Items closed by `PER 0004` (5-network Three-Archetype `XDS` Split promoted as `INV-204`, `INV-303` elevated to `Tier-2 Candidate` on ABC + FOX, FOX Wave-2 `DTG1 = 0`, NBC primetime `AFD` + `708 Service 2/3` Spanish-track pause, and clean `< 0.1% TE` CBS/NBC/FOX primetime `PaintOn` replication) have been promoted or archived above. The following questions remain open as we design the executable invariant harness and Stage 1 `broadcast-truth-signals` classifier:

1. **`INV-303` & `INV-304` Tier-2 replication gates:**
   - **`INV-303` (Archetype-A two-half `XDS`):** Capture a second FOX genre/hour (scripted drama/comedy or syndicated show) supplying `>= 5` cumulative local avails to confirm whether local traffic slates (`0x01:0x03`) and `XDS → None` generalize beyond 1 reality show.
   - **`INV-304` (`RollUp → PopOn|PaintOn`):** Collect `>= 5` caught live-news breaks each on CBS and FOX, and design guards separating commercial breaks from `RollUp → PopOn` program-genre transitions (`NBC daytime t=2853.7s`) and mid-pod `RollUp(2)` commercials (now observed across all 4 major networks).
2. **Drama Act-return & show-bumper `PaintOn → PopOn` disambiguation:** Evaluate combining NBC's 5-frame `PaintOn(".") → EDM` sync-dot filter (`PER 0004`, currently single-drama scope), post-pulse sustained `PopOn` duration, caption row/anchor geometry, `XDS`, and text casing (accounting for the `1 / 17` ALL-CAPS ad counterexample) to separate Act returns and return bumpers from commercial spots.
3. **NBC `XdsResumed` (`95ee554`) break-exit latency & `INV-309` cross-show replication:** Capture additional NBC primetime and syndicated blocks under `0.1.0+95ee554+` to measure exact `XdsResumed` latency at Act returns and test whether `XDS` silence, `PaintOn(".")` sync dots, and `CEA-708 Service 2/3` Spanish-track pause generalize across NBC genres (comedy, sports, syndication) or replicate on another broadcaster.
4. **Additional-broadcaster (CW / PBS) wire profiles:** Survey non-big-four multiplexes (local CW affiliate and public-television PBS if receivable) under Wave 2 to measure `PSIP`, `PMT 0x87`, `XDS`, `DTG1` AFD, `AC-3 bsmod`, and underwriting/pledge-break behavior.
5. **Longitudinal multi-day drift detection (Executable Canon):** Turn Tier 1–3 invariants into an automated daily corpus-audit suite that runs over rotating multi-tower daypart captures and flags station encoder changes, `STT` clock drift, `AC-3 bsmod` changes, or new `PaintOn`/`XDS` counterexamples before they silently invalidate assumptions.
