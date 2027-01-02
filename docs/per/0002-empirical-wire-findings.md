# Empirical Field Study: Multi-Tower ATSC 1.0 Signals & Commercial-Boundary Precision

- **Linked RFC:** [0001-metadata-corpus-collector.md](../rfcs/0001-metadata-corpus-collector.md) (`stage: accepted`)
- **Feeds into:** [0003-broadcast-truth-signals.md](../rfcs/0003-broadcast-truth-signals.md) (Stage 1)
- **Date:** 2026-12-29
- **Tooling:** `aircheck` (`250dd4b+`), verified on 3 archived single-program recordings (`~5.75 GB` total) and 5 live ATSC 1.0 RF multiplexes (`30` virtual channels total).

This note captures early empirical findings outside chat so design assumptions can be reviewed, questioned, and checked against future multi-day corpora.

---

## 1. Physical RF Carriers vs. Virtual Channels (`major.minor`)

In analog NTSC television, "Channel 2" meant a literal radio frequency (`54–60 MHz`, VHF-Lo). In **ATSC 1.0 (8VSB)**, the number displayed on a TV (`2.1`, `6.1`, `8.1`, `12.1`, `32.1`) is **pure metadata**, decoupled from the radio frequency carrying it:

1. **One physical RF carrier = one `19.39 Mbps` MPEG-TS pipe** on a 6 MHz VHF or UHF channel (e.g., RF 12 at `207 MHz`, RF 24 at `533 MHz`).
2. **Legacy brand preservation (`major` number):** During the 2009 digital transition—and again during the 2017–2020 FCC Incentive Auction spectrum repack—stations moved to different UHF/VHF frequencies (or sold their transmitters outright and rented bandwidth on a neighbor's transmitter via **channel-sharing agreements**). Rather than losing decades of viewer recognition ("Watch Channel 2 News"), ATSC A/65 `PSIP` lets any RF carrier declare arbitrary **virtual channel numbers** (`major.minor`) in its `TVCT` (`PID 0x1FFB`, `table_id 0xC8`).
3. **Subchannels (`minor` number) & statistical multiplexing:** Because MPEG-2 HD only needs ~6–12 Mbps and SD only needs ~1.5–3 Mbps, stations pack **4 to 8 virtual channels** (their primary HD network feed, SD diginets, and sometimes a completely separate channel-sharing partner station) into one 19.39 Mbps transport stream.
4. **How a tuner resolves a virtual channel on the wire:**
   ```text
   RF Carrier (e.g., 533 MHz / RF 24)
     └─ PID 0x1FFB TVCT  ──▶  maps "2.1" -> program_number=3, source_id=1
     └─ PID 0x0000 PAT   ──▶  maps program_number=3 -> PMT PID 0x0030
     └─ PID 0x0030 PMT   ──▶  lists Video PID 0x0031, Audio PIDs 0x0034/0x0035, 0x87 advisory
     └─ PID 0x1FFB MGT   ──▶  maps EIT-k / ETT-k guide PIDs (0x1D00+, 0x1E00+) keyed by source_id
   ```
   A station's virtual channels don't even have to live on the same physical tower: in our 5-tower survey, one channel-sharing station's `.1` HD subchannel rides on the local ABC carrier while its `.2`, `.3`, and `.4` SD subchannels ride on the local CBS carrier.

---

## 2. Five-Tower Broadcaster Profile Matrix (30 Virtual Channels)

A 20-second live full-multiplex capture (`aircheck capture --rf <N>`) across five major local RF carriers revealed **five distinct station engineering profiles**:

| Carrier Profile | Band | Subchannels | `PMT 0x87` | `PSIP ETT` | `XDS` Observed | `STT` vs. NTP Skew |
|---|---|---:|---|---|---|---|
| **FOX affiliate + partner** | VHF-Hi | 6 | Present (absent on primary news/show) | Yes (`94`) | `0x01:0x05` (`TV-PG`, `TV-14`) | `+0.6s` |
| **ION national mux** | UHF | 8 | Present | Yes (`369`) | **Absent on all 8** | `+0.4s` |
| **ABC affiliate + partner** | UHF | 4 | Present | Yes (`62`) | `0x01:0x05` (`TV-G`, `TV-PG`, `None`) | **`+26.5s` slow** |
| **CBS affiliate + partner** | UHF | 6 | **Absent on all 6** | **Absent (`0`)** | Sparse `0x01:0x05` (`TV-14`) | `+1.8s` |
| **NBC affiliate + partner** | UHF | 6 | Present | Yes (`182`) | `0x01:0x05` + **`0x01:0x03` `ProgramName`** | `+3.1s` |

### Key Takeaways from the Multi-Tower Pass

- **Broadcast `PSIP STT` skew is station-specific:** Four of five towers match NTP UTC within `0.4–3.1s`, while one affiliate's `STT` lags by `26.5s` (consistent with omitting the `+18s` GPS leap offset plus ~8.5s playout delay). Separating `observed_at_utc_ms` from `stt_utc_ms` in `CorpusRecord` is mandatory.
- **No single signal is universal across all stations:** CBS omitted both `PMT 0x87` and `ETT` across all 6 subchannels; ION omitted `XDS` across all 8 subchannels; NBC populated live upstream `XDS 0x01:0x03` program titles (e.g., `"DATELINE"`). Downstream broadcast-truth classifiers cannot assume one network's signal matrix applies everywhere.
- **AFD behavior varies by subchannel:** While the primary ABC 720p59.94 feed held `DTG1` AFD locked at `10` across hours of programming and ads, an SD subchannel on the CBS carrier actively toggled `AFD 8 ↔ 0` within a 20-second window.

---

## 3. Sub-Second Commercial-Boundary & Show-Transition Study

Ingesting three archived recordings from the ABC affiliate (`~5.75 GB` total at `~112 MB/s` → `~2.36 MB` compressed, **`2,259×–2,578×` reduction**) and overlaying `aircheck timeline` PTS timestamps against video-based Comskip cut lists overturned two earlier hypotheses and surfaced a new ad-boundary signal:

### A. Correction: `XDS 0x01:0x05` Is Sub-Second Accurate on *Both* Break Entry and Exit

Earlier spot checks using coarse 3-second byte-offset probes suggested an ~18-second `XDS` break-exit lag. Re-measuring with exact MPEG-TS `PTS` timestamps disproved that lag:

| Recording & Boundary | Comskip Visual Cut | `XDS 0x01:0x05` Flip | Delta (`XDS − Comskip`) | Caption Context |
|---|---:|---:|---:|---|
| **Rec A** Break #1 entry | `290.7s` | `291.0s` (`→ None`) | **`+0.3s`** | `"We'll be right back."` → `0.6s` later ad begins |
| **Rec A** Break #1 exit | `440.7s` | `441.7s` (`→ TV-G`) | **`+1.0s`** | First interview caption at `441.2s` |
| **Rec A** Break #2 entry | `716.8s` | `716.9s` (`→ None`) | **`+0.1s`** | Break entry |
| **Rec A** Break #2 exit | `936.9s` | `937.8s` (`→ TV-G`) | **`+0.9s`** | Break exit |
| **Rec A** Break #3 entry | `1388.0s` | `1388.1s` (`→ None`) | **`+0.1s`** | `"Stay with us."` → `0.2s` later ad begins |
| **Rec A** Break #3 exit | `1638.2s` | `1619.4s` (`→ TV-G`) | **`−18.8s` (early!)** | Syndicated return bumper (`1619.4–1638.9s`, **zero captions**); host speaks at `1638.9s` (`+0.7s`!) |
| **Rec B** Live sports → show cut | `830.3s` | `830.6s` (`→ TV-G`) | **`+0.3s`** | Joined in progress; first show caption at `830.7s` |
| **Rec B** Shortened 10s break | `1130.3s–1140.2s` | `1130.5s–1141.0s` | **`+0.2s / +0.8s`** | Station skipped local pod to catch up after sports overrun |
| **Rec A / B / C** Next syndicated show start | — | `→ TV-G` | **`−0.15s to −0.25s`** | Immediately followed (`0.15–0.25s`) by top-row opening title caption |

**Why Break #3 looked "18s off":** It was actually `18.8s` *early*, not late—`XDS` flipped `TV-G` the exact second the station cut back to the upstream syndicated feed for a ~19-second uncaptioned promotional/return bumper, and Comskip cut past that silent bumper right to the first spoken line (`1638.9s`).

### B. Explaining Mid-Break `TV-G` Blips & Micro-Blinks

Two non-show `XDS` anomalies appeared across the three recordings, and both have clear non-visual fingerprints:

1. **19-second mid-break `TV-G` island (`Rec A` Break #3, `1449.2s–1468.2s`):** `XDS` returned to `TV-G` for 19.0s between two ad blocks, with **zero EIA-608 caption frames** during the entire 19 seconds (consistent with an uncaptioned syndicated promo/bumper). Real show segments resume captions within `0.1–2.0s`.
2. **0.33-second single-packet `None` micro-blink (`Rec B`, `1870.7s–1871.0s`):** Brief `TV-G → None → TV-G` flicker at a bumper splice; trivially rejected by a minimal debounce window (~2–3 seconds).

### C. New Signal Discovered: EIA-608 `PaintOn` (`0x14 0x29`) Marks Individual Ad Spots

In `Rec A` Break #3, **five consecutive commercial spots** (`1388.3s`, `1403.8s`, `1418.4s`, `1433.6s`, `1468.2s`) each began their very first caption cue with **`Cea608Mode::PaintOn` (`0x14 0x29`, Resume Direct Captioning)** before switching to `PopOn` for the rest of the ad—whereas the two syndicated quiz shows emitted **zero `PaintOn` commands** across >150 minutes of recordings. Every single `PaintOn` event in the corpus sat on an ad-spot boundary.

### D. Falsified Hypothesis: AC-3 `acmod`/`dialnorm` & `DTG1` AFD on This Affiliate

On the tested ABC affiliate, AC-3 stayed completely constant (`5.1` 384 kbps `dialnorm=-24` primary `eng`, `2.0` 192 kbps `-24` `spa`) and `DTG1` AFD stayed constant (`10`) across live sports, syndicated quiz shows, local news, and every commercial break. Neither signal triggers at commercial splices on this station.

### E. Separating Back-to-Back Syndicated Shows (Same `TV-G` Rating)

When two `TV-G` `PopOn` syndicated shows air back-to-back (`Rec B` and `Rec C`), three non-visual signals cleanly separate them:

1. **Closing caption credit** (`"Captioned by ..."`), followed by
2. A **`4.3-second` `XDS` drop (`TV-G → None → TV-G`)** across the syndication handoff bumper, followed within `0.2s` by
3. An **instantaneous caption-geometry jump** from lower-middle/bottom rows (`13–15`, `CEA-708 v=65..73`) to top-of-screen rows (`1–2`, `CEA-708 v=0`).

Conversely, a `PMT` version bump (`v=31 → v=0`, advisory unchanged `TV-G`) observed five minutes *into* the second show proved that bare `PMT` version rolls do **not** reliably mark program boundaries.

---

## 4. Wire-Parser Bugs Caught by Empirical Data

Testing `aircheck-wire` against real recordings and live RF carriers caught four spec/encoder edge cases that synthetic happy-path fixtures missed:

1. **MPEG-2 Open GOPs (`I(ref=2)` followed by `B(ref=0), B(ref=1)`):** Flushing a GOP on `temporal_reference == 0` prematurely emitted `I(2)` before its own `B(0)/B(1)` frames, scrambling ~223 `XDS` packets. Flushing only on `0xB3`/`0xB8` or a second `I`-frame dropped corrupted `XDS` checksums to **0 across 30.6 million packets**.
2. **`DTG1` AFD trailing zero stuffing:** Encoders pad `DTG1` with alternating `00 00` / `00 00 00` bytes before the next start code; canonical 5–6 byte slicing collapsed `4,785` false `AfdChanged` events to `1`.
3. **Per-PID PSIP `EIT` deduplication:** `EIT-0..EIT-3` share `table_id 0xCB`, `source_id`, and `section_number` across distinct MGT PIDs (`0x1D00+`), requiring `(pid, source_id, section_number)` keying.
4. **AC-3 per-frame DRC/CRC bytes:** Deduplicating on decoded `Ac3Header` instead of raw bytes `4..12` prevents firing on per-frame dynamic range compression (`compr`) changes.

---

## 5. Open Questions for Ongoing Continuous Capture

With continuous unlocked port `65001` collection running hourly on the primary carrier:

- Does over-the-air `PSIP EIT` (`0x1D00+`) ever update dynamically during live sports overruns or breaking news preemptions, or does it stay frozen on the planned grid?
- How consistent is the `608 [PaintOn]` ad-spot marker across different times of day (afternoon talk, evening news, prime time) and across other networks (CBS, NBC, FOX)?
- Do any other networks shift AC-3 `acmod`/`dialnorm` at ad breaks during full-length shows (a 20-second snapshot only catches steady state)?
- What is the true daily storage footprint and query profile after 3–7 days of continuous capture (to inform revisiting the `CorpusSink` storage two-way door before RFC 0001 `2→3`)?
