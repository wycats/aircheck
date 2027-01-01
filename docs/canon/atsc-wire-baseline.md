# ATSC 1.0 Wire Baseline

Present-tense reference for the unencrypted North American ATSC 1.0 (8VSB) broadcast signals and network-tuner interfaces verified directly against live terrestrial broadcasts and recorded MPEG-TS streams.

## 1. Network Tuner Acquisition Surfaces (HDHomeRun ATSC 1.0)

Standard SiliconDust ATSC 1.0 network tuners (such as the dual-tuner `HDFX-2US`) expose three acquisition layers over LAN without DRM or A3SA attestation:

| Layer | Interface | Payload |
|---|---|---|
| **Filtered program stream** | `GET http://<tuner>:5004/auto/v<major>.<minor>` | Single-program MPEG-TS (`PAT`, `PMT`, video, audio). Strips multiplex-level PSIP (`PID 0x1FFB`) and sibling subchannels. |
| **Raw RF multiplex** | `GET http://<tuner>:5004/auto/ch<rf>` | Unfiltered ~19.39 Mbps 8VSB transport stream carrying all subchannels on the physical RF carrier plus `PID 0x1FFB` (`MGT`, `TVCT`, `STT`) and `EIT`/`ETT` guide PIDs. |
| **Native control protocol** | TCP/UDP port `65001` | Direct tuner control (`/tunerN/channel`, `/tunerN/filter <pid-ranges>`, `/tunerN/target rtp://...`, `/tunerN/status`, `/tunerN/debug`) for custom hardware PID filtering and live RF demodulator telemetry (SNR, signal quality, symbol quality, error counters). |

Local HTTP status endpoints (`/discover.json`, `/status.json`, `/lineup.json`) expose active tuner locks, signal metrics, and scanned virtual channels without disturbing active streams.

## 2. Multiplex & PSIP Structure (`PID 0x1FFB`)

An ATSC 1.0 RF carrier multiplexes multiple virtual channels (often including channel-sharing partner stations) inside a single 188-byte MPEG-TS stream (`0x47` sync byte):

- `PID 0x0000` (`PAT`) maps program numbers to per-channel `PMT` PIDs.
- `PID 0x1FFB` carries base ATSC A/65 PSIP tables:
  - **`STT` (`0xCD`)**: GPS epoch seconds (`1980-01-06T00:00:00Z`) plus `gps_utc_offset` (18s as of 2026).
  - **`TVCT` (`0xC8`)**: Virtual channel `major.minor`, short name, `program_number`, and `source_id`.
  - **`MGT` (`0xC7`)**: Master Guide Table mapping `EIT-k` (`0xCB`) and `ETT-k` (`0xCC`) PIDs (commonly `0x1D00+` / `0x1E00+`, or station-specific ranges such as `0x1388+` / `0x13EC+`; slow/bursty `ETT` carousels can exhibit `>11–20s` gaps between bursts, so captures should span `>= 30s` before treating `ETT` as absent).
- `EIT` / `ETT` tables carry local broadcast titles, start times, minute-accurate runtimes, per-event `0x87` Content Advisory ratings, and Multiple String Structure (MSS) descriptions. Unlike cloud EPG feeds (Gracenote/TMS), OTA PSIP typically omits `Season`/`Episode` identifiers and `New` vs. rerun tags.
- **SCTE-35 (`stream_type 0x86`, `CUEI`):** Observed absent on tested local affiliate OTA broadcasts.

## 3. Non-Visual In-Band Program Signals

Inside a single virtual channel's MPEG-TS stream, rich structural signals are embedded in the `PMT` and in MPEG-2 video `user_data` (`00 00 01 B2`) without decoding video frames:

### Station Automation vs. Upstream Feed V-Chip (`PMT 0x87` vs. `XDS 0x01:0x05`)

- **`PMT` Descriptor `0x87` (ATSC Content Advisory):** Managed by the local station's playout automation. Reflects scheduled program ratings (`TV-G`, `TV-14`, or absent for unrated local news), **but can flip on wall-clock schedule during live sports overruns** even while an unrated live game is still airing.
- **`XDS` (`Class 0x01`, `Type 0x05`) in `GA94` Field 2 (`cc_type == 1`):** Embedded in the upstream syndicated program feed (EIA-608-E Section 9.5.1.5). Because FCC V-Chip rules mandate ratings on syndicated entertainment while exempting live sports, local news, and local commercials, upstream `XDS 0x01:0x05` stays `None`/absent during live sports overruns and local ad splices, and switches immediately when the video bus cuts to the rated syndicated feed.
  - Observed 2-byte US TV Parental Guidelines encoding `(b1, b2)`: `b1 = 0x48` (`bits 4..3 = 01` US TV, `bit 5 = D`); `b2` encodes `L/S/V` in bits `5..3` and rating tier in bits `2..0` (`000 = None` / `0x40`, `011 = TV-G` / `0x43`, `100 = TV-PG`, `101 = TV-14`, `110 = TV-MA`).
  - Observed commercial-boundary behavior arises from a **two-layer SDI VANC splice model** (upstream program feed/tape × local master-control ad-insertion bus; see [Broadcast Signal Invariants](broadcast-signal-invariants.md) `INV-204`, `INV-302`, `INV-303`, `INV-309`):
    1. **`InjectsNone` local ad bus (ABC primary, FOX network-fed primetime):** Upstream `XDS 0x01:0x05` stays rated across national/barter pods and the local ad bus actively asserts explicit `None` on local affiliate avails (within `<= 1.0s` of visual cuts on syndicated programming; on FOX primetime, local playout automation also overwrites `XDS 0x01:0x03 ProgramName` with literal commercial/promo traffic clip strings during local avails).
    2. **`SilentVanc` local ad bus (NBC, CW channel-share, CBS syndicated tapes, FOX daytime/overnight local transitions):** Local commercials omit Field-2 XDS altogether, producing deterministic `XdsSilence` / `XdsResumed` liveness transitions whenever any XDS-bearing upstream feed (rated or continuous `XDS = None` syndicated tape) cuts to commercials.
    3. **`UpstreamAbsent` network feed (CBS network feeds, ION national mux):** Primary upstream network feeds omit `0x01:0x05` V-Chip completely (`0` valid packets even during clean rated primetime), while syndicated tapes played on the same transmitter may still carry XDS and exhibit `SilentVanc` breaks.

### ATSC A/53 Closed Captions (`GA94` — `00 00 01 B2 47 41 39 34 03`)

Each `cc_data` triplet carries `(marker, b1, b2)` where `valid = (marker & 0x04) != 0` and `cc_type = marker & 0x03`:

- **`cc_type 0` (EIA-608 Field 1: CC1 `0x14` and CC2 `0x1C`):** Carries caption text, captioning mode (`0x14 0x20` pop-on, `0x14 0x25..0x27` roll-up 2/3/4, `0x14 0x29` paint-on), and explicit 15×32 screen placement via Preamble Address Codes (`b1 ∈ 0x10..0x17` for CC1, `0x18..0x1F` for CC2; `b2 >= 0x40`) and Tab Offsets (`0x17`/`0x1F` `0x21..0x23`).
- **`cc_type 1` (EIA-608 Field 2):** Carries XDS packets (`Start: b1 ∈ 0x01..0x0E`, `End: b1 == 0x0F`).
- **`cc_type 2 & 3` (CEA-708 DTVCC data and packet start):** Carries modern digital captions with up to 8 independent windows (`DefineWindow` `0x98..0x9F`) anchored on a 75×210 grid, preserving captioner placement clear of lower-third graphics, scoreboards, and game boards.

### Other Non-Visual Headers

- **`DTG1` (`00 00 01 B2 44 54 47 31`):** Active Format Description (AFD) emitted per picture/GOP (5–6 canonical bytes, often followed by variable MPEG-2 start-code zero-byte stuffing that parsers must ignore when detecting changes).
- **AC-3 Audio (`stream_type 0x81`):** Dual elementary streams (`PMT language = "eng"` primary and `"spa"` secondary/SAP) carrying per-frame `acmod` channel layouts (`1.0`, `2.0`, `5.1`), `dialnorm`, and bitstream mode **`bsmod`** (`0 = CM` Complete Main, `2 = VI` Visually Impaired / Audio Description, `4 = D` Dialogue). Tested broadcasters hold AC-3 structural headers constant across shows and breaks (`INV-203`), and **repurpose the `PMT language = "spa"` secondary stream across all three modes (`bsmod = 2 VI` on FOX and CBS, `bsmod = 4 D` mono `-27 dB` on PBS, vs. `bsmod = 0 CM` on ABC, NBC, and ION)**—so parsers and downstream apps must inspect `AC-3 bsmod` rather than relying on `PMT` ISO 639-2 language descriptors alone.

## 4. Wire-Parsing Invariants

1. **Display-order caption reassembly (anchor-interval MPEG-2 reordering & Sequence/GOP-level `DTG1` AFD):** `GA94` packets in MPEG-2 arrive in decode order (I/P/B frames), and North American ATSC 1.0 broadcasts routinely use both **Open GOPs** (`I(temporal_reference=2)` arriving before `B(0)` and `B(1)`), **field-coded 1080i**, and **long GOPs** (`> 64` pictures; e.g., `1.502s` ~90-picture `59.94p` GOPs, or intra-refresh streams with 10-bit `temporal_reference` wraparound). Because MPEG-2 B-pictures are never referenced and always arrive in display order immediately after the future reference anchor (`I` or `P`) they depend on, parsers only need to buffer the single current reference anchor (1 frame picture or 2 complementary field pictures sharing a `temporal_reference`), emit intervening B-pictures immediately in display order, and flush the held anchor on the next distinct reference anchor or Sequence/GOP header (`0xB3`/`0xB8`). This eliminates GOP buffer caps and wraparound sorting while keeping memory O(1) and flush latency to ~1–3 frames (~33–100 ms). `DTG1` AFD payloads occurring at Sequence or GOP header level (before the next `0x00` Picture Start) must be retained and attached to the following picture rather than dropped.
2. **EIA-608 2-byte control pairs, CC1/CC2 separation, and null resets:** When `(b1 & 0x7F) < 0x20`, `(b1, b2)` is a control code pair and `b2` must never be emitted as printable text. Consecutive identical control pairs on the same channel are error-resilience duplicates and must be deduplicated—but **CC1 (`0x14`) and CC2 (`0x1C`) must be tracked and tagged separately** (never merged into a single unnamed stream or shared dedup slot), and null padding pairs (`0x00 0x00`) must reset duplicate tracking so repeated commands separated by silent frames are not dropped.
3. **Complete CEA-708 command decoding & transcode awareness:** Parsers must expose all structural C1 commands (including `ClearWindows` `0x88`, `ToggleWindows` `0x8B`, `DeleteWindows` `0x8C`, `Reset` `0x8F`, and `DefineWindow` `0x98..0x9F`) with their service number (`s1..s6+`) intact—skipping an opcode silently makes absence look like empirical zero. Downstream consumers must also check whether a station carries native 42-column 708 geometry or a real-time 608→708 up-converter (`col_count == 32`, 2-char/frame cadence, `±1`-frame pipeline offset—observed from `-33.4ms` 708-ahead to `+33.4ms` 708-behind across tested plants).
4. **PTS vs. host wall clock:** Host wall-clock timestamps (`observed_at_utc_ms`) are subject to network/OS scheduling jitter and picture-reorder buffering (up to ~0.5–1.5s in GOP-buffered archives, or ~33–100 ms under anchor-interval reordering). Sub-second causal ordering and duration arithmetic between video-bound events (captions, `XDS`, `AFD`) must use signed 33-bit MPEG-2 `pts_90khz` deltas, never `observed_at_utc_ms`.
5. **Per-PID PSIP `EIT`/`ETT` deduplication & `STT` clock skew:** `EIT-0`, `EIT-1`, `EIT-2`, ... reuse `table_id 0xCB`, `source_id`, and `section_number` across distinct MGT-assigned PIDs (`0x1D00+` or station-specific ranges such as `0x1388+`), and events spanning a 3-hour `EIT` window boundary reuse the same `etm_id` across adjacent `ETT-k` / `ETT-(k+1)` PIDs with distinct `table_id_extension` bytes. Carousel deduplication for both `EIT` and `ETT` must include `pid` in its key so cross-boundary programs do not ping-pong across PIDs. Broadcast `PSIP STT` can lag host NTP wall clock by tens of seconds on misconfigured stations, so observation clocks and broadcast clocks must stay distinct.
6. **Canonical `DTG1` AFD & decoded `AC-3` deduplication:** Ignore trailing MPEG-2 zero-byte stuffing after canonical 5–6 byte `DTG1` payloads, and deduplicate `AC-3` on decoded structural header fields (`acmod`, `bsmod`, bitrate, sample rate, `dialnorm`) rather than raw frame bytes that include per-frame DRC/CRC data.
7. **Byte-offset vs. timeline coverage:** Padded DVR recordings may contain the target program at the start (normal runtime + long trailing pad) or shifted deep into the file (long sports overrun). Analysis cannot assume the program resides at a fixed tail offset.
8. **Deliberate `XDS` identical-packet deduplication boundary (`last_xds_raw`):** To prevent 1–3 Hz identical steady-state `XDS` repeats from inflating compressed corpus archives by an order of magnitude, `WireDemuxer` suppresses consecutive byte-identical valid `XDS` packets per `(program, class, packet_type)` while passing every change and every checksum-invalid fragment through. V-Chip (`0x01:0x05`) presence/absence liveness is preserved orthogonally via `VchipSilenceTracker` (`XdsSilence` / `XdsResumed` stamped with `last_vchip_pts_90khz`).
